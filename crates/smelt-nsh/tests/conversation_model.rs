//! 对话状态跟着会话、不跟着界面（独立进程，避开 `nsh_platform_gpui::rt::JOBS` `OnceLock`）：
//! 真实在 QuickJS 沙箱里挂载 `smelt/conversation` 的 `<SmeltConversation>`，只看外面看得到的
//! `acp.subscribe` / `acp.unsubscribe` 调用、输入框里的字和露出来的消息，验证：
//! 1. 同一轮里先卸后挂（分屏重排）不断流：不退订、不重订，草稿还在，还停在翻到的地方；
//! 2. 换到别的会话再换回来：草稿还在，还停在翻到的地方，预填不再放一次；会话收到过一帧以后
//!    再连不带分叉参数；
//! 3. 整个卸下（没人看了）才退订。

use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gpui::{
    Modifiers, ScrollDelta, ScrollEvent, ScrollSource, TestAppContext, TouchPhase,
    VisualTestContext, point, px,
};
use nsh_core::element::description::SetDescription;
use nsh_platform_gpui::{AppOptions, AppView, Limits};
use serde_json::{Value, json};
use smelt_acp::ConversationClientLaunch;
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
import { host, signal, View } from "nsh";
import { SmeltConversation } from "smelt/conversation";

const shown = signal(true);
const session = signal("acp-a");
/** 对话挂在哪一格：换格就是分屏重排，前一格先卸、后一格再挂，同一轮里完成。 */
const slot = signal(0);
let api: any = null;

host.on("test.show", (v: any) => shown.set(v === true));
host.on("test.session", (v: any) => session.set(String(v)));
host.on("test.move", () => slot.set(1 - slot()));
host.on("test.type", (text: any) => api?.insertText(String(text)));

function Conversation() {
  return (
    <SmeltConversation
      machine={null}
      sessionId={session()}
      spec={{ agent: "pi", cwd: "/repo", binding: { type: "direct" } }}
      start={
        session() === "acp-a"
          ? { fork: { provider_session_id: "prov-a", cut: null }, prefill: "预填" }
          : null
      }
      conversationRef={(next) => {
        api = next;
      }}
    />
  );
}

export default function Probe() {
  return (
    <View style={{ flex: 1, width: 800, height: 600 }}>
      <If when={shown() && slot() === 0}>
        <Conversation />
      </If>
      <If when={shown() && slot() === 1}>
        <Conversation />
      </If>
    </View>
  );
}
"#;

#[derive(Debug, Clone)]
struct SubscribeRecord {
    sub_id: String,
    launch: ConversationClientLaunch,
}

/// 输入框里现在的字（对话里只有这一个多行输入框）。
fn composer_text(cx: &mut VisualTestContext) -> Option<String> {
    let raw = cx.update(|window, _| window.debug_a11y_tree_json())?;
    let parsed: Value = serde_json::from_str(&raw).ok()?;
    parsed
        .get("nodes")?
        .as_object()?
        .values()
        .find(|node| node.pointer("/aria/role").and_then(Value::as_str) == Some("TextInput"))
        .map(|node| {
            node.pointer("/aria/value")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        })
}

/// 有没有露出含这段字的节点（列表只画视口里的行）。
fn shows_text(cx: &mut VisualTestContext, needle: &str) -> bool {
    let Some(raw) = cx.update(|window, _| window.debug_a11y_tree_json()) else {
        return false;
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    parsed["nodes"]
        .as_object()
        .into_iter()
        .flat_map(|nodes| nodes.values())
        .any(|node| {
            ["/aria/value", "/aria/label"].iter().any(|ptr| {
                node.pointer(ptr)
                    .and_then(Value::as_str)
                    .is_some_and(|text| text.contains(needle))
            })
        })
}

/// 一帧就绪快照，带 40 条提问（`条目-00` … `条目-39`），窗口里放不下。
fn snapshot_with_entries(sub_id: &str, revision: u64) -> Value {
    let entries: Vec<Value> = (0..40)
        .map(|i| json!({ "User": format!("条目-{i:02}") }))
        .collect();
    json!({
        "sub_id": sub_id,
        "kind": "snapshot",
        "snapshot": {
            "phase": "ready",
            "replaying_history": false,
            "entries": entries,
            "entries_offset": 0,
            "entries_total": 40,
            "snapshot_revision": revision,
            "config_options": [],
            "model": null,
        },
    })
}

#[gpui::test]
fn conversation_state_follows_session_not_view(cx: &mut TestAppContext) {
    // 独立测试进程单测试：开 GPUI a11y 树捕获，读输入框里的字。
    // SAFETY: 这个测试二进制只有这一个测试，函数一开头就设，此时没有别的线程在读写环境变量。
    unsafe {
        std::env::set_var("GPUI_A11Y_ACTIVE", "1");
    }
    cx.executor().allow_parking();
    nsh_platform_gpui::set_ui_sets(vec![
        nsh_base::registry(),
        smelt_nsh::testing::host_registry(),
    ]);

    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("conversation_model");
    let _ = fs::remove_dir_all(&root);

    let host = PluginHost::new();
    host.set_plugin_limits(Limits {
        memory_bytes: 32 << 20,
        load_budget: Duration::from_millis(250),
        call_budget: Duration::from_millis(120),
        ..Limits::default()
    });

    let subscribes: Arc<Mutex<Vec<SubscribeRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let unsubscribes: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let app_errors: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    host.handle("state", |_plugin, call| {
        call.resolve(json!({
            "revision": 1,
            "locale": "zh-CN",
            "theme": smelt_nsh::testing::theme_state(16.),
            "machines_meta": [{ "machine": null, "online": true }],
            "sessions_data": [],
        }));
    });
    host.handle("call", |_plugin, call| call.resolve(Value::Null));
    {
        let subscribes = Arc::clone(&subscribes);
        host.handle("acp.subscribe", move |_plugin, mut call| {
            let mut data = call.take_data();
            let sub_id = data["sub_id"].as_str().unwrap_or_default().to_owned();
            match serde_json::from_value::<ConversationClientLaunch>(data["launch"].take()) {
                Ok(launch) => {
                    subscribes
                        .lock()
                        .unwrap()
                        .push(SubscribeRecord { sub_id, launch });
                    call.resolve(Value::Null);
                }
                Err(err) => call.reject(format!("acp.subscribe：launch 参数不对：{err}")),
            }
        });
    }
    {
        let unsubscribes = Arc::clone(&unsubscribes);
        host.handle("acp.unsubscribe", move |_plugin, call| {
            let sub_id = call.data()["sub_id"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            unsubscribes.lock().unwrap().push(sub_id);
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
        let app_errors = Arc::clone(&app_errors);
        let err_host = host.clone();
        view.update(cx, |view, _| {
            view.on_app_error(move |error| {
                app_errors.lock().unwrap().push(error.to_string());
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
        |cx: &mut VisualTestContext, what: &str, done: &dyn Fn(&mut VisualTestContext) -> bool| {
            let begin = Instant::now();
            loop {
                cx.run_until_parked();
                cx.update(|window, _| window.refresh());
                if done(cx) {
                    return;
                }
                assert!(
                    begin.elapsed() < Duration::from_secs(10),
                    "等待 {what} 超时；errors={:?}",
                    app_errors.lock().unwrap(),
                );
                // 轮询例外：测试平台无引擎帧完成事件；周期 10ms，上限 10s。
                std::thread::sleep(Duration::from_millis(10));
            }
        };
    // 证明「没发生」：没有事件可等，跑几帧再看。
    let settle = |cx: &mut VisualTestContext| {
        for _ in 0..8 {
            cx.run_until_parked();
            cx.update(|window, _| window.refresh());
            // 轮询例外：证明某个调用没发生无事件可等；共 80ms。
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let subscribe_count = || subscribes.lock().unwrap().len();
    let last_subscribe = || subscribes.lock().unwrap().last().cloned().unwrap();
    let unsubscribed = || unsubscribes.lock().unwrap().clone();

    // 新会话：第一次连带分叉参数，预填放进输入框。
    wait_until(cx, "acp-a 订阅", &|_| subscribe_count() == 1);
    let first = last_subscribe();
    assert_eq!(first.launch.id, "acp-a");
    assert_eq!(first.launch.fork_id.as_deref(), Some("prov-a"));
    wait_until(cx, "预填进输入框", &|cx| {
        composer_text(cx).as_deref() == Some("预填")
    });

    // 会话起来了（收到第一帧，40 条消息，贴底显示最新的），再打几个字。
    host.send_to(
        "probe",
        "smelt.acp.event",
        snapshot_with_entries(&first.sub_id, 1),
    );
    host.broadcast("test.type", json!("草稿"));
    wait_until(cx, "打字进输入框", &|cx| {
        composer_text(cx).as_deref() == Some("预填 草稿")
    });
    wait_until(cx, "贴底显示最新一条", &|cx| {
        shows_text(cx, "条目-39")
    });
    assert!(
        !shows_text(cx, "条目-00"),
        "40 条应该放不下，最早的一条不该露出来"
    );

    // 翻到最上面：一下滚过整段，视口第一行就是条目-00。不能一屏一屏滚、看到条目-00 就停：
    // 列表在视口上下各多画一屏，条目-00 进了上方那一屏就算露出，视口其实还停在第五条前后。
    wait_until(cx, "翻到最上面", &|cx| {
        cx.simulate_event(ScrollEvent {
            position: point(px(400.), px(200.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(100_000.))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::default(),
        });
        shows_text(cx, "条目-00")
    });
    settle(cx);

    // 1. 同一轮里先卸后挂：不退订、不重订，草稿还在，还停在最上面。
    host.broadcast("test.move", Value::Null);
    settle(cx);
    assert_eq!(subscribe_count(), 1, "先卸后挂不应重新订阅");
    assert!(unsubscribed().is_empty(), "先卸后挂不应退订");
    wait_until(cx, "重挂后停在翻到的地方", &|cx| {
        shows_text(cx, "条目-00")
    });
    assert_eq!(composer_text(cx).as_deref(), Some("预填 草稿"));
    assert!(!shows_text(cx, "条目-39"), "重挂后不该跳回最新处");

    // 2. 换到别的会话：旧的退订，新的输入框是空的。
    host.broadcast("test.session", json!("acp-b"));
    wait_until(cx, "acp-b 订阅", &|_| subscribe_count() == 2);
    assert_eq!(last_subscribe().launch.id, "acp-b");
    wait_until(cx, "acp-a 退订", &|_| {
        unsubscribed() == [first.sub_id.clone()]
    });
    // 读的是上一帧画出来的树：等换过去的那一帧画完。
    wait_until(cx, "acp-b 输入框是空的", &|cx| {
        composer_text(cx).as_deref() == Some("")
    });

    // 换回来：草稿还在，预填不再放一次；会话已经建起来了，不再带分叉参数。
    let b_sub = last_subscribe().sub_id;
    host.broadcast("test.session", json!("acp-a"));
    wait_until(cx, "acp-a 重新订阅", &|_| subscribe_count() == 3);
    let again = last_subscribe();
    assert_eq!(again.launch.id, "acp-a");
    assert_eq!(again.launch.fork_id, None, "会话起来以后再连不该再分叉");
    wait_until(cx, "acp-b 退订", &|_| unsubscribed().len() == 2);
    assert_eq!(unsubscribed()[1], b_sub);
    // 实时条目到手之前先显示上次的最后一段，停在翻到的地方；实时条目到了也不跳。
    wait_until(cx, "换回来停在翻到的地方", &|cx| {
        shows_text(cx, "条目-00")
    });
    assert_eq!(composer_text(cx).as_deref(), Some("预填 草稿"));
    assert!(!shows_text(cx, "条目-39"));
    host.send_to(
        "probe",
        "smelt.acp.event",
        snapshot_with_entries(&again.sub_id, 2),
    );
    settle(cx);
    assert!(shows_text(cx, "条目-00"), "实时条目到了不该跳走");
    assert!(!shows_text(cx, "条目-39"));

    // Provider identity comes from the conversation stream, even if the embedding props are stale.
    let mut switched = snapshot_with_entries(&again.sub_id, 3);
    switched["snapshot"]["conversation_state"] = json!({"provider": {
        "sid": "acp-a", "agent": "codex", "profile_id": "work", "cwd": "/repo",
        "history_session_id": "native-codex", "launch": {"command": "codex", "env": {}}
    }});
    host.send_to("probe", "smelt.acp.event", switched);
    settle(cx);
    host.send_to(
        "probe",
        "smelt.acp.event",
        json!({"sub_id": again.sub_id, "kind": "closed"}),
    );
    wait_until(cx, "provider 切换后重连", &|_| subscribe_count() == 4);
    let switched_again = last_subscribe();
    assert_eq!(switched_again.launch.id, "acp-a");
    assert_eq!(switched_again.launch.cwd.as_deref(), Some("/repo"));
    assert_eq!(
        switched_again.launch.provider_key.as_deref(),
        Some("profile:work")
    );
    assert_eq!(switched_again.launch.engine_kind.id(), "codex");
    assert_eq!(
        switched_again.launch.resume_id.as_deref(),
        Some("native-codex")
    );
    assert_eq!(switched_again.launch.fork_id, None);
    assert!(switched_again.launch.initial_prompt.is_none());
    settle(cx);
    assert_eq!(composer_text(cx).as_deref(), Some("预填 草稿"));

    // 3. 整个卸下：退订。
    host.broadcast("test.show", json!(false));
    wait_until(cx, "卸下后退订", &|_| unsubscribed().len() == 4);
    assert_eq!(unsubscribed()[3], switched_again.sub_id);
    settle(cx);
    assert_eq!(subscribe_count(), 4);

    let errs = app_errors.lock().unwrap();
    assert!(errs.is_empty(), "unexpected app_errors: {errs:?}");
}
