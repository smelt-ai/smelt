//! 对话 Markdown 图片的回归测试（独立进程，避开 `nsh_platform_gpui::rt::JOBS` `OnceLock`）：
//! 图片路径属于对话所在的机器，先取到本机，再以 Blob 交给 `<Image>`：插件没有 `fs.read` 权限，
//! 直接给路径，本机会话的图也显示不了。

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gpui::{
    Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PinchEvent, TestAppContext, TouchPhase,
    VisualTestContext, point, px,
};
use nsh_core::element::description::SetDescription;
use nsh_core::host_channel::{HostAnswer, HostBlob};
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
import { SmeltMarkdown } from "smelt/sdk";

const CASES = {
  wide: "![wide](/srv/work/wide.png)",
  again: "![again](/srv/work/wide.png)",
  relative: "![relative](shots/图.png)",
  inline: "text ![inline](/srv/work/wide.png) text",
  missing: "![missing](/srv/work/missing.png)",
  huge: "![huge](/srv/work/huge.png)",
  local: "![local](/srv/work/wide.png)",
  thumbnail: "![thumbnail](/srv/work/wide.png)",
};

export default function Probe() {
  return (
    <View style={{ width: 200 }}>
      {Object.entries(CASES).map(([part, markdown]) => (
        <View
          style={{ width: 200 }}
          onLayout={({ bounds }: any) => {
            host
              .call("test.layout", { part, y: bounds.origin.y, height: bounds.size.height })
              .catch(() => {});
          }}
        >
          <SmeltMarkdown machine={part === "local" ? null : "remote-1"} cwd="/srv/work" imageThumbnails={part === "thumbnail"} markdown={markdown} />
        </View>
      ))}
    </View>
  );
}
"#;

type Layouts = Arc<Mutex<BTreeMap<String, (f32, f32)>>>;

/// 等到 `done`，上限 10s。
fn wait_until(
    cx: &mut VisualTestContext,
    what: &str,
    seen: &dyn std::fmt::Debug,
    mut done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let start = Instant::now();
    loop {
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        if done(cx) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "没等到{what}：{seen:?}",
        );
        // 轮询例外：测试平台无引擎帧完成事件；周期 10ms，上限 10s。
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn click(cx: &mut VisualTestContext, x: f32, y: f32) {
    cx.simulate_click(point(px(x), px(y)), Modifiers::default());
}

#[gpui::test]
fn markdown_images_show_files_of_the_conversations_machine(cx: &mut TestAppContext) {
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

    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("markdown_image");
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
    host.handle("call", |_plugin, call| {
        let data = call.data();
        assert_eq!(data["method"], "file.open");
        // 取到本机的那份由本机读；远程的路径不能直接交给它。
        assert_eq!(data["machine"], Value::Null);
        assert!(matches!(data["params"]["path"].as_str(), Some("/cache/wide.png" | "/srv/work/wide.png")));
        call.answer(HostAnswer {
            value: json!({"ok": true, "value": {"content": {"kind": "image", "mime": "image/png", "data": null}}}),
            blobs: vec![HostBlob {
                at: "/value/content/data".into(),
                bytes: include_bytes!("../../../assets/icon-1024.png").to_vec().into(),
                mime: "image/png".into(),
            }],
        });
    });
    let fetches: Arc<Mutex<Vec<String>>> = Arc::default();
    {
        let step_fetches = Arc::clone(&fetches);
        let fetches = Arc::clone(&fetches);
        host.handle("fs.fetch_begin", move |_plugin, call| {
            let path = call.data()["path"].as_str().unwrap().to_owned();
            let remote = call.data()["machine"] == "remote-1";
            fetches
                .lock()
                .unwrap()
                .push(format!("{}{path}", if remote { "remote-1:" } else { "" }));
            let (size, done) = match path.as_str() {
                "/srv/work/missing.png" => return call.reject("no such file"),
                "/srv/work/huge.png" => (21 * 1024 * 1024, false),
                _ => (1000, true),
            };
            call.resolve(json!({
                "path": path, "size": size, "modified": null, "chunk": 0,
                "fetched": if done { size } else { 0 }, "done": done,
                "local": if remote { "/cache/wide.png" } else { path.as_str() },
            }));
        });
        let fetches = Arc::clone(&step_fetches);
        host.handle("fs.fetch_step", move |_plugin, call| {
            fetches.lock().unwrap().push("step".into());
            call.reject("unexpected step");
        });
    }

    let layouts = Layouts::default();
    {
        let layouts = Arc::clone(&layouts);
        host.handle("test.layout", move |_plugin, call| {
            let data = call.data();
            let number = |key: &str| data[key].as_f64().unwrap() as f32;
            layouts.lock().unwrap().insert(
                data["part"].as_str().unwrap().to_owned(),
                (number("y"), number("height")),
            );
            call.resolve(Value::Null);
        });
    }
    let opened: Arc<Mutex<Vec<Value>>> = Arc::default();
    {
        let opened = Arc::clone(&opened);
        host.handle("open_file", move |_plugin, call| {
            opened.lock().unwrap().push(call.data().clone());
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

    let layout = |part: &str| {
        layouts
            .lock()
            .unwrap()
            .get(part)
            .copied()
            .unwrap_or_default()
    };
    // 图是 1:1 的：占满 200 宽就有 200 高，没显示时只有一行字高。
    for part in ["wide", "again", "relative", "local"] {
        wait_until(cx, part, &layouts, |_| (layout(part).1 - 200.).abs() < 1.);
    }
    // 正文宽 200，缩略图最高 160。
    wait_until(cx, "thumbnail", &layouts, |_| {
        (layout("thumbnail").1 - 160.).abs() < 1.
    });
    // 夹在文字里的也不撑破正文：图独占一行，前后的字各一行。
    wait_until(cx, "inline", &layouts, |_| {
        (200. ..280.).contains(&layout("inline").1)
    });
    for part in ["missing", "huge"] {
        assert!(
            (1. ..60.).contains(&layout(part).1),
            "{part} 只留名字：{:?}",
            layout(part)
        );
    }
    {
        let mut fetched = fetches.lock().unwrap().clone();
        fetched.sort();
        assert_eq!(
            fetched,
            [
                "/srv/work/wide.png",
                "remote-1:/srv/work/huge.png",
                "remote-1:/srv/work/missing.png",
                "remote-1:/srv/work/shots/图.png",
                "remote-1:/srv/work/wide.png",
            ],
            "同一个文件只取一次，太大的不往下下"
        );
    }

    // 取不到的留着名字，点了交给文件预览，路径还是那台机器上的。
    let (y, height) = layout("missing");
    click(cx, 10., y + height / 2.);
    wait_until(cx, "打开取不到的图片", &opened, |_| {
        !opened.lock().unwrap().is_empty()
    });
    assert_eq!(
        *opened.lock().unwrap(),
        [json!({"machine": "remote-1", "path": "/srv/work/missing.png", "line": null})]
    );

    let (y, height) = layout("wide");
    click(cx, 100., y + height / 2.);
    wait_until(cx, "大图预览", &opened, |cx| {
        cx.update(|window, _| window.debug_a11y_tree_json())
            .is_some_and(|tree| tree.contains("Image preview"))
    });
    assert_eq!(
        opened.lock().unwrap().len(),
        1,
        "显示出来的图不再去打开文件"
    );

    // 窗口 1920×1080，弹窗居中，图片在正中间。
    let center = point(px(960.), px(560.));
    let has = |cx: &mut VisualTestContext, text: &str| {
        cx.update(|window, _| window.debug_a11y_tree_json())
            .is_some_and(|tree| tree.contains(text))
    };
    assert!(!has(cx, "%\""), "刚打开时适应窗口，不显示倍率");
    for (delta, phase) in [
        (0., TouchPhase::Started),
        (1., TouchPhase::Moved),
        (0., TouchPhase::Ended),
    ] {
        cx.simulate_event(PinchEvent {
            position: center,
            delta,
            modifiers: Modifiers::default(),
            phase,
        });
    }
    wait_until(cx, "双指放大到 200%", &opened, |cx| {
        has(cx, "\"200%\"")
    });

    let double_click = |cx: &mut VisualTestContext| {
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
    };
    double_click(cx);
    wait_until(cx, "双击还原", &opened, |cx| !has(cx, "%\""));
    double_click(cx);
    wait_until(cx, "双击放大到 300%", &opened, |cx| {
        has(cx, "\"300%\"")
    });
    assert!(errors.lock().unwrap().is_empty(), "{errors:?}");
}
