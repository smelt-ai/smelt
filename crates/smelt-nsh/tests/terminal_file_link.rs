//! 终端里 Cmd+点击文件链接，弹出和对话页一样的预览（独立进程，避开 `nsh_platform_gpui::rt::JOBS`
//! `OnceLock`）：挂真实的 `plugins/sessions/terminal_pane.tsx`，会话回放 Claude Code 那样的 OSC 8
//! 相对路径链接。

use std::{
    fs,
    io::{self, BufRead as _, BufReader, Read as _, Write as _},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gpui::{
    AnyWindowHandle, App, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext,
    VisualTestContext, point, px,
};
use nsh_core::element::description::SetDescription;
use nsh_core::host_channel::{HostAnswer, HostBlob};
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
import { View } from "nsh";
import { TerminalPane } from "./terminal_pane.tsx";

export default function Probe() {
  return (
    <View style={{ width: 800, height: 600 }}>
      <TerminalPane args={{ machine: null, session_id: "t-a", cwd: "@CWD@" }} />
    </View>
  );
}
"#;

/// 扮演运行时的终端会话：应答打开请求，回放固定的一屏。
struct Session {
    replay: String,
}

impl Connector for Session {
    fn connect(&self) -> io::Result<RuntimeStream> {
        let (client, mut server) = RuntimeStream::pair()?;
        let replay = self.replay.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(server.try_clone().unwrap());
            let mut open = String::new();
            reader.read_line(&mut open).unwrap();
            let reply = json!({
                "ok": true,
                "rows": 24,
                "cols": 80,
                "replay_len": replay.len(),
                "daemon_handles_color_requests": true,
                "daemon_answers_queries": true,
            });
            writeln!(server, "{reply}").unwrap();
            server.write_all(replay.as_bytes()).unwrap();
            let mut buf = [0u8; 4096];
            while let Ok(1..) = reader.read(&mut buf) {}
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

#[gpui::test]
fn cmd_click_on_a_file_link_opens_the_conversation_preview(cx: &mut TestAppContext) {
    // 看预览弹窗开没开要靠 GPUI 的 a11y 树。
    // SAFETY: nextest 每个测试单独一个进程，函数一开头就设，此时没有别的线程在读写环境变量。
    unsafe {
        std::env::set_var("GPUI_A11Y_ACTIVE", "1");
    }
    cx.executor().allow_parking();
    nsh_platform_gpui::set_ui_sets(vec![
        nsh_base::registry(),
        smelt_nsh::testing::host_registry(),
    ]);

    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("terminal_file_link");
    let _ = fs::remove_dir_all(&root);
    let cwd = root.join("work");
    fs::create_dir_all(cwd.join("out")).unwrap();
    let file = cwd.join("out").join("notes.txt");
    fs::write(&file, "hello").unwrap();
    fs::write(cwd.join("out/garden.png"), "").unwrap();

    let session = Arc::new(Session {
        replay: "\x1b]8;id=a;out/notes.txt:3\x07Overview of the garden\x1b]8;;\x07\r\n".repeat(10)
            + &"\x1b]8;id=b;out/garden.png\x07Whole garden, seen from above\x1b]8;;\x07\r\n"
                .repeat(10),
    });
    cx.update(|cx| {
        smelt_ui::init(cx);
        api::set_locale("en", cx);
        api::install(TerminalHost { session }, cx);
    });

    let host = PluginHost::new();
    host.set_plugin_limits(Limits {
        memory_bytes: 64 << 20,
        load_budget: Duration::from_secs(2),
        call_budget: Duration::from_secs(1),
        ..Limits::default()
    });
    host.handle("state", |_plugin, call| {
        call.resolve(json!({
            "revision": 1,
            "locale": "en",
            "theme": smelt_nsh::testing::theme_state(16.),
            "machines_meta": [],
            "sessions_data": [],
        }));
    });
    let opened: Arc<Mutex<Vec<Value>>> = Arc::default();
    {
        let opened = Arc::clone(&opened);
        host.handle("call", move |_plugin, call| {
            let data = call.data().clone();
            opened
                .lock()
                .unwrap()
                .push(json!([data["machine"], data["method"], data["params"]]));
            let image = data["params"]["path"]
                .as_str()
                .is_some_and(|path| path.ends_with(".png"));
            if image {
                call.answer(HostAnswer {
                    value: json!({"ok": true, "value": {"content": {"kind": "image", "mime": "image/png", "data": null}}}),
                    blobs: vec![HostBlob {
                        at: "/value/content/data".into(),
                        bytes: include_bytes!("../../../assets/icon-1024.png").to_vec().into(),
                        mime: "image/png".into(),
                    }],
                });
                return;
            }
            call.answer(HostAnswer {
                value: json!({"ok": true, "value": {"content": {"kind": "text", "text": null}}}),
                blobs: vec![HostBlob {
                    at: "/value/content/text".into(),
                    bytes: b"hello".to_vec().into(),
                    mime: "text/plain".into(),
                }],
            });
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
    let repo_plugins = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    let sessions = repo_plugins.join("sessions");
    plugins.set_modules(smelt_nsh::discover_module_packages(&[
        smelt_nsh::SourceDir {
            path: repo_plugins,
            source: smelt_nsh::PluginSource::Builtin,
            watch: false,
        },
    ]));
    let plugin_dir = root.join("sources/probe");
    fs::create_dir_all(&plugin_dir).unwrap();
    for name in ["terminal_pane.tsx", "model.js"] {
        fs::copy(sessions.join(name), plugin_dir.join(name)).unwrap();
    }
    fs::write(
        plugin_dir.join("main.tsx"),
        PLUGIN.replace("\"@CWD@\"", &json!(cwd).to_string()),
    )
    .unwrap();
    plugins
        .install_entry(
            "probe",
            &plugin_dir,
            "main.tsx",
            &["smelt/conversation".to_owned()],
        )
        .unwrap();
    let start = plugins.start();
    view.update(cx, |view, _| host.apply(view, start));

    let link = point(px(60.), px(100.));
    let tree = |cx: &mut VisualTestContext| {
        cx.update(|window, _| window.debug_a11y_tree_json())
            .unwrap_or_default()
    };
    let settle = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        // 轮询例外：测试平台无引擎帧完成事件；周期 10ms，上限由调用处定。
        std::thread::sleep(Duration::from_millis(10));
    };

    // 会话什么时候画出来没有事件可等：Cmd+点击直到打开文件。
    let begin = Instant::now();
    while opened.lock().unwrap().is_empty() {
        assert!(
            begin.elapsed() < Duration::from_secs(15),
            "点了没打开；errors={:?}；{}",
            errors.lock().unwrap(),
            tree(cx),
        );
        cx.simulate_click(link, Modifiers::command());
        settle(cx);
    }
    assert_eq!(
        opened.lock().unwrap()[0],
        json!([null, "file.open", { "path": file }])
    );
    // 标题是相对会话目录的路径加行号。
    let title = format!("{}:3", Path::new("out").join("notes.txt").display());
    let title = json!(title).to_string();
    let begin = Instant::now();
    while !tree(cx).contains(title.trim_matches('"')) {
        assert!(
            begin.elapsed() < Duration::from_secs(10),
            "没弹出预览；errors={:?}；{}",
            errors.lock().unwrap(),
            tree(cx),
        );
        settle(cx);
    }
    // 弹窗在按下时就开了，手松开时落在遮罩上，不能把它关掉。
    cx.simulate_mouse_up(link, MouseButton::Left, Modifiers::command());
    for _ in 0..30 {
        settle(cx);
    }
    assert!(
        tree(cx).contains(title.trim_matches('"')),
        "松手把预览关掉了"
    );

    // 图片能双击放大，和看大图一样。
    let until = |cx: &mut VisualTestContext, what: &str, shown: bool| {
        let begin = Instant::now();
        while tree(cx).contains(what) != shown {
            assert!(
                begin.elapsed() < Duration::from_secs(10),
                "{what} 应该{}；errors={:?}；{}",
                if shown { "出现" } else { "消失" },
                errors.lock().unwrap(),
                tree(cx),
            );
            settle(cx);
        }
    };
    cx.simulate_keystrokes("escape");
    until(cx, title.trim_matches('"'), false);
    cx.simulate_click(point(px(60.), px(280.)), Modifiers::command());
    until(cx, "garden.png", true);
    let center = cx.update(|window, _| {
        let size = window.viewport_size();
        point(size.width / 2., size.height / 2.)
    });
    // 图片什么时候排好版没有事件可等：双击直到倍率出来。
    let begin = Instant::now();
    while !tree(cx).contains("\"300%\"") {
        assert!(
            begin.elapsed() < Duration::from_secs(10),
            "双击没放大；{}",
            tree(cx)
        );
        for click_count in [1, 2] {
            cx.simulate_event(MouseDownEvent {
                position: center,
                button: MouseButton::Left,
                click_count,
                ..MouseDownEvent::default()
            });
            cx.simulate_event(MouseUpEvent {
                position: center,
                button: MouseButton::Left,
                click_count,
                ..MouseUpEvent::default()
            });
        }
        for _ in 0..60 {
            if tree(cx).contains("\"300%\"") {
                break;
            }
            settle(cx);
        }
    }
    assert!(errors.lock().unwrap().is_empty(), "{errors:?}");
}
