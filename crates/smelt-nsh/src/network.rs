use std::{
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use futures_util::stream;
use nsh_engine::{
    FetchEvent, FetchEvents, FetchTask, HttpBody, HttpCache, HttpHead, HttpRequest, Network,
};
use tokio::{
    runtime::Runtime,
    sync::{mpsc, watch},
    task::AbortHandle,
};

pub(crate) fn network() -> Arc<dyn Network> {
    static NETWORK: OnceLock<Arc<ReqwestNetwork>> = OnceLock::new();
    NETWORK
        .get_or_init(|| Arc::new(ReqwestNetwork::new()))
        .clone()
}

struct ReqwestNetwork {
    runtime: Runtime,
    follow: reqwest::Client,
    manual: reqwest::Client,
}

impl ReqwestNetwork {
    fn new() -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("nsh-fetch")
            .build()
            .expect("create fetch runtime");
        let client = |policy| {
            reqwest::Client::builder()
                .redirect(policy)
                .connect_timeout(Duration::from_secs(30))
                .build()
                .expect("create fetch client")
        };
        Self {
            runtime,
            follow: client(reqwest::redirect::Policy::limited(20)),
            manual: client(reqwest::redirect::Policy::none()),
        }
    }
}

type Events = Arc<Mutex<FetchEvents>>;

fn emit(events: &Events, event: FetchEvent) {
    (events.lock().expect("fetch events"))(event);
}

impl Network for ReqwestNetwork {
    fn fetch(&self, request: HttpRequest, events: FetchEvents) -> Box<dyn FetchTask> {
        let client = if request.follow_redirects {
            self.follow.clone()
        } else {
            self.manual.clone()
        };
        let (tx, rx) = if matches!(request.body, HttpBody::Stream) {
            let (tx, rx) = mpsc::unbounded_channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let (paused, pause_rx) = watch::channel(false);
        let events = Arc::new(Mutex::new(events));
        let future = self.runtime.spawn(async move {
            if let Err(error) = run(client, request, rx, pause_rx, events.clone()).await {
                emit(&events, FetchEvent::Failed(error));
            }
        });
        Box::new(Task {
            abort: future.abort_handle(),
            body: tx,
            paused,
        })
    }
}

struct Task {
    abort: AbortHandle,
    body: Option<mpsc::UnboundedSender<Vec<u8>>>,
    paused: watch::Sender<bool>,
}

impl FetchTask for Task {
    fn send(&mut self, chunk: Vec<u8>) {
        if let Some(body) = &self.body {
            let _ = body.send(chunk);
        }
    }
    fn finish(&mut self) {
        self.body.take();
    }
    fn pause(&mut self, paused: bool) {
        self.paused.send_replace(paused);
    }
    fn cancel(self: Box<Self>) {
        self.abort.abort();
    }
}

async fn run(
    client: reqwest::Client,
    request: HttpRequest,
    body: Option<mpsc::UnboundedReceiver<Vec<u8>>>,
    mut paused: watch::Receiver<bool>,
    events: Events,
) -> Result<(), String> {
    if request.cache == HttpCache::OnlyIfCached {
        return Err("no cached response (`cache: \"only-if-cached\"`)".into());
    }
    let url = reqwest::Url::parse(&request.url).map_err(|e| e.to_string())?;
    let method =
        reqwest::Method::from_bytes(request.method.as_bytes()).map_err(|e| e.to_string())?;
    let post = method == reqwest::Method::POST;
    let mut builder = client.request(method, url.clone());
    for (name, value) in &request.headers {
        builder = builder.header(name, value);
    }
    let streamed = matches!(request.body, HttpBody::Stream);
    builder = match request.body {
        HttpBody::Empty => builder,
        HttpBody::Bytes(bytes) => builder.body(bytes),
        HttpBody::Stream => {
            let rx = body.expect("stream body channel");
            let body_events = events.clone();
            let chunks = stream::unfold((rx, body_events), |(mut rx, events)| async move {
                loop {
                    emit(&events, FetchEvent::BodyWanted);
                    match rx.recv().await {
                        Some(chunk) if chunk.is_empty() => continue,
                        Some(chunk) => return Some((Ok::<_, std::io::Error>(chunk), (rx, events))),
                        None => return None,
                    }
                }
            });
            builder.body(reqwest::Body::wrap_stream(chunks))
        }
    };
    let built = builder.build().map_err(|e| e.to_string())?;
    let requested = built.url().clone();
    let mut response = client.execute(built).await.map_err(|e| e.to_string())?;
    // reqwest returns the redirect when its request body cannot be replayed.
    if request.follow_redirects
        && streamed
        && (matches!(response.status().as_u16(), 307 | 308)
            || (!post && matches!(response.status().as_u16(), 301 | 302)))
        && response.headers().contains_key(reqwest::header::LOCATION)
    {
        return Err("cannot follow redirect with a non-replayable streamed body".into());
    }
    let status = response.status();
    emit(
        &events,
        FetchEvent::Head(HttpHead {
            status: status.as_u16(),
            status_text: status.canonical_reason().unwrap_or_default().to_owned(),
            url: response.url().to_string(),
            redirected: *response.url() != requested,
            headers: response
                .headers()
                .iter()
                .map(|(name, value)| {
                    (
                        name.to_string(),
                        String::from_utf8_lossy(value.as_bytes()).into_owned(),
                    )
                })
                .collect(),
        }),
    );
    loop {
        while *paused.borrow_and_update() {
            if paused.changed().await.is_err() {
                return Ok(());
            }
        }
        match response.chunk().await.map_err(|e| e.to_string())? {
            Some(chunk) => emit(&events, FetchEvent::Data(chunk.to_vec())),
            None => {
                emit(&events, FetchEvent::End);
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use nsh_engine::{FetchEvent, FetchTask, HttpBody, HttpCache, HttpRequest};
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{TcpListener, TcpStream},
        sync::mpsc::{self, Receiver},
        time::Duration,
    };

    const WAIT: Duration = Duration::from_secs(10);

    fn server(f: impl Fn(TcpStream) + Send + 'static) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                f(stream.unwrap());
            }
        });
        format!("http://{addr}")
    }

    fn head(stream: &mut BufReader<TcpStream>) -> String {
        let mut head = String::new();
        loop {
            let mut line = String::new();
            assert_ne!(stream.read_line(&mut line).unwrap(), 0);
            head.push_str(&line);
            if line == "\r\n" {
                return head;
            }
        }
    }

    fn start(request: HttpRequest) -> (Box<dyn FetchTask>, Receiver<FetchEvent>) {
        let (tx, rx) = mpsc::channel();
        let task = super::network().fetch(
            request,
            Box::new(move |e| {
                let _ = tx.send(e);
            }),
        );
        (task, rx)
    }

    fn event(rx: &Receiver<FetchEvent>) -> FetchEvent {
        rx.recv_timeout(WAIT).unwrap()
    }

    fn response(rx: &Receiver<FetchEvent>) -> (nsh_engine::HttpHead, Vec<u8>) {
        let FetchEvent::Head(head) = event(rx) else {
            panic!("expected head")
        };
        let mut bytes = Vec::new();
        loop {
            match event(rx) {
                FetchEvent::Data(data) => bytes.extend(data),
                FetchEvent::End => return (head, bytes),
                e => panic!("unexpected {e:?}"),
            }
        }
    }

    #[test]
    fn plugin_fetch_round_trips_through_reqwest() {
        struct Sink;
        impl nsh_engine::MountSink for Sink {
            fn submit(&self, _: nsh_core::MountBatch) {}
        }

        let url = server(|stream| {
            let mut r = BufReader::new(stream);
            assert!(head(&mut r).starts_with("GET /quote HTTP/1.1\r\n"));
            r.get_mut()
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nquote",
                )
                .unwrap();
        });
        let source = format!(
            r#"import {{ host }} from "nsh";
fetch({:?}).then(response => response.text())
  .then(text => host.post("probe", text));"#,
            format!("{url}/quote")
        );
        let code = nsh_bundler::compile_module("App.tsx", &source, &[]).unwrap();
        let mut capabilities = nsh_core::access::Capabilities::all();
        capabilities.host = vec!["probe".into()];
        let policy = nsh_engine::Policy {
            declared: Some(capabilities),
            ..nsh_engine::Policy::default()
        };
        let (tx, rx) = mpsc::channel();
        let host = nsh_engine::HostChannel::new();
        host.handle("probe", move |call| tx.send(call.data().clone()).unwrap());
        let mut config = nsh_engine::EngineConfig::new(nsh_engine::App::Js(
            nsh_engine::Bundle::source(String::new()),
        ));
        config.network = Some(super::network());
        let engine =
            nsh_engine::Engine::start(config, || nsh_core::ApproxTextEngine, Sink).unwrap();
        engine.control().load_plugin(
            nsh_engine::PluginConfig::new(
                "quote",
                nsh_engine::Bundle::source(code).with_policy(policy),
            )
            .with_host(host),
        );
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), "quote");
    }

    #[test]
    fn response_and_duplicate_headers() {
        let url = server(|stream| {
            let mut r = BufReader::new(stream);
            let h = head(&mut r).to_lowercase();
            assert!(h.starts_with("get /test http/1.1\r\n"));
            assert!(h.contains("x-test: one\r\n") && h.contains("x-test: two\r\n"));
            r.get_mut().write_all(b"HTTP/1.1 404 Not Found\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnope").unwrap();
        });
        let mut request = HttpRequest::new("GET", format!("{url}/test"));
        request.headers = vec![
            ("X-Test".into(), "one".into()),
            ("X-Test".into(), "two".into()),
        ];
        let (_task, rx) = start(request);
        let (head, data) = response(&rx);
        assert_eq!(head.status, 404);
        assert_eq!(head.status_text, "Not Found");
        assert_eq!(head.url, format!("{url}/test"));
        assert!(!head.redirected);
        assert_eq!(
            head.headers
                .iter()
                .filter(|(k, _)| k == "set-cookie")
                .count(),
            2
        );
        assert_eq!(data, b"nope");
    }

    #[test]
    fn upload_stream_wants_each_chunk() {
        let url = server(|stream| {
            let mut r = BufReader::new(stream);
            assert!(
                head(&mut r)
                    .to_lowercase()
                    .contains("transfer-encoding: chunked")
            );
            let mut data = Vec::new();
            loop {
                let mut size = String::new();
                r.read_line(&mut size).unwrap();
                let n = usize::from_str_radix(size.trim(), 16).unwrap();
                let mut chunk = vec![0; n + 2];
                r.read_exact(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&chunk[..n]);
            }
            write!(
                r.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                data.len()
            )
            .unwrap();
            r.get_mut().write_all(&data).unwrap();
        });
        let mut request = HttpRequest::new("POST", url);
        request.body = HttpBody::Stream;
        let (mut task, rx) = start(request);
        for chunk in [b"hello ".as_slice(), b"world"] {
            assert!(matches!(event(&rx), FetchEvent::BodyWanted));
            task.send(chunk.to_vec());
        }
        assert!(matches!(event(&rx), FetchEvent::BodyWanted));
        task.finish();
        assert_eq!(response(&rx).1, b"hello world");
    }

    #[test]
    fn redirect_and_manual() {
        let url = server(|stream| {
            let mut r = BufReader::new(stream);
            let h = head(&mut r);
            if h.starts_with("GET /a ") {
                r.get_mut().write_all(b"HTTP/1.1 302 Found\r\nLocation: /b\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            } else {
                r.get_mut()
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .unwrap();
            }
        });
        let (_task, rx) = start(HttpRequest::new("GET", format!("{url}/a")));
        let (head, data) = response(&rx);
        assert!(head.redirected);
        assert_eq!(head.url, format!("{url}/b"));
        assert_eq!(data, b"ok");
        let mut request = HttpRequest::new("GET", format!("{url}/a"));
        request.follow_redirects = false;
        let (_task, rx) = start(request);
        let (head, _) = response(&rx);
        assert_eq!(head.status, 302);
        assert!(!head.redirected);
    }

    #[test]
    fn only_if_cached_and_invalid_url_fail() {
        let mut request = HttpRequest::new("GET", "http://127.0.0.1/");
        request.cache = HttpCache::OnlyIfCached;
        let (_task, rx) = start(request);
        assert!(matches!(event(&rx), FetchEvent::Failed(_)));
        let (_task, rx) = start(HttpRequest::new("GET", "not a url"));
        assert!(matches!(event(&rx), FetchEvent::Failed(_)));
    }

    #[test]
    fn redirect_removes_credentials_across_origins() {
        let (seen, received) = mpsc::channel();
        let target = server(move |stream| {
            let mut r = BufReader::new(stream);
            seen.send(head(&mut r).to_lowercase()).unwrap();
            r.get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
        });
        let source = server(move |stream| {
            let mut r = BufReader::new(stream);
            head(&mut r);
            write!(r.get_mut(), "HTTP/1.1 302 Found\r\nLocation: {target}/next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        });
        let mut req = HttpRequest::new("GET", source);
        req.headers = vec![
            ("Authorization".into(), "Bearer secret".into()),
            ("Cookie".into(), "secret=yes".into()),
            ("X-Test".into(), "kept".into()),
        ];
        let (_task, rx) = start(req);
        response(&rx);
        let h = received.recv_timeout(WAIT).unwrap();
        assert!(!h.contains("authorization:"));
        assert!(!h.contains("cookie:"));
        assert!(h.contains("x-test: kept"));
    }

    #[test]
    fn redirect_307_replays_bytes_but_fails_for_stream() {
        let url = server(|stream| {
            let mut r = BufReader::new(stream);
            let h = head(&mut r).to_lowercase();
            if h.starts_with("post /first ") {
                r.get_mut().write_all(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /second\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            } else {
                let mut data = [0; 5];
                r.read_exact(&mut data).unwrap();
                assert_eq!(&data, b"hello");
                r.get_mut()
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .unwrap();
            }
        });
        let mut req = HttpRequest::new("POST", format!("{url}/first"));
        req.body = HttpBody::Bytes(b"hello".to_vec());
        let (_task, rx) = start(req);
        assert_eq!(response(&rx).1, b"ok");
        let mut req = HttpRequest::new("POST", format!("{url}/first"));
        req.body = HttpBody::Stream;
        let (mut task, rx) = start(req);
        loop {
            match event(&rx) {
                FetchEvent::BodyWanted => task.finish(),
                FetchEvent::Failed(error) => {
                    assert!(error.contains("non-replayable"));
                    break;
                }
                e => panic!("unexpected {e:?}"),
            }
        }
    }

    #[test]
    fn redirect_308_stream_is_not_replayed() {
        let url = server(|stream| {
            let mut r = BufReader::new(stream);
            let h = head(&mut r);
            assert!(h.starts_with("POST /first "));
            r.get_mut().write_all(b"HTTP/1.1 308 Permanent Redirect\r\nLocation: /second\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        });
        let mut req = HttpRequest::new("POST", format!("{url}/first"));
        req.body = HttpBody::Stream;
        let (mut task, rx) = start(req);
        loop {
            match event(&rx) {
                FetchEvent::BodyWanted => task.finish(),
                FetchEvent::Failed(error) => {
                    assert!(error.contains("non-replayable"));
                    break;
                }
                e => panic!("unexpected {e:?}"),
            }
        }
    }

    #[test]
    fn url_credentials_are_not_a_redirect() {
        let url = server(|stream| {
            let mut r = BufReader::new(stream);
            let h = head(&mut r).to_lowercase();
            assert!(h.contains("authorization: basic dxnlcjpwyxnz"));
            r.get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
        });
        let url = url.replacen("http://", "http://user:pass@", 1);
        let (_task, rx) = start(HttpRequest::new("GET", url));
        let (head, _) = response(&rx);
        assert!(!head.redirected);
        assert!(!head.url.contains("user:pass"));
    }

    #[test]
    fn pause_and_resume_response() {
        let (connected, ready) = mpsc::channel();
        let (release, go) = mpsc::channel();
        let go = std::sync::Mutex::new(go);
        let url = server(move |stream| {
            let mut r = BufReader::new(stream);
            head(&mut r);
            connected.send(()).unwrap();
            go.lock().unwrap().recv_timeout(WAIT).unwrap();
            r.get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndata")
                .unwrap();
        });
        let (mut task, rx) = start(HttpRequest::new("GET", url));
        ready.recv_timeout(WAIT).unwrap();
        task.pause(true);
        release.send(()).unwrap();
        assert!(matches!(event(&rx), FetchEvent::Head(_)));
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(200)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        task.pause(false);
        let mut data = Vec::new();
        loop {
            match event(&rx) {
                FetchEvent::Data(chunk) => data.extend(chunk),
                FetchEvent::End => break,
                e => panic!("unexpected {e:?}"),
            }
        }
        assert_eq!(data, b"data");
    }

    #[test]
    fn truncated_body_fails_after_head() {
        let url = server(|stream| {
            let mut r = BufReader::new(stream);
            head(&mut r);
            r.get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nabc")
                .unwrap();
        });
        let (_task, rx) = start(HttpRequest::new("GET", url));
        assert!(matches!(event(&rx), FetchEvent::Head(_)));
        assert!(matches!(event(&rx), FetchEvent::Data(_)));
        assert!(matches!(event(&rx), FetchEvent::Failed(_)));
    }

    #[test]
    fn cancel_during_stream_upload_closes_connection() {
        let (closed, result) = mpsc::channel();
        let (started, ready) = mpsc::channel();
        let url = server(move |stream| {
            let mut r = BufReader::new(stream);
            head(&mut r);
            started.send(()).unwrap();
            r.get_mut().set_read_timeout(Some(WAIT)).unwrap();
            closed
                .send(matches!(r.get_mut().read(&mut [0; 1]), Ok(0)))
                .unwrap();
        });
        let mut req = HttpRequest::new("POST", url);
        req.body = HttpBody::Stream;
        let (task, rx) = start(req);
        assert!(matches!(event(&rx), FetchEvent::BodyWanted));
        ready.recv_timeout(WAIT).unwrap();
        task.cancel();
        assert!(result.recv_timeout(WAIT).unwrap());
        assert!(rx.recv_timeout(WAIT).is_err());
    }

    #[test]
    fn cancel_closes_waiting_connection() {
        let (started, ready) = mpsc::channel();
        let (closed, result) = mpsc::channel();
        let url = server(move |stream| {
            let mut r = BufReader::new(stream);
            head(&mut r);
            started.send(()).unwrap();
            r.get_mut().set_read_timeout(Some(WAIT)).unwrap();
            let n = r.get_mut().read(&mut [0; 1]);
            closed.send(matches!(n, Ok(0))).unwrap();
        });
        let (task, rx) = start(HttpRequest::new("GET", url));
        ready.recv_timeout(WAIT).unwrap();
        task.cancel();
        assert!(result.recv_timeout(WAIT).unwrap());
        assert!(rx.recv_timeout(WAIT).is_err());
    }
}
