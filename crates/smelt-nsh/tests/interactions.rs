//! 主壳端到端 GPUI 交互回归测试（独立进程，避开 `nsh_platform_gpui::rt::JOBS` 单进程 `OnceLock`）：
//! 真实加载仓库 `plugins/`（纯 NSH `<Icon>` 与 `<SmeltButton>`，不经任何测试插桩），验证：
//! 1. 本机上线后事件驱动唤醒 `waitOnline`，底部栏渲染出 Claude 额度芯片；
//! 2. 悬停展开的项目行触发 `icons/folder-open.svg` -> 折叠箭头切换，点箭头、点项目名字都折叠/展开；
//! 3. 悬停会话行右侧露出关闭按钮；
//! 4. 拖拽会话行调整顺序且不误触发打开会话。

use std::{
    cell::RefCell,
    io::{BufRead as _, BufReader, Write as _},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, IntoElement, Modifiers, Pixels, Render,
    TestAppContext, VisualTestContext, Window, div, point, px, size,
};
use serde_json::{Value, json};
use smelt_nsh::{
    BackdropHooks, MainShell, OutletTarget, PluginSource, ShellConfig, ShellLabels, SourceDir,
    WindowCorners,
};
use smelt_plugin_api::{
    self as api, Host, HostEvent, Machine, NotificationPermission, PluginView, RuntimeKey,
    ViewHandle, ViewSpec,
    client::{Connector, RuntimeClient, RuntimeStream, protocol::control::ControlResponse},
    model::{
        daemon_state::{DaemonSessionState, RuntimePresence},
        runtime_path::PathStyle,
        workspace_directory::{WorkspaceConversation, WorkspaceDirectory, WorkspaceTerminal},
    },
};

struct InteractionHost {
    local_online: Arc<AtomicBool>,
    rpc_methods: Arc<Mutex<Vec<String>>>,
}

impl Host for InteractionHost {
    fn machines(&self, _cx: &App) -> Vec<Machine> {
        vec![Machine {
            key: RuntimeKey::Local,
            name: "This Mac".into(),
            unavailable: None,
        }]
    }

    fn client(&self, machine: &RuntimeKey, _cx: &App) -> Option<RuntimeClient> {
        if *machine != RuntimeKey::Local {
            return None;
        }
        let methods = self.rpc_methods.clone();
        Some(RuntimeClient::new(move || {
            let (client, server) = RuntimeStream::pair()?;
            let methods = methods.clone();
            std::thread::spawn(move || {
                let mut line = String::new();
                if BufReader::new(server.try_clone().unwrap())
                    .read_line(&mut line)
                    .is_err()
                {
                    return;
                }
                let Ok(req) = serde_json::from_str::<Value>(&line) else {
                    return;
                };
                let request_id = req["request_id"].as_str().unwrap_or("req");
                let method = req["method"].as_str().unwrap_or("");
                methods.lock().unwrap().push(method.to_owned());
                let payload = match method {
                    "quota.get" | "quota.refresh" => json!({
                        "targets": ["claude"],
                        "statuses": [[
                            "claude",
                            {
                                "quota": {
                                    "windows": {
                                        "windows": [
                                            {
                                                "label": "5h",
                                                "used_percent": 38.0,
                                                "resets_at_ms": null,
                                                "reset_after_seconds": 3600,
                                                "scope": null
                                            }
                                        ]
                                    }
                                },
                                "checked_at_ms": 1_700_000_000_000i64,
                                "error": null
                            }
                        ]]
                    }),
                    "remote.config.get" => json!({ "enabled": false, "iroh_relay": "" }),
                    "new_session.catalog" => {
                        json!({
                            "sections": {
                                "common": [],
                                "terminal": [{
                                    "key": "term:zsh",
                                    "kind": "terminal",
                                    "label": "Zsh",
                                    "target": "blankTerminal",
                                    "pinned": false
                                }],
                                "conversation": []
                            }
                        })
                    }
                    _ => json!({}),
                };
                let resp = serde_json::to_value(ControlResponse::ok(request_id, payload)).unwrap();
                let _ = writeln!(&server, "{resp}");
            });
            Ok(client)
        }))
    }

    fn connector(&self, _machine: &RuntimeKey, _cx: &App) -> Option<Arc<dyn Connector>> {
        None
    }

    fn machine_online(&self, machine: &RuntimeKey, _cx: &App) -> bool {
        *machine == RuntimeKey::Local && self.local_online.load(Ordering::SeqCst)
    }

    fn connections(&self, _cx: &App) -> api::Connections {
        api::Connections::default()
    }

    fn view_shown(&self, _id: &str, _cx: &App) -> bool {
        true
    }

    fn view_laid_out(&self, _id: &str, _cx: &App) -> bool {
        true
    }

    fn main_window(&self, _cx: &App) -> Option<AnyWindowHandle> {
        None
    }

    fn window_active(&self, _cx: &App) -> bool {
        true
    }

    fn overlay_open(&self, _cx: &App) -> bool {
        false
    }

    fn path_style(&self, _machine: &RuntimeKey, _cx: &App) -> PathStyle {
        PathStyle::Posix
    }

    fn session_states(&self, _machine: &RuntimeKey, _cx: &App) -> Vec<DaemonSessionState> {
        Vec::new()
    }

    fn session_presence(
        &self,
        _machine: &RuntimeKey,
        _session_id: &str,
        _cx: &App,
    ) -> Option<RuntimePresence> {
        None
    }

    fn workspace_directory(&self, _machine: &RuntimeKey, _cx: &App) -> Option<WorkspaceDirectory> {
        Some(WorkspaceDirectory {
            epoch: "1".into(),
            revision: 1,
            projects: vec!["/work/smelt".into(), "/work/other".into()],
            repositories: Vec::new(),
            worksets: Vec::new(),
            conversations: vec![
                WorkspaceConversation {
                    id: "conv-a".into(),
                    custom_title: Some("Alpha Chat".into()),
                    last_updated_at: 1_700_000_200,
                    terminals: vec![WorkspaceTerminal {
                        id: Some("t-a".into()),
                        cwd: Some("/work/smelt".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                WorkspaceConversation {
                    id: "conv-b".into(),
                    custom_title: Some("Beta Chat".into()),
                    last_updated_at: 1_700_000_100,
                    terminals: vec![WorkspaceTerminal {
                        id: Some("t-b".into()),
                        cwd: Some("/work/smelt".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
        })
    }

    fn notification_permission(&self, _cx: &App) -> NotificationPermission {
        NotificationPermission::Unsupported
    }
}

struct StubView;

impl Render for StubView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl PluginView for StubView {
    fn open(&mut self, _: &Value, _: &mut Window, _: &mut Context<Self>) {}
}

fn stub_spec(name: &str) -> ViewSpec {
    ViewSpec {
        name: name.to_owned().into(),
        title: name.to_owned().into(),
        icon: "icons/layout-dashboard.svg".into(),
        draws_top_bar: true,
        settings: None,
        instances: false,
        keep_alive: false,
        fills: Vec::new(),
        build: Rc::new(|_, cx| -> Rc<dyn ViewHandle> { Rc::new(cx.new(|_| StubView)) }),
    }
}

fn a11y_labels(cx: &mut VisualTestContext) -> Vec<(String, String)> {
    let Some(raw) = cx.update(|window, _| window.debug_a11y_tree_json()) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let Some(nodes) = parsed.get("nodes").and_then(Value::as_object) else {
        return Vec::new();
    };
    nodes
        .values()
        .filter_map(|node| {
            let aria = node.get("aria")?;
            let role = aria.get("role")?.as_str()?.to_owned();
            let label = aria.get("label")?.as_str()?.to_owned();
            Some((role, label))
        })
        .collect()
}

fn has_a11y(cx: &mut VisualTestContext, role: Option<&str>, label: &str) -> bool {
    a11y_labels(cx)
        .into_iter()
        .any(|(r, l)| l == label && role.is_none_or(|want| r == want))
}

fn wait_for(
    cx: &mut VisualTestContext,
    what: &str,
    mut done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let start = Instant::now();
    loop {
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        if start.elapsed() >= Duration::from_secs(15) {
            panic!("未等到：{what}；当前 a11y：{:?}", a11y_labels(cx));
        }
        // 轮询例外：测试平台等待引擎线程提交帧并完成重绘；周期 15ms，上限 15s。
        std::thread::sleep(Duration::from_millis(15));
    }
}

/// 无障碍树里按文档先后排的标签（从根往下、子节点按顺序），用来看会话行谁在上。
fn a11y_labels_in_order(cx: &mut VisualTestContext) -> Vec<String> {
    let Some(raw) = cx.update(|window, _| window.debug_a11y_tree_json()) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let (Some(root), Some(nodes)) = (
        parsed.get("root").and_then(Value::as_str),
        parsed.get("nodes").and_then(Value::as_object),
    ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut stack = vec![root.to_owned()];
    while let Some(key) = stack.pop() {
        let Some(node) = nodes.get(&key) else {
            continue;
        };
        if let Some(label) = node.pointer("/aria/label").and_then(Value::as_str) {
            out.push(label.to_owned());
        }
        if let Some(children) = node.get("children").and_then(Value::as_array) {
            stack.extend(
                children
                    .iter()
                    .rev()
                    .filter_map(Value::as_str)
                    .map(str::to_owned),
            );
        }
    }
    out
}

/// 会话行（无障碍标签以标题开头的按钮）在侧栏里的先后：`Some(true)` 是 `upper` 在 `lower` 上面。
fn session_above(cx: &mut VisualTestContext, upper: &str, lower: &str) -> Option<bool> {
    let labels = a11y_labels_in_order(cx);
    let at = |title: &str| labels.iter().position(|label| label.starts_with(title));
    Some(at(upper)? < at(lower)?)
}

/// 侧栏第 `index` 条会话行的头像格（标准布局、1200×800 窗口、一个展开的项目下）。
fn session_avatar(index: usize) -> Bounds<Pixels> {
    Bounds::new(
        point(px(16.), px(148. + 46. * index as f32)),
        size(px(36.), px(36.)),
    )
}

#[gpui::test]
fn main_shell_hover_toggle_and_quota_regressions(cx: &mut TestAppContext) {
    // 独立测试进程单测试，开启 GPUI a11y 树捕获以直接校验一等 NSH 节点可见性。
    // SAFETY: 这个测试二进制只有这一个测试，函数一开头就设，此时没有别的线程在读写环境变量。
    unsafe {
        std::env::set_var("GPUI_A11Y_ACTIVE", "1");
    }

    let local_online = Arc::new(AtomicBool::new(false));
    let rpc_methods = Arc::new(Mutex::new(Vec::<String>::new()));
    let settings_clicked = Arc::new(AtomicBool::new(false));
    let settings_clicked_cmd = settings_clicked.clone();

    cx.executor().allow_parking();
    cx.update(|cx| {
        smelt_ui::init(cx);
        api::set_locale("en", cx);
        api::install(
            InteractionHost {
                local_online: local_online.clone(),
                rpc_methods: rpc_methods.clone(),
            },
            cx,
        );
        api::register_views(
            "smelt",
            vec![stub_spec("outlet"), stub_spec("settings")],
            cx,
        )
        .unwrap();
        api::register_commands(
            "smelt.app",
            "App",
            vec![
                api::CommandSpec {
                    name: "open-view".into(),
                    title: "Open view".into(),
                    key: None,
                    context: "Workspace".into(),
                    requires_args: false,
                    args: None,
                    cli: false,
                    handler: Rc::new(|_, _, _| {
                        api::Handled::Done(gpui::Task::ready(Ok(json!(true))))
                    }),
                },
                api::CommandSpec {
                    name: "settings".into(),
                    title: "Settings".into(),
                    key: None,
                    context: "Workspace".into(),
                    requires_args: false,
                    args: None,
                    cli: false,
                    handler: Rc::new(move |_, _, _| {
                        settings_clicked_cmd.store(true, Ordering::SeqCst);
                        api::Handled::Done(gpui::Task::ready(Ok(json!(true))))
                    }),
                },
            ],
            cx,
        )
        .unwrap();
    });

    let repo_plugins = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    let backdrop_regions: Rc<RefCell<std::collections::BTreeMap<u8, Option<Bounds<Pixels>>>>> =
        Rc::default();
    let r_reset = backdrop_regions.clone();
    let r_record = backdrop_regions.clone();
    let placement_key = |p: smelt_nsh::BackdropPlacement| match p {
        smelt_nsh::BackdropPlacement::Center => 0u8,
        smelt_nsh::BackdropPlacement::Left => 1,
        smelt_nsh::BackdropPlacement::Right => 2,
        smelt_nsh::BackdropPlacement::Bottom => 3,
    };
    let hooks = BackdropHooks {
        reset: Some(Rc::new(move || {
            r_reset.borrow_mut().clear();
        })),
        record: Some(Rc::new(move |placement, bounds, _| {
            r_record
                .borrow_mut()
                .insert(placement_key(placement), bounds);
        })),
    };

    let (shell, cx) = cx.add_window_view(|window, cx| {
        MainShell::new(
            ShellConfig {
                sources: vec![SourceDir {
                    path: repo_plugins,
                    source: PluginSource::Builtin,
                    watch: false,
                }],
                cache_dir: None,
                backdrop: hooks,
                corners: WindowCorners {
                    lights: px(78.),
                    rounded: px(10.),
                },
                padding: 0.,
                labels: ShellLabels::default(),
            },
            window,
            cx,
        )
    });
    cx.simulate_resize(size(px(1200.), px(800.)));

    wait_for(cx, "内置插件初始化完毕", |cx| {
        shell.read_with(cx, |s, _| s.initial_plugins_settled())
            && cx.update(|_, cx| api::layout("smelt.layouts/standard", cx).is_some())
    });

    let standard = cx
        .update(|_, cx| api::layout("smelt.layouts/standard", cx))
        .expect("standard layout");
    shell.update(cx, |shell, cx| {
        shell
            .load_page("smelt.layouts/workbench".into(), &standard, cx)
            .unwrap();
        shell.set_active_page(
            "smelt.layouts/workbench".into(),
            Some(OutletTarget {
                id: "smelt.sessions/session".into(),
                args: Value::Null,
                seq: 1,
                managed_rust_instance: false,
            }),
            cx,
        );
    });

    wait_for(cx, "侧栏项目与两条会话渲染完成", |cx| {
        session_above(cx, "Alpha Chat", "Beta Chat") == Some(true)
            && has_a11y(cx, None, "icons/folder-open.svg")
            && !has_a11y(cx, Some("Button"), "Collapse")
            && !has_a11y(cx, Some("Button"), "Close")
    });

    // 1. 额度查询：本机上线后事件唤醒 waitOnline，底部栏渲染出 Claude 额度芯片。
    local_online.store(true, Ordering::SeqCst);
    cx.update(|_, cx| api::emit(HostEvent::MachinesChanged, cx));
    wait_for(cx, "额度栏渲染出 Claude 芯片", |cx| {
        has_a11y(cx, None, "Claude") && has_a11y(cx, Some("Button"), "Settings")
    });

    // 1b. 左侧栏底部嵌套横排 fit 栏（设置 / 归档 / 额度）必须保留内容高度、完整落在 800px 窗口内，
    // 不能因 `flex: 1` 泄漏 `flexBasis: 0` 而被压成 0px 贴底截断（正常约 y=764..800，点击 y=776 必命中 Settings）。
    let settings_btn = point(px(40.), px(776.));
    cx.simulate_mouse_move(settings_btn, None, Modifiers::default());
    cx.simulate_click(settings_btn, Modifiers::default());
    wait_for(
        cx,
        "点击底部左侧 Settings 按钮触发 smelt.app/settings",
        |_| settings_clicked.load(Ordering::SeqCst),
    );

    // 2. 悬停项目行：icons/folder-open.svg 隐藏、折叠箭头按钮露出来。
    let a_rect = session_avatar(0);
    let project_hover = point(a_rect.origin.x + px(40.), a_rect.origin.y - px(16.));
    cx.simulate_mouse_move(project_hover, None, Modifiers::default());
    wait_for(
        cx,
        "悬停项目行后 folder-open 隐藏、Collapse 箭头露出",
        |cx| {
            !has_a11y(cx, None, "icons/folder-open.svg") && has_a11y(cx, Some("Button"), "Collapse")
        },
    );

    // 2b. 点行首折叠箭头：项目下的会话收起，再点展开回来。
    // 列表左内边距 8 + 行左内边距 8 + 16 宽的行首格一半 = x 24。
    let chevron = point(px(24.), a_rect.origin.y - px(22.));
    cx.simulate_mouse_move(chevron, None, Modifiers::default());
    cx.simulate_click(chevron, Modifiers::default());
    wait_for(cx, "点折叠箭头后项目收起", |cx| {
        session_above(cx, "Alpha Chat", "Beta Chat").is_none()
            && has_a11y(cx, Some("Button"), "Expand")
    });
    cx.simulate_click(chevron, Modifiers::default());
    wait_for(cx, "再点折叠箭头后项目展开", |cx| {
        session_above(cx, "Alpha Chat", "Beta Chat") == Some(true)
            && has_a11y(cx, Some("Button"), "Collapse")
    });

    // 2c. 点项目名字也折叠/展开（同时选中项目）。
    let project_name = point(px(80.), a_rect.origin.y - px(22.));
    cx.simulate_mouse_move(project_name, None, Modifiers::default());
    cx.simulate_click(project_name, Modifiers::default());
    wait_for(cx, "点项目名字后项目收起", |cx| {
        session_above(cx, "Alpha Chat", "Beta Chat").is_none()
            && has_a11y(cx, Some("Button"), "Expand")
    });
    cx.simulate_click(project_name, Modifiers::default());
    wait_for(cx, "再点项目名字后项目展开", |cx| {
        session_above(cx, "Alpha Chat", "Beta Chat") == Some(true)
            && has_a11y(cx, Some("Button"), "Collapse")
    });

    // 3. 悬停会话行：右侧露出纯 NSH SmeltButton 关闭按钮。
    cx.simulate_mouse_move(
        point(a_rect.center().x + px(40.), a_rect.center().y),
        None,
        Modifiers::default(),
    );
    wait_for(cx, "悬停会话行后露出 Close 按钮", |cx| {
        has_a11y(cx, Some("Button"), "Close")
    });

    // 4. 红绿灯旁的左抽屉开关按钮：点击收起、再点击展开，同帧同步材质分块，无重复抖动。
    let layout_changes = Rc::new(std::cell::Cell::new(0usize));
    let lc = layout_changes.clone();
    let _sub = cx.update(|_, cx| {
        cx.subscribe(&shell, move |_, event: &smelt_nsh::MainShellEvent, _| {
            if matches!(event, smelt_nsh::MainShellEvent::LayoutChanged { .. }) {
                lc.set(lc.get() + 1);
            }
        })
    });
    let left_toggle = point(px(78. + 10.), px(17.));
    cx.simulate_mouse_move(left_toggle, None, Modifiers::default());
    cx.simulate_click(left_toggle, Modifiers::default());
    wait_for(
        cx,
        "点击左抽屉开关后收起左侧栏并同步更新材质分块",
        |cx| {
            let regions = backdrop_regions.borrow();
            let left_cleared = regions.get(&1).copied().flatten().is_none();
            let center_expanded = regions
                .get(&0)
                .copied()
                .flatten()
                .is_some_and(|b| b.origin.x == px(0.) && b.size.width > px(800.));
            shell.read_with(cx, |s, _| s.shell_view().left_dock == Some(false))
                && has_a11y(cx, Some("Button"), "Expand left sidebar")
                && left_cleared
                && center_expanded
        },
    );
    assert_eq!(
        layout_changes.get(),
        1,
        "单次收起不应触发多次 LayoutChanged"
    );

    cx.simulate_click(left_toggle, Modifiers::default());
    wait_for(
        cx,
        "再次点击左抽屉开关后展开左侧栏并恢复材质分块",
        |cx| {
            let regions = backdrop_regions.borrow();
            let left_open = regions
                .get(&1)
                .copied()
                .flatten()
                .is_some_and(|b| b.origin.x == px(0.) && b.size.width > px(200.));
            let center_shifted = regions
                .get(&0)
                .copied()
                .flatten()
                .is_some_and(|b| b.origin.x > px(200.));
            shell.read_with(cx, |s, _| s.shell_view().left_dock == Some(true))
                && has_a11y(cx, Some("Button"), "Collapse left sidebar")
                && left_open
                && center_shifted
        },
    );
    assert_eq!(
        layout_changes.get(),
        2,
        "再展开应只多触发一次 LayoutChanged"
    );

    // 5. 项目行「+」按钮：点击弹出新建会话弹层，再次点击收起（不能开完立刻被 Popover 自己关掉）。
    // 左停靠区宽 260，列表水平内边距 8，行右内边距 4，20x20 按钮中心在 x=238。
    let plus_pos = point(px(238.), a_rect.origin.y - px(22.));
    cx.simulate_mouse_move(plus_pos, None, Modifiers::default());
    wait_for(
        cx,
        "悬停到项目行 + 号所在行后 Collapse 露出",
        |cx| has_a11y(cx, Some("Button"), "Collapse"),
    );
    cx.simulate_click(plus_pos, Modifiers::default());
    wait_for(
        cx,
        "点击项目行 + 号弹出新建会话菜单并列出 Zsh，项目不跟着收起",
        |cx| {
            has_a11y(cx, Some("Button"), "Zsh")
                && session_above(cx, "Alpha Chat", "Beta Chat") == Some(true)
        },
    );

    cx.simulate_click(plus_pos, Modifiers::default());
    wait_for(
        cx,
        "再次点击项目行 + 号收起新建会话菜单，项目仍展开",
        |cx| {
            !has_a11y(cx, Some("Button"), "Zsh")
                && session_above(cx, "Alpha Chat", "Beta Chat") == Some(true)
        },
    );

    // 6. 设置窗口在两个插件的页面间来回切，每次都要画出内容（曾因卸载旧页排到挂载新页之后而整页空白）。
    let main_window = cx.update(|window, _| window.window_handle());
    shell.update(cx, |shell, cx| shell.open_settings_window(cx));
    for (page, button) in [
        ("smelt.agents/settings", "Add launch item"),
        ("smelt.capabilities/models", "Add custom provider…"),
        ("smelt.agents/settings", "Add launch item"),
        ("smelt.capabilities/models", "Add custom provider…"),
    ] {
        shell.update(cx, |shell, cx| {
            shell.set_settings_page(Some((page.into(), "Page".into())), cx);
        });
        wait_for(cx, &format!("设置窗口画出 {page}"), |cx| {
            let Some(settings) = cx
                .update(|_, cx| cx.windows())
                .into_iter()
                .find(|window| *window != main_window)
            else {
                return false;
            };
            let tree = cx
                .update_window(settings, |_, window, _| {
                    window.refresh();
                    window.debug_a11y_tree_json()
                })
                .unwrap();
            tree.is_some_and(|tree| tree.contains(button))
        });
    }

    shell.update(cx, |shell, cx| shell.shutdown(cx));
}
