// Smelt 主窗口 NSH 外壳（SMELT_SHELL=nsh）：
// - 单引擎线程 + 单界面树（Core）承载全部页面、DockArea、浮动的左右停靠区开关与插件无头根；
// - 每个面板通过外壳专用的 `<HostView>` 挂载（JS 插件走内部 `<Slot>`，Rust 视图走 `smelt.view`）；
// - 不含任何具体功能或插件名称，完全按宿主推送的 `smelt.state.shell` 驱动。
import { cleanup, computed, effect, host, keymap, List, signal, Text, View } from "nsh";
import { DockArea } from "nsh/base";
import { Window, type WindowRef } from "nsh/desktop";
import { Slot } from "smelt/slots";
import {
  HostSettingsPage,
  isHostSettingsPage,
  sendSettingsAction,
  SettingsNavPanel,
} from "./HostSettings.tsx";
import {
  DIALOG_SURFACE_CLASS,
  initHost,
  jsViews,
  safeArea,
  shellState,
  SmeltBackdropRegion,
  SmeltButton,
  SmeltConfirmDialog,
  SmeltDialog,
  SmeltIcon,
  SmeltNativeView,
  SmeltNativeWindowBar,
  SmeltNativeWindowDrag,
  SmeltRow,
  stableMemo,
  theme as currentTheme,
  views,
} from "smelt/sdk";

void initHost(["locale", "theme", "shell", "js_views", "views", "pages", "safe_areas"]);

/** 外壳专用视图挂载：JS 插件走内部 `<Slot>`，宿主内置/Rust 视图走 `<SmeltNativeView>`。 */
function HostView(props: {
  view: string;
  args?: unknown;
  style?: any;
}) {
  const jsTargetKey = computed(() => {
    const target = jsViews()?.[props.view];
    return target ? `${target.plugin}\0${target.view}` : "";
  });
  const jsPlugin = computed(() => {
    const key = jsTargetKey();
    const sep = key.indexOf("\0");
    return sep >= 0 ? key.slice(0, sep) : "";
  });
  const jsView = computed(() => {
    const key = jsTargetKey();
    const sep = key.indexOf("\0");
    return sep >= 0 ? key.slice(sep + 1) : "default";
  });
  const nativeSpec = stableMemo(() => ({
    view: props.view,
    args: props.args ?? null,
  }));
  const viewStyle = () => props.style ?? { flex: 1 };

  return (
    <If
      when={jsTargetKey() !== ""}
      else={<SmeltNativeView spec={nativeSpec()} style={viewStyle()} />}
    >
      <Slot id={jsPlugin()} view={jsView()} args={props.args} style={viewStyle()} />
    </If>
  );
}

const TOP_BAR_HEIGHT = 34;
const WINDOW_EDGE_MARGIN = 18;

interface StackNodeSpec {
  axis: "horizontal" | "vertical";
  items: Array<{
    view?: string;
    stack?: StackNodeSpec;
    fit?: boolean;
  }>;
}

interface PageSnapshot {
  key: string;
  active: boolean;
  layout_rev?: number;
  layout: any;
  panels: any[];
  meta: Record<string, any>;
  group_areas: Record<string, any>;
  outlet: { id: string; args: any; seq: number; managed_rust_instance?: boolean } | null;
  left_dock: boolean | null;
  right_dock: boolean | null;
  left_toggle_x: number;
  zoomed: number | null;
}

interface QuitDialogSnapshot {
  title: string;
  body: string;
  cancel_label: string;
  confirm_label: string;
  quitting: boolean;
}

interface DirPickerEntrySnapshot {
  name: string;
  path: string;
  is_dir: boolean;
  selected: boolean;
}

interface DirPickerDialogSnapshot {
  title: string;
  current_path: string | null;
  can_go_up: boolean;
  loading: boolean;
  error: string | null;
  entries: DirPickerEntrySnapshot[];
  multiple: boolean;
  selected_summary: string | null;
  confirm_label: string;
  can_confirm: boolean;
  cancel_label: string;
  up_tooltip: string;
  home_label: string;
  loading_label: string;
  empty_label: string;
  select_tooltip: string;
  deselect_tooltip: string;
  list_rev: number;
}

interface ConfirmDialogSnapshot {
  title: string;
  description: string;
  note: string | null;
  note_bad: boolean;
  cancel_label: string;
  confirm_label: string;
  danger: boolean;
  busy: boolean;
}

interface HostDialogsSnapshot {
  quit: QuitDialogSnapshot | null;
  dir_picker: DirPickerDialogSnapshot | null;
  confirm: ConfirmDialogSnapshot | null;
}

interface ShellSnapshot {
  padding: number;
  pages: PageSnapshot[];
  settings_page: { id: string; title: string } | null;
  /** 设置窗口：`null` 关着。开着时 `request` 是请求打开的次数，变了就把窗口拉到前面；
   * `controls` 是红黄绿按钮的位置，和主窗口一样。 */
  settings_window: { request: number; controls: { x: number; y: number } } | null;
  host_dialogs?: HostDialogsSnapshot;
  plugin_roots: string[];
  labels: {
    collapse_left: string;
    expand_left: string;
    collapse_right: string;
    expand_right: string;
    zoom: string;
    restore: string;
    settings_page_gone: string;
  };
}

function StackView(props: { node: StackNodeSpec; style?: any }) {
  const vertical = props.node.axis === "vertical";
  return (
    <View
      style={{
        // 嵌套 `fit: true` 子栈靠父级传入的 `{ flexShrink: 0, flexGrow: 0, ... }` 保留 `flexBasis: "auto"`，
        // 不能先铺 `flex: 1`（会展开出 `flexBasis: 0` 把底栏压成 0px 贴底截断）。
        ...(props.style ?? { flex: 1 }),
        flexDirection: vertical ? "column" : "row",
      }}
    >
      {props.node.items.map((item) => {
        const fit = Boolean(item.fit);
        const itemStyle = vertical
          ? fit
            ? { flexShrink: 0, flexGrow: 0, width: "100%" }
            : { flex: 1, width: "100%" }
          : fit
            ? { flexShrink: 0, flexGrow: 0, height: "100%" }
            : { flex: 1, height: "100%" };
        if (item.view) return <HostView view={item.view} style={itemStyle} />;
        if (item.stack) return <StackView node={item.stack} style={itemStyle} />;
        return null;
      })}
    </View>
  );
}

function OutletPanel(props: { pageKey: string }) {
  const outlet = computed(() => {
    const pages = (shellState() as ShellSnapshot | undefined)?.pages ?? [];
    return pages.find((p) => p.key === props.pageKey)?.outlet ?? null;
  });
  const outletArea = stableMemo(() => safeArea("smelt/outlet"));
  const isKeepAliveView = (viewList: any[] | undefined, id: string) => {
    const spec = viewList?.find((v: any) => v.id === id);
    return Boolean(spec?.keep_alive) && !spec?.instances;
  };
  // 用纯字符串区分出口挂载方式：
  // - 单例 JS 视图（如会话页）：同视图切参数时字符串不变，默认切走即卸载；声明 `keep_alive: true` 的切走后隐藏保活；
  // - 按实例建的 JS 视图（如远程桌面）：每次打开（seq 递增）按语义建新实例。
  const outletMode = computed(() => {
    const o = outlet();
    if (!o) return outletArea().title_bar ? "empty-bar" : "empty";
    if (o.managed_rust_instance) return "managed";
    if (jsViews()?.[o.id]) {
      const isInstance = Boolean(views()?.find((v: any) => v.id === o.id)?.instances);
      return isInstance ? `js-inst:${o.id}:${o.seq}` : `js:${o.id}`;
    }
    return `rust:${o.id}`;
  });
  const cachedJsIds = signal<string[]>([]);
  const cachedArgs = new Map<string, ReturnType<typeof signal<any>>>();
  cleanup(() => cachedArgs.clear());

  effect(() => {
    const validJs = jsViews();
    const viewList = views();
    const current = cachedJsIds();
    const pruned = current.filter((id) => {
      const keep = Boolean(validJs?.[id]) && isKeepAliveView(viewList, id);
      if (!keep) cachedArgs.delete(id);
      return keep;
    });
    let next = pruned.length === current.length ? current : pruned;

    const o = outlet();
    if (o && !o.managed_rust_instance && validJs?.[o.id] && isKeepAliveView(viewList, o.id)) {
      let argSig = cachedArgs.get(o.id);
      if (!argSig) {
        argSig = signal(o.args);
        cachedArgs.set(o.id, argSig);
      } else {
        argSig.set(o.args);
      }
      if (!next.includes(o.id)) {
        next = [...next, o.id];
      }
    }

    if (next !== current) {
      cachedJsIds.set(next);
    }
  });

  const managedSpec = { view: "smelt/outlet" };
  const rustSpec = stableMemo(() => ({ view: outlet()?.id ?? "" }));
  const nonCachedMode = computed(() => {
    const mode = outletMode();
    if (mode.startsWith("js:")) {
      const id = mode.slice(3);
      if (cachedJsIds().includes(id)) return "";
    }
    return mode;
  });

  return (
    <View style={{ flex: 1, minWidth: 0, minHeight: 0 }}>
      <Each of={cachedJsIds()} key={(id: string) => id}>
        {(id: () => string) => {
          const active = () => outletMode() === `js:${id()}`;
          return (
            <View
              style={{
                flex: 1,
                minWidth: 0,
                minHeight: 0,
                display: active() ? "flex" : "none",
              }}
            >
              <HostView view={id()} args={cachedArgs.get(id())?.()} style={{ flex: 1 }} />
            </View>
          );
        }}
      </Each>
      {(() => {
        const mode = nonCachedMode();
        if (!mode) return null;
        if (mode === "managed") {
          return <SmeltNativeView spec={managedSpec} style={{ flex: 1 }} />;
        }
        if (mode.startsWith("js-inst:")) {
          const rest = mode.slice(8);
          const id = rest.slice(0, rest.lastIndexOf(":"));
          return <HostView view={id} args={outlet()?.args} style={{ flex: 1 }} />;
        }
        if (mode.startsWith("js:")) {
          const id = mode.slice(3);
          return <HostView view={id} args={outlet()?.args} style={{ flex: 1 }} />;
        }
        if (mode.startsWith("rust:")) {
          return <SmeltNativeView spec={rustSpec()} style={{ flex: 1 }} />;
        }
        if (mode === "empty-bar") {
          return (
            <SmeltNativeWindowBar
              safeArea={outletArea()}
              style={{ width: "100%", height: TOP_BAR_HEIGHT, flexShrink: 0 }}
            />
          );
        }
        return null;
      })()}
    </View>
  );
}

/** 设置窗口右栏：顶上那条写这一页的名字、能拖窗口，下面是选中的那一页。 */
function SettingsContentPanel() {
  const settingsPage = computed(
    () => (shellState() as ShellSnapshot | undefined)?.settings_page ?? null,
  );
  const settingsId = computed(() => settingsPage()?.id ?? "");
  const settingsTitle = computed(() => settingsPage()?.title ?? "");
  const emptyText = computed(
    () =>
      (shellState() as ShellSnapshot | undefined)?.labels?.settings_page_gone ??
      "Settings page unavailable",
  );

  return (
    <View style={{ flex: 1 }}>
      <View
        class="border-b border-b-border"
        style={{
          position: "relative",
          width: "100%",
          flexShrink: 0,
          height: TOP_BAR_HEIGHT,
          paddingHorizontal: 20,
          flexDirection: "row",
          alignItems: "center",
        }}
      >
        <SmeltNativeWindowDrag
          style={{ position: "absolute", top: 0, left: 0, right: 0, bottom: 0 }}
        />
        <If when={settingsId() !== ""}>
          <Text
            class="text-(length:--type-ui) leading-(--leading-ui) font-[530] text-foreground"
            style={{
              pointerEvents: "none",
              numberOfLines: 1,
            }}
          >
            {settingsTitle()}
          </Text>
        </If>
      </View>
      <View style={{ flex: 1 }}>
        <If
          when={settingsId() !== ""}
          else={
            <View style={{ padding: 24 }}>
              <Text class="text-(length:--type-ui) text-muted-foreground">
                {emptyText()}
              </Text>
            </View>
          }
        >
          <If
            when={isHostSettingsPage(settingsId())}
            else={<HostView view={settingsId()} style={{ flex: 1 }} />}
          >
            <HostSettingsPage pageId={settingsId()} />
          </If>
        </If>
      </View>
    </View>
  );
}

/** 设置窗口里的 ⌘W（Windows、Linux 是 Ctrl+W）关掉它。绑在窗口里面，只管这扇窗口里按的键。 */
function SettingsWindowBody() {
  keymap.bind("mod+w", () => sendSettingsAction({ page: "window", kind: "closed" }));
  return (
    <View class="bg-background" style={{ flex: 1, flexDirection: "row", minWidth: 0, minHeight: 0 }}>
      <View class="border-r border-r-border" style={{ width: 220, flexShrink: 0, height: "100%" }}>
        <SettingsNavPanel />
      </View>
      <View style={{ flex: 1, minWidth: 0, height: "100%" }}>
        <SettingsContentPanel />
      </View>
    </View>
  );
}

/**
 * 设置窗口：开没开由宿主说了算（快照里的 `settings_window`），用户关了报给宿主。
 * 系统标题栏跟的是系统的明暗、不跟主题，同主窗口一样藏掉：顶上那条由两栏自己画。
 * 底铺实的主题底色，和原来设置那一页一样（没写材质的地方不透）。
 * 不记窗口位置：主窗口也不记，要记得进客户端库。
 */
function SettingsWindow() {
  const state = computed(
    () => (shellState() as ShellSnapshot | undefined)?.settings_window ?? null,
  );
  const request = computed(() => state()?.request ?? null);
  const controls = stableMemo(() => state()?.controls ?? { x: 0, y: 0 });
  const title = computed(
    () => (shellState() as ShellSnapshot | undefined)?.settings_page?.title ?? "",
  );
  let windowRef: WindowRef | null = null;
  // 开着时又请求打开：拉到前面。刚打开时还没有 ref（或是上次关掉的那个，对它的请求不起作用），
  // 窗口自己会激活。
  effect(() => {
    if (request() !== null) windowRef?.focus();
  });

  return (
    <Window
      id="settings"
      title={title()}
      open={request() !== null}
      onOpenChange={({ open }: { open: boolean }) => {
        if (!open) sendSettingsAction({ page: "window", kind: "closed" });
      }}
      ref={(r: WindowRef) => {
        windowRef = r;
      }}
      defaultSize={{ width: 920, height: 640 }}
      minSize={{ width: 640, height: 420 }}
      defaultPosition="center"
      titleBar={{ style: "hidden", height: TOP_BAR_HEIGHT, controlsOffset: controls() }}
    >
      <SettingsWindowBody />
    </Window>
  );
}

function PanelBody(props: { pageKey: string; panelId: string }) {
  // 只挑结构字段并按内容去重：仅切换会话或更新标题/角标时绝不重挂面板内容树。
  const bodySpec = stableMemo(() => {
    const pages = (shellState() as ShellSnapshot | undefined)?.pages ?? [];
    const m = pages.find((p) => p.key === props.pageKey)?.meta?.[props.panelId] ?? null;
    if (!m || m.kind === "placeholder") return { kind: "placeholder" as const };
    if (m.kind === "stack" && m.stack) return { kind: "stack" as const, stack: m.stack as StackNodeSpec };
    return { kind: "view" as const, view: String(m.view ?? "") };
  });
  return (
    <View style={{ flex: 1 }}>
      {(() => {
        const spec = bodySpec();
        if (spec.kind === "placeholder") return null;
        if (spec.kind === "stack") return <StackView node={spec.stack} />;
        if (spec.view === "smelt/outlet") return <OutletPanel pageKey={props.pageKey} />;
        return <HostView view={spec.view} style={{ flex: 1 }} />;
      })()}
    </View>
  );
}

function TabBarLeading(props: { pageKey: string; groupId: string }) {
  const area = stableMemo(() => {
    const pages = (shellState() as ShellSnapshot | undefined)?.pages ?? [];
    const entry = pages.find((p) => p.key === props.pageKey)?.group_areas?.[props.groupId];
    return {
      left: Number(entry?.top_bar_insets?.left ?? 0),
      titleBar: Boolean(entry?.title_bar),
    };
  });
  return (
    <If when={area().left > 0}>
      <View style={{ width: area().left, height: TOP_BAR_HEIGHT, flexShrink: 0 }}>
        <If when={area().titleBar}>
          <SmeltNativeWindowDrag style={{ width: "100%", height: "100%" }} />
        </If>
      </View>
    </If>
  );
}

function TabItem(props: { pageKey: string; panelId: string; active: boolean }) {
  const tabSpec = stableMemo(() => {
    const pages = (shellState() as ShellSnapshot | undefined)?.pages ?? [];
    const page = pages.find((p) => p.key === props.pageKey);
    const meta = page?.meta?.[props.panelId];
    const title = typeof meta?.title === "string" && meta.title.length > 0 ? meta.title : props.panelId;
    const rawView = typeof meta?.view === "string" ? meta.view : null;
    const viewId = rawView === "smelt/outlet" ? (page?.outlet?.id ?? null) : rawView;
    const fallbackBadge = typeof meta?.badge === "string" && meta.badge.length > 0 ? meta.badge : null;
    return { title, viewId, fallbackBadge };
  });
  // 角标直接读 `views` 切片，避免 `ViewBadgesChanged` 触发整份 `shell` 快照重建与全页 memo 重算。
  const badge = computed(() => {
    const spec = tabSpec();
    if (spec.viewId) {
      const list = views() ?? [];
      const found = list.find((v: any) => v?.id === spec.viewId);
      if (found) {
        return typeof found.badge === "string" && found.badge.length > 0 ? found.badge : null;
      }
    }
    return spec.fallbackBadge;
  });
  return (
    <View
      class={
        props.active
          ? "flex-row items-center gap-1 px-2 rounded-(--radius-row) bg-row-selected"
          : "flex-row items-center gap-1 px-2 rounded-(--radius-row) bg-transparent"
      }
      style={{ height: TOP_BAR_HEIGHT - 8 }}
    >
      <Text
        class={
          props.active
            ? "text-(length:--type-ui) leading-(--leading-ui) font-[530] text-foreground"
            : "text-(length:--type-ui) leading-(--leading-ui) font-[440] text-muted-foreground"
        }
        style={{ numberOfLines: 1 }}
      >
        {tabSpec().title}
      </Text>
      <If when={badge() !== null}>
        <View
          class="rounded-full bg-soft items-center justify-center"
          style={{ paddingHorizontal: 5, height: 16 }}
        >
          <Text class="text-(length:--type-text-xsmall) text-foreground">{badge() ?? ""}</Text>
        </View>
      </If>
    </View>
  );
}

function TabBarTrailing(props: {
  pageKey: string;
  groupId: string;
  activePanel: string | null;
  zoomed: boolean;
  onToggleZoom: () => void;
}) {
  const trailing = stableMemo(() => {
    const snap = shellState() as ShellSnapshot | undefined;
    const currentPage = (snap?.pages ?? []).find((p) => p.key === props.pageKey);
    const area = currentPage?.group_areas?.[props.groupId];
    const right = Number(area?.top_bar_insets?.right ?? 0);
    const titleBar = Boolean(area?.title_bar);
    const activeMeta = props.activePanel ? currentPage?.meta?.[props.activePanel] : null;
    const canZoom =
      props.zoomed ||
      Boolean(activeMeta && !activeMeta.draws_top_bar && activeMeta.kind === "view");
    const lbl = snap?.labels;
    return {
      right,
      titleBar,
      canZoom,
      zoomLabel: lbl?.zoom ?? "Zoom",
      restoreLabel: lbl?.restore ?? "Restore",
    };
  });

  return (
    <View
      style={{
        flexDirection: "row",
        alignItems: "center",
        width: "100%",
        height: TOP_BAR_HEIGHT,
      }}
    >
      <View style={{ flex: 1, height: "100%", minWidth: 8 }}>
        <If when={trailing().titleBar}>
          <SmeltNativeWindowDrag style={{ width: "100%", height: "100%" }} />
        </If>
      </View>
      <If when={trailing().canZoom}>
        <SmeltButton
          variant="quiet"
          size="sm"
          class="shrink-0 mr-1"
          selected={props.zoomed}
          icon={props.zoomed ? "icons/minimize.svg" : "icons/maximize.svg"}
          tooltip={props.zoomed ? trailing().restoreLabel : trailing().zoomLabel}
          onPress={props.onToggleZoom}
        />
      </If>
      <If when={trailing().right > 0}>
        <View style={{ width: trailing().right, height: TOP_BAR_HEIGHT, flexShrink: 0 }}>
          <If when={trailing().titleBar}>
            <SmeltNativeWindowDrag style={{ width: "100%", height: "100%" }} />
          </If>
        </View>
      </If>
    </View>
  );
}

function PageWorkspace(props: { pageKey: string }) {
  let dockRef: any = null;
  effect(() => {
    const unsub = host.on("shell.unzoom", (data: any) => {
      if (data?.page === props.pageKey && dockRef) {
        dockRef.toggleZoom(null);
      }
    });
    cleanup(() => {
      if (typeof unsub === "function") unsub();
    });
  });
  const page = computed(() => {
    const pages = (shellState() as ShellSnapshot | undefined)?.pages ?? [];
    return pages.find((p) => p.key === props.pageKey) ?? null;
  });
  const hasPage = computed(() => page() !== null);
  const pageActive = computed(() => Boolean(page()?.active));
  // 本地乐观布局：用户点击开合停靠区或拖动分隔条时当帧直接生效，不等宿主往返与存盘；
  // 宿主主动重装/显露视图时 `layout_rev` 递增，自然覆盖本地缓存。
  const localLayout = signal<{ rev: number; layout: any } | null>(null);
  const dockLayout = stableMemo(() => {
    const p = page();
    if (!p) return null;
    const loc = localLayout();
    if (loc && loc.rev === (p.layout_rev ?? 0)) return loc.layout;
    return p.layout ?? null;
  });
  const dockPanels = stableMemo(() => page()?.panels ?? []);
  const hasLeftDock = computed(() => page()?.left_dock != null);
  const leftDockOpen = computed(() => {
    const left = dockLayout()?.left;
    if (left && typeof left.open === "boolean") return left.open;
    return Boolean(page()?.left_dock);
  });
  const leftToggleX = computed(() => page()?.left_toggle_x ?? WINDOW_EDGE_MARGIN);
  const hasRightDock = computed(() => page()?.right_dock != null);
  const rightDockOpen = computed(() => {
    const right = dockLayout()?.right;
    if (right && typeof right.open === "boolean") return right.open;
    return Boolean(page()?.right_dock);
  });
  const theme = currentTheme;
  const labels = stableMemo(() => (shellState() as ShellSnapshot | undefined)?.labels);
  const padding = computed(() => (shellState() as ShellSnapshot | undefined)?.padding ?? 0);
  const backdropPlacements = stableMemo<string[]>(
    () => (shellState() as any)?.backdrop_placements ?? [],
  );
  const hasAnyBackdrop = computed(() => backdropPlacements().length > 0);
  const renderRegionBackdrop = (placement: string) => (
    <If when={backdropPlacements().includes(placement)}>
      <SmeltBackdropRegion
        placement={placement}
        style={{ width: "100%", height: "100%", pointerEvents: "none" }}
      />
    </If>
  );

  const reportLayout = (event: { layout?: any } | any) => {
    const nextLayout = event?.layout ?? event;
    if (!nextLayout) return;
    localLayout.set({ rev: page()?.layout_rev ?? 0, layout: nextLayout });
    host
      .call("shell.layout_changed", { page: props.pageKey, layout: nextLayout })
      .catch(() => {});
  };
  const reportZoom = (event: { panel?: string | null } | string | null) => {
    const panel = typeof event === "object" && event !== null ? event.panel ?? null : event;
    const group = dockRef && panel ? dockRef.groupOf(panel) : null;
    host
      .call("shell.zoom_changed", { page: props.pageKey, group: group ?? null })
      .catch(() => {});
  };

  return (
    <View
      style={{
        position: "absolute",
        top: padding(),
        left: padding(),
        right: padding(),
        bottom: padding(),
        display: pageActive() ? "flex" : "none",
      }}
    >
      <If when={hasPage()}>
        <DockArea
          ref={(api: any) => {
            dockRef = api;
          }}
          style={{ flex: 1 }}
          compact={false}
          layout={dockLayout()}
          panels={dockPanels()}
          onLayoutChange={reportLayout}
          onZoomChange={reportZoom}
          tabBarStyle={{
            flexDirection: "row",
            alignItems: "center",
            gap: 4,
            paddingHorizontal: 2,
            height: TOP_BAR_HEIGHT,
            flexShrink: 0,
            borderBottomWidth: 1,
            borderBottomColor: theme().palette.hair,
          }}
            handleStyle={{
              backgroundColor: theme().palette.hair,
            }}
            dropIndicatorStyle={{
              backgroundColor: theme().palette.row_selected,
              borderWidth: 1,
              borderColor: theme().palette.focus,
              borderRadius: theme().radius.md,
            }}
            renderRegionBackdrop={hasAnyBackdrop() ? renderRegionBackdrop : undefined}
            renderTabBarLeading={(group: any) => (
              <TabBarLeading pageKey={props.pageKey} groupId={String(group.id)} />
            )}
            renderTab={(tab: any) => (
              <TabItem pageKey={props.pageKey} panelId={tab.panel} active={Boolean(tab.active)} />
            )}
            renderTabBarTrailing={(group: any) => (
              <TabBarTrailing
                pageKey={props.pageKey}
                groupId={String(group.id)}
                activePanel={group.active ?? null}
                zoomed={Boolean(group.zoomed)}
                onToggleZoom={() => {
                  if (dockRef) dockRef.toggleZoom(group.id);
                }}
              />
            )}
            renderPanel={(panel: any) => (
              <PanelBody pageKey={props.pageKey} panelId={panel.id} />
            )}
          />

          {/* 左右停靠区浮动开合按钮，与主壳原位对齐 */}
          <If when={hasLeftDock()}>
            <View
              style={{
                position: "absolute",
                top: 0,
                left: leftToggleX(),
                height: TOP_BAR_HEIGHT,
                alignItems: "center",
                justifyContent: "center",
              }}
            >
              <SmeltButton
                variant="quiet"
                icon={leftDockOpen() ? "icons/panel-left-filled.svg" : "icons/panel-left.svg"}
                tooltip={
                  leftDockOpen()
                    ? labels()?.collapse_left ?? "Collapse left sidebar"
                    : labels()?.expand_left ?? "Expand left sidebar"
                }
                onPress={() => {
                  if (dockRef) dockRef.toggleDock("left");
                }}
              />
            </View>
          </If>

          <If when={hasRightDock()}>
            <View
              style={{
                position: "absolute",
                top: 0,
                right: WINDOW_EDGE_MARGIN,
                height: TOP_BAR_HEIGHT,
                alignItems: "center",
                justifyContent: "center",
              }}
            >
              <SmeltButton
                variant="quiet"
                icon={rightDockOpen() ? "icons/panel-right-filled.svg" : "icons/panel-right.svg"}
                tooltip={
                  rightDockOpen()
                    ? labels()?.collapse_right ?? "Collapse right sidebar"
                    : labels()?.expand_right ?? "Expand right sidebar"
                }
                onPress={() => {
                  if (dockRef) dockRef.toggleDock("right");
                }}
              />
            </View>
          </If>
      </If>
    </View>
  );
}

function sendHostDialogAction(kind: string, path?: string) {
  host
    .call("shell.host_dialog_action", path === undefined ? { kind } : { kind, path })
    .catch(() => {});
}

function HostDialogs() {
  const theme = currentTheme;
  const dialogs = computed(() => (shellState() as ShellSnapshot | undefined)?.host_dialogs);
  const quit = computed(() => dialogs()?.quit ?? null);
  const picker = computed(() => dialogs()?.dir_picker ?? null);
  const confirm = computed(() => dialogs()?.confirm ?? null);

  let dirListRef: any = null;
  effect(() => {
    const rev = picker()?.list_rev ?? 0;
    if (rev > 0) {
      dirListRef?.scrollToIndex?.({ index: 0, animated: false });
    }
  });

  const dirBodyKind = computed(() => {
    const p = picker();
    if (!p) return "none";
    if (p.error != null) return "error";
    if (p.current_path == null) return "loading";
    if (p.entries.length === 0) return "empty";
    return "list";
  });

  return (
    <>
      <SmeltDialog
        open={quit() != null}
        role="alertdialog"
        closeOnBackdropPress={false}
        closeOnEscape={!quit()?.quitting}
        accessibilityLabel={quit()?.title ?? ""}
        accessibilityDescription={quit()?.body ?? ""}
        onOpenChange={({ open }: { open: boolean }) => {
          if (!open && !quit()?.quitting) sendHostDialogAction("quit_cancel");
        }}
        class={`m-auto ${DIALOG_SURFACE_CLASS} p-4`}
        style={{ width: 440, gap: 12 }}
      >
        <If when={quit() != null}>
          <Text
            class="text-(length:--type-ui) leading-(--leading-ui) font-[530] text-foreground"
          >
            {quit()?.title ?? ""}
          </Text>
          <Text
            class="text-(length:--type-ui) leading-(--leading-ui) text-muted-foreground"
          >
            {quit()?.body ?? ""}
          </Text>
          <View style={{ flexDirection: "row", justifyContent: "flex-end", gap: 8 }}>
            <SmeltButton
              variant="quiet"
              size="sm"
              disabled={Boolean(quit()?.quitting)}
              label={quit()?.cancel_label ?? ""}
              onPress={() => sendHostDialogAction("quit_cancel")}
            />
            <SmeltButton
              variant="primary"
              size="sm"
              loading={Boolean(quit()?.quitting)}
              disabled={Boolean(quit()?.quitting)}
              label={quit()?.confirm_label ?? ""}
              onPress={() => sendHostDialogAction("quit_confirm")}
            />
          </View>
        </If>
      </SmeltDialog>

      <SmeltDialog
        open={picker() != null}
        role="dialog"
        closeOnBackdropPress={false}
        closeOnEscape={true}
        accessibilityLabel={picker()?.title ?? ""}
        onOpenChange={({ open }: { open: boolean }) => {
          if (!open) sendHostDialogAction("dir_picker_cancel");
        }}
        class={`m-auto ${DIALOG_SURFACE_CLASS} p-4`}
        style={{ width: 520, gap: 12 }}
      >
        <If when={picker() != null}>
          <Text
            class="text-(length:--type-ui) leading-(--leading-ui) font-[530] text-foreground"
          >
            {picker()?.title ?? ""}
          </Text>

          <View style={{ flexDirection: "row", alignItems: "center", gap: 8 }}>
            <SmeltButton
              variant="quiet"
              size="sm"
              icon="icons/arrow-up.svg"
              tooltip={picker()?.up_tooltip ?? ""}
              disabled={!picker()?.can_go_up}
              onPress={() => sendHostDialogAction("dir_picker_up")}
            />
            <SmeltButton
              variant="quiet"
              size="sm"
              label={picker()?.home_label ?? ""}
              onPress={() => sendHostDialogAction("dir_picker_home")}
            />
            <Text
              class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) text-muted-foreground"
              style={{
                flex: 1,
                minWidth: 0,
                numberOfLines: 1,
              }}
            >
              {picker()?.current_path ?? "…"}
            </Text>
          </View>

          <If when={dirBodyKind() === "loading"}>
            <View style={{ paddingVertical: 24 }}>
              <Text
                class="text-(length:--type-ui) leading-(--leading-ui) text-muted-foreground"
              >
                {picker()?.loading_label ?? ""}
              </Text>
            </View>
          </If>

          <If when={dirBodyKind() === "error"}>
            <View style={{ paddingVertical: 24 }}>
              <Text
                class="text-(length:--type-ui) leading-(--leading-ui) text-bad"
              >
                {picker()?.error ?? ""}
              </Text>
            </View>
          </If>

          <If when={dirBodyKind() === "empty"}>
            <View style={{ paddingVertical: 24 }}>
              <Text
                class="text-(length:--type-ui) leading-(--leading-ui) text-muted-foreground"
              >
                {picker()?.empty_label ?? ""}
              </Text>
            </View>
          </If>

          <If when={dirBodyKind() === "list"}>
            <View
              class="rounded-(--radius-row) border border-border"
              style={{ height: 320 }}
            >
              <List
                ref={(api: any) => {
                  dirListRef = api;
                }}
                each={picker()?.entries ?? []}
                keyExtractor={(e: DirPickerEntrySnapshot) => e.path}
                estimatedItemSize={32}
                style={{ flex: 1 }}
                contentStyle={{ padding: 4, gap: 2 }}
              >
                {(entry: () => DirPickerEntrySnapshot) => (
                  <SmeltRow
                    selected={entry().selected}
                    onPress={() => {
                      const item = entry();
                      sendHostDialogAction(
                        item.is_dir ? "dir_picker_navigate" : "dir_picker_toggle",
                        item.path,
                      );
                    }}
                    style={{ height: 30, paddingHorizontal: 8, gap: 8 }}
                  >
                    <SmeltIcon
                      path={entry().is_dir ? "icons/folder.svg" : "icons/file.svg"}
                      size={14}
                      color={theme().palette.muted}
                    />
                    <Text
                      class="text-(length:--type-ui) leading-(--leading-ui) text-foreground"
                      style={{
                        flex: 1,
                        minWidth: 0,
                        numberOfLines: 1,
                      }}
                    >
                      {entry().name}
                    </Text>
                    <If when={Boolean(picker()?.multiple && entry().is_dir)}>
                      <SmeltButton
                        variant="quiet"
                        size="sm"
                        icon={entry().selected ? "icons/check.svg" : "icons/plus.svg"}
                        tooltip={
                          entry().selected
                            ? picker()?.deselect_tooltip ?? ""
                            : picker()?.select_tooltip ?? ""
                        }
                        onPress={(e: any) => {
                          e?.stopPropagation?.();
                          sendHostDialogAction("dir_picker_toggle", entry().path);
                        }}
                      />
                    </If>
                  </SmeltRow>
                )}
              </List>
            </View>
          </If>

          <If when={picker()?.selected_summary != null}>
            <Text
              class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) text-muted-foreground"
            >
              {picker()?.selected_summary ?? ""}
            </Text>
          </If>

          <View style={{ flexDirection: "row", justifyContent: "flex-end", gap: 8 }}>
            <SmeltButton
              variant="quiet"
              size="sm"
              label={picker()?.cancel_label ?? ""}
              onPress={() => sendHostDialogAction("dir_picker_cancel")}
            />
            <SmeltButton
              variant="primary"
              size="sm"
              disabled={!picker()?.can_confirm}
              label={picker()?.confirm_label ?? ""}
              onPress={() => sendHostDialogAction("dir_picker_confirm")}
            />
          </View>
        </If>
      </SmeltDialog>

      <SmeltConfirmDialog
        open={confirm() != null}
        title={confirm()?.title ?? ""}
        description={confirm()?.description ?? ""}
        confirmLabel={confirm()?.confirm_label ?? ""}
        cancelLabel={confirm()?.cancel_label ?? ""}
        danger={Boolean(confirm()?.danger)}
        busy={Boolean(confirm()?.busy)}
        onConfirm={() => sendHostDialogAction("confirm_accept")}
        onCancel={() => sendHostDialogAction("confirm_cancel")}
      >
        <If when={Boolean(confirm()?.note)}>
          <Text
            class={
              confirm()?.note_bad
                ? "text-(length:--type-ui) leading-(--leading-ui) text-bad"
                : "text-(length:--type-ui) leading-(--leading-ui) text-muted-foreground"
            }
          >
            {confirm()?.note ?? ""}
          </Text>
        </If>
      </SmeltConfirmDialog>
    </>
  );
}

export function Shell() {
  const pageKeys = stableMemo(() =>
    ((shellState() as ShellSnapshot | undefined)?.pages ?? []).map((p) => p.key),
  );
  const pluginRoots = stableMemo(
    () => (shellState() as ShellSnapshot | undefined)?.plugin_roots ?? [],
  );

  // 主题到之前不画：页面都按主题取色，窗口底由宿主铺。
  return (
    <View style={{ position: "relative", width: "100%", height: "100%", flex: 1, minWidth: 0, minHeight: 0 }}>
      <Each of={currentTheme() ? pageKeys() : []} key={(key: string) => key}>
        {(key: () => string) => <PageWorkspace pageKey={key()} />}
      </Each>

      <If when={Boolean(currentTheme())}>
        <HostDialogs />
        <SettingsWindow />
      </If>

      {/* 插件无头根：不占空间，承载命令弹出的对话框（新建会话、仓库管理）及后台事件循环 */}
      <View
        style={{
          position: "absolute",
          top: 0,
          left: 0,
          width: 0,
          height: 0,
          overflow: "hidden",
        }}
      >
        <Each of={pluginRoots()} key={(id: string) => id}>
          {(id: () => string) => <Slot id={id()} view="root" />}
        </Each>
      </View>
    </View>
  );
}
