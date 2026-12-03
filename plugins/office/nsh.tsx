import { cleanup, computed, effect, lifecycle, List, reduceMotion, signal, Text, View } from "nsh";
import { agentCatalog, bootTask, currentTheme, daemonStateStatus, initHost, machines, onEvent, registerViews, run, SmeltIcon, SmeltRow, SmeltVector, t, text, viewShown, windowActive } from "smelt/sdk";
import { Cast, settledFrame } from "./actors.js";
import { buildRows, columns, anchorAt, restoreAnchor, roomWidth, HEIGHT, WIDTH } from "./layout.js";
import { buildRooms, running, sessionTarget } from "./model.js";
import { monitor, SpriteCache, staticAssets } from "./scene.js";

const VIEW = "smelt.office/main";
const rooms = signal<any[]>([]);
const failure = signal<string | null>(null);
const cast = new Cast();
const assets = staticAssets();

function rebuild() {
  const catalog = agentCatalog();
  const next = buildRooms(machines(), { classify: daemonStateStatus, untitled: t("session.untitled"), terminal: t("session.terminal"), ungrouped: t("office.ungrouped"), catalog: [...catalog.conversation_agents, ...catalog.agent_engines] });
  cast.sync(next, Date.now());
  rooms.set(next);
}
onEvent(rebuild, ["sessions_changed", "machines_changed", "locale_changed"]);
bootTask(async () => {
  await initHost(["views", "machines_meta", "sessions_data", "locale", "window_active"]);
  await registerViews([{ name: "main", export: "main", title: text("office.title"), icon: "icons/layout-grid.svg", draws_top_bar: false, instances: false }]);
  rebuild();
});

function lightTheme() {
  const value = String(currentTheme().palette.bg).replace("#", "");
  const channel = (i: number) => parseInt(value.slice(i, i + 2), 16);
  return .299 * channel(0) + .587 * channel(2) + .114 * channel(4) > 150;
}

// 对外仍是原来的 view id；全是 SDK 组件，宿主不再点名注册本功能。
export function main() {
  const width = signal(1000);
  const rows = signal<any[]>([]);
  const clock = signal(Date.now());
  const visible = signal(new Set<string>());
  const sprites = new SpriteCache();
  const light = computed(lightTheme);
  let list: any = null;
  let offset = 0;
  let rowSnapshot: any[] = [];
  let previousCols = 0, previousRem = 0;
  let frame: number | null = null;
  const animate = () => viewShown(VIEW) && windowActive() && lifecycle() === "active" && !reduceMotion();

  effect(() => {
    const cols = columns(width()), rem = currentTheme().rem ?? 16, next = buildRows(rooms(), cols, rem);
    const resized = previousCols > 0 && (cols !== previousCols || rem !== previousRem);
    const anchor = resized ? anchorAt(rowSnapshot, offset) : null;
    previousCols = cols; previousRem = rem;
    rowSnapshot = next;
    rows.set(next);
    if (anchor) {
      const target = restoreAnchor(next, anchor);
      const index = next.findIndex((row: any) => row.bottom > target);
      // 索引定位由原生列表等新行排版后完成，不留延后一帧的恢复命令覆盖用户滚动。
      if (index >= 0) list?.scrollToIndex({ index, viewOffset: next[index].top - target, animated: false });
    }
  });

  effect(() => {
    const enabled = animate(), keys = visible();
    rooms(); // 状态事件重新唤醒已收尾的时钟。
    if (frame !== null) { cancelAnimationFrame(frame); frame = null; }
    const tick = () => {
      frame = null;
      const now = Date.now();
      if (now - last >= 1000 / 12) { clock.set(now); last = now; }
      if ([...keys].some((key) => cast.frame(key, now, true)?.animating)) frame = requestAnimationFrame(tick);
    };
    let last = Date.now();
    clock.set(last);
    if (enabled && keys.size && [...keys].some((key) => cast.frame(key, last, true)?.animating)) frame = requestAnimationFrame(tick);
  });
  cleanup(() => {
    if (frame !== null) cancelAnimationFrame(frame);
    sprites.items.clear();
  });

  const open = async (room: any, worker: any) => {
    try { await run("smelt.app/open-view", sessionTarget(room, worker)); failure.set(null); }
    catch (error) { failure.set(`${t("office.open_failed")} ${String(error)}`); }
  };

  function Worker(props: { worker: () => any; room: () => any }) {
    const worker = props.worker;
    // 名册事件先删 actor，原生列表在本轮末尾才卸载旧 cell；过渡帧用该 cell 的稳定姿势。
    const sample = computed(() => cast.frame(worker().key, clock(), animate()) ?? settledFrame(worker().activity));
    const markup = computed(() => sprites.get(sample(), worker().look, light()));
    const label = () => `${worker().title}, ${worker().provider}, ${t(`status.${worker().activity}`)}`;
    return (
      <SmeltRow testID={`office-worker-${worker().conversation}`} accessibilityLabel={label()}
        tooltip={`${label()}\n${props.room().root}${worker().detail ? `\n${worker().detail}` : ""}`}
        onPress={() => open(props.room(), worker())}
        style={{ width: WIDTH + 28, flexShrink: 0, flexDirection: "column", alignItems: "flex-start", paddingHorizontal: 14, paddingVertical: 4 }}>
        <View style={{ width: WIDTH, height: HEIGHT, position: "relative", pointerEvents: "none" }}>
          <SmeltVector markup={assets[Number(light())].rear[Number(worker().look % 6n)]} width={WIDTH} height={HEIGHT} style={{ position: "absolute", left: 0, top: 0 }} />
          <If when={running(worker().activity)}>
            <SmeltVector markup={monitor[sample().step % 3]} width={WIDTH} height={HEIGHT} style={{ position: "absolute", left: 0, top: 0 }} />
          </If>
          <SmeltVector markup={markup()} width={80} height={76}
            style={{ position: "absolute", left: (Math.round(sample().position.x) - 4) * 2, top: (Math.round(sample().position.y) - 14) * 2 }} />
          <SmeltVector markup={assets[Number(light())].front} width={WIDTH} height={HEIGHT} style={{ position: "absolute", left: 0, top: 0 }} />
        </View>
        <Text class="text-(length:--type-ui) leading-(--leading-ui) font-medium text-foreground" style={{ width: WIDTH, numberOfLines: 1 }}>{worker().title}</Text>
        <View style={{ flexDirection: "row", alignItems: "center", gap: 4, width: WIDTH }}>
          <If when={Boolean(worker().icon)}><SmeltIcon path={worker().icon} size={13} color={currentTheme().palette.muted} /></If>
          <Text class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) text-muted-foreground" style={{ flex: 1, minWidth: 0, numberOfLines: 1 }}>
            {`${worker().provider} · ${t(`status.${worker().activity}`)}`}
          </Text>
        </View>
      </SmeltRow>
    );
  }

  function Row(props: { row: () => any }) {
    const row = props.row;
    const floorWidth = () => roomWidth(Math.min(columns(width()), row().room.workers.length));
    return (
      <View style={{ height: row().height, flexShrink: 0 }}>
        <If when={row().kind === "header"}>
          <View style={{ height: row().height, paddingHorizontal: 12, flexDirection: "row", alignItems: "center", gap: 10 }}>
            <Text class="text-(length:--type-ui) leading-(--leading-ui) font-medium text-foreground">{row().room.name}</Text>
            <Text class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) text-muted-foreground">{row().room.machine_name}</Text>
          </View>
        </If>
        <If when={row().kind === "workers"}>
          <View style={{ width: floorWidth(), maxWidth: "100%", height: row().height, overflow: "hidden", position: "relative", paddingTop: row().first ? 28 : 8, paddingHorizontal: 8, flexDirection: "row", gap: 8,
            borderLeftWidth: 4, borderRightWidth: 4, borderBottomWidth: row().last ? 4 : 0, borderColor: light() ? "#7c8f8c" : "#283b3f" }}>
            <Each of={Array.from({ length: Math.ceil(row().height / 64) }, (_, i) => i)} key={(i: number) => i}>
              {(i: () => number) => <SmeltVector markup={assets[Number(light())].floor} width={928} height={64} style={{ position: "absolute", left: 0, top: i() * 64 }} />}
            </Each>
            <If when={row().first}>
              <SmeltVector markup={assets[Number(light())].wall[Math.min(columns(width()), row().room.workers.length) - 1]} width={floorWidth()} height={28} style={{ position: "absolute", left: 0, top: 0 }} />
            </If>
            <Each of={row().workers ?? []} key={(w: any) => w.key}>
              {(worker: () => any) => <Worker worker={worker} room={() => row().room} />}
            </Each>
          </View>
        </If>
      </View>
    );
  }

  return (
    <View class="flex-1 min-h-0" style={{ padding: 12, gap: 8 }}>
      <If when={Boolean(failure())}><Text class="text-bad">{failure()}</Text></If>
      <List each={rows()} keyExtractor={(row: any) => row.key} estimatedItemSize={240} testID="office-list"
        style={{ flex: 1, minHeight: 0, width: "100%" }} ref={(ref: any) => { list = ref; }}
        onLayout={({ bounds }: any) => { if (bounds?.size?.width > 0) width.set(bounds.size.width); }}
        onScroll={(event: any) => { offset = Math.max(0, event?.offset?.y ?? 0); }}
        onViewableItemsChange={({ viewableItems }: any) => visible.set(new Set(viewableItems.flatMap((v: any) => v.item.workers?.map((w: any) => w.key) ?? [])))}
        empty={() => <Text class="text-muted-foreground p-3">{t("office.empty")}</Text>}>
        {(row: () => any) => <Row row={row} />}
      </List>
    </View>
  );
}
