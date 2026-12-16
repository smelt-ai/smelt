#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! smelt 工作台宿主：开主窗口，给插件提供机制和服务（视图注册表、页和路由、命令与快捷键、
//! 运行时连接和本机守护、外观、设置页的框架），自己不认识具体功能。功能都是插件，在
//! `plugin_host::install` 里登记。
//!
//! 运行： cargo run --bin smelt

// 主题判断在组件库 smelt-ui 里，这里重导出成宿主一直用的模块路径。
pub(crate) use smelt_ui::ui_theme;

mod app_commands;
mod bundled_helpers;
mod daemon_states;
mod dir_picker;
mod dock;
mod host_views;
mod keymap;
mod language;
mod local_daemon;
mod maintenance;
mod overlay;
mod plugin_host;
mod plugins;
mod router;
mod runtime_events;
mod runtimes;
pub(crate) use daemon_states::DaemonStates;
pub(crate) use runtimes::RuntimeKey;
mod settings;
mod status_item;
mod system_open;
mod terminal_settings;
mod updater;
mod window_backdrop;
mod workspace_commands;
mod workspace_frame;
mod workspace_layout;
mod workspace_persist;
mod workspace_prepare;
mod workspace_shell;
mod workspace_update;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "macos")]
use std::thread;
use std::time::Duration;

use gpui::InteractiveElement;
use gpui::*;
use smelt_client::daemon_state::DaemonStateEvent;

use settings::{Appearance, load_appearance};

rust_i18n::i18n!("locales", fallback = "en");

fn nsh_corners(corners: workspace_frame::WindowCorners) -> smelt_nsh::WindowCorners {
    smelt_nsh::WindowCorners {
        lights: corners.lights,
        rounded: corners.rounded,
    }
}

fn nsh_shell_labels() -> smelt_nsh::ShellLabels {
    use rust_i18n::t;
    smelt_nsh::ShellLabels {
        collapse_left: t!("dock.collapse_left").into_owned(),
        expand_left: t!("dock.expand_left").into_owned(),
        collapse_right: t!("dock.collapse_right").into_owned(),
        expand_right: t!("dock.expand_right").into_owned(),
        zoom: t!("pane.zoom").into_owned(),
        restore: t!("pane.restore").into_owned(),
        settings_page_gone: t!("settings.page_gone").into_owned(),
    }
}

/// 文件事件里有没有名叫 `name` 的文件。
fn event_touches_file(event: &notify::Event, name: &std::ffi::OsStr) -> bool {
    event
        .paths
        .iter()
        .any(|path| path.file_name() == Some(name))
}

#[cfg(target_os = "macos")]
static QUIT_WATCHDOG_ARMED: AtomicBool = AtomicBool::new(false);

/// 请求正常退出；macOS 的 GPUI 实现会把 `terminate:` 投递回主队列。ACP 视图持续重绘
/// 时该队列可能被长期占用，因此仅在正常退出两秒后兜底结束当前 GUI 进程。会话由 smeltd
/// 托管，强制结束 GUI 不会中断后台会话。
pub(crate) fn request_app_quit(cx: &mut App) {
    cx.quit();

    #[cfg(target_os = "macos")]
    if !QUIT_WATCHDOG_ARMED.swap(true, Ordering::Relaxed) {
        thread::spawn(|| {
            thread::sleep(Duration::from_secs(2));
            eprintln!("[workspace] 优雅退出超时，强制结束 GUI 进程");
            std::process::exit(0);
        });
    }
}

/// App 全局持有退出订阅，避免 `app.run` 初始化闭包返回时自动取消它。
struct AppQuitSubscription {
    _subscription: Subscription,
}

impl Global for AppQuitSubscription {}

struct DaemonStatesSubscription {
    _subscription: Subscription,
}

impl Global for DaemonStatesSubscription {}

/// App 级常驻的 NSH A2 主壳（单引擎线程 + 所有插件 VM）：
/// macOS 关掉主窗口时只经 `detach_window` 卸载各页画布，引擎和后台插件（通知、自动化、会话命令等）
/// 保持运行；重开主窗口时经 `attach_window` 零延迟挂回。
struct PersistentShell(Entity<smelt_nsh::MainShell>);

impl Global for PersistentShell {}

/// 各运行时推来的工作区目录（项目、对话的名册）。唯一的 daemon 订阅循环写入：首帧整份
/// 替换，之后的推送只收版本更新的（库换过的算新的，见 `WorkspaceRevision::supersedes`）。
/// 插件经宿主接口读（见 `SmeltHost::workspace_directory`），变了发 `HostEvent::SessionsChanged`。
#[derive(Default)]
struct WorkspaceDirectoriesGlobal {
    received: HashMap<RuntimeKey, smelt_model::workspace_directory::WorkspaceDirectory>,
    revisions: HashMap<RuntimeKey, u64>,
    next_revision: u64,
}

impl Global for WorkspaceDirectoriesGlobal {}

impl WorkspaceDirectoriesGlobal {
    fn revision(key: &RuntimeKey, cx: &App) -> u64 {
        cx.try_global::<Self>()
            .and_then(|global| global.revisions.get(key).copied())
            .unwrap_or(0)
    }

    fn receive(
        key: &RuntimeKey,
        directory: smelt_model::workspace_directory::WorkspaceDirectory,
        snapshot: bool,
        cx: &mut App,
    ) {
        // 先只读判断收不收：可写地取全局就算它变了，插件收到 `SessionsChanged` 会整份重算。
        // 快照一样（重连）、增量不比手上的新，都不碰。
        let current = cx
            .try_global::<Self>()
            .and_then(|global| global.received.get(key));
        let take = match current {
            None => true,
            Some(current) if snapshot => *current != directory,
            Some(current) => directory.version().supersedes(&current.version()),
        };
        if take {
            let global = cx.default_global::<Self>();
            global.next_revision = global.next_revision.wrapping_add(1).max(1);
            let rev = global.next_revision;
            global.received.insert(key.clone(), directory);
            global.revisions.insert(key.clone(), rev);
        }
    }
}

// 工作台级的动作都是命令（见 `workspace_commands`），快捷键和菜单绑 `RunCommand`。这里只剩
// 意思随焦点变的 Esc，键位在 `keymap`。
// 不绑 `None`——无 context 的键位和最内层同深度，后注册会盖过 Input。
gpui::actions!(smelt, [DismissWorkspace]);

/// 当前主工作台。窗口在不在只看 `window`：主窗口关掉之后，别处（还没跑完的任务）可能
/// 还握着 `Workspace`，它仍能 `upgrade`。
#[derive(Clone)]
struct MainWindow {
    window: WindowHandle<Workspace>,
    workspace: WeakEntity<Workspace>,
}

type MainWindowTask = Box<dyn FnOnce(&MainWindow, &mut App)>;

/// 主窗口槽：开着的那扇，或者正在开。GPUI 开窗口要等下一轮事件循环，这期间再要主窗口的
/// 排在后面等同一扇，不另开。
enum MainSlot {
    Closed,
    /// 开好后依次要在主窗口里做的事。
    Opening(Vec<MainWindowTask>),
    Open(MainWindow),
}

impl MainSlot {
    fn open(&self) -> Option<&MainWindow> {
        match self {
            MainSlot::Open(main) => Some(main),
            MainSlot::Closed | MainSlot::Opening(_) => None,
        }
    }
}

fn current_workspace(current: &Rc<RefCell<MainSlot>>) -> Option<WeakEntity<Workspace>> {
    current.borrow().open().map(|main| main.workspace.clone())
}

/// 窗口还在窗口表里。`is_active` 返回 `None` 表示已关，或这扇窗口正在被借用。
/// 不要在它自己的 update 里调用。
fn window_handle_is_open<V: 'static + Render>(window: &WindowHandle<V>, cx: &mut App) -> bool {
    window.is_active(cx).is_some()
}

/// 在主窗口里做 `then`：主窗口开着马上做；关着就开一扇，开好再做；正在开就排在后面。
/// 不要在主窗口自己的 update 里调用：窗口被借用时 `is_active` 也是 `None`。
fn with_main_window(
    current: &Rc<RefCell<MainSlot>>,
    cx: &mut App,
    then: impl FnOnce(&MainWindow, &mut App) + 'static,
) {
    let open = match &mut *current.borrow_mut() {
        MainSlot::Opening(waiting) => {
            waiting.push(Box::new(then));
            return;
        }
        MainSlot::Open(main) => Some(main.clone()),
        MainSlot::Closed => None,
    };
    if let Some(main) = open
        && window_handle_is_open(&main.window, cx)
    {
        then(&main, cx);
        return;
    }
    *current.borrow_mut() = MainSlot::Opening(vec![Box::new(then)]);
    let opening = open_workspace_window(cx);
    let current = current.clone();
    cx.spawn(async move |cx| {
        let opened = opening.await;
        cx.update(|cx| {
            let waiting = match std::mem::replace(&mut *current.borrow_mut(), MainSlot::Closed) {
                MainSlot::Opening(waiting) => waiting,
                MainSlot::Closed | MainSlot::Open(_) => Vec::new(),
            };
            match opened {
                Ok(main) => {
                    *current.borrow_mut() = MainSlot::Open(main.clone());
                    for then in waiting {
                        then(&main, cx);
                    }
                }
                Err(error) => log::error!("打开主窗口失败：{error:#}"),
            }
        });
    })
    .detach();
}

/// 工作台根视图：主窗口里的页（每页一块 Dock，功能的视图都是里面的面板）、宿主自己的
/// 对话框和遮罩层、外观落到窗口上、本机守护换代。
struct Workspace {
    /// 主窗口开过的页，每页一块 Dock，视图都是里面的面板（见 `workspace_layout`、
    /// `workspace_shell`）。开着的那页总在里面。
    pages: Vec<workspace_layout::PageDock>,
    /// 主窗口的路由：开着哪页、来路、各页出口里放着什么（见 `router`）。
    router: router::Router,
    /// 首批脚本插件落定后是否已经做过首启进首页（用来区分「启动中」与「确实没有首页布局」）。
    home_opened: bool,
    /// 上次退出时首页出口里放着的视图。视图登记好、进首页时放回去（见 `open_home_page`）。
    startup_outlet: Option<String>,
    /// 上次写进客户端库的首页出口，没变就不再写（见 `save_state`）。`None` 是这次还没写过。
    saved_outlet: Option<Option<String>>,
    /// 各页出口里放着的按实例建的视图：路由只记 id，这一份归工作台留着（见
    /// `Workspace::open_instance`），出口换了内容就放掉。
    outlet_instances: HashMap<String, smelt_plugin_api::ViewInstance>,
    /// 开着的那页摆着什么、看得见什么的快照。Dock 一变、换页就重算，render 只读它。
    pub(crate) shell_view: workspace_shell::ShellView,
    /// 窗口自己此刻占掉的角（进出全屏时变），算 [`Self::shell_view`] 用。
    window_corners: workspace_frame::WindowCorners,
    _window_bounds_sub: Option<Subscription>,
    _layout_choice_sub: Option<Subscription>,
    /// 已经交给系统的窗口材质，没变就不再发（见 `window_backdrop::paint`）。窗口根的铺底在
    /// paint 里读写它。
    backdrop: Rc<RefCell<window_backdrop::Backdrop>>,
    /// 外壳记下的各块地方的位置，窗口根铺底时读（见 `window_backdrop::Regions`）。
    regions: window_backdrop::SharedRegions,
    /// 上次应用到窗口的界面基准字号（rem_size）。
    applied_ui_font_px: Option<u32>,
    /// 主窗口。没有 Window 的变更用它在本轮更新结束后、绘制前刷新外观。
    window_handle: AnyWindowHandle,
    /// 已经排队一次外观刷新。同一轮里的多次变更合并成一次。
    appearance_sync_scheduled: bool,
    /// 正在刷新外观。这段里的变更不再排队第二次。
    appearance_sync_running: bool,
    /// 调试 HUD 开关，见 `overlay::debug_hud`。
    debug_hud: bool,
    /// 退出确认拦截弹窗开关
    show_quit_confirm: bool,
    /// 用户已确认退出；防止重复提交退出动作。
    quit_requested: bool,
    /// 远程机器上的目录选择器：插件要在远程机器上选路径时开（见 `dir_picker`）。
    dir_picker: Option<dir_picker::DirPickerState>,
    /// 守护落后时的自动重启进行中，防止重入。
    daemon_upgrading: bool,
    /// 上次看到主窗口在不在前台（应用在前台、窗口是 key）。变成在前台时告诉插件人回来了。
    workspace_window_active: bool,
    /// 宿主转给插件的事件里，工作台自己要管的（见 `subscribe_host_events`）。
    _host_events_sub: Option<Subscription>,
    /// 每次通知后让宿主对话框跟上状态，再看遮罩层开关变没变（见 `sync_host_dialogs`、
    /// `note_overlay`）。
    _overlay_sub: Option<Subscription>,
    /// 外观全局变化。
    _appearance_sub: Option<Subscription>,
    /// 主窗口激活时告诉插件、补查守护是否落后。
    _window_activation_sub: Option<Subscription>,
    /// 系统换深浅时把窗口材质的深浅设回 smelt 的主题。
    _system_appearance_sub: Option<Subscription>,
    /// 本机运行时最近一次是不是在线。从不在线变成在线，就是守护（重新）连上了。
    local_runtime_online: bool,
    /// 这个窗口见过本机运行时在线没有，见 [`Self::start_daemon_outdated_watch`]。
    local_runtime_seen_online: bool,
    /// 本机运行时连上时查守护是否落后，见 [`Self::start_daemon_outdated_watch`]。
    _local_runtime_sub: Option<Subscription>,
    /// 盯着 App 里的 smeltd 所在目录：重编译、覆盖安装后查一次守护是否落后。
    _daemon_binary_watcher: Option<notify::RecommendedWatcher>,
    /// 守护落后，但有会话在跑没重启：等会话都停下来再查一次。
    daemon_restart_waiting_idle: bool,
    /// 根节点自己的焦点句柄：有的页面自身没有可聚焦的元素，切过去后如果谁都不 focus，
    /// 窗口的 focus 仍停在切走前那个（可能已经不在当前渲染树里的）视图上——GPUI 找不到
    /// 就把 focus 兜底纠正到 window 的真正根节点，而 Workspace 的键位 context 挂在 Root
    /// 组件之下、并非那个根节点，于是匹配不到，表现为"切到别的页面后快捷键全部失灵"。
    /// 切到这类页面时把 focus 显式认领到这个句柄上，保证 Workspace context 始终在 dispatch
    /// 路径上。
    focus_handle: FocusHandle,
    /// 主窗口唯一的 NSH A2 外壳（承载各页 `DockArea` 和所有 JS 插件 VM）。
    nsh_shell: Entity<smelt_nsh::MainShell>,
    /// 各页出口最近一次传入的 `(view_id, args, seq)`。
    nsh_outlet_args: HashMap<String, (String, serde_json::Value, u64)>,
    nsh_outlet_seq: u64,
    /// 宿主设置导航与 8 个宿主设置页的异步状态与缓存（渲染在 NSH 主壳）。
    host_settings: settings::HostSettingsState,
    _nsh_shell_sub: Subscription,
    _nsh_shell_observe: Subscription,
    _settings_sel_sub: Subscription,
    _host_settings_subs: Vec<Subscription>,
}

impl Workspace {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let workspace_id = cx.entity_id();
        plugin_host::attach_main_window(workspace_id, window.is_window_active(), cx);
        // 自带命令先于插件登记：出厂键位撞了先登记的留着，自带的键不让插件抢走。
        workspace_commands::register(cx.weak_entity(), cx);
        // 宿主自己的视图（出口、设置）和插件登记在同一张视图注册表里，布局按 id 摆它们。先登记再
        // 建壳和订阅：这几次登记不用重装布局，布局本来就还没装。
        host_views::register(cx.weak_entity(), cx);

        let regions: window_backdrop::SharedRegions = Rc::default();
        let window_corners = workspace_frame::WindowCorners::of(window);
        let mut sources = Vec::new();
        if let Some(dir) = plugins::builtin_dir() {
            sources.push(smelt_nsh::SourceDir {
                path: dir.to_path_buf(),
                source: smelt_nsh::PluginSource::Builtin,
                watch: false,
            });
        }
        if let Some(dir) = plugins::user_plugin_dir() {
            sources.push(smelt_nsh::SourceDir {
                path: dir,
                source: smelt_nsh::PluginSource::User,
                watch: true,
            });
        }
        let reset_regions = regions.clone();
        let record_regions = regions.clone();
        let backdrop = smelt_nsh::BackdropHooks {
            reset: Some(Rc::new(move || {
                reset_regions.borrow_mut().begin();
            })),
            record: Some(Rc::new(move |placement, bounds, _| {
                let placement = match placement {
                    smelt_nsh::BackdropPlacement::Center => smelt_plugin_api::DockPlacement::Center,
                    smelt_nsh::BackdropPlacement::Left => smelt_plugin_api::DockPlacement::Left,
                    smelt_nsh::BackdropPlacement::Right => smelt_plugin_api::DockPlacement::Right,
                    smelt_nsh::BackdropPlacement::Bottom => smelt_plugin_api::DockPlacement::Bottom,
                };
                record_regions.borrow_mut().set(placement, bounds);
            })),
        };
        let padding = f32::from(ui_theme::shell_padding());
        let labels = nsh_shell_labels();
        let corners = nsh_corners(window_corners);
        let shell = if let Some(existing) = cx
            .try_global::<PersistentShell>()
            .map(|persistent| persistent.0.clone())
        {
            existing.update(cx, |shell, cx| {
                shell.attach_window(backdrop, corners, padding, labels, window, cx);
            });
            existing
        } else {
            let config = smelt_nsh::ShellConfig {
                sources,
                cache_dir: smelt_paths::smelt_home().map(|home| home.join("cache").join("plugins")),
                backdrop,
                corners,
                padding,
                labels,
            };
            let created = cx.new(|cx| smelt_nsh::MainShell::new(config, window, cx));
            cx.set_global(PersistentShell(created.clone()));
            created
        };
        // NSH 壳每有一次提交重绘就同帧带起 Workspace 铺底，让 window_floor 读到当帧刚 prepaint 好的 Regions，
        // 停靠区开合、拖分隔条与切页都不再慢一帧闪底色或留下过期的毛玻璃区域。
        let nsh_shell_observe = cx.observe(&shell, |_, _, cx| cx.notify());
        let nsh_shell_sub = cx.subscribe_in(
            &shell,
            window,
            |this, shell, event: &smelt_nsh::MainShellEvent, window, cx| match event {
                smelt_nsh::MainShellEvent::LayoutChanged { page_key } => {
                    this.page_layout_changed(page_key, window, cx);
                }
                smelt_nsh::MainShellEvent::StateChanged => {
                    this.sync_shell_view(cx);
                    cx.notify();
                }
                smelt_nsh::MainShellEvent::PluginsChanged => {
                    let all = shell.read(cx).installed_plugins();
                    plugins::status::publish(&all);
                    let user_plugins = all
                        .into_iter()
                        .filter(|p| p.source == smelt_nsh::PluginSource::User)
                        .map(|p| plugins::InstalledPlugin {
                            id: p.id,
                            name: p.name,
                            version: p.version,
                            root: p.root,
                            overrides_builtin: p.overrides_builtin,
                            fallback_to_builtin: p.fallback_to_builtin,
                            error: p.error,
                        })
                        .collect();
                    plugins::set_installed(user_plugins);
                    this.sync_host_settings(cx);
                    cx.notify();
                }
                smelt_nsh::MainShellEvent::InitialReady => {
                    this.open_home_page(window, cx);
                    this.sync_nsh_settings_page(cx);
                    this.sync_host_settings(cx);
                }
                smelt_nsh::MainShellEvent::HostDialogAction(action) => {
                    this.handle_host_dialog_action(action, cx);
                }
                smelt_nsh::MainShellEvent::HostSettingsAction(action) => {
                    this.handle_host_settings_action(action, window, cx);
                }
            },
        );
        let settings_sel_sub = settings::observe_selection(window, cx, |this, _, cx| {
            this.sync_nsh_settings_page(cx);
            this.sync_host_settings(cx);
        });
        let mut host_settings_subs = vec![
            cx.observe_global::<keymap::KeymapState>(|this, cx| this.sync_host_settings(cx)),
            cx.observe_global::<smelt_ui::theme_catalog::ThemeCatalog>(|this, cx| {
                this.host_settings.invalidate_themes();
                this.sync_host_settings(cx);
            }),
        ];
        #[cfg(any(target_os = "macos", windows))]
        if let Some(updater) = updater::updater(cx) {
            host_settings_subs.push(cx.observe(&updater, |this, _, cx| {
                this.sync_host_settings(cx);
                this.sync_host_dialogs(cx);
                this.note_overlay(cx);
            }));
        }

        let mut ws = Self {
            pages: Vec::new(),
            router: Default::default(),
            home_opened: false,
            startup_outlet: workspace_persist::load_outlet(),
            saved_outlet: None,
            outlet_instances: HashMap::new(),
            shell_view: Default::default(),
            window_corners,
            _window_bounds_sub: None,
            _layout_choice_sub: None,
            backdrop: Rc::default(),
            regions,
            applied_ui_font_px: None,
            window_handle: window.window_handle(),
            appearance_sync_scheduled: false,
            appearance_sync_running: false,
            debug_hud: false,
            show_quit_confirm: false,
            quit_requested: false,
            dir_picker: None,
            daemon_upgrading: false,
            workspace_window_active: false,
            _host_events_sub: None,
            _overlay_sub: None,
            _appearance_sub: None,
            _window_activation_sub: None,
            _system_appearance_sub: None,
            local_runtime_online: false,
            local_runtime_seen_online: false,
            _local_runtime_sub: None,
            _daemon_binary_watcher: None,
            daemon_restart_waiting_idle: false,
            focus_handle: cx.focus_handle(),
            nsh_shell: shell,
            nsh_outlet_args: HashMap::new(),
            nsh_outlet_seq: 0,
            host_settings: settings::HostSettingsState::new(),
            _nsh_shell_sub: nsh_shell_sub,
            _nsh_shell_observe: nsh_shell_observe,
            _settings_sel_sub: settings_sel_sub,
            _host_settings_subs: host_settings_subs,
        };
        ws._host_events_sub = Some(ws.subscribe_host_events(window, cx));
        // 对话框和遮罩层的开关散在各处（确认框、命令面板），开关时都会通知工作台。
        ws._overlay_sub = Some(cx.observe_self(|this, cx| {
            this.sync_host_dialogs(cx);
            this.note_overlay(cx);
        }));
        // 主窗口关了，工作台里的视图就都看不见了。若已经重开了新主窗口，旧工作台滞后释放时不覆盖。
        let shell_for_release = ws.nsh_shell.clone();
        cx.on_release(move |_, cx| {
            if plugin_host::release_main_window(workspace_id, cx) {
                plugin_host::set_window_shown(HashSet::new(), cx);
                // 主壳的设置窗口随 `detach_window` 一起关。
                plugin_host::set_settings_shown(None, cx);
                shell_for_release.update(cx, |shell, cx| shell.detach_window(cx));
            }
        })
        .detach();
        ws._layout_choice_sub = Some(Self::watch_layout_choice(window, cx));
        // 装布局要用 `cx.entity()` 背后的工作台（宿主自己的视图画它），等它建好。
        cx.defer_in(window, |this, window, cx| {
            this.open_home_page(window, cx);
            this.sync_nsh_settings_page(cx);
        });
        ws.start_daemon_outdated_watch(cx);
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            this.note_window_activation(window, cx);
            if window.is_window_active() {
                this.check_daemon_outdated_on_event(cx);
            }
        });
        ws._window_activation_sub = Some(activation);
        // 进出全屏时红黄绿按钮、窗口圆角出现、消失，贴着角的视图跟着让位。全屏切换会改窗口
        // 大小。
        ws._window_bounds_sub = Some(cx.observe_window_bounds(window, |this, window, cx| {
            let corners = workspace_frame::WindowCorners::of(window);
            if corners != this.window_corners {
                this.window_corners = corners;
                this.nsh_shell.update(cx, |shell, cx| {
                    shell.set_corners(nsh_corners(corners), cx);
                });
                this.sync_shell_view(cx);
            }
        }));
        // Windows 上系统换深浅时，GPUI 先通知这里，再把窗口的深浅标记改回跟系统，Mica 和
        // 系统标题栏就跟主题对不上了。所以等这条系统消息处理完，再按主题设一次。
        ws._system_appearance_sub = Some(cx.observe_window_appearance(window, |_, window, cx| {
            cx.spawn_in(window, async move |this, cx| {
                this.update_in(cx, |this, window, _| {
                    this.backdrop.borrow_mut().invalidate();
                    window.refresh();
                })
                .ok();
            })
            .detach();
        }));
        ws._appearance_sub = Some(cx.observe_global_in::<Appearance>(
            window,
            |this, _window, cx| {
                this.schedule_appearance_sync(cx);
                this.sync_host_settings(cx);
            },
        ));
        // 首帧绘制前就把窗口材质和界面字号对上。观察器只在之后的外观变化时再排一次。
        ws.sync_appearance(window, cx);
        ws
    }

    /// 记下主窗口在不在前台。从不在前台变成在前台（人回来了）时，刷新系统通知授权、立刻探
    /// 一次离线的远程机器，再告诉插件。
    pub(crate) fn note_window_activation(&mut self, window: &Window, cx: &mut Context<Self>) {
        let application_active = status_item::is_app_active();
        let main_window_key = window.is_window_active();
        plugin_host::set_main_window_key(cx.entity_id(), main_window_key, cx);
        let active = application_active && main_window_key;
        let became_active = active && !self.workspace_window_active;
        self.workspace_window_active = active;
        if became_active {
            status_item::refresh_system_notification_authorization();
            // 离线的远程机器隔几分钟才探一次；人回到这里时多半要用，立刻探一次。
            crate::runtime_events::probe_remotes(cx);
            // 监听收不到的变化（监听登记失败、旧运行时）由插件在人回来时补上。这里可能在
            // 绘制路径上，事件挪到这一帧之后发。
            cx.defer(|cx| {
                smelt_plugin_api::emit(smelt_plugin_api::HostEvent::WindowActivated, cx);
            });
        }
    }

    /// 守护是否落后于 App 里的 smeltd 没有专门的「更新事件」，下面这几件事发生时各查一次；
    /// 探到落后交给 `check_daemon_outdated`：没有进行中的会话才自动重启，有的话等会话都
    /// 停下来再查（见 [`Self::retry_daemon_restart_when_idle`]）。
    /// - App 里的 smeltd 变了（dev 重编译、`make install`、覆盖安装）：盯着它所在的目录；
    /// - 主窗口激活（在 `new` 里挂）：整个 `.app` 被换掉时换的是上一级目录项，目录监听
    ///   跟不上，人切回来时补查；
    /// - 本机运行时连上：这个窗口第一次看到它在线时照常查（启动时还在跑的旧守护在这里换掉）；
    ///   之后的重新连上多半就是一次换代的结果，只刷新提示，不在这里重启——换完还落后时再接着
    ///   重启，会和重连互相触发、停不下来。
    fn start_daemon_outdated_watch(&mut self, cx: &mut Context<Self>) {
        let reconnects = cx.observe_global::<crate::runtimes::RuntimeHub>(|this, cx| {
            let online = crate::runtimes::runtime_online(&RuntimeKey::Local, cx);
            if online && !this.local_runtime_online {
                let first = !this.local_runtime_seen_online;
                this.local_runtime_seen_online = true;
                this.probe_daemon_outdated(first, cx);
            }
            this.local_runtime_online = online;
        });
        self._local_runtime_sub = Some(reconnects);
        self._daemon_binary_watcher = Self::watch_bundled_daemon(cx);
    }

    /// 盯着分发物 smeltd 所在的目录，只认 smeltd 这个名字上的变化。
    fn watch_bundled_daemon(cx: &mut Context<Self>) -> Option<notify::RecommendedWatcher> {
        use notify::Watcher as _;
        /// 拷贝、链接一个映像会连着来一串事件：静下来这么久才算写完，免得哈希半截文件、
        /// 拿半截映像去换守护。
        const QUIET: Duration = Duration::from_secs(2);

        let dir = local_daemon::bundled_daemon_dir()?;
        let name = std::ffi::OsString::from(local_daemon::bundled_daemon_file_name());
        // 容量 1：一串事件只需要一次唤醒。
        let (changed_tx, changed_rx) = smol::channel::bounded::<()>(1);
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            if event.is_ok_and(|event| event_touches_file(&event, &name)) {
                let _ = changed_tx.try_send(());
            }
        });
        let mut watcher = match watcher {
            Ok(watcher) => watcher,
            Err(error) => {
                eprintln!("[daemon] 监听 {} 失败：{error}", dir.display());
                return None;
            }
        };
        if let Err(error) = watcher.watch(&dir, notify::RecursiveMode::NonRecursive) {
            eprintln!("[daemon] 监听 {} 失败：{error}", dir.display());
            return None;
        }
        // 监听器随 Workspace 丢掉时发送端跟着没了，循环随之结束。
        cx.spawn(async move |this, cx| {
            while changed_rx.recv().await.is_ok() {
                loop {
                    let quiet = cx.background_executor().timer(QUIET);
                    let changed = async { changed_rx.recv().await.is_ok() };
                    let settled = async {
                        quiet.await;
                        false
                    };
                    if !smol::future::or(changed, settled).await {
                        break;
                    }
                }
                if this
                    .update(cx, |this, cx| this.check_daemon_outdated_on_event(cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Some(watcher)
    }

    /// 事件触发的落后检查。本机运行时连上之前不查：拉起守护（见 `runtimes::local_status`）
    /// 可能还没做完，不能和它并行换守护；连上时自己会查一次。
    fn check_daemon_outdated_on_event(&mut self, cx: &mut Context<Self>) {
        if self.local_runtime_online {
            self.check_daemon_outdated(cx);
        }
    }

    /// 守护落后、因为有会话在跑没重启的话，会话状态一变就看看是不是都停下来了，停了就再查
    /// 一次（查到还落后就重启）。只看内存里的会话状态。
    pub(crate) fn retry_daemon_restart_when_idle(&mut self, cx: &mut Context<Self>) {
        if self.daemon_restart_waiting_idle && !self.local_has_busy_work(cx) {
            self.daemon_restart_waiting_idle = false;
            self.check_daemon_outdated(cx);
        }
    }

    pub(crate) fn sync_backdrop_placements(&self, cx: &mut Context<Self>) {
        let placements = window_backdrop::needed_placements(
            self.open_page_materials(cx),
            cx.global::<Appearance>().bg_opacity,
            window_backdrop::available(),
        );
        self.nsh_shell.update(cx, |shell, cx| {
            shell.set_backdrop_placements(&placements, cx)
        });
    }

    pub(crate) fn sync_nsh_chrome(&mut self, cx: &mut Context<Self>) {
        let padding = f32::from(ui_theme::shell_padding());
        let labels = nsh_shell_labels();
        self.nsh_shell
            .update(cx, |shell, cx| shell.set_chrome(padding, labels, cx));
        self.sync_backdrop_placements(cx);
    }

    /// 把设置停着的那一页推给主壳；设置窗口开着时这一页算看得见。
    pub(crate) fn sync_nsh_settings_page(&mut self, cx: &mut Context<Self>) {
        let resolved = settings::resolved_page(cx);
        let shown = if self.nsh_shell.read(cx).settings_window_open() {
            resolved.as_ref().map(|(id, _)| id.clone())
        } else {
            None
        };
        plugin_host::set_settings_shown(shown, cx);
        let page = resolved.map(|(id, title)| (id.to_string(), title.to_string()));
        self.nsh_shell
            .update(cx, |shell, cx| shell.set_settings_page(page, cx));
    }

    pub(crate) fn sync_host_dialogs(&mut self, cx: &mut Context<Self>) {
        use rust_i18n::t;
        let quit = self.show_quit_confirm.then(|| smelt_nsh::QuitDialogState {
            title: t!("quit.title").into_owned(),
            body: t!("quit.body").into_owned(),
            cancel_label: t!("action.cancel").into_owned(),
            confirm_label: if self.quit_requested {
                t!("quit.quitting").into_owned()
            } else {
                t!("quit.quit").into_owned()
            },
            quitting: self.quit_requested,
        });
        let dir_picker = self.dir_picker_dialog_state(cx);
        let confirm = updater::pending_confirm_dialog(cx);
        let state = smelt_nsh::HostDialogsState {
            quit,
            dir_picker,
            confirm,
        };
        self.nsh_shell
            .update(cx, |shell, cx| shell.set_host_dialogs(state, cx));
    }

    fn handle_host_dialog_action(
        &mut self,
        action: &smelt_nsh::HostDialogAction,
        cx: &mut Context<Self>,
    ) {
        match action {
            smelt_nsh::HostDialogAction::QuitConfirm => self.confirm_quit(cx),
            smelt_nsh::HostDialogAction::QuitCancel => {
                if !self.quit_requested && self.show_quit_confirm {
                    self.show_quit_confirm = false;
                    cx.notify();
                }
            }
            smelt_nsh::HostDialogAction::DirPickerUp => self.dir_picker_go_up(cx),
            smelt_nsh::HostDialogAction::DirPickerHome => self.dir_picker_navigate(None, cx),
            smelt_nsh::HostDialogAction::DirPickerNavigate(path) => {
                self.dir_picker_navigate(Some(path.clone()), cx);
            }
            smelt_nsh::HostDialogAction::DirPickerToggle(path) => {
                self.dir_picker_toggle(path.clone(), cx);
            }
            smelt_nsh::HostDialogAction::DirPickerConfirm => self.dir_picker_confirm(cx),
            smelt_nsh::HostDialogAction::DirPickerCancel => self.cancel_dir_picker(cx),
            smelt_nsh::HostDialogAction::ConfirmAccept => updater::confirm_pending_dialog(cx),
            smelt_nsh::HostDialogAction::ConfirmCancel => updater::cancel_pending_dialog(cx),
        }
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 工作台每帧都会重跑这里：debug 构建下，期间读写 SQLite 会被报出来。
        let _render_scope = smelt_client_store::render_guard::RenderScope::enter();
        let _timing = smelt_ui::frame_stats::RenderTiming::start("Workspace");
        // 帧上只认前台。窗口材质、界面字号在外观变化时刷新。
        self.prepare_frame(window, cx);

        // 整窗只在这里管底（最先画的那块，见 `window_backdrop::paint`）：布局声明了材质的
        // 停靠区按底色不透明度透出毛玻璃，别处铺实的主题底色；里面的分栏和视图不铺页面底。
        // 背景图也在这一层，铺满整扇窗口，叠在底色上、所有内容下面。
        let appearance = cx.global::<Appearance>();
        let window_floor = {
            let materials = self.open_page_materials(cx);
            let bg_opacity = appearance.bg_opacity;
            let regions = self.regions.clone();
            let backdrop = self.backdrop.clone();
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    window_backdrop::paint(
                        bounds,
                        materials,
                        &regions.borrow(),
                        bg_opacity,
                        &mut backdrop.borrow_mut(),
                        window,
                    );
                },
            )
            .absolute()
            .inset_0()
        };
        let background_image = appearance.bg_image.as_deref().map(|path| {
            workspace_frame::background_image_layer(path, appearance.bg_image_opacity, cx)
        });

        // 壳层走界面字体（默认系统 UI）；终端/diff/代码块各自绑代码字体。
        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .child(window_floor)
            .children(background_image)
            .font_family(settings::resolved_ui_font_family(
                cx.global::<Appearance>(),
            ))
            // 见 focus_handle 字段注释：非终端页面没有可聚焦的子元素时，靠这个把
            // window 的 focus 兜底钉在这层，保证 Workspace 键位 context 在 dispatch 路径上。
            .track_focus(&self.focus_handle)
            // 挂在这一层才浅于 Terminal / Input。
            .key_context("Workspace")
            // 快捷键、应用菜单、右键菜单执行命令都走这里，见 `workspace_commands`。
            // 命令眼下不适用（`Pass`）就交给下一条绑定，失败了报出来。
            .on_action(|action: &smelt_plugin_api::RunCommand, window, cx| {
                let handled = smelt_plugin_api::invoke(&action.command, &action.args, Some(window), cx);
                if workspace_commands::finish(handled, cx) {
                    cx.propagate();
                }
            })
            // Esc：还原放大的面板组。对话框、命令面板在窗口根的对话框层上，自己处理 Esc；
            // 自己要 Esc 的视图（终端里的 vim 等）在更深的 context 上绑走，都到不了这里。
            .on_action(cx.listener(|this, _: &DismissWorkspace, window, cx| {
                if this.unzoom_layout(window, cx) {
                    return;
                }
                cx.propagate();
            }))
            // 主窗口由 NSH A2 外壳承载各页的 DockArea、JS 插件与原生重组件；
            // 首批插件落定后仍无可用首页布局时，在壳上叠加明确的空态/排错页（外壳保持挂载以支持热恢复）。
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.nsh_shell.clone())
                    .children(
                        (self.home_opened && self.router.page().is_none())
                            .then(|| self.render_no_layout_state(cx)),
                    ),
            )
            // 调试 HUD 叠在内容上面；对话框和命令面板在窗口根的对话框层上。
            .child(self.render_overlay_layers(window, cx))
    }
}

/// 开一扇主工作台窗口（Workspace + Root 包装）。
/// 首启和「点 Dock 图标重开」共用这一份：`Workspace::new` 本来就会从存档重新摆出布局，
/// 功能的状态在插件和运行时里，跟正常重启应用效果一致。
/// 结果同时留下窗口句柄：主窗口还在不在看它，不看 Workspace 还能不能升级。
fn open_workspace_window(cx: &mut App) -> Task<anyhow::Result<MainWindow>> {
    let window_options = workspace_frame::workspace_window_options(ui_theme::shell_padding());
    let opening = cx.open_window(window_options, |window, cx| {
        // 界面文字（侧边栏/标签页/状态栏等）用的都是 text_xs/text_sm 这类相对 rem
        // 单位。根据外观设置里的 ui_font_px（默认 16px）统一设置，全局跟着等比例缩放。
        // 终端内容的字号归终端插件自己管，不受这个影响。
        let ui_font_px = cx.global::<Appearance>().ui_font_px;
        window.set_rem_size(px(ui_font_px as f32));
        cx.new(|cx| Workspace::new(window, cx))
    });
    cx.spawn(async move |cx| {
        let window = opening.await?;
        let workspace = cx.update(|cx| window.entity(cx))?.downgrade();
        Ok(MainWindow { window, workspace })
    })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(code) = plugins::maybe_run_cli(&args) {
        std::process::exit(code);
    }
    if let Some(code) = smelt_cli::maybe_run(&args) {
        std::process::exit(code);
    }
    // 整个 GUI 生命周期持共享 lease。installer 只有等所有 GUI 退出并拿到独占 lease
    // 后才可交换 Bundle；若交换已经开始，新 GUI fail-fast，避免从旧 vnode 启动。
    // 这把锁保护的是 macOS .app 交换，其它平台没有安装事务（设计文档 D4）。
    #[cfg(target_os = "macos")]
    let _app_runtime_lease = match smelt_client::updater::acquire_app_runtime_lease() {
        Ok(lease) => lease,
        Err(error) => {
            eprintln!("Smelt 正在更新，暂时无法启动：{error:#}");
            std::process::exit(75);
        }
    };
    // Windows 安装程序靠它认出 Smelt 还开着，覆盖装和卸载前先请用户关掉。
    #[cfg(windows)]
    smelt_sys::mark_desktop_running();
    // GUI 启动失败时用户通常看不到终端输出；把原始 panic 先落到统一日志，
    // 尤其能保留 GPUI 清理阶段二次 panic 之前的第一条错误。
    smelt_sys::app_log::install_panic_hook("smelt");
    smelt_sys::app_log::tee_stderr("smelt");
    // 插件的 console 输出和脚本错误是 tracing 事件，不接就看不见。
    plugins::install_log();
    // Finder / launchd 启动的 GUI 默认软上限常是 256；在创建窗口、socket 和终端
    // 线程之前先抬高，避免正常多会话也让更新检查等新连接触发 EMFILE。
    smelt_sys::fd_limit::raise_fd_limit();
    // with_assets 注册资源表：IconName 和智能体图标的 svg（见 smelt_ui::assets），加上插件目录里
    // 的文件（见 plugins::Assets）。
    let app = gpui_platform::application().with_assets(plugins::Assets);
    // Dock / Finder「打开」投递的 file:// URL（拖文件夹到 Dock 图标、右键用 Smelt 打开）。
    // 回调里没有 cx，经 channel 转发；unbounded 会缓存首启动时窗口建好前到达的 URL。
    let (url_tx, url_rx) = smol::channel::unbounded::<Vec<String>>();
    app.on_open_urls(move |urls| {
        let _ = url_tx.send_blocking(urls);
    });
    // 菜单栏常驻图标/下拉菜单点击：见 status_item.rs 顶部注释，回调发生在纯 AppKit 层
    // （没有 GPUI 的 cx），一样经 channel 转发到下面 run() 里 drain。
    let (status_tx, status_rx) = smol::channel::unbounded::<status_item::StatusItemEvent>();

    // 当前主窗口。窗口在不在看 WindowHandle，不看 Workspace 弱句柄：主窗口关掉后，
    // 还没跑完的任务可能还握着那份实体，upgrade 仍然成功。
    // on_reopen 得在 run() 之前挂在 Application builder 上（跟 on_open_urls 一样），
    // 但它触发时 run() 早已跑起来，Rc 到时候已经被 run() 里的首启逻辑填过了。
    let current_ws = Rc::new(RefCell::new(MainSlot::Closed));
    {
        let current_ws = current_ws.clone();
        // 点 Dock 图标 / 双击程序图标重开：GPUI 只在系统判定「没有可见窗口」时才会调这个
        // 回调。主窗口的句柄还在就什么都不做，只有窗口真的没了才重新开一扇。
        app.on_reopen(move |cx| {
            with_main_window(&current_ws, cx, |_, _| {});
        });
    }

    app.run(move |cx| {
        // 载入内置界面字体 Inter（要在开窗口之前装）。
        smelt_ui::init(cx);
        // 内嵌终端默认字体 Maple Mono NF（Regular/Bold，v7.9）。Ghostty 同款思路：
        // 默认字体自己带，不赌用户装没装——任何机器上默认字体族都能解析成功，
        // 杜绝"没装字体 → 测量/渲染各自 fallback 到不同字体 → 列宽错乱"。它是打过
        // Nerd Font 补丁的完整版，自带全部图标码位，兼任图标 fallback（用户在设置页
        // 自选的字体缺图标时落到它，见终端插件的 `terminal_font`）。
        cx.text_system()
            .add_fonts(vec![
                std::borrow::Cow::Borrowed(
                    include_bytes!("../../../assets/fonts/MapleMono-NF-Regular.ttf").as_slice(),
                ),
                std::borrow::Cow::Borrowed(
                    include_bytes!("../../../assets/fonts/MapleMono-NF-Bold.ttf").as_slice(),
                ),
            ])
            .expect("加载内嵌字体失败");
        // 外观设置：读盘设为全局单例。
        // 主题模式在建窗口之前落地，首帧就是对的，不会先闪一下深色再变浅。
        // 主题先登记再恢复外观，插件主题在首帧前即可生效。
        // 界面语言在主窗口打开之前按用户设置（或系统首选）定下，避免首帧闪烁。
        language::restore_saved_locale(cx);
        plugins::register_initial_themes(cx);
        let appearance = load_appearance();
        cx.set_global(appearance.clone());
        smelt_model::font_config::set_font_family(&appearance.font_family);
        settings::apply_named_theme(&appearance.theme_name, cx);

        // 原生通知/菜单栏桥必须先于任何 Attention producer 就绪。daemon 快照可能在
        // 首帧前到达；若先启动观察器再 setup，应用级消费者会正确 drain 事件，但
        // UNUserNotificationCenter 尚无 delegate/队列，通知仍会在启动竞态里丢失。
        status_item::setup(status_tx);
        // 菜单栏图标每个插件一个，插件设了、改了、撤了就同步。
        smelt_plugin_api::observe_status_menus(cx, |cx| {
            status_item::sync(
                &smelt_plugin_api::status_menus(cx),
                cx.asset_source().as_ref(),
            );
        })
        .detach();

        // 状态通道：每个运行时一条常驻 subscribe（见 `runtime_events`），把会话状态写进
        // DaemonStates、工作区目录写进 WorkspaceDirectoriesGlobal，插件经宿主接口读。
        cx.set_global(DaemonStates::default());
        cx.set_global(WorkspaceDirectoriesGlobal::default());
        let current_ws_for_daemon_states = current_ws.clone();
        let daemon_states_subscription = cx.observe_global::<DaemonStates>(move |cx| {
            if let Some(ws) = current_workspace(&current_ws_for_daemon_states) {
                let _ = ws.update(cx, |ws, cx| ws.retry_daemon_restart_when_idle(cx));
            }
        });
        cx.set_global(DaemonStatesSubscription {
            _subscription: daemon_states_subscription,
        });
        // 先把 App 内最新版 smelt-notify 同步到稳定的 managed 路径，智能体的 hook 命令指着它。
        // 失败时保留旧 helper，不阻塞 GUI。
        if let Err(error) = bundled_helpers::sync_bundled_smelt_notify() {
            eprintln!("[workspace] 同步 smelt-notify 失败：{error}");
        }
        // 登记过的远程运行时：同步读客户端库，iroh 推迟到第一次连接时在后台绑。
        runtimes::start_runtime_hub(cx);
        // 插件要读机器列表，在 RuntimeHub 之后、开主窗口之前装。
        plugin_host::install(current_ws.clone(), cx);
        // 内置设置与系统模块：界面语言、终端设置、清理与命令行、在线更新。
        language::register(cx);
        terminal_settings::register(cx);
        maintenance::register(cx);
        updater::register(cx);
        // 快捷键（命令的出厂键位 + 用户改过的）和应用菜单栏，见 `keymap`。要订阅宿主事件，
        // 在插件宿主之后装；命令随后由工作台和插件登记，登记一次重装一次键表。
        keymap::init(cx);
        // 每个运行时一条常驻 subscribe。手机建的会话目录、自动化、外观请求这些投影
        // 目前只认本机；会话状态、项目文件变化、智能体记忆变化各运行时都有。
        let runtime_events::RuntimeEventReceivers {
            states: daemon_state_rx,
            topics: topic_rx,
            commands: command_rx,
        } = runtime_events::start(cx);
        app_commands::serve(command_rx, cx);
        // 会话提醒是宿主镜像给插件读的（见 `DaemonStates`），宿主自己要这个话题。
        if let Err(error) = smelt_plugin_api::register_topics(
            "smelt.app",
            [smelt_event_protocol::CORE_TOPIC_ATTENTION_CHANGED],
            cx,
        ) {
            eprintln!("[attention] 话题登记失败：{error}");
        }
        // 单独订阅的话题，原样转给插件；会话提醒先记进镜像，该响的另发一条。
        cx.spawn(async move |cx| {
            use smelt_client::daemon_state::TopicMessage;
            while let Ok((runtime, topic, message)) = topic_rx.recv().await {
                let message = match message {
                    TopicMessage::Event { payload, .. } => {
                        smelt_plugin_api::TopicMessage::Event(payload)
                    }
                    TopicMessage::Snapshot { payload, .. } => {
                        smelt_plugin_api::TopicMessage::Snapshot(payload)
                    }
                    TopicMessage::Lagged => smelt_plugin_api::TopicMessage::Lagged,
                    TopicMessage::Unavailable(reason) => {
                        smelt_plugin_api::TopicMessage::Unavailable(reason)
                    }
                };
                cx.update(|cx| {
                    let alert = (topic == smelt_event_protocol::CORE_TOPIC_ATTENTION_CHANGED)
                        .then(|| DaemonStates::apply_attention(&runtime, &message, cx))
                        .flatten();
                    smelt_plugin_api::emit(
                        smelt_plugin_api::HostEvent::RuntimeTopic {
                            machine: runtime.clone(),
                            topic,
                            message,
                        },
                        cx,
                    );
                    if let Some((session, alert)) = alert {
                        smelt_plugin_api::emit(
                            smelt_plugin_api::HostEvent::AttentionAlert {
                                machine: runtime,
                                session,
                                alert,
                            },
                            cx,
                        );
                    }
                });
            }
        })
        .detach();
        cx.spawn(async move |cx| {
            while let Ok((runtime, event)) = daemon_state_rx.recv().await {
                let is_local = runtime == RuntimeKey::Local;
                // v7 旧运行时仍用无回执的外观广播；本机桌面继续按原协议处理。
                if let DaemonStateEvent::AppearanceChangeRequested { settings } = &event {
                    if is_local {
                        let result = cx.update(|cx| settings::apply_requested_appearance(settings, cx));
                        if let Err(error) = result {
                            crate::status_item::notify_error(&rust_i18n::t!("appearance.apply_failed", error = error));
                        }
                    }
                    continue;
                }
                if let DaemonStateEvent::AppearanceApplyRequested { request_id, settings } = &event {
                    if is_local {
                        let result = cx.update(|cx| settings::apply_requested_appearance(settings, cx));
                        let outcome = match result {
                            Ok(()) => smelt_event_protocol::AppearanceApplyOutcome::Applied,
                            Err(smelt_model::appearance_settings::SettingsError::Invalid(message)) => {
                                smelt_event_protocol::AppearanceApplyOutcome::Invalid { message }
                            }
                            Err(smelt_model::appearance_settings::SettingsError::Store(message)) => {
                                smelt_event_protocol::AppearanceApplyOutcome::Failed { message }
                            }
                        };
                        let receipt = smelt_event_protocol::AppearanceApplyReceipt {
                            request_id: request_id.clone(),
                            outcome,
                        };
                        smelt_sys::blocking::spawn_detached(move || {
                            let request = serde_json::json!({
                                "op": smelt_runtime_client::protocol::daemon::DaemonOperation::AppearanceReceipt,
                                "receipt": receipt,
                            });
                            if let Err(error) = smelt_client::daemon_state::local_runtime().request_ok(
                                &request, std::time::Duration::from_secs(4),
                            ) {
                                eprintln!("[appearance] 发送外观修改回执失败：{error}");
                            }
                        });
                    }
                    continue;
                }
                cx.update(|cx| match event {
                    DaemonStateEvent::Snapshot {
                        sessions,
                        workspace,
                        ..
                    } => {
                        // 重新订阅上：插件据「重新连上」重取自己的（运行时换了进程，它替插件建的
                        // 监听也没了）。
                        smelt_plugin_api::emit(
                            smelt_plugin_api::HostEvent::Reconnected(runtime.clone()),
                            cx,
                        );
                        // 工作区目录首帧整份替换，之后只收版本更新的。
                        if let Some(directory) = workspace {
                            WorkspaceDirectoriesGlobal::receive(&runtime, directory, true, cx);
                        }
                        DaemonStates::replace_all(&runtime, sessions, cx);
                    }
                    DaemonStateEvent::Update(state) => DaemonStates::upsert(&runtime, state, cx),
                    DaemonStateEvent::Removed { id } => DaemonStates::remove(&runtime, &id, cx),
                    DaemonStateEvent::Workspace(directory) => {
                        WorkspaceDirectoriesGlobal::receive(&runtime, directory, false, cx)
                    }
                    // 项目文件在报事件的那台机器上。
                    DaemonStateEvent::ProjectChanged { root } => smelt_plugin_api::emit(
                        smelt_plugin_api::HostEvent::ProjectChanged {
                            machine: runtime.clone(),
                            root,
                        },
                        cx,
                    ),
                    DaemonStateEvent::Disconnected => {
                        DaemonStates::mark_subscription_disconnected(&runtime, cx)
                    }
                    // 外观请求上面已经处理。
                    DaemonStateEvent::AppearanceApplyRequested { .. }
                    | DaemonStateEvent::AppearanceChangeRequested { .. } => {}
                    // 桌面不在核心订阅里收自动化投影（归自动化插件），也不订终端进度
                    // （见 `SubscriptionShape::DESKTOP`）。
                    DaemonStateEvent::Automations(_)
                    | DaemonStateEvent::TerminalProgress { .. }
                    | DaemonStateEvent::TerminalNotification { .. } => {}
                });
            }
        })
        .detach();

        // 会话不需要在退出时做任何事：终端和 agent 子进程都是 smeltd 托管的，GUI 这边只是
        // 个薄客户端，Cmd+Q 直接杀整个 GUI 进程也不会带走子进程。远程访问同理跑在 smeltd
        // 里，GUI 退出不影响远程设备。
        // 首启主窗口，记入 current_ws（reopen 回调 / URL 投递循环都靠它判断当前主窗口）。
        with_main_window(&current_ws, cx, |_, _| {});

        // 退出时的收尾。订阅必须由 app global 持有，否则 app.run 的初始化闭包返回时会被
        // Subscription::drop 自动取消。
        let quit_subscription = cx.on_app_quit(move |cx| {
            if let Some(shell) = cx
                .try_global::<PersistentShell>()
                .map(|persistent| persistent.0.clone())
            {
                shell.update(cx, |shell, cx| shell.shutdown(cx));
            }
            plugins::shutdown(cx);
            async {}
        });
        cx.set_global(AppQuitSubscription {
            _subscription: quit_subscription,
        });

        // 消费 Dock / Finder 投递的路径：交给插件（`HostEvent::OpenPaths`，怎么开由插件定）。
        // 循环常驻到应用退出。主窗口没了先重开，路径要开在用户看得见的地方。
        cx.spawn(async move |cx| {
            while let Ok(urls) = url_rx.recv().await {
                let paths: Vec<String> = urls
                    .iter()
                    .filter_map(|url| {
                        smelt_model::file_link::file_uri_to_path(
                            url,
                            smelt_model::runtime_path::PathStyle::LOCAL,
                        )
                    })
                    .collect();
                if paths.is_empty() {
                    continue;
                }
                cx.update(|cx| {
                    with_main_window(&current_ws, cx, |_, cx| {
                        smelt_plugin_api::emit(
                            smelt_plugin_api::HostEvent::OpenPaths {
                                machine: RuntimeKey::Local,
                                paths,
                            },
                            cx,
                        );
                    });
                });
            }
        })
        .detach();

        // 菜单栏下拉菜单和系统通知发回的事件：权限变化推给插件，带的命令照常执行，开不开
        // 窗口由命令自己定。
        cx.spawn(async move |cx| {
            let mut notification_permission = status_item::notification_permission();
            while let Ok(event) = status_rx.recv().await {
                match event {
                    status_item::StatusItemEvent::SystemNotificationStateChanged => {
                        status_item::sync_system_notifications();
                        let notification_status = status_item::system_notification_status();
                        for error in status_item::take_system_notification_errors() {
                            eprintln!(
                                "system notification ({:?}, {} pending): {error}",
                                notification_status.authorization,
                                notification_status.pending_count
                            );
                        }
                        let permission = status_item::notification_permission();
                        if permission != notification_permission {
                            notification_permission = permission;
                            cx.update(|cx| {
                                smelt_plugin_api::emit(
                                    smelt_plugin_api::HostEvent::NotificationPermissionChanged,
                                    cx,
                                )
                            });
                        }
                    }
                    status_item::StatusItemEvent::RunCommand { command, args } => {
                        cx.update(|cx| {
                            let result = smelt_plugin_api::run(&command, args, cx);
                            workspace_commands::report_failure(result, cx);
                        });
                    }
                }
            }
        })
        .detach();
    });
}

#[cfg(test)]
mod main_tests;
