// 输入栏工具弹层：模型与推理强度/配置弹层、能力（Skills/MCP）弹层、上下文用量弹层。
import { computed, Scroll, signal, Text, View } from "nsh";
import {
  SmeltButton,
  SmeltIcon,
  SmeltInput,
  SmeltPopover,
  SmeltRow,
  SmeltSegmented,
  SmeltSwitch,
  SmeltVector,
  theme,
} from "smelt/sdk";
import { ct } from "./i18n.ts";
import {
  buildVisibleModels,
  colorWithAlpha,
  compactTokenCount,
  composerModelLabel,
  isThinkingConfig,
  selectedConfigIndex,
  selectedProviderGroup,
  usagePercent,
} from "./model.js";

export function ModelConfigPopover(props: {
  model: () => any | null;
  configs: () => any[];
  fallbackLabel: () => string;
  hasPendingNotice?: () => boolean;
  onSelectConfig: (configId: string, valueId: string, boolVal?: boolean) => void;
}) {
  const look = theme;
  const open = signal(false);
  const query = signal("");
  const activeProvider = signal<string | null>(null);

  const label = computed(() => composerModelLabel(props.model(), props.fallbackLabel()));
  const providerGroups = computed(() => props.model()?.provider_groups ?? []);
  const currentGroupId = computed(
    () => activeProvider() ?? selectedProviderGroup(props.model())?.id ?? null,
  );
  const visibleModels = computed(() => buildVisibleModels(props.model(), currentGroupId(), query()));

  const thinkingConfig = computed(
    () => (props.configs() ?? []).find((c) => isThinkingConfig(c)) ?? null,
  );

  const thinkingMeta = computed(() => {
    const cfg = thinkingConfig();
    if (!cfg || !Array.isArray(cfg.options) || cfg.options.length === 0) return null;
    const index = selectedConfigIndex(cfg);
    return { currentName: cfg.current_name ?? cfg.options[index]?.[1] ?? "" };
  });

  const pendingNotice = () => Boolean(props.hasPendingNotice?.());

  return (
    <SmeltPopover
      open={open()}
      onOpenChange={({ open: next }: any) => {
        open.set(Boolean(next));
        if (!next) {
          query.set("");
          activeProvider.set(null);
        }
      }}
      placement="top"
      align="start"
      offset={8}
      popupClass="rounded-xl border border-border bg-popover p-0 shadow-md"
      popupStyle={{ width: 348 }}
      trigger={
        <SmeltButton
          variant="quiet"
          size="sm"
          selected={open()}
          trailingIcon="icons/chevron-down.svg"
          accessibilityLabel={label()}
          shape="pill"
        >
          <View style={{ flexDirection: "row", alignItems: "center", gap: 6, minWidth: 0 }}>
            <Text
              class="text-(length:--type-text-xsmall) font-medium"
              style={{
                // 改了模型要等下一轮才生效：字提亮一档，不用要你的橙。
                color: pendingNotice() || open() ? look().palette.text : look().palette.muted,
                numberOfLines: 1,
              }}
            >
              {label()}
            </Text>
            <If when={thinkingMeta() != null && Boolean(thinkingMeta()?.currentName)}>
              <Text
                class="text-(length:--type-text-xsmall)"
                style={{
                  color: pendingNotice() ? look().palette.muted : look().palette.faint,
                  numberOfLines: 1,
                }}
              >
                · {thinkingMeta()?.currentName ?? ""}
              </Text>
            </If>
          </View>
        </SmeltButton>
      }
    >
      <View style={{ width: "100%" }}>
        {/* 1. 无底框搜索栏（对齐设计语言可搜索下拉：38px 高 + 左侧放大镜 + 底部分隔线） */}
        <If when={props.model() != null}>
          <View>
            <View
              class="border-b border-b-border"
              style={{
                height: 38,
                paddingHorizontal: 12,
                flexDirection: "row",
                alignItems: "center",
                gap: 8,
              }}
            >
              <SmeltIcon path="icons/search.svg" size={14} color={look().palette.faint} />
              <SmeltInput
                bare
                class="flex-1 min-w-0"
                value={query()}
                placeholder={ct("model.search")}
                onChange={({ value }) => query.set(value)}
              />
            </View>

            {/* 2. 多 Provider 胶囊切换条 */}
            <If when={providerGroups().length > 1 && !query().trim()}>
              <Scroll horizontal style={{ maxHeight: 36 }}>
                <View
                  role="tablist"
                  style={{
                    flexDirection: "row",
                    alignItems: "center",
                    gap: 2,
                    paddingHorizontal: 10,
                    paddingTop: 8,
                    paddingBottom: 2,
                  }}
                >
                  <Each of={providerGroups()}>
                    {(group) => {
                      const active = computed(() => currentGroupId() === group().id);
                      // 当前模型在这家：切到别家看时也认得出在用哪家的。
                      const holdsCurrent = computed(() =>
                        (group().options ?? []).some(([value]: any) => value === props.model()?.current_value),
                      );
                      return (
                        <SmeltButton
                          variant="quiet"
                          size="sm"
                          shape="pill"
                          role="tab"
                          selected={active()}
                          label={group().name}
                          onPress={() => activeProvider.set(group().id)}
                        >
                          <If when={holdsCurrent()}>
                            <View
                              class="rounded-full"
                              style={{
                                width: 5,
                                height: 5,
                                backgroundColor: active() ? look().palette.text : look().palette.muted,
                              }}
                            />
                          </If>
                        </SmeltButton>
                      );
                    }}
                  </Each>
                </View>
              </Scroll>
            </If>

            {/* 3. 模型列表 */}
            <Scroll style={{ maxHeight: 216 }}>
              <View role="listbox" accessibilityLabel={label()} style={{ padding: 6, gap: 2 }}>
                <If
                  when={visibleModels().length > 0}
                  else={
                    <Text
                      class="text-(length:--type-text-xsmall) text-faint"
                      style={{
                        paddingHorizontal: 10,
                        paddingVertical: 14,
                        textAlign: "center",
                      }}
                    >
                      {ct("model.empty")}
                    </Text>
                  }
                >
                  <Each of={visibleModels()}>
                    {(item) => {
                      const selected = computed(() => props.model()?.current_value === item().value);
                      return (
                        <SmeltRow
                          onPress={() => {
                            const cfgId = props.model()?.config_id || "model";
                            props.onSelectConfig(cfgId, item().value);
                          }}
                          role="option"
                          selected={selected()}
                          accessibilityLabel={item().label}
                          style={{ height: 30, paddingHorizontal: 10, gap: 8 }}
                        >
                          <Text
                            class="text-(length:--type-ui) text-foreground"
                            style={{
                              flex: 1,
                              minWidth: 0,
                              fontWeight: selected()
                                ? look().type.ui_medium.weight
                                : look().type.ui.weight,
                              numberOfLines: 1,
                            }}
                          >
                            {item().label}
                          </Text>
                          <If when={Boolean(item().providerTag)}>
                            <Text
                              class="text-(length:--type-text-xsmall) text-faint"
                            >
                              {item().providerTag ?? ""}
                            </Text>
                          </If>
                          <If when={selected()}>
                            <SmeltIcon path="icons/check.svg" size={13} color={look().palette.text} />
                          </If>
                        </SmeltRow>
                      );
                    }}
                  </Each>
                </If>
              </View>
            </Scroll>
          </View>
        </If>

        {/* 4. 会话设置：按智能体给的顺序一行一项，名字在左、控件在右；放不下时控件折到下一行。 */}
        <If when={(props.configs() ?? []).length > 0}>
          <View
            class="border-t-border"
            style={{
              paddingHorizontal: 6,
              paddingVertical: 4,
              borderTopWidth: props.model() != null ? 1 : 0,
            }}
          >
            <Each of={props.configs() ?? []}>
              {(cfg) => (
                <ConfigRow
                  cfg={cfg}
                  pending={() => pendingNotice() && isThinkingConfig(cfg())}
                  onSelectConfig={props.onSelectConfig}
                />
              )}
            </Each>
          </View>
        </If>
      </View>
    </SmeltPopover>
  );
}


/** 一项会话设置：布尔给开关；两档以上给分段；只有一档没得选，直接写值。 */
function ConfigRow(props: {
  cfg: () => any;
  pending: () => boolean;
  onSelectConfig: (configId: string, valueId: string, boolVal?: boolean) => void;
}) {
  const look = theme;
  const name = () => props.cfg().name || props.cfg().config_id;
  const options = (): any[] => props.cfg().options ?? [];
  const currentName = () => {
    const cfg = props.cfg();
    return cfg.current_name ?? options()[selectedConfigIndex(cfg)]?.[1] ?? "";
  };
  return (
    <View
      style={{
        minHeight: 34,
        paddingLeft: 10,
        paddingRight: 4,
        paddingVertical: 4,
        flexDirection: "row",
        flexWrap: "wrap",
        alignItems: "center",
        justifyContent: "space-between",
        columnGap: 12,
        rowGap: 4,
      }}
    >
      <View style={{ flexDirection: "row", alignItems: "center", gap: 6, flexShrink: 1, minWidth: 0 }}>
        <Text
          class="text-(length:--type-text-xsmall) text-muted-foreground"
          style={{
            numberOfLines: 1,
          }}
        >
          {name()}
        </Text>
        <If when={props.pending()}>
          <Text class="text-(length:--type-text-xsmall) text-faint" style={{ numberOfLines: 1 }}>
            · {ct("model.next_turn")}
          </Text>
        </If>
      </View>
      <If
        when={props.cfg().boolean != null}
        else={
          <If
            when={options().length > 1}
            else={
              <Text
                class="text-(length:--type-text-xsmall) text-faint"
                style={{
                  paddingRight: 6,
                  numberOfLines: 1,
                }}
              >
                {currentName()}
              </Text>
            }
          >
            <SmeltSegmented
              class="flex-wrap max-w-full"
              accessibilityLabel={name()}
              options={options().map((o) => ({ value: String(o[0]), label: String(o[1]) }))}
              value={String(options().find((o) => o[1] === currentName())?.[0] ?? "")}
              onChange={(value) => props.onSelectConfig(props.cfg().config_id, value)}
            />
          </If>
        }
      >
        <SmeltSwitch
          checked={Boolean(props.cfg().boolean)}
          accessibilityLabel={name()}
          onChange={(checked: boolean) => {
            const val = Boolean(checked);
            props.onSelectConfig(props.cfg().config_id, val ? "true" : "false", val);
          }}
        />
      </If>
    </View>
  );
}

export function CapabilitiesPopover(props: {
  skills: () => { command: string; name: string; description: string }[];
  mcpServers: () => string[];
  byAgent: () => boolean;
  /** 插入技能命令（不带斜杠），例如 Pi 的 `skill:foo`。 */
  onUseSkill: (command: string) => void;
  onManage?: () => void;
}) {
  const look = theme;
  const open = signal(false);
  const total = computed(() => props.skills().length + props.mcpServers().length);

  // 会话什么都没报（还在启动、或引擎报不出来）就不画入口。
  return (
    <If when={total() > 0}>
      <SmeltPopover
        open={open()}
        onOpenChange={({ open: next }: any) => open.set(Boolean(next))}
        placement="top"
        align="start"
        offset={8}
        popupClass="rounded-xl border border-border bg-popover p-0 shadow-md"
        popupStyle={{ width: 320 }}
        trigger={
          <SmeltButton
            variant="quiet"
            size="sm"
            selected={open()}
            icon="icons/puzzle.svg"
            label={String(total())}
            tooltip={ct("capabilities.title")}
            accessibilityLabel={ct("capabilities.title")}
            shape="pill"
          />
        }
      >
        <View>
          <Scroll style={{ maxHeight: 340 }}>
            <View style={{ padding: 6 }}>
              {/* 技能：点了把它的斜杠命令插进输入框，悬停时右边写出来 */}
              <If when={props.skills().length > 0}>
                <CapabilityHeader icon="icons/sparkles.svg" label={ct("capabilities.skills")} count={props.skills().length} />
                <Each of={props.skills()}>
                  {(skill) => (
                    <SmeltRow
                      onPress={() => {
                        open.set(false);
                        props.onUseSkill(skill().command);
                      }}
                      class="group/row"
                      accessibilityLabel={skill().name}
                      accessibilityHint={ct("capabilities.insert")}
                      style={{ gap: 10, paddingHorizontal: 8, paddingVertical: 6 }}
                    >
                      <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                        <Text class="text-(length:--type-ui) text-foreground" style={{ numberOfLines: 1 }}>
                          {skill().name}
                        </Text>
                        <If when={Boolean(skill().description)}>
                          <Text
                            class="text-(length:--type-text-xsmall) text-faint"
                            style={{
                              numberOfLines: 1,
                            }}
                          >
                            {String(skill().description).replace(/\s+/g, " ").trim()}
                          </Text>
                        </If>
                      </View>
                      <Text
                        class="opacity-0 group-hover/row:opacity-100 group-focus-within/row:opacity-100 text-(length:--type-small) text-muted-foreground"
                        style={{ numberOfLines: 1 }}
                      >
                        {ct("capabilities.insert")}
                      </Text>
                    </SmeltRow>
                  )}
                </Each>
              </If>

              <If when={props.skills().length > 0 && props.mcpServers().length > 0}>
                <View class="bg-border" style={{ height: 1, marginVertical: 6, marginHorizontal: 2 }} />
              </If>

              {/* MCP：只列出来、点不了，所以不给悬停底色 */}
              <If when={props.mcpServers().length > 0}>
                <CapabilityHeader icon="icons/wrench.svg" label={ct("capabilities.mcp")} count={props.mcpServers().length} />
                <View style={{ paddingBottom: 2 }}>
                  <Each of={props.mcpServers()}>
                    {(srv) => (
                      <Text
                        class="text-(length:--type-ui) text-foreground"
                        style={{
                          height: 26,
                          paddingHorizontal: 8,
                          lineHeight: 26,
                          numberOfLines: 1,
                        }}
                      >
                        {srv()}
                      </Text>
                    )}
                  </Each>
                </View>
              </If>
            </View>
          </Scroll>

          <If when={Boolean(props.onManage)}>
            <View
              class="border-t border-t-border"
              style={{
                paddingLeft: 14,
                paddingRight: 6,
                paddingVertical: 6,
                flexDirection: "row",
                alignItems: "center",
                justifyContent: "space-between",
                gap: 8,
              }}
            >
              <Text class="text-(length:--type-text-xsmall) text-faint" style={{ flex: 1, numberOfLines: 1 }}>
                {props.byAgent() ? ct("capabilities.by_agent") : ct("capabilities.by_pi")}
              </Text>
              <SmeltButton
                variant="quiet"
                size="sm"
                trailingIcon="icons/arrow-right.svg"
                label={props.byAgent() ? ct("capabilities.edit_agent") : ct("capabilities.manage_library")}
                onPress={() => {
                  open.set(false);
                  if (props.onManage) props.onManage();
                }}
              />
            </View>
          </If>
        </View>
      </SmeltPopover>
    </If>
  );
}

/** 能力弹层的分组标题：图标、名字，数量靠右。 */
function CapabilityHeader(props: { icon: string; label: string; count: number }) {
  const look = theme;
  return (
    <View style={{ height: 26, paddingHorizontal: 8, flexDirection: "row", alignItems: "center", gap: 6 }}>
      <SmeltIcon path={props.icon} size={12} color={look().palette.faint} />
      <Text
        class="flex-1 text-(length:--type-small) font-[530] text-faint"
      >
        {props.label}
      </Text>
      <Text class="text-(length:--type-small) text-faint">{props.count}</Text>
    </View>
  );
}

/** 上下文用到这么多就提醒（`need` 色并写出百分比），到第二档换 `bad`。 */
const USAGE_WARN_PCT = 65;
const USAGE_BAD_PCT = 85;

export function UsagePopover(props: {
  usage: () => [number, number] | null;
  breakdown: () => any | null;
  compacting: () => boolean;
  visible?: () => boolean;
  supportsCompaction: () => boolean;
  compactDisabled?: () => boolean;
  onCompact: () => void;
}) {
  const look = theme;
  const open = signal(false);
  const pct = computed(() => {
    const u = props.usage();
    return u ? usagePercent(u[0], u[1]) : 0;
  });

  const rows = computed(() => {
    const b = props.breakdown();
    if (!b) return [];
    // 五类固定开销各占一个分类色；后三类是对话本身，用三档灰，相邻两段深浅错开。
    const list: Array<{ label: string; tokens: number; colorClass: string }> = [
      { label: ct("usage.system"), tokens: b.systemPrompt ?? 0, colorClass: "bg-chart-1" },
      { label: ct("usage.tools"), tokens: b.toolsDefinition ?? 0, colorClass: "bg-chart-2" },
      { label: ct("usage.rules"), tokens: b.rules ?? 0, colorClass: "bg-chart-3" },
      { label: ct("usage.skills"), tokens: b.skills ?? 0, colorClass: "bg-chart-4" },
      { label: ct("usage.mcp"), tokens: b.mcpDynamic ?? 0, colorClass: "bg-chart-5" },
      { label: ct("usage.subagents"), tokens: b.subagent ?? 0, colorClass: "bg-foreground" },
      { label: ct("usage.summarized"), tokens: b.summarized ?? 0, colorClass: "bg-faint" },
      { label: ct("usage.conversation"), tokens: b.conversation ?? 0, colorClass: "bg-muted-foreground" },
    ];
    return list.filter((r) => r.tokens > 0);
  });

  const totalBreakdown = computed(() => {
    const u = props.usage();
    const sum = rows().reduce((acc, r) => acc + r.tokens, 0);
    return Math.max(u?.[1] ?? 0, u?.[0] ?? 0, sum, 1);
  });

  const meterColor = computed(() => {
    const p = pct();
    if (p >= USAGE_BAD_PCT) return look().palette.bad;
    if (p >= USAGE_WARN_PCT) return look().palette.need;
    return look().palette.muted;
  });
  const meterTrack = computed(() => colorWithAlpha(look().palette.muted, 0.28));
  const meterSvg = computed(() => {
    const p = Math.max(0, Math.min(100, pct()));
    const color = meterColor();
    const track = meterTrack();
    if (p <= 0) {
      return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 13 13"><circle cx="6.5" cy="6.5" r="6" fill="${track}"/></svg>`;
    }
    if (p >= 100) {
      return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 13 13"><circle cx="6.5" cy="6.5" r="6" fill="${color}"/></svg>`;
    }
    const rad = (p / 100) * Math.PI * 2 - Math.PI / 2;
    const x = (6.5 + 6 * Math.cos(rad)).toFixed(2);
    const y = (6.5 + 6 * Math.sin(rad)).toFixed(2);
    const largeArc = p > 50 ? 1 : 0;
    return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 13 13"><circle cx="6.5" cy="6.5" r="6" fill="${track}"/><path d="M6.5 6.5 L6.5 0.5 A6 6 0 ${largeArc} 1 ${x} ${y} Z" fill="${color}"/></svg>`;
  });

  return (
    <If when={props.compacting() || props.usage() != null}>
      <SmeltPopover
        open={open()}
        onOpenChange={({ open: next }: any) => open.set(Boolean(next))}
        placement="top"
        align="end"
        offset={8}
        popupClass="rounded-xl border border-border bg-popover p-3 shadow-md"
        popupStyle={{ width: 280 }}
        trigger={
          <SmeltButton
            variant="quiet"
            size="sm"
            selected={open()}
            tooltip={`${ct("usage.title")} ${pct()}%`}
            accessibilityLabel={`${ct("usage.title")} ${pct()}%`}
            shape="pill"
          >
            <View style={{ flexDirection: "row", alignItems: "center", gap: 5 }}>
              <If
                when={props.compacting()}
                else={
                  // 用量饼：灰底圆上按比例填一块扇形，平时只画它，具体数字在悬停提示里
                  <SmeltVector markup={meterSvg()} width={13} height={13} />
                }
              >
                <SmeltIcon
                  spin={props.visible ? props.visible() : true}
                  size={12}
                  color={look().palette.muted}
                />
              </If>
              {/* 快满了才把百分比写出来；压缩中写「压缩中」 */}
              <If when={props.compacting() || pct() >= USAGE_WARN_PCT}>
                <Text
                  class="text-(length:--type-text-xsmall)"
                  style={{
                    color: props.compacting() ? look().palette.muted : meterColor(),
                  }}
                >
                  {props.compacting() ? ct("usage.compacting") : `${pct()}%`}
                </Text>
              </If>
            </View>
          </SmeltButton>
        }
      >
        <View style={{ gap: 10 }}>
          <View style={{ flexDirection: "row", justifyContent: "space-between", alignItems: "center" }}>
            <Text
              class="text-(length:--type-ui) font-[530] text-foreground"
            >
              {ct("usage.title")}
            </Text>
            <If when={props.usage() != null}>
              <Text class="text-(length:--type-text-xsmall) text-muted-foreground">
                {`${compactTokenCount(props.usage()![0])} / ${compactTokenCount(props.usage()![1])}`}
              </Text>
            </If>
          </View>

          {/* 分类占比进度条 */}
          <View
            class="rounded-full bg-soft"
            style={{
              width: "100%",
              height: 6,
              flexDirection: "row",
              overflow: "hidden",
              gap: 1,
            }}
          >
            <If
              when={rows().length > 0}
              else={
                <View
                  class="rounded-full"
                  style={{ width: `${pct()}%`, height: "100%", backgroundColor: meterColor() }}
                />
              }
            >
              <Each of={rows()}>
                {(row) => (
                  <View
                    class={row().colorClass}
                    style={{
                      width: `${Math.max(1.5, (row().tokens / totalBreakdown()) * 100)}%`,
                      height: "100%",
                    }}
                  />
                )}
              </Each>
            </If>
          </View>

          <If when={rows().length > 0}>
            <View style={{ gap: 5 }}>
              <Each of={rows()}>
                {(row) => (
                  <View style={{ flexDirection: "row", justifyContent: "space-between", alignItems: "center" }}>
                    <View style={{ flexDirection: "row", alignItems: "center", gap: 6 }}>
                      <View
                        class={`rounded-full ${row().colorClass}`}
                        style={{ width: 6, height: 6 }}
                      />
                      <Text class="text-(length:--type-text-xsmall) text-muted-foreground">
                        {row().label}
                      </Text>
                    </View>
                    <Text
                      class="text-(length:--type-text-xsmall) font-mono text-foreground"
                    >
                      {compactTokenCount(row().tokens)}
                    </Text>
                  </View>
                )}
              </Each>
            </View>
          </If>

          <If when={props.supportsCompaction()}>
            <View class="border-t border-t-border" style={{ paddingTop: 8 }}>
              <SmeltButton
                fill
                size="sm"
                disabled={props.compactDisabled ? props.compactDisabled() : props.compacting()}
                label={props.compacting() ? ct("usage.compacting") : ct("usage.compact")}
                onPress={() => {
                  open.set(false);
                  props.onCompact();
                }}
              />
            </View>
          </If>
        </View>
      </SmeltPopover>
    </If>
  );
}
