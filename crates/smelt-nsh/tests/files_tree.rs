//! 文件面板与 Git 面板列表渲染回归测试（独立进程，避开 `nsh_platform_gpui::rt::JOBS` 单进程 `OnceLock`）：
//! 覆盖：
//! 1. 冷启动时 `fs.read_dir` 晚于首帧返回，`Loading…` 必须响应式切到文件树而不是永远卡住；
//!    离线时发出的请求在重连之后才失败，也不能把目录、Git 状态、项目监听记成失败；
//! 2. `ContextMenu` 必须通过 `trigger={...}` 挂载文件行/目录行，而不是丢进 `children` 导致列表全空；
//! 3. 点击目录行可展开子目录、点击文件行可打开文件；
//! 4. Git 改动树（同样使用 `ContextMenu`）能渲染改动文件行；
//! 5. 打开的正文以 Blob 交给编辑器，存盘时宿主收到的就是编辑器里的正文；
//! 6. 右键「新建文件…」在树里就地起名，回车后只新建、不覆盖，并打开它；
//! 7. 右键「复制」再「粘贴」到原处：重名时按访达的规矩另起名，不覆盖；
//! 8. 打开的图片能双击放大。

use std::{
    io::{BufRead as _, BufReader, Write as _},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, IntoElement, Modifiers, MouseButton, Render,
    TestAppContext, VisualTestContext, Window, div, point, px, size,
};
use serde_json::{Value, json};
use smelt_nsh::{
    BackdropHooks, MainShell, OutletTarget, PluginSource, ShellConfig, ShellLabels, SourceDir,
    WindowCorners,
};
use smelt_plugin_api::{
    self as api, ActiveContext, Host, HostEvent, Machine, NotificationPermission, PluginView,
    Project, RuntimeKey, ViewHandle, ViewSpec,
    client::{
        Connector, RuntimeClient, RuntimeStream,
        protocol::control::{ControlError, ControlErrorCode, ControlResponse},
    },
    model::{
        daemon_state::{DaemonSessionState, RuntimePresence},
        runtime_path::PathStyle,
        workspace_directory::WorkspaceDirectory,
    },
};

/// 1×1 的图。
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

/// 离线时发出的请求先挂住，测试放行后以断线失败。用来固定「失败晚于重连事件到达」这个先后：
/// 机器慢时就是这样，插件若把这种失败记下来，重连后目录会永远停在 Loading…。
#[derive(Default)]
struct OfflineRequests {
    state: Mutex<OfflineState>,
    released: Condvar,
}

#[derive(Default)]
struct OfflineState {
    methods: Vec<String>,
    released: bool,
}

impl OfflineRequests {
    fn sent(&self, method: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .methods
            .iter()
            .any(|m| m == method)
    }

    fn release(&self) {
        self.state.lock().unwrap().released = true;
        self.released.notify_all();
    }
}

struct FilesTestHost {
    local_online: Arc<AtomicBool>,
    offline: Arc<OfflineRequests>,
    methods: Arc<Mutex<Vec<String>>>,
    tree_calls: Arc<Mutex<Vec<String>>>,
    opened_files: Arc<Mutex<Vec<String>>>,
    saved_texts: Arc<Mutex<Vec<Value>>>,
    /// 改文件系统的调用（`fs.write`、`fs.copy`）和参数。
    fs_changes: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Host for FilesTestHost {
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
        if !self.local_online.load(Ordering::SeqCst) {
            let offline = self.offline.clone();
            return Some(RuntimeClient::new(move || {
                let (client, server) = RuntimeStream::pair()?;
                let offline = offline.clone();
                std::thread::spawn(move || {
                    let mut line = String::new();
                    if BufReader::new(server.try_clone().unwrap())
                        .read_line(&mut line)
                        .is_err()
                    {
                        return;
                    }
                    let method = serde_json::from_str::<Value>(&line)
                        .ok()
                        .and_then(|req| req["method"].as_str().map(str::to_owned))
                        .unwrap_or_default();
                    let mut state = offline.state.lock().unwrap();
                    state.methods.push(method);
                    while !state.released {
                        state = offline.released.wait(state).unwrap();
                    }
                    // 放行后丢掉 server 端：对端读到 EOF，请求以断线失败。
                });
                Ok(client)
            }));
        }
        let methods = self.methods.clone();
        let tree_calls = self.tree_calls.clone();
        let opened_files = self.opened_files.clone();
        let saved_texts = self.saved_texts.clone();
        let fs_changes = self.fs_changes.clone();
        Some(RuntimeClient::new(move || {
            let (client, server) = RuntimeStream::pair()?;
            let methods = methods.clone();
            let tree_calls = tree_calls.clone();
            let opened_files = opened_files.clone();
            let saved_texts = saved_texts.clone();
            let fs_changes = fs_changes.clone();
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
                let params = &req["params"];
                if method == "fs.write" || method == "fs.copy" {
                    fs_changes
                        .lock()
                        .unwrap()
                        .push((method.to_owned(), params.clone()));
                }
                // 同运行时：目标已存在时 fs.copy、只新建的 fs.write 报 conflict，不覆盖。
                let target = if method == "fs.copy" {
                    &params["to"]
                } else {
                    &params["path"]
                };
                if (method == "fs.copy" || method == "fs.write")
                    && target == "/work/smelt/Cargo.toml"
                {
                    let error = ControlError::new(
                        ControlErrorCode::Conflict,
                        "/work/smelt/Cargo.toml already exists",
                    );
                    let resp =
                        serde_json::to_value(ControlResponse::<Value>::error(request_id, error))
                            .unwrap();
                    let _ = writeln!(&server, "{resp}");
                    return;
                }
                let payload = match method {
                    "fs.read_dir" => {
                        let dir = params["path"].as_str().unwrap_or("").to_owned();
                        tree_calls.lock().unwrap().push(dir.clone());
                        match dir.as_str() {
                            "/work/smelt" => json!({
                                "entries": [
                                    { "name": "crates", "kind": "dir" },
                                    { "name": "Cargo.toml", "kind": "file" },
                                    { "name": "shot.png", "kind": "file" }
                                ]
                            }),
                            "/work/smelt/crates" => json!({
                                "entries": [
                                    { "name": "smelt-nsh", "kind": "dir" }
                                ]
                            }),
                            _ => json!({ "entries": [] }),
                        }
                    }
                    "file.open" => {
                        let path = params["path"].as_str().unwrap_or("").to_owned();
                        let image = path.ends_with(".png");
                        opened_files.lock().unwrap().push(path);
                        if image {
                            json!({ "content": { "kind": "image", "mime": "image/png", "data": PNG } })
                        } else {
                            json!({
                                "content": {
                                    "kind": "text",
                                    "text": "[workspace]\nmembers = []\n",
                                    "version": "v1"
                                }
                            })
                        }
                    }
                    "file.save" => {
                        saved_texts.lock().unwrap().push(params["text"].clone());
                        json!({ "version": "v2" })
                    }
                    "git.discover" => json!({
                        "repos": [{
                            "root": "/work/smelt",
                            "rel_path": "",
                            "kind": "root"
                        }],
                        "truncated": false
                    }),
                    "git.status" => json!({
                        "ok": true,
                        "branch": "main",
                        "ahead": 0,
                        "behind": 0,
                        "upstream": "origin/main",
                        "stash_count": 0,
                        "files": [
                            [" M", "Cargo.toml"]
                        ]
                    }),
                    "git.branches" => json!({
                        "local": ["main"],
                        "remote": ["origin/main"]
                    }),
                    "git.diff" => json!({
                        "patch": "",
                        "truncated": false
                    }),
                    "remote.config.get" => json!({ "enabled": false, "iroh_relay": "" }),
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
            projects: vec!["/work/smelt".into()],
            ..Default::default()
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

fn a11y_texts(cx: &mut VisualTestContext) -> Vec<String> {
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
            let text = aria
                .get("label")
                .and_then(Value::as_str)
                .or_else(|| aria.get("value").and_then(Value::as_str))?;
            Some(text.to_owned())
        })
        .collect()
}

fn has_a11y_text(cx: &mut VisualTestContext, text: &str) -> bool {
    a11y_texts(cx).iter().any(|t| t == text)
}

fn focused_text_input_label(cx: &mut VisualTestContext) -> Option<String> {
    let raw = cx.update(|window, _| window.debug_a11y_tree_json())?;
    let parsed: Value = serde_json::from_str(&raw).ok()?;
    let focus_id = parsed.get("gpui_focus")?.as_str()?;
    let node = parsed.get("nodes")?.get(focus_id)?;
    if node.pointer("/aria/role")?.as_str()? != "TextInput" {
        return None;
    }
    node.pointer("/aria/label")
        .and_then(Value::as_str)
        .map(str::to_owned)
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
        if start.elapsed() >= Duration::from_secs(10) {
            panic!("未等到：{what}；当前 a11y：{:?}", a11y_texts(cx));
        }
        // 轮询例外：测试平台等待引擎线程提交帧并完成重绘；周期 15ms，上限 10s。
        std::thread::sleep(Duration::from_millis(15));
    }
}

#[gpui::test]
fn files_tree_renders_and_interacts_after_async_load(cx: &mut TestAppContext) {
    // 独立测试进程单测试，开启 GPUI a11y 树捕获以直接校验一等 NSH 节点可见性。
    // SAFETY: 这个测试二进制只有这一个测试，函数一开头就设，此时没有别的线程在读写环境变量。
    unsafe {
        std::env::set_var("GPUI_A11Y_ACTIVE", "1");
    }

    let local_online = Arc::new(AtomicBool::new(false));
    let offline = Arc::new(OfflineRequests::default());
    let methods = Arc::new(Mutex::new(Vec::<String>::new()));
    let tree_calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let opened_files = Arc::new(Mutex::new(Vec::<String>::new()));
    let saved_texts = Arc::new(Mutex::new(Vec::<Value>::new()));
    let fs_changes = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));

    cx.executor().allow_parking();
    cx.update(|cx| {
        smelt_ui::init(cx);
        api::set_locale("en", cx);
        api::install(
            FilesTestHost {
                local_online: local_online.clone(),
                offline: offline.clone(),
                methods: methods.clone(),
                tree_calls: tree_calls.clone(),
                opened_files: opened_files.clone(),
                saved_texts: saved_texts.clone(),
                fs_changes: fs_changes.clone(),
            },
            cx,
        );
        api::register_views(
            "smelt",
            vec![stub_spec("outlet"), stub_spec("settings")],
            cx,
        )
        .unwrap();
    });

    let repo_plugins = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    for name in ["files", "git", "automations"] {
        let dir = repo_plugins.join(name);
        smelt_nsh::check_plugin(&dir)
            .unwrap_or_else(|err| panic!("插件 {name} check_plugin 失败：{err}"));
    }
    let subset_dir =
        std::env::temp_dir().join(format!("smelt-nsh-files-tree-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&subset_dir).unwrap();
    for name in ["files", "git", "layouts", "themes"] {
        #[cfg(unix)]
        std::os::unix::fs::symlink(repo_plugins.join(name), subset_dir.join(name)).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(repo_plugins.join(name), subset_dir.join(name)).unwrap();
    }
    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _guard = TempDir(subset_dir.clone());

    let (shell, cx) = cx.add_window_view(|window, cx| {
        MainShell::new(
            ShellConfig {
                sources: vec![SourceDir {
                    path: subset_dir,
                    source: PluginSource::Builtin,
                    watch: false,
                }],
                cache_dir: None,
                backdrop: BackdropHooks::default(),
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
            && cx.update(|_, cx| {
                api::layout("smelt.layouts/standard", cx).is_some()
                    && api::is_registered("smelt.files/main", cx)
                    && api::is_registered("smelt.git/main", cx)
            })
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
                id: "smelt/outlet".into(),
                args: Value::Null,
                seq: 1,
                managed_rust_instance: false,
            }),
            cx,
        );
    });
    cx.update(|_, cx| {
        api::set_active_context(
            ActiveContext {
                project: Some(Project {
                    machine: RuntimeKey::Local,
                    root: "/work/smelt".into(),
                }),
                session: None,
            },
            cx,
        );
    });

    // 1. 守护未上线时，文件面板先显示 Loading…；目录、Git 状态、项目监听的请求都已发出、挂着没回。
    wait_for(
        cx,
        "文件面板显示 Loading…，离线请求都已发出",
        |cx| {
            has_a11y_text(cx, "Loading…")
                && ["fs.read_dir", "git.status", "project.watch"]
                    .iter()
                    .all(|method| offline.sent(method))
        },
    );

    // 2. 守护上线重连：插件处理完重连事件（重新发出 project.watch）之后，离线那批请求才以断线失败。
    // 这些失败发生在重连之前，不能作数：fs.read_dir 要重新取到，Loading… 消失，文件树行
    // （crates、Cargo.toml）和 Git 状态渲染出来。
    local_online.store(true, Ordering::SeqCst);
    cx.update(|_, cx| {
        api::emit(HostEvent::MachinesChanged, cx);
        api::emit(HostEvent::Reconnected(RuntimeKey::Local), cx);
    });
    wait_for(
        cx,
        "插件处理完重连事件，重新发出 project.watch",
        |_| methods.lock().unwrap().iter().any(|m| m == "project.watch"),
    );
    offline.release();
    wait_for(cx, "fs.read_dir 已完成抓取", |_| {
        tree_calls
            .lock()
            .unwrap()
            .iter()
            .any(|d| d == "/work/smelt")
    });
    wait_for(
        cx,
        "文件树渲染出 crates 与带 Git 状态的 Cargo.toml",
        |cx| {
            // Git 面板在没选中的「Changes」标签页后面，无障碍树里没有它；它重连后的恢复
            // 由下一步的重新发现、取分支来验。
            !has_a11y_text(cx, "Loading…")
                && has_a11y_text(cx, "crates")
                && has_a11y_text(cx, "Cargo.toml M")
        },
    );

    // Git 面板同理：重连前挂着的仓库发现、取分支后来失败了，不能当成已经取过。
    wait_for(
        cx,
        "Git 面板重连后重新发现仓库、取分支",
        |_| {
            let methods = methods.lock().unwrap();
            methods.iter().any(|m| m == "git.discover")
                && methods.iter().any(|m| m == "git.branches")
        },
    );

    // 重连前那次 project.watch 后来失败了，不能让插件忘掉重连后新开的监听：项目变化后文件面板
    // 重读目录，Git 面板重取分支。
    let root_reads = || {
        tree_calls
            .lock()
            .unwrap()
            .iter()
            .filter(|d| *d == "/work/smelt")
            .count()
    };
    let branch_reads = || {
        methods
            .lock()
            .unwrap()
            .iter()
            .filter(|m| *m == "git.branches")
            .count()
    };
    let reads_before = root_reads();
    let branch_reads_before = branch_reads();
    cx.update(|_, cx| {
        api::emit(
            HostEvent::ProjectChanged {
                machine: RuntimeKey::Local,
                root: "/work/smelt".into(),
            },
            cx,
        );
    });
    wait_for(
        cx,
        "项目变化后文件面板重读根目录、Git 面板重取分支",
        |_| root_reads() > reads_before && branch_reads() > branch_reads_before,
    );

    // 3. 点击第一行目录（crates），展开并渲染子目录 smelt-nsh。
    // 窗口 1200x800，右停靠区 340px（x=860..1200），文件树固定宽 190px（x=1010..1200）；
    // 顶部标签栏 34px + 搜索栏 39px = 73px，第 1 行 y=75..99，第 2 行 y=99..123。
    let row0 = point(px(1080.), px(87.));
    cx.simulate_mouse_move(row0, None, Modifiers::default());
    cx.simulate_click(row0, Modifiers::default());
    wait_for(cx, "展开 crates 后渲染出 smelt-nsh", |cx| {
        has_a11y_text(cx, "smelt-nsh")
    });

    // 4. 展开后 Cargo.toml 下移一行到第 3 行（y=123..147），点击应触发 file.open 并渲染顶部面包屑栏。
    let row2 = point(px(1080.), px(135.));
    cx.simulate_mouse_move(row2, None, Modifiers::default());
    cx.simulate_click(row2, Modifiers::default());
    wait_for(
        cx,
        "点击 Cargo.toml 触发 file.open 并出现面包屑栏",
        |cx| {
            opened_files
                .lock()
                .unwrap()
                .iter()
                .any(|p| p == "/work/smelt/Cargo.toml")
                && has_a11y_text(cx, "Hide file tree")
        },
    );

    // 正文以 Blob 交给编辑器：编辑器里是读到的正文；存盘时宿主收到的也是它（Blob 按文本送出）。
    wait_for(cx, "编辑器显示读到的正文", |cx| {
        a11y_texts(cx).iter().any(|t| t.contains("members = []"))
    });
    cx.update(|_, cx| api::run("smelt.files/save", json!({}), cx).detach());
    wait_for(cx, "存盘送出编辑器里的正文", |_| {
        !saved_texts.lock().unwrap().is_empty()
    });
    assert_eq!(
        saved_texts.lock().unwrap().as_slice(),
        [json!("[workspace]\nmembers = []\n")],
    );

    // 5. 打开文件后顶部多出面包屑栏（约 39px），右键文件行应弹出包含 Copy file path 与 Delete file 的上下文菜单。
    let row2_after_breadcrumb = point(px(1080.), px(174.));
    cx.simulate_mouse_move(row2_after_breadcrumb, None, Modifiers::default());
    cx.simulate_mouse_down(
        row2_after_breadcrumb,
        MouseButton::Right,
        Modifiers::default(),
    );
    cx.simulate_mouse_up(
        row2_after_breadcrumb,
        MouseButton::Right,
        Modifiers::default(),
    );
    wait_for(cx, "右键文件行弹出上下文菜单", |cx| {
        has_a11y_text(cx, "Copy file path") && has_a11y_text(cx, "Delete file")
    });

    // 6. 菜单从右键处往下展开（贴着窗口右边缘时往左让），菜单项 28 高、上内边距 2：第一项
    //    「New file…」在右键处下方约 16。点它后树里出现起名框并拿到焦点，Esc 收起、什么都不建；
    //    重名时回车不收起、就地报原因；回车建成后打开它；点别处也算确定。都只新建（`create`）。
    let menu_x = px(1060.);
    let new_file_item = point(menu_x, row2_after_breadcrumb.y + px(16.));
    let open_menu = |cx: &mut VisualTestContext, what: &str| {
        cx.simulate_mouse_move(row2_after_breadcrumb, None, Modifiers::default());
        cx.simulate_mouse_down(
            row2_after_breadcrumb,
            MouseButton::Right,
            Modifiers::default(),
        );
        cx.simulate_mouse_up(
            row2_after_breadcrumb,
            MouseButton::Right,
            Modifiers::default(),
        );
        wait_for(cx, what, |cx| has_a11y_text(cx, "Copy file path"));
    };
    let start_new_file = |cx: &mut VisualTestContext| {
        cx.simulate_mouse_move(new_file_item, None, Modifiers::default());
        cx.simulate_click(new_file_item, Modifiers::default());
        wait_for(cx, "树里出现起名框并拿到焦点", |cx| {
            focused_text_input_label(cx).as_deref() == Some("File name")
        });
    };
    let press_escape = |cx: &mut VisualTestContext| {
        cx.simulate_keystrokes("escape");
        // simulate_keystrokes 只发 KeyDown；补上松手，免得下一次 Esc 被当成长按连发。
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("escape").unwrap(),
        });
    };
    let write_of = |name: &str| {
        (
            "fs.write".to_owned(),
            json!({
                "path": format!("/work/smelt/{name}"),
                "content": "",
                "encoding": "utf8",
                "mode": "create",
            }),
        )
    };

    start_new_file(cx);
    press_escape(cx);
    wait_for(cx, "Esc 收起起名框", |cx| {
        !has_a11y_text(cx, "File name")
    });
    assert!(fs_changes.lock().unwrap().is_empty(), "Esc 不该建文件");

    open_menu(cx, "右键 Cargo.toml 弹出菜单");
    start_new_file(cx);
    cx.simulate_input("Cargo.toml");
    cx.simulate_keystrokes("enter");
    wait_for(cx, "重名时起名框留着、下面写着原因", |cx| {
        has_a11y_text(cx, "“Cargo.toml” already exists here")
            && focused_text_input_label(cx).as_deref() == Some("File name")
    });
    press_escape(cx);
    wait_for(cx, "Esc 收起起名框", |cx| {
        !has_a11y_text(cx, "File name")
    });

    open_menu(cx, "右键 Cargo.toml 弹出菜单");
    start_new_file(cx);
    cx.simulate_input("notes.md");
    cx.simulate_keystrokes("enter");
    wait_for(cx, "回车后起名框收起、打开新文件", |cx| {
        !has_a11y_text(cx, "File name")
            && opened_files
                .lock()
                .unwrap()
                .iter()
                .any(|p| p == "/work/smelt/notes.md")
    });

    open_menu(cx, "右键 Cargo.toml 弹出菜单");
    start_new_file(cx);
    cx.simulate_input("todo.txt");
    let editor_area = point(px(400.), px(400.));
    cx.simulate_mouse_move(editor_area, None, Modifiers::default());
    cx.simulate_click(editor_area, Modifiers::default());
    wait_for(cx, "点别处后起名框收起、建了文件", |cx| {
        !has_a11y_text(cx, "File name") && fs_changes.lock().unwrap().len() == 3
    });
    assert_eq!(
        fs_changes.lock().unwrap().as_slice(),
        [
            write_of("Cargo.toml"),
            write_of("notes.md"),
            write_of("todo.txt")
        ],
    );
    fs_changes.lock().unwrap().clear();

    // 7. 「Copy」是第三项（第一项后有分隔线，上下各 2、线 1），有东西可粘时紧跟着「Paste」。
    let item_center = |index: f32| {
        point(
            menu_x,
            row2_after_breadcrumb.y + px(2. + 28. + 5. + 28. * (index - 1.) + 14.),
        )
    };
    open_menu(cx, "右键 Cargo.toml 弹出菜单，还没东西可粘");
    assert!(!has_a11y_text(cx, "Paste"), "还没复制时不该有 Paste");
    cx.simulate_mouse_move(item_center(2.), None, Modifiers::default());
    cx.simulate_click(item_center(2.), Modifiers::default());
    wait_for(cx, "点 Copy 后菜单关上", |cx| {
        !has_a11y_text(cx, "Copy file path")
    });
    open_menu(cx, "复制后再右键 Cargo.toml");
    assert!(has_a11y_text(cx, "Paste"), "复制后菜单里该有 Paste");
    cx.simulate_mouse_move(item_center(3.), None, Modifiers::default());
    cx.simulate_click(item_center(3.), Modifiers::default());
    wait_for(cx, "粘贴撞上原名后另起名再复制", |_| {
        fs_changes.lock().unwrap().len() == 2
    });
    assert_eq!(
        fs_changes.lock().unwrap().as_slice(),
        [
            (
                "fs.copy".to_owned(),
                json!({ "from": "/work/smelt/Cargo.toml", "to": "/work/smelt/Cargo.toml" }),
            ),
            (
                "fs.copy".to_owned(),
                json!({ "from": "/work/smelt/Cargo.toml", "to": "/work/smelt/Cargo copy.toml" }),
            ),
        ],
    );

    wait_for(cx, "粘贴后菜单关上", |cx| {
        !has_a11y_text(cx, "Copy file path")
    });
    // shot.png 就在 Cargo.toml 下面一行。
    let shot = row2_after_breadcrumb + point(px(0.), px(24.));
    cx.simulate_mouse_move(shot, None, Modifiers::default());
    cx.simulate_click(shot, Modifiers::default());
    wait_for(cx, "打开 shot.png", |_| {
        opened_files
            .lock()
            .unwrap()
            .iter()
            .any(|p| p == "/work/smelt/shot.png")
    });
    // 右侧面板里文件树左边那一条。
    let image = point(px(935.), px(450.));
    // 图片什么时候排好版没有事件可等：双击直到倍率出来。
    wait_for(cx, "双击图片放大", |cx| {
        if has_a11y_text(cx, "300%") {
            return true;
        }
        for click_count in [1, 2] {
            cx.simulate_event(gpui::MouseDownEvent {
                position: image,
                button: MouseButton::Left,
                click_count,
                ..Default::default()
            });
            cx.simulate_event(gpui::MouseUpEvent {
                position: image,
                button: MouseButton::Left,
                click_count,
                ..Default::default()
            });
        }
        for _ in 0..60 {
            cx.run_until_parked();
            cx.update(|window, _| window.refresh());
            if has_a11y_text(cx, "300%") {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    });

    shell.update(cx, |shell, cx| shell.shutdown(cx));
}
