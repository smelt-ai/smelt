//! 对话输入框留住 Tab / Shift+Tab（独立进程，避开 `nsh_platform_gpui::rt::JOBS` `OnceLock`）：
//! 真实挂载 `smelt/conversation` 的 `<SmeltConversation>`，前面放一个按钮（侧栏顶上的「新对话」）。
//! 输入框不留住 Tab 时，焦点会挪到窗口里别的按钮上，界面看不出来，人以为还在输入框里，
//! 回车就按了那个按钮，新开出一个对话。

use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gpui::{TestAppContext, VisualTestContext};
use nsh_core::element::description::SetDescription;
use nsh_platform_gpui::{AppOptions, AppView, Limits};
use serde_json::{Value, json};
use smelt_nsh::plugins::{PluginHost, Plugins};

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
import { host, View } from "nsh";
import { SmeltButton } from "smelt/sdk";
import { SmeltConversation } from "smelt/conversation";

let api: any = null;
host.on("test.type", (text: any) => api?.insertText(String(text)));

export default function Probe() {
  return (
    <View style={{ flex: 1, width: 800, height: 600 }}>
      <SmeltButton
        label="New conversation"
        onPress={() => host.call("test.press", {}).catch(() => {})}
      />
      <SmeltConversation
        machine={null}
        sessionId="acp-a"
        spec={{ agent: "pi", cwd: "/repo", binding: { type: "direct" } }}
        conversationRef={(next) => {
          api = next;
        }}
      />
    </View>
  );
}
"#;

/// 焦点在不在对话输入框上（对话里只有这一个多行输入框），以及框里的字。
fn composer(cx: &mut VisualTestContext) -> (bool, Option<String>) {
    let tree: Value = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(Value::Null);
    let input = tree
        .get("nodes")
        .and_then(Value::as_object)
        .and_then(|nodes| {
            nodes.iter().find(|(_, node)| {
                node.pointer("/aria/role").and_then(Value::as_str) == Some("TextInput")
            })
        });
    let focused = input
        .is_some_and(|(id, _)| tree.get("gpui_focus").and_then(Value::as_str) == Some(id.as_str()));
    let text = input.and_then(|(_, node)| {
        node.pointer("/aria/value")
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    (focused, text)
}

fn press(cx: &mut VisualTestContext, key: &'static str) {
    cx.simulate_keystrokes(key);
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse(key).unwrap(),
    });
}

#[gpui::test]
fn the_composer_keeps_tab_and_shift_tab(cx: &mut TestAppContext) {
    // 读焦点和输入框里的字要靠 GPUI 的 a11y 树。
    // SAFETY: nextest 每个测试单独一个进程，函数一开头就设，此时没有别的线程在读写环境变量。
    unsafe {
        std::env::set_var("GPUI_A11Y_ACTIVE", "1");
    }
    cx.executor().allow_parking();
    nsh_platform_gpui::set_ui_sets(vec![
        nsh_base::registry(),
        smelt_nsh::testing::host_registry(),
    ]);

    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("composer_tab");
    let _ = fs::remove_dir_all(&root);

    let host = PluginHost::new();
    host.set_plugin_limits(Limits {
        memory_bytes: 32 << 20,
        load_budget: Duration::from_millis(250),
        call_budget: Duration::from_millis(120),
        ..Limits::default()
    });
    let presses: Arc<Mutex<usize>> = Arc::default();
    let errors: Arc<Mutex<Vec<String>>> = Arc::default();
    host.handle("state", |_plugin, call| {
        call.resolve(json!({
            "revision": 1,
            "locale": "en",
            "theme": smelt_nsh::testing::theme_state(16.),
            "machines_meta": [{ "machine": null, "online": true }],
            "sessions_data": [],
        }));
    });
    host.handle("call", |_plugin, call| call.resolve(Value::Null));
    let sub_id: Arc<Mutex<Option<String>>> = Arc::default();
    {
        let sub_id = Arc::clone(&sub_id);
        host.handle("acp.subscribe", move |_plugin, call| {
            *sub_id.lock().unwrap() = call.data()["sub_id"].as_str().map(str::to_owned);
            call.resolve(Value::Null);
        });
    }
    host.handle("acp.unsubscribe", |_plugin, call| call.resolve(Value::Null));
    {
        let presses = Arc::clone(&presses);
        host.handle("test.press", move |_plugin, call| {
            *presses.lock().unwrap() += 1;
            call.resolve(Value::Null);
        });
    }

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
    plugins.set_modules(smelt_nsh::discover_module_packages(&[
        smelt_nsh::SourceDir {
            path: repo_plugins,
            source: smelt_nsh::PluginSource::Builtin,
            watch: false,
        },
    ]));
    let plugin_dir = root.join("sources/probe");
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::write(plugin_dir.join("main.tsx"), PLUGIN).unwrap();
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

    let wait_until =
        |cx: &mut VisualTestContext, what: &str, done: &dyn Fn(&(bool, Option<String>)) -> bool| {
            let begin = Instant::now();
            loop {
                cx.run_until_parked();
                cx.update(|window, _| window.refresh());
                let state = composer(cx);
                if done(&state) {
                    return;
                }
                assert!(
                    begin.elapsed() < Duration::from_secs(10),
                    "没等到{what}；输入框 {state:?}；errors={:?}",
                    errors.lock().unwrap(),
                );
                // 轮询例外：测试平台无引擎帧完成事件；周期 10ms，上限 10s。
                std::thread::sleep(Duration::from_millis(10));
            }
        };
    // 证明焦点没挪走：没有事件可等，跑几帧再看。
    let settle = |cx: &mut VisualTestContext| {
        for _ in 0..8 {
            cx.run_until_parked();
            cx.update(|window, _| window.refresh());
            // 轮询例外：证明某件事没发生无事件可等；共 80ms。
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    // 会话起来了（收到第一帧），再往输入框里放字：放字也给它焦点。
    let begin = Instant::now();
    let sub = loop {
        settle(cx);
        if let Some(sub) = sub_id.lock().unwrap().clone() {
            break sub;
        }
        assert!(
            begin.elapsed() < Duration::from_secs(10),
            "没等到订阅；errors={:?}",
            errors.lock().unwrap()
        );
    };
    host.send_to(
        "probe",
        "smelt.acp.event",
        json!({
            "sub_id": sub,
            "kind": "snapshot",
            "snapshot": {
                "phase": "ready",
                "replaying_history": false,
                "entries": [],
                "entries_offset": 0,
                "entries_total": 0,
                "snapshot_revision": 1,
                "config_options": [],
                "model": null,
            },
        }),
    );
    settle(cx);
    host.broadcast("test.type", json!("draft"));
    wait_until(cx, "输入框有字且有焦点", &|(focused, text)| {
        *focused && text.as_deref() == Some("draft")
    });

    for key in ["tab", "shift-tab"] {
        press(cx, key);
        settle(cx);
        assert_eq!(
            composer(cx),
            (true, Some("draft".to_owned())),
            "按 {key} 后焦点离开了输入框"
        );
    }
    assert_eq!(*presses.lock().unwrap(), 0, "按钮不该被按");
}
