// 输入框上方的交互卡片：权限审批卡、Elicitation 提问表单卡、记忆变更审核卡。
import { computed, Scroll, signal, Text, View } from "nsh";
import {
  call,
  openUrl,
  SmeltButton,
  SmeltDisclosure,
  SmeltDisclosureChevron,
  SmeltIcon,
  SmeltInput,
  SmeltRow,
  SmeltTooltip,
  theme,
} from "smelt/sdk";
import { ct } from "./i18n.ts";

function isAllowPermissionKind(kind: unknown): boolean {
  return (
    kind === "AllowOnce" ||
    kind === "AllowAlways" ||
    kind === "allow_once" ||
    kind === "allow_always"
  );
}

function elicitFieldOptions(field: any): { options: any[]; multi: boolean } | null {
  const k = field?.kind;
  if (!k || typeof k !== "object") return null;
  if (Array.isArray(k.Select)) return { options: k.Select, multi: false };
  if (Array.isArray(k.MultiSelect)) return { options: k.MultiSelect, multi: true };
  return null;
}

function elicitOptionDisplayLabel(opt: any): string {
  if (opt?.flag === true) return ct("choice.yes");
  if (opt?.flag === false) return ct("choice.no");
  return String(opt?.label ?? "");
}

export function PermissionTray(props: {
  permissions: () => any[];
  submitting: () => boolean;
  onSelect: (toolCallId: string, optionId: string) => void;
}) {
  const look = theme;
  const first = computed(() => props.permissions()[0] ?? null);
  const remaining = computed(() => Math.max(0, props.permissions().length - 1));
  const details = computed(() => first()?.details ?? null);

  const title = computed(() => {
    const d = details();
    if (!d || typeof d !== "object") return ct("approval.title");
    if (d.kind === "command") return ct("approval.kind.command");
    if (d.kind === "file_change") return ct("approval.kind.file_change");
    if (d.kind === "permissions") return ct("approval.kind.permissions");
    return ct("approval.title");
  });

  const primaryIndex = computed(() => {
    const opts: any[] = first()?.options ?? [];
    const ix = opts.findIndex((o) => isAllowPermissionKind(o?.kind));
    return ix >= 0 ? ix : 0;
  });

  return (
    <If when={first() != null}>
      <View
        class="border-b border-b-border"
        style={{
          width: "100%",
          paddingHorizontal: 18,
          paddingTop: 14,
          paddingBottom: 12,
          gap: 10,
        }}
      >
        <View style={{ flexDirection: "row", alignItems: "center", gap: 8 }}>
          <View class="rounded-full bg-need" style={{ width: 7, height: 7 }} />
          <Text
            class="text-(length:--type-ui) font-[530] text-foreground"
          >
            {title()}
          </Text>
          <Text class="flex-1 text-(length:--type-text-xsmall) text-muted-foreground">
            {ct("approval.waiting")}
          </Text>
          <If when={remaining() > 0}>
            <Text class="text-(length:--type-text-xsmall) text-muted-foreground">
              {ct("approval.remaining", { count: remaining() })}
            </Text>
          </If>
        </View>

        <Scroll style={{ maxHeight: 160, paddingLeft: 15 }}>
          <View style={{ gap: 6 }}>
            <If when={details()?.kind === "command"}>
              <View class="px-3 py-2 rounded-lg border border-border bg-sidebar">
                <Text
                  class="font-mono text-foreground text-(length:--type-text-xsmall)"
                >
                  {details()?.command ?? ""}
                </Text>
              </View>
              <If when={Boolean(details()?.reason)}>
                <Text class="text-(length:--type-text-xsmall) text-muted-foreground">
                  {details()?.reason ?? ""}
                </Text>
              </If>
              <If when={Boolean(details()?.cwd)}>
                <Text
                  class="text-(length:--type-text-xsmall) font-mono text-faint"
                >
                  {ct("approval.cwd", { path: details()?.cwd ?? "" })}
                </Text>
              </If>
            </If>
            <If when={details()?.kind === "file_change"}>
              <Text class="text-(length:--type-text-xsmall) text-muted-foreground">
                {details()?.reason ?? first()?.question ?? ""}
              </Text>
              <If when={Boolean(details()?.grant_root)}>
                <Text
                  class="text-(length:--type-text-xsmall) font-mono text-faint"
                >
                  {ct("approval.root", { path: details()?.grant_root ?? "" })}
                </Text>
              </If>
            </If>
            <If when={details()?.kind === "permissions"}>
              <Text class="text-(length:--type-text-xsmall) text-muted-foreground">
                {details()?.summary ?? ""}
              </Text>
            </If>
            <If when={!details() || details()?.kind === "generic" || !details()?.kind}>
              <Text class="text-(length:--type-text-xsmall) text-muted-foreground">
                {first()?.question ?? ""}
              </Text>
            </If>
          </View>
        </Scroll>

        <If
          when={!props.submitting()}
          else={
            <View style={{ paddingLeft: 16, paddingVertical: 4 }}>
              <Text class="text-(length:--type-text-small) leading-(--leading-text-small) text-muted-foreground">
                {ct("status.working")}
              </Text>
            </View>
          }
        >
          <View style={{ paddingLeft: 12, gap: 3 }}>
            <Each of={first()?.options ?? []} key="index">
              {(opt, idx) => {
                const isPrimary = computed(() => idx() === primaryIndex());
                return (
                  <SmeltRow
                    selected={isPrimary()}
                    onPress={() => {
                      const p = first();
                      if (p) props.onSelect(p.tool_call_id, opt().option_id);
                    }}
                    style={{ height: 32, paddingHorizontal: 10, gap: 8 }}
                  >
                    <Text
                      class="text-(length:--type-ui) text-foreground"
                      style={{
                        flex: 1,
                        minWidth: 0,
                        fontWeight: isPrimary() ? 530 : 440,
                        numberOfLines: 1,
                      }}
                    >
                      {opt().name}
                    </Text>
                    <If when={isPrimary()}>
                      <Text class="text-(length:--type-text-xsmall) text-faint">
                        ⌘⏎
                      </Text>
                    </If>
                  </SmeltRow>
                );
              }}
            </Each>
          </View>
        </If>
      </View>
    </If>
  );
}

export function ElicitationCard(props: {
  elicitation: () => any | null;
  onChoose: (fieldIx: number, optIx: number) => void;
  onText: (fieldIx: number, value: string) => void;
  onSubmit: () => void;
  onDismiss: () => void;
}) {
  const look = theme;
  const item = () => props.elicitation();

  // 每次改动都会回来一份新快照、新对象：按对象认行会整卡重建，输入框随之丢焦点。
  // 卡按 id 认（换卡才重建），字段、选项按位置认。
  return (
    <Each of={item() ? [String(item()?.id ?? "")] : []}>
      {() => {
        // 几道题一次只出一道：答完一道再出下一道，最后一道交卷。
        const fields = computed<any[]>(() => item()?.fields ?? []);
        const total = computed(() => fields().length);
        const multi = computed(() => total() > 1);
        const step = signal(0);
        const current = computed(() => Math.min(step(), Math.max(0, total() - 1)));
        const isLast = computed(() => current() >= total() - 1);
        // 输入以本地为准，快照只给初值（重连后恢复）：回传有延迟，绑快照会把还没回来的字冲掉。
        const tv0 = item()?.text_values ?? {};
        const texts = signal<Record<number, string>>(
          Object.fromEntries(
            fields().map((_, ix) => [ix, String(tv0[String(ix)] ?? tv0[ix] ?? "")]),
          ),
        );
        const chosenOf = (ix: number): number[] => {
          const chosen = item()?.chosen ?? {};
          const arr = chosen[String(ix)] ?? chosen[ix];
          return Array.isArray(arr) ? arr : [];
        };
        const answered = (ix: number): boolean =>
          chosenOf(ix).length > 0 || (texts()[ix] ?? "").trim().length > 0;
        const canAdvance = computed(() => {
          const f = fields()[current()];
          if (!f?.required) return true;
          if (f?.kind?.ExternalUrl != null) return true;
          return answered(current());
        });
        const canSubmit = computed(() =>
          fields().every(
            (f, ix) => !f?.required || f?.kind?.ExternalUrl != null || answered(ix),
          ),
        );
        const next = () => {
          if (!isLast()) step.set(current() + 1);
        };
        return (
          <View
            class="border-b border-b-border"
            style={{
              width: "100%",
              paddingHorizontal: 18,
              paddingTop: 14,
              paddingBottom: 12,
              gap: 10,
            }}
          >
            <View style={{ flexDirection: "row", alignItems: "center", gap: 8 }}>
              <View class="rounded-full bg-need" style={{ width: 7, height: 7 }} />
              <Text class="flex-1 text-(length:--type-ui) font-[530] text-foreground">
                {item()?.message || ct("elicit.title")}
              </Text>
              <If when={multi()}>
                <Text class="text-(length:--type-text-xsmall) text-muted-foreground">
                  {ct("elicit.progress", { current: current() + 1, total: total() })}
                </Text>
              </If>
              <SmeltButton variant="quiet" size="sm" label={ct("elicit.skip")} onPress={props.onDismiss} />
            </View>

            <If when={multi()}>
              <View style={{ flexDirection: "row", gap: 4, paddingLeft: 15 }}>
                <Each of={fields()} key="index">
                  {(_f, ix) => (
                    // 细条太矮不好点：外层给点击区和手型光标，内层是看得见的条，悬停加粗。
                    <View
                      role="button"
                      class="group"
                      tooltip={
                        <SmeltTooltip>
                          <Text class="text-xs text-foreground">
                            {`${ix() + 1}. ${fields()[ix()]?.title || fields()[ix()]?.key || ""}`}
                          </Text>
                        </SmeltTooltip>
                      }
                      onPress={() => step.set(ix())}
                      // 定高：悬停时条从 3 变 5 只在格子里长，不把整张卡撑高。
                      style={{ flex: 1, height: 13, cursor: "pointer", justifyContent: "center" }}
                    >
                      <View
                        class={
                          ix() === current()
                            ? "rounded-full bg-need h-[3px] group-hover:h-[5px]"
                            : answered(ix())
                              ? "rounded-full bg-muted-foreground h-[3px] group-hover:h-[5px]"
                              : "rounded-full bg-border h-[3px] group-hover:h-[5px] group-hover:bg-muted-foreground"
                        }
                      />
                    </View>
                  )}
                </Each>
              </View>
            </If>

            <Scroll style={{ maxHeight: 260 }}>
              <View style={{ gap: 10, paddingLeft: 14 }}>
                <Each of={fields()} key="index">
                  {(field, fieldIdx) => {
                    const optGroup = computed(() => elicitFieldOptions(field()));
                    const isTextKind = computed(() => Boolean(field()?.kind?.Text));
                    const externalUrl = computed(() =>
                      typeof field()?.kind?.ExternalUrl === "string" ? field().kind.ExternalUrl : null,
                    );
                    const chosenList = computed(() => chosenOf(fieldIdx()));
                    return (
                      <If when={fieldIdx() === current()}>
                        <View style={{ gap: 6 }}>
                          <If when={Boolean(field().title || field().key)}>
                            <Text class="text-(length:--type-ui) text-foreground">
                              {field().title || field().key}
                            </Text>
                          </If>
                          <If when={externalUrl() != null}>
                            <SmeltButton
                              variant="quiet"
                              size="sm"
                              icon="icons/external-link.svg"
                              label={externalUrl() ?? ""}
                              onPress={() => {
                                const u = externalUrl();
                                if (u) void openUrl(u);
                              }}
                            />
                          </If>
                          <If when={optGroup() != null}>
                            <View style={{ gap: 3 }}>
                              <Each of={optGroup()?.options ?? []} key="index">
                                {(opt, optIdx) => {
                                  const selected = computed(() => chosenList().includes(optIdx()));
                                  return (
                                    <SmeltRow
                                      selected={selected()}
                                      onPress={() => {
                                        props.onChoose(fieldIdx(), optIdx());
                                        // 单选点了就算答完，直接翻到下一道；最后一道留给「提交」。
                                        if (multi() && !optGroup()?.multi) next();
                                      }}
                                      style={{
                                        flexDirection: "column",
                                        alignItems: "flex-start",
                                        paddingHorizontal: 10,
                                        paddingVertical: 6,
                                        gap: 2,
                                      }}
                                    >
                                      <Text class="text-(length:--type-ui) text-foreground">
                                        {elicitOptionDisplayLabel(opt())}
                                      </Text>
                                      <If when={Boolean(opt().description)}>
                                        <Text class="text-(length:--type-text-xsmall) text-muted-foreground">
                                          {opt().description}
                                        </Text>
                                      </If>
                                    </SmeltRow>
                                  );
                                }}
                              </Each>
                            </View>
                          </If>
                          <If when={isTextKind() || Boolean(field().allow_custom_input)}>
                            <SmeltInput
                              multiline={!field()?.kind?.Text?.secret}
                              class="w-full min-h-16 max-h-40"
                              value={texts()[fieldIdx()] ?? ""}
                              placeholder={ct("elicit.custom_placeholder")}
                              masked={Boolean(field()?.kind?.Text?.secret)}
                              onChange={({ value }) => {
                                texts.set({ ...texts(), [fieldIdx()]: value });
                                props.onText(fieldIdx(), value);
                              }}
                            />
                          </If>
                        </View>
                      </If>
                    );
                  }}
                </Each>
              </View>
            </Scroll>

            <View style={{ flexDirection: "row", justifyContent: "flex-end", gap: 8 }}>
              <If when={multi() && current() > 0}>
                <SmeltButton
                  variant="quiet"
                  size="sm"
                  label={ct("elicit.prev")}
                  onPress={() => step.set(current() - 1)}
                />
              </If>
              <If
                when={multi() && !isLast()}
                else={
                  <SmeltButton
                    variant="primary"
                    size="sm"
                    label={ct("elicit.submit")}
                    disabled={!canSubmit()}
                    onPress={props.onSubmit}
                  />
                }
              >
                <SmeltButton
                  variant="primary"
                  size="sm"
                  label={ct("elicit.next")}
                  disabled={!canAdvance()}
                  onPress={next}
                />
              </If>
            </View>
          </View>
        );
      }}
    </Each>
  );
}

export function MemoryChangesCard(props: {
  machine: () => string | null;
  changes: () => any | null;
  onOpenAgentMemory?: (agentId: string) => void;
}) {
  const look = theme;
  const dismissedId = signal<number | null>(null);
  const expandedKey = signal<string | null>(null);
  const deleteArmedKey = signal<string | null>(null);
  const busyKey = signal<string | null>(null);
  const errorMsg = signal<string | null>(null);

  const visible = computed(() => {
    const ch = props.changes();
    if (!ch || !Array.isArray(ch.entries) || ch.entries.length === 0) return null;
    if (ch.id != null && dismissedId() === ch.id) return null;
    return ch;
  });

  const runAction = async (kind: "approve" | "delete", entry: any) => {
    const ch = visible();
    if (!ch) return;
    const key = `${entry.layer}:${entry.file_name}`;
    busyKey.set(key);
    errorMsg.set(null);
    try {
      const method = kind === "approve" ? "agent.memory.approve" : "agent.memory.delete";
      await call(props.machine(), method, {
        agent_id: ch.agent_id,
        layer: entry.layer,
        file_name: entry.file_name,
      });
      deleteArmedKey.set(null);
    } catch (err: any) {
      errorMsg.set(err?.message ?? String(err));
    } finally {
      busyKey.set(null);
    }
  };

  return (
    <If when={visible() != null}>
      <View style={{ width: "100%", alignItems: "center", paddingHorizontal: 16, paddingTop: 8 }}>
        <View
          class="w-full rounded-2xl border border-border bg-card shadow-md"
          style={{ maxWidth: 768 }}
        >
          <View
            style={{
              flexDirection: "row",
              alignItems: "center",
              gap: 8,
              paddingLeft: 12,
              paddingRight: 6,
              paddingTop: 6,
              paddingBottom: 4,
            }}
          >
            <SmeltIcon path="icons/brain.svg" size={14} color={look().palette.muted} />
            <Text class="flex-1 text-(length:--type-text-xsmall) text-muted-foreground">
              {ct("memory.summary", { count: visible()?.entries.length ?? 0 })}
            </Text>
            <If when={Boolean(props.onOpenAgentMemory)}>
              <SmeltButton
                variant="quiet"
                size="sm"
                label={ct("memory.page")}
                onPress={() => {
                  const id = visible()?.agent_id;
                  if (id && props.onOpenAgentMemory) props.onOpenAgentMemory(id);
                }}
              />
            </If>
            <SmeltButton
              variant="quiet"
              size="sm"
              icon="icons/close.svg"
              onPress={() => {
                const id = visible()?.id;
                if (id != null) dismissedId.set(id);
              }}
            />
          </View>

          <Scroll style={{ maxHeight: 220 }}>
            <View style={{ padding: 4, gap: 2 }}>
              <Each of={visible()?.entries ?? []}>
                {(entry) => {
                  const rowKey = computed(() => `${entry().layer}:${entry().file_name}`);
                  const expanded = computed(() => expandedKey() === rowKey());
                  const armed = computed(() => deleteArmedKey() === rowKey());
                  const busy = computed(() => busyKey() === rowKey());
                  return (
                    <SmeltDisclosure
                      open={expanded() && Boolean(entry().body || entry().content)}
                      content={
                        <View style={{ paddingBottom: 6 }}>
                          <Scroll style={{ maxHeight: 140, paddingLeft: 26, paddingRight: 8 }}>
                            <Text
                              class="text-(length:--type-text-xsmall) font-mono text-muted-foreground"
                            >
                              {entry().body ?? entry().content ?? ""}
                            </Text>
                          </Scroll>
                        </View>
                      }
                    >
                      <View style={{ flexDirection: "row", alignItems: "center", gap: 6, paddingRight: 8 }}>
                        <SmeltRow
                          onPress={() => expandedKey.set(expanded() ? null : rowKey())}
                          style={{ flex: 1, gap: 6, minWidth: 0, paddingHorizontal: 8, paddingVertical: 6 }}
                        >
                          <SmeltDisclosureChevron
                            open={expanded()}
                            size={12}
                            color={look().palette.faint}
                          />
                          <View style={{ flex: 1, minWidth: 0 }}>
                            <Text
                              class="text-(length:--type-ui) leading-(--leading-ui) text-foreground"
                              style={{
                                numberOfLines: 1,
                              }}
                            >
                              {entry().description || entry().name}
                            </Text>
                            <Text class="text-(length:--type-text-xsmall) text-faint">
                              {[
                                entry().description ? entry().name : null,
                                entry().created ? ct("memory.created") : ct("memory.changed"),
                                entry().layer === "user" ? ct("memory.global") : null,
                                entry().pending_reason ? ct("memory.pending") : null,
                              ]
                                .filter(Boolean)
                                .join(" · ")}
                            </Text>
                          </View>
                        </SmeltRow>
                        <If when={Boolean(entry().pending_reason)}>
                          <SmeltButton
                            size="sm"
                            disabled={busy()}
                            label={ct("memory.approve")}
                            onPress={() => void runAction("approve", entry())}
                          />
                        </If>
                        <SmeltButton
                          variant={armed() ? "danger" : "quiet"}
                          size="sm"
                          disabled={busy()}
                          label={armed() ? ct("memory.confirm_delete") : ct("memory.delete")}
                          onPress={() => {
                            if (armed()) {
                              void runAction("delete", entry());
                            } else {
                              deleteArmedKey.set(rowKey());
                            }
                          }}
                        />
                      </View>
                    </SmeltDisclosure>
                  );
                }}
              </Each>
            </View>
          </Scroll>

          <If when={Boolean(errorMsg())}>
            <Text class="text-(length:--type-text-xsmall) text-bad" style={{ paddingHorizontal: 12, paddingBottom: 8 }}>
              {errorMsg() ?? ""}
            </Text>
          </If>
        </View>
      </View>
    </If>
  );
}
