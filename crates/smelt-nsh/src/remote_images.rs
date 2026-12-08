//! 插件界面里 `http(s)` 图片（`<Image>`、`<Avatar>`）的下载通道。
//!
//! NSH 的图片加载器自己不带网络栈：宿主用 [`loader::set_transport`] 交给它一个
//! [`Transport`]。NSH 的 `net` 特性自带的 ureq 通道只认代理环境变量，而从访达或程序坞
//! 拉起的 Smelt 没有这些变量，走不了系统代理。这里改用 reqwest：和 Smelt 其它 HTTP 请求
//! 一样先看代理环境变量，没有再探测系统代理（macOS 网络设置、Windows 注册表）。
//!
//! 通道只管一次下载：逐跳跟随重定向，每一跳都过插件的网络权限（[`loader::redirect`]，
//! 不许从 https 降到 http）；整次下载限时 [`TIMEOUT`]、限量 [`MAX_BYTES`]，没人等了就停。
//! 去重、优先级、磁盘缓存（`~/Library/Caches/nsh/…/images` 这类系统缓存目录）和失败记忆
//! 仍由加载器负责。

use std::{
    io::Read,
    sync::{Arc, OnceLock, atomic::Ordering},
    time::Instant,
};

use nsh_core::image::{
    CacheHeaders, Fetched,
    loader::{self, Get, MAX_BYTES, MAX_REDIRECTS, TIMEOUT, Transport},
};
use reqwest::blocking::{Client, ClientBuilder, Response};

/// 让本进程所有插件界面的远程图片都走这条通道。只有第一次调用生效。
pub(crate) fn install() {
    loader::set_transport(Arc::new(Http::new(Client::builder)));
}

struct Http {
    builder: fn() -> ClientBuilder,
    /// 第一次下载时才建：阻塞客户端会起一条自己的运行时线程，没有远程图片的会话用不着。
    client: OnceLock<Result<Client, String>>,
}

impl Http {
    fn new(builder: fn() -> ClientBuilder) -> Self {
        Self {
            builder,
            client: OnceLock::new(),
        }
    }

    fn client(&self) -> Result<&Client, String> {
        self.client
            .get_or_init(|| {
                (self.builder)()
                    .user_agent(concat!("Smelt/", env!("CARGO_PKG_VERSION")))
                    // 每一跳都要先过权限检查，所以自己跟随。
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .map_err(|e| e.to_string())
            })
            .as_ref()
            .map_err(Clone::clone)
    }
}

impl Transport for Http {
    fn get(&self, get: Get<'_>) -> Result<Fetched, String> {
        let client = self.client()?;
        let deadline = Instant::now() + TIMEOUT;
        let mut url = get.url.to_owned();
        let mut redirects = Vec::new();
        let mut response = loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or("timed out")?;
            let mut request = client.get(&url).timeout(remaining);
            for (name, value) in get.headers {
                request = request.header(*name, value);
            }
            let response = request.send().map_err(|e| e.to_string())?;
            let status = response.status().as_u16();
            if !matches!(status, 301 | 302 | 303 | 307 | 308) {
                break response;
            }
            if redirects.len() == MAX_REDIRECTS {
                return Err("too many redirects".into());
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| format!("{url}: redirect without a Location"))?;
            match loader::redirect(get.access, &url, location) {
                Ok(next) => {
                    redirects.push(next.clone());
                    url = next;
                }
                Err(refusal) => return Ok(Fetched::refused(status, refusal)),
            }
        };

        let status = response.status().as_u16();
        let cache = cache_headers(&response);
        if status >= 300 {
            return Ok(Fetched::new(status, cache, Vec::new()).redirected(redirects));
        }
        let total = response.content_length().unwrap_or(0);
        if total > MAX_BYTES {
            return Err(format!("larger than {MAX_BYTES} bytes"));
        }
        let mut bytes = Vec::with_capacity(total as usize);
        let mut chunk = [0u8; 16 << 10];
        loop {
            if get.cancelled.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            let n = response.read(&mut chunk).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..n]);
            if bytes.len() as u64 > MAX_BYTES {
                return Err(format!("larger than {MAX_BYTES} bytes"));
            }
            (get.progress)(bytes.len() as u64, total);
        }
        Ok(Fetched::new(status, cache, bytes).redirected(redirects))
    }
}

fn cache_headers(response: &Response) -> CacheHeaders {
    CacheHeaders::from_lookup(|name| {
        let values: Vec<&str> = response
            .headers()
            .get_all(name)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        (!values.is_empty()).then(|| values.join(", "))
    })
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    use nsh_core::{
        access::{Access, Capabilities},
        image::loader::{Context, read_now, resolve},
    };

    use super::*;

    /// 本机起一个只答 `routes` 的 HTTP 服务（每个连接答一次），返回它的地址。
    fn serve(routes: Vec<(&'static str, String)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut line = String::new();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                reader.read_line(&mut line).unwrap();
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap() <= 2 {
                        break;
                    }
                }
                let path = line.split(' ').nth(1).unwrap_or("");
                let reply = routes.iter().find(|(p, _)| *p == path).map_or(
                    "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n",
                    |(_, r)| r.as_str(),
                );
                stream.write_all(reply.as_bytes()).unwrap();
            }
        });
        addr
    }

    fn context(access: Access) -> Context {
        Context {
            access: Arc::new(access),
            // 测试连本机服务，不能被开发机的系统代理截走。
            transport: Some(Arc::new(Http::new(|| Client::builder().no_proxy()))),
            ..Context::default()
        }
    }

    #[test]
    fn follows_redirects_to_the_image() {
        let addr = serve(vec![
            (
                "/avatar",
                "HTTP/1.1 302 Found\r\nlocation: /cdn/a.png?sign=x\r\ncontent-length: 0\r\n\r\n"
                    .into(),
            ),
            (
                "/cdn/a.png?sign=x",
                "HTTP/1.1 200 OK\r\ncontent-type: image/png\r\ncontent-length: 4\r\n\r\nPNG!"
                    .into(),
            ),
        ]);
        let location = resolve(&format!("http://{addr}/avatar"), None).unwrap();
        let image = read_now(&location, &context(Access::default())).unwrap();
        assert_eq!(image.bytes(), b"PNG!");
    }

    #[test]
    fn refuses_redirects_the_plugin_may_not_follow() {
        let addr = serve(vec![(
            "/avatar",
            "HTTP/1.1 302 Found\r\nlocation: http://localhost/a.png\r\ncontent-length: 0\r\n\r\n"
                .into(),
        )]);
        let access = Access {
            declared: Capabilities::from_json(
                &serde_json::json!({ "network": { "hosts": ["127.0.0.1"] } }),
            )
            .unwrap(),
            granted: None,
        };
        let location = resolve(&format!("http://{addr}/avatar"), None).unwrap();
        let error = read_now(&location, &context(access)).unwrap_err();
        assert!(error.contains("not granted"), "{error}");
    }
}
