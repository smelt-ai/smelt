//! 终端聚焦时 Tab / Shift+Tab 归终端（独立进程，避开 `nsh_platform_gpui::rt::JOBS` `OnceLock`）：
//! 真实挂载 `<SmeltNativeTerminal>`，前面放一个按钮（侧栏里的项）。按键要送到会话，焦点留在终端。

use std::{
    fs,
    io::{self, BufRead as _, BufReader, Read as _, Write as _},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gpui::{AnyWindowHandle, App, TestAppContext, VisualTestContext};
use nsh_core::element::description::SetDescription;
use nsh_platform_gpui::{AppOptions, AppView, Limits};
use serde_json::{Value, json};
use smelt_nsh::plugins::{PluginHost, Plugins};
use smelt_plugin_api::{
    self as api, Host, Machine, NotificationPermission, RuntimeKey,
    client::{Connector, RuntimeClient, RuntimeStream},
    model::{
        daemon_state::{DaemonSessionState, RuntimePresence},
        runtime_path::PathStyle,
        workspace_directory::WorkspaceDirectory,
    },
};

const SHELL: &str = r#"
import { View } from "nsh";
import { Slot } from "./slots.tsx";

export function Shell() {
  return (
    <View style={{ flex: 1 }}>
      <Slot id="probe" />
    </View>
  );
}
"#;

const PLUGIN: &str = r#"
import { host, signal, View } from "nsh";
import { SmeltButton, SmeltNativeTerminal } from "smelt/sdk";

const spec = { machine: null, session_id: "t-a", cwd: "/repo" };

export default function Probe() {
  const focusSeq = signal(0);
  host.on("test.focus", () => focusSeq.set(focusSeq() + 1));
  return (
    <View style={{ flex: 1, width: 800, height: 600 }}>
      <SmeltButton label="Sidebar item" onPress={() => {}} />
      <SmeltNativeTerminal
        spec={spec}
        focusSeq={focusSeq()}
        style={{ flex: 1 }}
        onStateChange={(e: any) => host.call("test.state", e).catch(() => {})}
      />
    </View>
  );
}
"#;

/// 扮演运行时的终端会话：应答打开请求，之后把客户端送来的字节全记下。
struct Session {
    received: Arc<Mutex<Vec<u8>>>,
}

impl Connector for Session {
    fn connect(&self) -> io::Result<RuntimeStream> {
        let (client, mut server) = RuntimeStream::pair()?;
        let received = Arc::clone(&self.received);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(server.try_clone().unwrap());
            let mut open = String::new();
            reader.read_line(&mut open).unwrap();
            let reply = json!({
                "ok": true,
                "rows": 24,
                "cols": 80,
                "replay_len": 0,
                "daemon_handles_color_requests": true,
                "daemon_answers_queries": true,
            });
            writeln!(server, "{reply}").unwrap();
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                received.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        Ok(client)
    }
}

struct TerminalHost {
    session: Arc<Session>,
}

impl Host for TerminalHost {
    fn machines(&self, _: &App) -> Vec<Machine> {
        vec![Machine {
            key: RuntimeKey::Local,
            name: "This Mac".into(),
            unavailable: None,
        }]
    }
    fn client(&self, _: &RuntimeKey, _: &App) -> Option<RuntimeClient> {
        None
    }
    fn connector(&self, _: &RuntimeKey, _: &App) -> Option<Arc<dyn Connector>> {
        Some(self.session.clone())
    }
    fn machine_online(&self, _: &RuntimeKey, _: &App) -> bool {
        true
    }
    fn connections(&self, _: &App) -> api::Connections {
        api::Connections::default()
    }
    fn view_shown(&self, _: &str, _: &App) -> bool {
        true
    }
    fn view_laid_out(&self, _: &str, _: &App) -> bool {
        true
    }
    fn main_window(&self, _: &App) -> Option<AnyWindowHandle> {
        None
    }
    fn window_active(&self, _: &App) -> bool {
        true
    }
    fn overlay_open(&self, _: &App) -> bool {
        false
    }
    fn path_style(&self, _: &RuntimeKey, _: &App) -> PathStyle {
        PathStyle::Posix
    }
    fn session_states(&self, _: &RuntimeKey, _: &App) -> Vec<DaemonSessionState> {
        Vec::new()
    }
    fn session_presence(&self, _: &RuntimeKey, _: &str, _: &App) -> Option<RuntimePresence> {
        None
    }
    fn workspace_directory(&self, _: &RuntimeKey, _: &App) -> Option<WorkspaceDirectory> {
        None
    }
    fn notification_permission(&self, _: &App) -> NotificationPermission {
        NotificationPermission::Unsupported
    }
}

fn press(cx: &mut VisualTestContext, key: &'static str) {
    cx.simulate_keystrokes(key);
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse(key).unwrap(),
    });
}

#[gpui::test]
fn a_focused_terminal_keeps_tab_and_shift_tab(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    nsh_platform_gpui::set_ui_sets(vec![
        nsh_base::registry(),
        smelt_nsh::testing::host_registry(),
    ]);
    let received: Arc<Mutex<Vec<u8>>> = Arc::default();
    let session = Arc::new(Session {
        received: Arc::clone(&received),
    });
    cx.update(|cx| {
        smelt_ui::init(cx);
        api::set_locale("en", cx);
        api::install(TerminalHost { session }, cx);
    });

    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("terminal_tab");
    let _ = fs::remove_dir_all(&root);

    let host = PluginHost::new();
    host.set_plugin_limits(Limits {
        memory_bytes: 32 << 20,
        load_budget: Duration::from_millis(250),
        call_budget: Duration::from_millis(120),
        ..Limits::default()
    });
    host.handle("state", |_plugin, call| {
        call.resolve(json!({
            "revision": 1,
            "locale": "en",
            "theme": smelt_nsh::testing::theme_state(16.),
        }));
    });
    let state: Arc<Mutex<String>> = Arc::default();
    {
        let state = Arc::clone(&state);
        host.handle("test.state", move |_plugin, call| {
            *state.lock().unwrap() = call.data().to_string();
            call.resolve(Value::Null);
        });
    }
    let errors: Arc<Mutex<Vec<String>>> = Arc::default();

    let (view, cx) = cx.add_window_view(|window, cx| {
        AppView::new(
            AppOptions {
                inline_root: true,
                ..AppOptions::default()
            },
            window,
            cx,
        )
    });
    {
        let errors = Arc::clone(&errors);
        let err_host = host.clone();
        view.update(cx, |view, _| {
            smelt_nsh::testing::register_terminal(view);
            view.on_app_error(move |error| {
                errors.lock().unwrap().push(error.to_string());
                err_host.on_app_error(error);
            });
        });
    }
    let ui_sets = vec![
        SetDescription::from(nsh_base::registry()),
        SetDescription::from(smelt_nsh::testing::host_registry()),
    ];
    let mut plugins = Plugins::new(&root.join("stage"), SHELL, ui_sets).unwrap();
    let plugin_dir = root.join("sources/probe");
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::write(plugin_dir.join("main.tsx"), PLUGIN).unwrap();
    plugins
        .install_entry("probe", &plugin_dir, "main.tsx", &[])
        .unwrap();
    let start = plugins.start();
    view.update(cx, |view, _| host.apply(view, start));

    let wait_for = |cx: &mut VisualTestContext, what: &str, done: &dyn Fn() -> bool| {
        let begin = Instant::now();
        loop {
            cx.run_until_parked();
            cx.update(|window, _| window.refresh());
            if done() {
                return;
            }
            assert!(
                begin.elapsed() < Duration::from_secs(10),
                "没等到{what}；终端状态 {}；会话收到 {:?}；errors={:?}",
                state.lock().unwrap(),
                String::from_utf8_lossy(&received.lock().unwrap()),
                errors.lock().unwrap(),
            );
            // 轮询例外：测试平台无引擎帧完成事件；周期 10ms，上限 10s。
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let got = |bytes: &'static [u8]| {
        let received = Arc::clone(&received);
        move || {
            received
                .lock()
                .unwrap()
                .windows(bytes.len())
                .any(|window| window == bytes)
        }
    };

    wait_for(cx, "终端连上", &|| {
        state.lock().unwrap().contains("live")
    });
    host.broadcast("test.focus", Value::Null);
    let begin = Instant::now();
    while !got(b"\x1b[A")() {
        // 焦点什么时候到终端没有事件可等：按「上」直到会话收到。
        assert!(begin.elapsed() < Duration::from_secs(10), "终端没拿到焦点");
        press(cx, "up");
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        std::thread::sleep(Duration::from_millis(10));
    }

    // 每个 Tab 后面再按一个别的键：焦点被挪走的话，那个键到不了会话。
    press(cx, "tab");
    wait_for(cx, "Tab 送到会话", &got(b"\t"));
    press(cx, "left");
    wait_for(cx, "Tab 之后的左键送到会话", &got(b"\x1b[D"));
    press(cx, "shift-tab");
    wait_for(cx, "Shift+Tab 送到会话", &got(b"\x1b[Z"));
    press(cx, "right");
    wait_for(cx, "Shift+Tab 之后的右键送到会话", &got(b"\x1b[C"));
}
