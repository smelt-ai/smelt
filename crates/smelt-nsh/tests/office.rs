//! Real QuickJS / NSH List integration for the migrated office plugin. No providers are started.
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gpui::{
    Modifiers, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext, point, px, size,
};
use nsh_core::element::description::SetDescription;
use nsh_platform_gpui::{AppOptions, AppView, Limits};
use serde_json::{Value, json};
use smelt_nsh::plugins::{PluginHost, Plugins};
use smelt_plugin_api::model::daemon_state::{DaemonPhase, DaemonSessionState};

const SHELL: &str = r#"
import { View } from "nsh";
import { Slot } from "./slots.tsx";
export function Shell() { return <View style={{ flex: 1 }}><Slot id="office" style={{ flex: 1 }} /></View>; }
"#;

fn labels(cx: &mut VisualTestContext) -> Vec<String> {
    let raw = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .unwrap_or_default();
    let tree: Value = serde_json::from_str(&raw).unwrap_or_default();
    tree["nodes"]
        .as_object()
        .into_iter()
        .flat_map(|nodes| nodes.values())
        .filter(|node| node["aria"]["role"] == "Button")
        .filter_map(|node| node["aria"]["label"].as_str().map(str::to_owned))
        .collect()
}

fn wait(
    cx: &mut VisualTestContext,
    errors: &Mutex<Vec<String>>,
    done: impl Fn(&mut VisualTestContext) -> bool,
) {
    let start = Instant::now();
    loop {
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(
            errors.lock().unwrap().is_empty(),
            "engine errors: {:?}",
            errors.lock().unwrap()
        );
        if done(cx) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "office did not settle: {:?}",
            cx.update(|window, _| window.debug_a11y_tree_json())
        );
        // 轮询例外：测试平台没有跨线程引擎帧完成事件；周期 10ms，上限 15s。
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
fn office_virtualizes_100_conversations_and_opens_the_last_remote_session(cx: &mut TestAppContext) {
    unsafe {
        std::env::set_var("GPUI_A11Y_ACTIVE", "1");
    }
    cx.executor().allow_parking();
    nsh_platform_gpui::set_ui_sets(vec![
        nsh_base::registry(),
        smelt_nsh::testing::host_registry(),
    ]);
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/office");
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("office");
    let plugin = root.join("sources");
    fs::create_dir_all(&plugin).unwrap();
    for name in ["nsh.tsx", "model.js", "layout.js", "actors.js", "scene.js"] {
        fs::copy(source.join(name), plugin.join(name)).unwrap();
    }
    fs::write(
        plugin.join("probe.tsx"),
        "export { main as default } from './nsh.tsx';",
    )
    .unwrap();
    let conversations: Vec<_> = (0..100).map(|i| json!({
        "id":format!("conv-{i}"), "acp":{"sid":format!("acp-{i}"),"agent":"codex","cwd":"/workspace/project"},"terminals":[]
    })).collect();
    let facts: Vec<_> = (0..100).map(|i| json!({
        "id":format!("conv-{i}"), "name":format!("Session {i:03}"), "status":"idle", "agent":{"id":"codex","label":"Codex","icon":"smelt-icons/agent-codex.svg"},
        "cwd":"/workspace/project", "placement":{"kind":"project","root":"/workspace/project"},"automation":false
    })).collect();
    let state = json!({
        "revision":1,"locale":"en","theme":smelt_nsh::testing::theme_state(16.),
        "views":[{"id":"smelt.office/main","shown":true}], "window_active":false,
        "machines_meta":[{"machine":"remote-1","name":"Remote","online":true,"unavailable":null}],
        "sessions_data":[{"machine":"remote-1","directory":{"conversations":conversations},"states":[],"facts":facts}]
    });
    let host = PluginHost::new();
    host.set_plugin_limits(Limits {
        memory_bytes: 64 << 20,
        load_budget: Duration::from_secs(1),
        call_budget: Duration::from_millis(250),
        ..Limits::default()
    });
    let snapshot = Arc::new(Mutex::new(state));
    let current = Arc::clone(&snapshot);
    host.handle("state", move |_, call| {
        call.resolve(current.lock().unwrap().clone())
    });
    host.handle("subscribe", |_, call| call.resolve(json!({"patch":{}})));
    host.handle("register_views", |_, call| call.resolve(Value::Null));
    let opened: Arc<Mutex<Vec<Value>>> = Arc::default();
    let target = Arc::clone(&opened);
    host.handle("run", move |_, call| {
        let mut calls = target.lock().unwrap();
        calls.push(call.data().clone());
        if calls.len() == 3 {
            call.reject("session view unavailable");
        } else {
            call.resolve(json!(true));
        }
    });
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
    cx.simulate_resize(size(px(1080.), px(800.)));
    let err = Arc::clone(&errors);
    let err_host = host.clone();
    view.update(cx, |view, _| {
        view.on_app_error(move |error| {
            err.lock().unwrap().push(error.to_string());
            err_host.on_app_error(error);
        })
    });
    let sets = vec![
        SetDescription::from(nsh_base::registry()),
        SetDescription::from(smelt_nsh::testing::host_registry()),
    ];
    let report = smelt_nsh::check_plugin_with_sources(&source, &[])
        .expect("office manifest, locales, imports and QuickJS bundle must validate");
    assert_eq!(report.manifest.id, "smelt.office");
    assert!(report.exports.iter().any(|name| name == "main"));
    let mut plugins = Plugins::new(&root.join("stage"), SHELL, sets).unwrap();
    plugins
        .install_entry("office", &plugin, "probe.tsx", &[])
        .unwrap();
    let start = plugins.start();
    view.update(cx, |view, _| host.apply(view, start));
    wait(cx, &errors, |cx| {
        labels(cx).iter().any(|s| s.starts_with("Session 000,"))
    });
    let count = labels(cx)
        .iter()
        .filter(|s| s.starts_with("Session "))
        .count();
    assert!(count <= 32, "all 100 workers must not mount; got {count}");
    assert!(!labels(cx).iter().any(|s| s.starts_with("Session 099,")));
    cx.simulate_event(ScrollEvent {
        position: point(px(500.), px(400.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(-100_000.))),
        ..ScrollEvent::default()
    });
    wait(cx, &errors, |cx| {
        labels(cx).iter().any(|s| s.starts_with("Session 099,"))
    });
    cx.simulate_click(point(px(820.), px(700.)), Modifiers::default());
    wait(cx, &errors, |_| !opened.lock().unwrap().is_empty());
    assert_eq!(
        opened.lock().unwrap()[0],
        json!({"command":"smelt.app/open-view","args":{"view":"smelt.sessions/session","args":{"machine":"remote-1","conversation_id":"conv-99"}}})
    );
    cx.simulate_resize(size(px(380.), px(800.)));
    // Resize is delivered to the engine asynchronously; wait for the one-column layout before scrolling.
    wait(cx, &errors, |cx| {
        let labels = labels(cx);
        let count = labels.iter().filter(|s| s.starts_with("Session ")).count();
        count > 0 && count < 16
    });
    cx.simulate_event(ScrollEvent {
        position: point(px(180.), px(400.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(-100_000.))),
        ..ScrollEvent::default()
    });
    wait(cx, &errors, |cx| {
        labels(cx).iter().any(|s| s.starts_with("Session 099,"))
    });
    cx.simulate_click(point(px(120.), px(700.)), Modifiers::default());
    wait(cx, &errors, |_| opened.lock().unwrap().len() == 2);
    {
        let opened = opened.lock().unwrap();
        assert_eq!(opened[0], opened[1]);
    }

    // Real Rust-to-JS state serialization and shared status classification, not a JS test double.
    let mut patch = snapshot.lock().unwrap().clone();
    patch["revision"] = json!(2);
    patch["sessions_data"][0]["states"] = json!([DaemonSessionState {
        id: "acp-99".into(),
        phase: DaemonPhase::Thinking,
        runtime: true,
        turn_events: true,
        ..DaemonSessionState::default()
    }]);
    host.broadcast("smelt.state", patch.clone());
    host.broadcast("smelt.event", json!({"type":"sessions_changed"}));
    wait(cx, &errors, |cx| {
        labels(cx)
            .iter()
            .any(|s| s.starts_with("Session 099,") && s.contains("thinking"))
    });
    cx.simulate_click(point(px(120.), px(700.)), Modifiers::default());
    wait(cx, &errors, |cx| {
        cx.update(|window, _| window.debug_a11y_tree_json())
            .is_some_and(|raw| raw.contains("office.open_failed"))
    });
    assert_eq!(
        opened.lock().unwrap()[2]["args"]["args"]["conversation_id"],
        "conv-99"
    );
    patch["revision"] = json!(3);
    patch["sessions_data"][0]["directory"]["conversations"][99]["archived_at"] =
        json!(1_700_000_000);
    host.broadcast("smelt.state", patch);
    host.broadcast("smelt.event", json!({"type":"sessions_changed"}));
    wait(cx, &errors, |cx| {
        let labels = labels(cx);
        !labels.iter().any(|s| s.starts_with("Session 099,"))
            && labels.iter().any(|s| s.starts_with("Session 098,"))
    });
}
