//! 弹窗里的受控输入框打字回归测试（独立进程，避开 `nsh_platform_gpui::rt::JOBS` `OnceLock`）：
//! 结构照历史插件的重命名框（`SmeltDialog` 里放受控 `SmeltInput`，每次改动整份换掉状态）。
//! `open` 读的就是这份状态，NSH 的 `Dialog` 曾在它每变一次时把整个框连同输入框重建，
//! 打字时字被下一个字替换、光标和焦点跟着跳。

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
import { signal, Text, View } from "nsh";
import { DIALOG_SURFACE_CLASS, SmeltButton, SmeltDialog, SmeltInput } from "smelt/sdk";

const rename = signal<{ value: string } | null>({ value: "Old title" });

function RenameDialogInput(props: { value: () => string; onChange: (value: string) => void }) {
  let inputEl: any = null;
  let initialSelected = false;
  let edited = false;
  return (
    <SmeltInput
      ref={(el: any) => {
        inputEl = el ?? null;
        el?.focus?.();
      }}
      accessibilityLabel="Rename"
      value={props.value()}
      autoFocus={true}
      onLayout={() => {
        if (initialSelected || edited || !inputEl) return;
        initialSelected = true;
        const len = props.value().length;
        if (len > 0) inputEl.setSelection?.(0, len);
      }}
      onChange={({ value }: { value: string }) => {
        edited = true;
        props.onChange(value);
      }}
    />
  );
}

export default function Probe() {
  return (
    <View style={{ width: 800, height: 600 }}>
      <SmeltDialog
        open={rename() != null}
        role="dialog"
        accessibilityLabel="Rename dialog"
        onOpenChange={({ open }: any) => {
          if (!open) rename.set(null);
        }}
        class={`m-auto ${DIALOG_SURFACE_CLASS} p-4`}
        style={{ width: 380, gap: 12 }}
      >
        <If when={rename() != null}>
          <Text>Rename</Text>
          <RenameDialogInput
            value={() => rename()?.value ?? ""}
            onChange={(value) => {
              const cur = rename();
              if (cur) rename.set({ ...cur, value });
            }}
          />
          <View style={{ flexDirection: "row", justifyContent: "flex-end", gap: 8 }}>
            <SmeltButton variant="quiet" size="sm" label="Cancel" />
            <SmeltButton variant="primary" size="sm" label="Save" />
          </View>
        </If>
      </SmeltDialog>
    </View>
  );
}
"#;

type InputState = (Option<String>, Option<String>, Option<String>);

/// 输入框节点的 id 和值，焦点所在节点的 id（GPUI 的 a11y 树；id 不随节点重建而变）。
fn input_state(cx: &mut VisualTestContext) -> InputState {
    let tree: Value = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(Value::Null);
    let focus = tree
        .get("gpui_focus")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let input = tree
        .get("nodes")
        .and_then(Value::as_object)
        .and_then(|nodes| {
            nodes.iter().find(|(_, node)| {
                node.pointer("/aria/role").and_then(Value::as_str) == Some("TextInput")
                    && node.pointer("/aria/label").and_then(Value::as_str) == Some("Rename")
            })
        });
    let id = input.map(|(id, _)| id.clone());
    let value = input.and_then(|(_, node)| {
        node.pointer("/aria/value")
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    (id, value, focus)
}

/// 等到 `done`，上限 10s。
fn wait_until(
    cx: &mut VisualTestContext,
    what: &str,
    errors: &Mutex<Vec<String>>,
    done: impl Fn(&InputState) -> bool,
) {
    let start = Instant::now();
    loop {
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        let state = input_state(cx);
        if done(&state) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "没等到{what}；输入框 {state:?}；errors={:?}",
            errors.lock().unwrap(),
        );
        // 轮询例外：测试平台无引擎帧完成事件；周期 10ms，上限 10s。
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
fn typing_in_a_dialog_input_keeps_every_key(cx: &mut TestAppContext) {
    // 读输入框的值和焦点要靠 GPUI 的 a11y 树。
    // SAFETY: nextest 每个测试单独一个进程，函数一开头就设，此时没有别的线程在读写环境变量。
    unsafe {
        std::env::set_var("GPUI_A11Y_ACTIVE", "1");
    }
    cx.executor().allow_parking();
    nsh_platform_gpui::set_ui_sets(vec![
        nsh_base::registry(),
        smelt_nsh::testing::host_registry(),
    ]);

    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("rename_dialog_input");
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
            "machines_meta": [],
            "sessions_data": [],
        }));
    });
    host.handle("call", |_plugin, call| call.resolve(Value::Null));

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
    let errors: Arc<Mutex<Vec<String>>> = Arc::default();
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
    let plugin_dir = root.join("sources/probe");
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::write(plugin_dir.join("main.tsx"), PLUGIN).unwrap();
    plugins
        .install_entry("probe", &plugin_dir, "main.tsx", &[])
        .unwrap();
    let start = plugins.start();
    view.update(cx, |view, _| host.apply(view, start));

    wait_until(
        cx,
        "输入框出现并聚焦",
        &errors,
        |(id, value, focus)| id.is_some() && id == focus && value.as_deref() == Some("Old title"),
    );

    // 一个字一个字地打，每个字落定再打下一个（人打字的节奏）。原名整段选中：第一个字
    // 替换它，后面的接在后面；输入框被重建过就会再全选一次，下一个字把前面的替换掉。
    let mut typed = String::new();
    for key in ["a", "b", "c", "d"] {
        cx.simulate_keystrokes(key);
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
        });
        typed.push_str(key);
        wait_until(
            cx,
            &format!("输入框里是 {typed}"),
            &errors,
            |(_, value, _)| value.as_deref() == Some(typed.as_str()),
        );
    }
}
