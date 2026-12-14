// 对话消息流列表：自然时间序虚拟列表（initialScrollAtEnd + maintainVisibleContentPosition 自动粘底，
// 零 inverted 空闲唤醒）、局部流式信号、跨气泡选区、折叠过程行、差异弹窗入口、子智能体卡片与右键菜单。
import { cleanup, computed, Image, List, Scroll, type Signal, signal, Text, untracked, View } from "nsh";
import { Menu } from "nsh/desktop";
import {
  clipboardWrite,
  clipboardWriteImage,
  contextMenuItems,
  diffLineStats,
  isInterruptMarker,
  run,
  SmeltButton,
  SmeltDisclosure,
  SmeltDisclosureChevron,
  SmeltIcon,
  SmeltRow,
  theme,
} from "smelt/sdk";
import { LinkedMarkdown } from "./file_preview.tsx";
import type { EditDiffDialogState, EditFileItem } from "./edit_diff_dialog.tsx";
import { ct } from "./i18n.ts";
import {
  collectEditFilesFromTool,
  entryUserText,
  formatDuration,
  isUserEntry,
  relativePathToCwd,
  stripCodeFence,
} from "./model.js";

const MESSAGE_MENU = "smelt.conversation/message";

function imageThumbSrc(img: any): string | null {
  if (!img || typeof img !== "object") return null;
  if (typeof img.preview_uri === "string" && img.preview_uri.length > 0) return img.preview_uri;
  if (typeof img.data_b64 === "string" && img.data_b64.length > 0) {
    return `data:${img.mime || "image/png"};base64,${img.data_b64}`;
  }
  return null;
}

function clipboardImagePayload(img: any): {
  ref_id?: string | null;
  data_b64?: string | null;
  mime?: string | null;
  data_uri?: string | null;
} | null {
  if (!img || typeof img !== "object") return null;
  const ref_id = typeof img.ref_id === "string" && img.ref_id.length > 0 ? img.ref_id : null;
  const data_b64 = typeof img.data_b64 === "string" && img.data_b64.length > 0 ? img.data_b64 : null;
  const mime = typeof img.mime === "string" && img.mime.length > 0 ? img.mime : null;
  const data_uri = typeof img.preview_uri === "string" && img.preview_uri.length > 0 ? img.preview_uri : null;
  if (!ref_id && !data_b64 && !data_uri) return null;
  return { ref_id, data_b64, mime, data_uri };
}

function toDesktopMenuItems(items: any[]): any[] {
  return items.filter(Boolean).map((it: any) => {
    if (it.type === "separator") return { type: "separator" as const };
    if (Array.isArray(it.submenu)) {
      return {
        label: it.label ?? "",
        disabled: Boolean(it.disabled),
        submenu: toDesktopMenuItems(it.submenu),
      };
    }
    return {
      label: it.label ?? "",
      disabled: Boolean(it.disabled),
      onSelect: () => {
        if (it.command) {
          void run(it.command, it.args ?? null).catch(() => {});
        }
      },
    };
  });
}

function ImageThumbContextMenu(props: {
  img: () => any;
  onPreview: (img: any) => void;
  children: any;
}) {
  return (
    <View
      onContextMenu={(e: any) => {
        const img = props.img();
        const at = e?.pagePosition ? { x: e.pagePosition.x, y: e.pagePosition.y } : undefined;
        void Menu.popup(
          [
            {
              label: ct("action.copy_image"),
              onSelect: () => {
                const payload = clipboardImagePayload(img);
                if (payload) void clipboardWriteImage(payload).catch(() => {});
              },
            },
            {
              label: ct("image.preview"),
              onSelect: () => props.onPreview(img),
            },
          ],
          at,
        );
      }}
    >
      {props.children}
    </View>
  );
}

function toolIconFor(kind: string): string {
  switch (kind) {
    case "read":
      return "icons/file.svg";
    case "search":
      return "icons/search.svg";
    case "edit":
    case "delete":
    case "move":
      return "icons/pencil.svg";
    case "execute":
      return "icons/terminal.svg";
    case "fetch":
      return "icons/globe.svg";
    case "collaborate":
      return "icons/bot.svg";
    default:
      return "icons/wrench.svg";
  }
}

function summarizeTally(tally: any): string {
  if (!tally || tally.total === 0) return ct("process.working");
  const parts: string[] = [];
  if (tally.reads > 0) parts.push(ct("process.reads", { count: tally.reads }));
  if (tally.searches > 0) parts.push(ct("process.searches", { count: tally.searches }));
  if (tally.edits > 0) parts.push(ct("process.edits", { count: tally.edits }));
  if (tally.commands > 0) parts.push(ct("process.commands", { count: tally.commands }));
  if (tally.web > 0) parts.push(ct("process.web", { count: tally.web }));
  if (tally.subagents > 0) parts.push(ct("process.subagents", { count: tally.subagents }));
  if (parts.length === 0) return ct("process.steps", { count: tally.total });
  return parts.join(" · ");
}

function formatNewSessionTime(atMs: number): string {
  try {
    const d = new Date(atMs);
    const pad = (n: number) => String(n).padStart(2, "0");
    return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
  } catch {
    return "";
  }
}

function turnHintMessage(hint: string | null | undefined): string {
  if (!hint) return "";
  switch (hint) {
    case "no_api_key":
      return ct("turn_hint.no_api_key");
    case "api_key_rejected":
      return ct("turn_hint.api_key_rejected");
    case "connection_refused":
      return ct("turn_hint.connection_refused");
    case "rate_limited":
      return ct("turn_hint.rate_limited");
    default:
      return "";
  }
}

function statusLabel(status: string): string {
  switch (status) {
    case "completed":
      return ct("status.completed");
    case "failed":
      return ct("status.failed");
    case "stopped":
      return ct("status.stopped");
    case "timed_out":
      return ct("status.timed_out");
    case "running":
      return ct("status.running");
    case "interrupted":
      return ct("status.interrupted");
    default:
      return status;
  }
}

function DiffFileChips(props: {
  files: () => EditFileItem[];
  cwd: () => string | null;
  machine: () => string | null;
  onOpenDiff: (state: EditDiffDialogState) => void;
}) {
  const look = theme;
  return (
    <If when={props.files().length > 0}>
      <View style={{ flexDirection: "row", flexWrap: "wrap", gap: 6, paddingTop: 4 }}>
        <Each of={props.files()}>
          {(file, idx) => (
            <SmeltButton
              size="sm"
              icon="icons/file.svg"
              accessibilityLabel={file().label}
              onPress={() =>
                props.onOpenDiff({
                  files: props.files(),
                  selected: idx(),
                  cwd: props.cwd(),
                  machine: props.machine(),
                })
              }
            >
              <Text
                class="text-(length:--type-text-xsmall) font-mono text-foreground"
                style={{
                  numberOfLines: 1,
                }}
              >
                {file().label}
              </Text>
              <If when={file().added > 0}>
                <Text class="text-(length:--type-text-xsmall) text-ok">
                  +{file().added}
                </Text>
              </If>
              <If when={file().removed > 0}>
                <Text class="text-(length:--type-text-xsmall) text-bad">
                  -{file().removed}
                </Text>
              </If>
            </SmeltButton>
          )}
        </Each>
      </View>
    </If>
  );
}

function MessageContextWrapper(props: {
  machine: () => string | null;
  sessionId: () => string;
  role: "user" | "assistant";
  globalIndex: () => number;
  selectedText: () => string;
  copyText: () => string;
  copyImage?: () => any | null;
  canFork: () => boolean;
  canEditResend: () => boolean;
  onFork: () => void;
  onEditResend: () => void;
  children: any;
}) {
  // 用原生 onContextMenu + Menu.popup 代替 <ContextMenu>：后者在触发器上挂了 Touch 手势，
  // 会把外层 <View selectable> 的跨段/跨气泡拖选截断成单段。
  let menuSeq = 0;

  const openMenu = (e: any) => {
    const seq = ++menuSeq;
    const at = e?.pagePosition ? { x: e.pagePosition.x, y: e.pagePosition.y } : undefined;
    const selected = props.selectedText();
    const fullText = props.copyText();
    const textToCopy = selected.trim().length > 0 ? selected : fullText;
    const img = props.copyImage?.() ?? null;
    const canFork = props.canFork();
    const canEditResend = props.canEditResend();
    const machine = props.machine();
    const sessionId = props.sessionId();
    const entryIndex = props.globalIndex();

    void contextMenuItems(MESSAGE_MENU, machine, {
      machine,
      session_id: sessionId,
      role: props.role,
      entry_index: entryIndex,
      text: textToCopy,
    })
      .catch(() => [])
      .then((raw) => {
        if (seq !== menuSeq) return;
        const items: any[] = [];
        if (textToCopy.trim().length > 0) {
          items.push({
            label: ct("action.copy"),
            onSelect: () => {
              void clipboardWrite(textToCopy).catch(() => {});
            },
          });
        } else if (img != null) {
          items.push({
            label: ct("action.copy_image"),
            onSelect: () => {
              const payload = clipboardImagePayload(img);
              if (payload) void clipboardWriteImage(payload).catch(() => {});
            },
          });
        }
        if (canFork) {
          items.push({
            label: ct("action.fork"),
            onSelect: props.onFork,
          });
        }
        if (canEditResend) {
          items.push({
            label: ct("action.edit_resend"),
            onSelect: props.onEditResend,
          });
        }
        const extra = Array.isArray(raw) ? toDesktopMenuItems(raw) : [];
        if (extra.length > 0) {
          if (items.length > 0) items.push({ type: "separator" });
          items.push(...extra);
        }
        if (items.length > 0) {
          void Menu.popup(items, at);
        }
      });
  };

  return <View onContextMenu={openMenu}>{props.children}</View>;
}

function ToolCallRow(props: {
  tc: () => any;
  visible: () => boolean;
  cwd: () => string | null;
  machine: () => string | null;
  liveSubagents: () => any[];
  expandedTools: () => Set<string>;
  onToggleTool: (id: string) => void;
  onOpenDiff: (state: EditDiffDialogState) => void;
  onPreviewImage: (img: any) => void;
  onInspectSubagent: (sub: { id: string; title: string }) => void;
  onOpenConversation?: (sid: string) => void;
}) {
  const look = theme;
  const tc = () => props.tc();

  // 1. Pi session_send / session_spawn 事件行
  const peer = computed(() => tc()?.peer ?? null);
  // 2. Pi smelt_ask_user 问答事件行
  const asked = computed(() => tc()?.asked ?? null);
  // 3. 普通工具或子智能体派发
  const editFiles = computed(() => collectEditFilesFromTool(tc(), diffPartStats));
  const textOutputs = computed(() =>
    (tc()?.output ?? [])
      .map((part: any) => {
        if (part && typeof part === "object") {
          if (typeof part.Text === "string") return { kind: "text", text: part.Text };
          if (part.Terminal) {
            return {
              kind: "terminal",
              text: part.Terminal.output ?? "",
              exitCode: part.Terminal.exit_code,
              truncated: Boolean(part.Terminal.truncated),
            };
          }
        }
        return null;
      })
      .filter(Boolean),
  );
  const imageOutputs = computed(() =>
    (tc()?.output ?? [])
      .map((part: any) => (part && typeof part === "object" && part.Image ? part.Image : null))
      .filter(Boolean),
  );
  const hasDetails = computed(
    () =>
      textOutputs().length > 0 ||
      imageOutputs().length > 0 ||
      (tc()?.children?.length ?? 0) > 0,
  );
  const expanded = computed(() => props.expandedTools().has(String(tc()?.id ?? "")));
  const running = computed(() => tc()?.status === "in_progress" || tc()?.status === "pending");
  const failed = computed(() => tc()?.status === "failed");

  const headerStyle = { minHeight: 26, paddingHorizontal: 8, paddingVertical: 4, gap: 8 };
  const header = () => (
    <>
      <If
        when={running()}
        else={
          <SmeltIcon
            path={toolIconFor(tc()?.kind)}
            size={13}
            color={failed() ? look().palette.bad : look().palette.muted}
          />
        }
      >
        <SmeltIcon spin={props.visible()} size={12} color={look().palette.muted} />
      </If>
      <Text
        class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall)"
        style={{
          flex: 1,
          minWidth: 0,
          color: failed() ? look().palette.bad : look().palette.muted,
          numberOfLines: 1,
        }}
      >
        {relativePathToCwd(String(tc()?.title ?? ""), props.cwd())}
      </Text>
      <If when={failed()}>
        <Text class="text-(length:--type-text-xsmall) text-bad">
          {ct("status.failed")}
        </Text>
      </If>
    </>
  );

  return (
    <If
      when={peer() == null && asked() == null}
      else={
        <If
          when={peer() != null}
          else={
            /* smelt_ask_user 问答行 */
            <View
              class="bg-card rounded-(--radius-md) border border-border"
              style={{
                paddingHorizontal: 10,
                paddingVertical: 8,
                gap: 4,
              }}
            >
              <View style={{ flexDirection: "row", alignItems: "center", gap: 6 }}>
                <SmeltIcon path="icons/info.svg" size={13} color={look().palette.muted} />
                <Text class="text-(length:--type-text-xsmall) text-muted-foreground">
                  {asked()?.skipped
                    ? ct("asked.skipped")
                    : (asked()?.answers?.length ?? 0) === 0
                      ? ct("asked.waiting")
                      : tc()?.title || ct("elicit.title")}
                </Text>
              </View>
              <Each of={asked()?.answers ?? []}>
                {(ans) => (
                  <View style={{ paddingLeft: 18, gap: 2 }}>
                    <Text class="text-(length:--type-text-xsmall) text-faint">
                      {ans().question}
                    </Text>
                    <If when={(ans().answer?.length ?? 0) > 0}>
                      <Text class="text-(length:--type-text-small) leading-(--leading-text-small) text-foreground">
                        {(ans().answer ?? []).join(", ")}
                      </Text>
                    </If>
                  </View>
                )}
              </Each>
            </View>
          }
        >
          {/* session_send / session_spawn 同伴消息行 */}
          <SmeltRow
            onPress={() => {
              const target = peer()?.toId ?? peer()?.to_id;
              if (target && props.onOpenConversation) props.onOpenConversation(target);
            }}
            class={`flex-col items-stretch rounded-(--radius-md) border bg-card hover:bg-accent ${
              peer()?.error ? "border-bad" : "border-border"
            }`}
            style={{
              paddingHorizontal: 10,
              paddingVertical: 6,
              gap: 3,
            }}
          >
            <View style={{ flexDirection: "row", alignItems: "center", gap: 6 }}>
              <SmeltIcon
                path={peer()?.spawned ? "icons/git-branch.svg" : "icons/arrow-right.svg"}
                size={12}
                color={peer()?.error ? look().palette.bad : look().palette.muted}
              />
              <Text class="text-(length:--type-text-xsmall) text-foreground">
                {ct(peer()?.spawned ? "peer.spawned" : "peer.sent", {
                  to: peer()?.toTitle || peer()?.to_title || peer()?.toId || peer()?.to_id || "",
                })}
              </Text>
            </View>
            <If when={Boolean(peer()?.text)}>
              <Text
                class="text-(length:--type-text-xsmall) text-muted-foreground"
                style={{
                  paddingLeft: 18,
                  numberOfLines: 2,
                }}
              >
                {peer()?.text ?? ""}
              </Text>
            </If>
            <If when={Boolean(peer()?.error)}>
              <Text class="text-(length:--type-text-xsmall) text-bad" style={{ paddingLeft: 18 }}>
                {peer()?.error ?? ""}
              </Text>
            </If>
          </SmeltRow>
        </If>
      }
    >
      {/* 展开后的文本 / 终端 / 图片 / 嵌套子条目 */}
      <SmeltDisclosure
        open={expanded()}
        style={{ width: "100%" }}
        content={
          <View style={{ paddingLeft: 22, paddingTop: 8, gap: 6 }}>
            <Each of={textOutputs()}>
              {(part: () => any) => (
                <View
                  class="border border-border bg-sidebar p-2.5 gap-1 rounded-(--radius-xl)"
                >
                  <Scroll style={{ maxHeight: 220 }}>
                    <Text
                      class="font-mono text-muted-foreground text-(length:--type-text-xsmall) leading-(--leading-text-xsmall)"
                    >
                      {stripCodeFence(part().text) || ct("tool.no_output")}
                    </Text>
                  </Scroll>
                  <If when={part().kind === "terminal" && (part().truncated || (part().exitCode != null && part().exitCode !== 0))}>
                    <View style={{ flexDirection: "row", gap: 8 }}>
                      <If when={Boolean(part().truncated)}>
                        <Text class="text-(length:--type-text-xsmall) text-faint">
                          {ct("tool.truncated")}
                        </Text>
                      </If>
                      <If when={part().exitCode != null && part().exitCode !== 0}>
                        <Text class="text-(length:--type-text-xsmall) text-bad">
                          {ct("tool.exit_code", { code: part().exitCode })}
                        </Text>
                      </If>
                    </View>
                  </If>
                </View>
              )}
            </Each>

            <If when={imageOutputs().length > 0}>
              <View style={{ flexDirection: "row", flexWrap: "wrap", gap: 8 }}>
                <Each of={imageOutputs()}>
                  {(img) => {
                    const src = computed(() => imageThumbSrc(img()));
                    return (
                      <If when={src() != null}>
                        <ImageThumbContextMenu img={img} onPreview={props.onPreviewImage}>
                          <View
                            class="bg-card rounded-(--radius-md) border border-border"
                            style={{
                              overflow: "hidden",
                            }}
                          >
                            <SmeltRow rounded={false} onPress={() => props.onPreviewImage(img())}>
                              <Image
                                src={src()!}
                                style={{ width: 120, height: 84, objectFit: "contain" }}
                              />
                            </SmeltRow>
                          </View>
                        </ImageThumbContextMenu>
                      </If>
                    );
                  }}
                </Each>
              </View>
            </If>

            <If when={(tc()?.children?.length ?? 0) > 0}>
              <View
                class="border-l-border"
                style={{
                  borderLeftWidth: 2,
                  paddingLeft: 10,
                  gap: 4,
                }}
              >
                <Each of={tc()?.children ?? []}>
                  {(child) => (
                    <View>
                      <If when={Boolean(child()?.Assistant)}>
                        <LinkedMarkdown
                          markdown={child().Assistant.text ?? ""}
                          cwd={props.cwd()}
                          machine={props.machine()}
                          styles={
                            child().Assistant.thought
                              ? { root: { color: look().palette.muted, fontSize: look().type.text_xsmall.size, lineHeight: look().type.text_xsmall.line_height } }
                              : undefined
                          }
                        />
                      </If>
                      <If when={Boolean(child()?.ToolCall)}>
                        <Text class="text-(length:--type-text-xsmall) text-muted-foreground">
                          · {child().ToolCall.title}
                        </Text>
                      </If>
                    </View>
                  )}
                </Each>
              </View>
            </If>
          </View>
        }
      >
        <View style={{ width: "100%", gap: 4 }}>
          {/* 有详情才能点开；没有就是一行说明，不响应悬停 */}
          <If
            when={hasDetails()}
            else={
              <View class="flex-row items-center" style={headerStyle}>
                {header()}
              </View>
            }
          >
            <SmeltRow onPress={() => props.onToggleTool(String(tc()?.id ?? ""))} style={headerStyle}>
              {header()}
              <SmeltDisclosureChevron open={expanded()} size={12} color={look().palette.faint} />
            </SmeltRow>
          </If>

          {/* 改动文件差异胶囊 */}
          <If when={editFiles().length > 0}>
            <View style={{ paddingLeft: 22 }}>
              <DiffFileChips
                files={editFiles}
                cwd={props.cwd}
                machine={props.machine}
                onOpenDiff={props.onOpenDiff}
              />
            </View>
          </If>

          {/* Pi 子智能体派发卡片 */}
          <If when={(tc()?.subagents?.length ?? 0) > 0}>
            <View style={{ paddingLeft: 22, gap: 4, paddingTop: 2 }}>
              <Each of={tc()?.subagents ?? []}>
                {(runItem) => {
                  const liveMatch = computed(() =>
                    props.liveSubagents().find((s: any) => s.id === runItem().id) ?? null,
                  );
                  const status = computed(() => liveMatch()?.status ?? runItem().status ?? "completed");
                  const isRunning = computed(() => status() === "running" || status() === "pending");
                  return (
                    <SmeltRow
                      onPress={() =>
                        props.onInspectSubagent({
                          id: runItem().id,
                          title: runItem().title || runItem().id,
                        })
                      }
                      class="rounded-(--radius-md) border border-border bg-card hover:bg-accent"
                      style={{
                        paddingHorizontal: 10,
                        paddingVertical: 6,
                        gap: 8,
                      }}
                    >
                      <If
                        when={isRunning()}
                        else={<SmeltIcon path="icons/bot.svg" size={13} color={look().palette.muted} />}
                      >
                        <SmeltIcon spin={props.visible()} size={12} color={look().palette.muted} />
                      </If>
                      <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
                        <Text class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) text-foreground" style={{ numberOfLines: 1 }}>
                          {runItem().title || runItem().id}
                        </Text>
                        <If when={Boolean(liveMatch()?.lastActivity)}>
                          <Text class="text-(length:--type-text-xsmall) text-faint" style={{ numberOfLines: 1 }}>
                            {liveMatch()?.lastActivity ?? ""}
                          </Text>
                        </If>
                      </View>
                      <Text
                        class="text-(length:--type-text-xsmall)"
                        style={{
                          color:
                            status() === "failed"
                              ? look().palette.bad
                              : isRunning()
                                ? look().palette.muted
                                : look().palette.faint,
                        }}
                      >
                        {statusLabel(status())}
                      </Text>
                    </SmeltRow>
                  );
                }}
              </Each>
            </View>
          </If>
        </View>
      </SmeltDisclosure>
    </If>
  );
}

/**
 * 一处改动的增删行数，按 `Diff` 对象缓存：显示行每次重建都会把窗口里的改动过一遍，而按行比对
 * 要把整段文本交给宿主算；合并条目时没变的条目沿用原对象，同一处改动只算一次。
 */
const diffStatsCache = new WeakMap<object, { added: number; removed: number }>();
export function diffPartStats(diff: any): { added: number; removed: number } {
  let stats = diffStatsCache.get(diff);
  if (!stats) {
    stats = diffLineStats(diff.old_text ?? null, diff.new_text ?? "");
    diffStatsCache.set(diff, stats);
  }
  return stats;
}

export function MessageList(props: {
  rows: () => any[];
  visible?: () => boolean;
  machine: () => string | null;
  sessionId: () => string;
  cwd: () => string | null;
  hasOlderHistory: () => boolean;
  loadingOlder: () => boolean;
  atLatest: () => boolean;
  /** 连上且没在跑：分叉、编辑重发、重试这些动历史的操作只在这时可用。 */
  settled: () => boolean;
  streamingGlobalIndex: () => number | null;
  streamingText: () => string;
  latestUserGlobalIndex: () => number | null;
  canFork: () => boolean;
  supportsRewind: () => boolean;
  liveSubagents: () => any[];
  onLoadOlder: () => void;
  onViewableRange: (firstRowIdx: number, lastRowIdx: number) => void;
  onScrollAtLatestChange: (atLatest: boolean) => void;
  onUserScroll?: () => void;
  onJumpToLatest?: () => void;
  onToggleTurnFold: (key: string) => void;
  onToggleProcessGroup: (key: string) => void;
  onOpenDiff: (state: EditDiffDialogState) => void;
  onPreviewImage: (img: any) => void;
  onForkAt: (globalIndex: number, role: "user" | "assistant") => void;
  onEditResendAt: (globalIndex: number, text: string) => void;
  onRetryTurn: () => void;
  onInspectSubagent: (sub: { id: string; title: string }) => void;
  onOpenConversation?: (sid: string) => void;
  listRef?: (api: any) => void;
  topPadding?: () => number;
  /** 展开了哪些工具调用、思考、任务说明：放在会话模型里，列表卸下再挂上还是展开的。 */
  expandedTools: Signal<Set<string>>;
  expandedThoughts: Signal<Set<string>>;
  expandedTaskNotes: Signal<Set<string>>;
  /** 挂上时从这一行开始显示（上次翻上去时视口里的第一行）；没有或已不在手里就贴底。 */
  initialScrollKey?: string | null;
}) {
  const look = theme;
  const isVisible = () => (props.visible ? props.visible() : true);
  const { expandedTools, expandedThoughts, expandedTaskNotes } = props;
  const initialIndex = (() => {
    const key = props.initialScrollKey;
    if (!key) return -1;
    return untracked(props.rows).findIndex((r: any) => r.key === key);
  })();
  const copiedKey = signal<string | null>(null);
  const selectedText = signal("");
  let copyResetTimer: ReturnType<typeof setTimeout> | null = null;
  let internalListApi: any = null;

  const markCopied = (key: string) => {
    copiedKey.set(key);
    if (copyResetTimer != null) clearTimeout(copyResetTimer);
    copyResetTimer = setTimeout(() => {
      if (copiedKey() === key) copiedKey.set(null);
      copyResetTimer = null;
    }, 1500);
  };

  const copyMessage = (key: string, text: string) => {
    if (!text) return;
    void clipboardWrite(text).catch(() => {});
    markCopied(key);
  };

  const copyImage = (key: string, img: any) => {
    const payload = clipboardImagePayload(img);
    if (!payload) return;
    void clipboardWriteImage(payload)
      .then(() => markCopied(key))
      .catch(() => {});
  };

  cleanup(() => {
    if (copyResetTimer != null) {
      clearTimeout(copyResetTimer);
      copyResetTimer = null;
    }
  });

  const toggleSet = (sig: Signal<Set<string>>, key: string) => {
    const next = new Set(sig());
    if (!next.delete(key)) next.add(key);
    sig.set(next);
  };

  const thoughtMarkdownStyles = computed(() => ({
    root: {
      color: look().palette.muted,
      fontSize: look().type.text_xsmall.size,
      lineHeight: look().type.text_xsmall.line_height,
    },
  }));

  return (
    <View
      selectable
      focusable
      onSelectionChange={(e: any) => selectedText.set(String(e?.text ?? ""))}
      onWheel={() => props.onUserScroll?.()}
      style={{ position: "relative", flex: 1, width: "100%", minHeight: 0 }}
    >
      <List
        ref={(api: any) => {
          internalListApi = api;
          props.listRef?.(api);
        }}
        each={props.rows()}
        keyExtractor={(r: any) => r.key}
        initialScrollAtEnd={initialIndex < 0}
        initialScrollIndex={initialIndex < 0 ? undefined : initialIndex}
        alignment="bottom"
        maintainVisibleContentPosition={{ autoscrollToBottomThreshold: 96 }}
        estimatedItemSize={100}
        onLoadMoreAtStart={() => {
          if (props.hasOlderHistory() && !props.loadingOlder()) {
            props.onLoadOlder();
          }
        }}
        viewabilityConfig={{ itemVisibleThreshold: 0.1 }}
        onViewableItemsChange={({ viewableItems }: any) => {
          if (!Array.isArray(viewableItems) || viewableItems.length === 0) return;
          const firstIdx = viewableItems[0]?.index ?? 0;
          const lastIdx = viewableItems[viewableItems.length - 1]?.index ?? firstIdx;
          props.onViewableRange(firstIdx, lastIdx);
          const total = props.rows().length;
          const nearEnd = total === 0 || lastIdx >= total - 2;
          props.onScrollAtLatestChange(nearEnd);
        }}
        style={{ flex: 1, width: "100%", minHeight: 0 }}
        contentStyle={{
          paddingTop: props.topPadding ? props.topPadding() : 16,
          paddingBottom: 20,
          paddingHorizontal: 24,
          gap: 12,
        }}
        header={
          <If when={props.hasOlderHistory()}>
            <View style={{ width: "100%", alignItems: "center", paddingBottom: 8 }}>
              <SmeltButton
                variant="quiet"
                size="sm"
                loading={props.loadingOlder()}
                label={ct("status.load_older")}
                onPress={props.onLoadOlder}
              />
            </View>
          </If>
        }
      >
        {(row: () => any) => {
          const r = () => row();
          const kind = () => r().kind;
          const entry = () => r().entry;

          return (
            <View style={{ width: "100%", maxWidth: 768, alignSelf: "center" }}>
              {/* 1. 折叠的整轮思考/工具汇总行 */}
              <If when={kind() === "turn_fold"}>
                <SmeltRow
                  onPress={() => props.onToggleTurnFold(r().key)}
                  style={{ height: 28, paddingHorizontal: 8, gap: 6 }}
                >
                  <SmeltDisclosureChevron
                    open={r().expanded}
                    size={12}
                    color={look().palette.faint}
                  />
                  <Text class="text-(length:--type-text-xsmall) text-muted-foreground">
                    {summarizeTally(r().fold?.tally)}
                  </Text>
                  <If when={r().fold?.elapsedMs != null}>
                    <Text class="text-(length:--type-text-xsmall) text-faint">
                      · {formatDuration(r().fold?.elapsedMs)}
                    </Text>
                  </If>
                </SmeltRow>
              </If>

              {/* 2. 折叠的工具过程分组行 + 改动文件差异标签 */}
              <If when={kind() === "process_group"}>
                <View style={{ width: "100%", gap: 4 }}>
                  <SmeltRow
                    onPress={() => props.onToggleProcessGroup(r().key)}
                    style={{ height: 28, paddingHorizontal: 8, gap: 6 }}
                  >
                    <If
                      when={Boolean(r().group?.active && (r().group?.tally?.running ?? 0) > 0)}
                      else={
                        <SmeltDisclosureChevron
                          open={r().expanded}
                          size={12}
                          color={look().palette.faint}
                        />
                      }
                    >
                      <SmeltIcon spin={isVisible()} size={12} color={look().palette.muted} />
                    </If>
                    <Text class="text-(length:--type-text-xsmall) text-muted-foreground">
                      {summarizeTally(r().group?.tally)}
                    </Text>
                    <If when={r().group?.showElapsed && r().group?.elapsedMs != null}>
                      <Text class="text-(length:--type-text-xsmall) text-faint">
                        · {formatDuration(r().group?.elapsedMs)}
                      </Text>
                    </If>
                  </SmeltRow>
                  <If when={!r().expanded && (r().editFiles?.length ?? 0) > 0}>
                    <View style={{ paddingLeft: 18 }}>
                      <DiffFileChips
                        files={() => r().editFiles ?? []}
                        cwd={props.cwd}
                        machine={props.machine}
                        onOpenDiff={props.onOpenDiff}
                      />
                    </View>
                  </If>
                </View>
              </If>

              {/* 2b. /compact 静默压缩进度或完成提示 */}
              <If when={kind() === "compact_status"}>
                <If
                  when={Boolean(r().active)}
                  else={
                    <View
                      style={{
                        flexDirection: "row",
                        alignItems: "center",
                        gap: 10,
                        paddingVertical: 10,
                      }}
                    >
                      <View class="h-px flex-1 bg-border" />
                      <Text class="text-(length:--type-text-xsmall) text-faint">
                        {r().elapsedMs != null
                          ? `${ct("entry.compacted")} · ${formatDuration(r().elapsedMs)}`
                          : ct("entry.compacted")}
                      </Text>
                      <View class="h-px flex-1 bg-border" />
                    </View>
                  }
                >
                  <View
                    style={{
                      flexDirection: "row",
                      alignItems: "center",
                      gap: 6,
                      paddingVertical: 4,
                      paddingHorizontal: 8,
                    }}
                  >
                    <SmeltIcon spin={isVisible()} size={12} color={look().palette.muted} />
                    <Text class="text-(length:--type-text-xsmall) text-muted-foreground">
                      {ct("usage.compacting")}
                    </Text>
                  </View>
                </If>
              </If>

              {/* 3. 具体消息条目 */}
              <If when={kind() === "entry"}>
                <View style={{ width: "100%", paddingLeft: r().inProcess ? 14 : 0 }}>
                  {/* 3a. User / UserWithImages */}
                  <If when={isUserEntry(entry())}>
                    {(() => {
                      const userText = () => entryUserText(entry());
                      const userImages = () =>
                        entry()?.UserWithImages?.images ?? [];
                      const interrupted = () => isInterruptMarker(userText());
                      const isLatestUser = () =>
                        props.latestUserGlobalIndex() === r().globalIndex && props.settled();
                      return (
                        <If
                          when={!interrupted()}
                          else={
                            <View style={{ paddingVertical: 4 }}>
                              <Text class="text-(length:--type-text-xsmall) text-faint">
                                {userText()}
                              </Text>
                            </View>
                          }
                        >
                          <View
                            class="group/user"
                            style={{
                              width: "100%",
                              flexDirection: "row",
                              justifyContent: "flex-end",
                              alignItems: "flex-end",
                              paddingTop: 6,
                              gap: 6,
                            }}
                          >
                            <If when={userText().trim().length > 0 || userImages().length === 1}>
                              <View
                                class={
                                  copiedKey() === r().key
                                    ? "opacity-100"
                                    : "opacity-0 group-hover/user:opacity-100 group-focus-within/user:opacity-100"
                                }
                                style={{
                                  paddingBottom: 8,
                                  flexShrink: 0,
                                  flexDirection: "row",
                                  alignItems: "center",
                                  transitionProperty: "opacity",
                                  transitionDuration: 120,
                                }}
                              >
                                <SmeltButton
                                  variant="quiet"
                                  size="sm"
                                  icon={copiedKey() === r().key ? "icons/check.svg" : "icons/copy.svg"}
                                  tooltip={
                                    copiedKey() === r().key
                                      ? ct("action.copied")
                                      : userText().trim().length > 0
                                        ? ct("action.copy")
                                        : ct("action.copy_image")
                                  }
                                  onPress={() => {
                                    if (userText().trim().length > 0) {
                                      copyMessage(r().key, userText());
                                    } else if (userImages().length === 1) {
                                      copyImage(r().key, userImages()[0]);
                                    }
                                  }}
                                />
                              </View>
                            </If>
                            <View style={{ maxWidth: "72%", flexShrink: 1 }}>
                              <MessageContextWrapper
                                machine={props.machine}
                                sessionId={props.sessionId}
                                role="user"
                                globalIndex={() => r().globalIndex}
                                selectedText={selectedText}
                                copyText={userText}
                                copyImage={() => (userImages().length === 1 ? userImages()[0] : null)}
                                canFork={() =>
                                  props.canFork() &&
                                  props.settled() &&
                                  Boolean(props.supportsRewind()) &&
                                  !isLatestUser()
                                }
                                canEditResend={() => Boolean(props.supportsRewind() && isLatestUser())}
                                onFork={() => props.onForkAt(r().globalIndex, "user")}
                                onEditResend={() => props.onEditResendAt(r().globalIndex, userText())}
                              >
                                <View class="rounded-3xl bg-foreground/[0.08] px-4 py-2.5 gap-2">
                                  <If when={userImages().length > 0}>
                                    <View style={{ flexDirection: "row", flexWrap: "wrap", gap: 6 }}>
                                      <Each of={userImages()}>
                                        {(img) => {
                                          const src = computed(() => imageThumbSrc(img()));
                                          return (
                                            <If when={src() != null}>
                                              <ImageThumbContextMenu img={img} onPreview={props.onPreviewImage}>
                                                <View
                                                  class="overflow-hidden border border-border rounded-(--radius-xl)"
                                                >
                                                  <SmeltRow rounded={false} onPress={() => props.onPreviewImage(img())}>
                                                    <Image
                                                      src={src()!}
                                                      style={{ width: 104, height: 78, objectFit: "cover" }}
                                                    />
                                                  </SmeltRow>
                                                </View>
                                              </ImageThumbContextMenu>
                                            </If>
                                          );
                                        }}
                                      </Each>
                                    </View>
                                  </If>
                                  <If when={userText().trim().length > 0}>
                                    <Text
                                      class="text-foreground"
                                      style={{
                                        fontSize: (14 / 16) * (look().rem ?? 16),
                                        lineHeight: (21 / 16) * (look().rem ?? 16),
                                      }}
                                    >
                                      {userText()}
                                    </Text>
                                  </If>
                                </View>
                              </MessageContextWrapper>
                            </View>
                          </View>
                        </If>
                      );
                    })()}
                  </If>

                  {/* 3b. Assistant (thought 或 正文) */}
                  <If when={Boolean(entry()?.Assistant)}>
                    {(() => {
                      const isStreamingCell = () => props.streamingGlobalIndex() === r().globalIndex;
                      const bodyText = () =>
                        isStreamingCell()
                          ? props.streamingText()
                          : String(entry()?.Assistant?.text ?? "");
                      const isThought = () => Boolean(entry()?.Assistant?.thought);
                      const thoughtExpanded = () =>
                        expandedThoughts().has(r().key) || isStreamingCell();
                      const showActionSlot = () =>
                        Boolean(r().presentation?.finalAnswer) || isStreamingCell();
                      const showActions = () =>
                        Boolean(r().presentation?.finalAnswer) && !isStreamingCell();
                      return (
                        <If
                          when={!isThought()}
                          else={
                            <SmeltDisclosure
                              open={thoughtExpanded()}
                              style={{ width: "100%" }}
                              content={
                                <View style={{ paddingTop: 4 }}>
                                  <View
                                    class="border-l-border"
                                    style={{
                                      paddingLeft: 18,
                                      borderLeftWidth: 2,
                                    }}
                                  >
                                    <LinkedMarkdown
                                      markdown={bodyText()}
                                      streaming={isStreamingCell()}
                                      cwd={props.cwd()}
                                      machine={props.machine()}
                                      styles={thoughtMarkdownStyles()}
                                    />
                                  </View>
                                </View>
                              }
                            >
                              <SmeltRow
                                onPress={() => toggleSet(expandedThoughts, r().key)}
                                style={{ height: 26, paddingHorizontal: 8, gap: 6 }}
                              >
                                <SmeltDisclosureChevron
                                  open={thoughtExpanded()}
                                  size={12}
                                  color={look().palette.faint}
                                />
                                <Text class="text-(length:--type-text-xsmall) text-faint">
                                  {isStreamingCell() ? ct("status.thinking") : ct("status.thinking").replace("…", "")}
                                </Text>
                              </SmeltRow>
                            </SmeltDisclosure>
                          }
                        >
                          <MessageContextWrapper
                            machine={props.machine}
                            sessionId={props.sessionId}
                            role="assistant"
                            globalIndex={() => r().globalIndex}
                            selectedText={selectedText}
                            copyText={bodyText}
                            canFork={() => props.canFork() && props.settled()}
                            canEditResend={() => false}
                            onFork={() => props.onForkAt(r().globalIndex, "assistant")}
                            onEditResend={() => {}}
                          >
                            <View style={{ width: "100%", paddingVertical: 4, gap: 4 }}>
                              <LinkedMarkdown
                                markdown={bodyText()}
                                streaming={isStreamingCell()}
                                cwd={props.cwd()}
                                machine={props.machine()}
                              />
                              <If when={showActionSlot()}>
                                <View
                                  style={{
                                    height: 24,
                                    paddingTop: 2,
                                    flexDirection: "row",
                                    alignItems: "center",
                                    gap: 2,
                                    opacity: showActions() ? 1 : 0,
                                    pointerEvents: showActions() ? "auto" : "none",
                                    transitionProperty: "opacity",
                                    transitionDuration: 180,
                                  }}
                                >
                                  <If when={showActions()}>
                                    <SmeltButton
                                      variant="quiet"
                                      size="sm"
                                      icon={copiedKey() === r().key ? "icons/check.svg" : "icons/copy.svg"}
                                      tooltip={copiedKey() === r().key ? ct("action.copied") : ct("action.copy")}
                                      onPress={() => copyMessage(r().key, bodyText())}
                                    />
                                    <If when={props.canFork() && props.settled()}>
                                      <SmeltButton
                                        variant="quiet"
                                        size="sm"
                                        icon="icons/git-branch.svg"
                                        tooltip={ct("action.fork")}
                                        onPress={() => props.onForkAt(r().globalIndex, "assistant")}
                                      />
                                    </If>
                                  </If>
                                </View>
                              </If>
                            </View>
                          </MessageContextWrapper>
                        </If>
                      );
                    })()}
                  </If>

                  {/* 3c. ToolCall */}
                  <If when={Boolean(entry()?.ToolCall)}>
                    <ToolCallRow
                      tc={() => entry()?.ToolCall}
                      visible={isVisible}
                      cwd={props.cwd}
                      machine={props.machine}
                      liveSubagents={props.liveSubagents}
                      expandedTools={expandedTools}
                      onToggleTool={(id) => toggleSet(expandedTools, id)}
                      onOpenDiff={props.onOpenDiff}
                      onPreviewImage={props.onPreviewImage}
                      onInspectSubagent={props.onInspectSubagent}
                      onOpenConversation={props.onOpenConversation}
                    />
                  </If>

                  {/* 3d. Divider / NewSession */}
                  <If when={typeof entry()?.Divider === "string" || Boolean(entry()?.NewSession)}>
                    {(() => {
                      const label = () =>
                        typeof entry()?.Divider === "string"
                          ? entry().Divider
                          : ct("entry.new_session", {
                              at: formatNewSessionTime(entry()?.NewSession?.at_ms ?? Date.now()),
                            });
                      return (
                        <View
                          style={{
                            flexDirection: "row",
                            alignItems: "center",
                            gap: 10,
                            paddingVertical: 10,
                          }}
                        >
                          <View class="h-px flex-1 bg-border" />
                          <Text class="text-(length:--type-text-xsmall) text-faint">
                            {label()}
                          </Text>
                          <View class="h-px flex-1 bg-border" />
                        </View>
                      );
                    })()}
                  </If>

                  {/* 3e. TurnFailed */}
                  <If when={Boolean(entry()?.TurnFailed)}>
                    {(() => {
                      const tf = () => entry()?.TurnFailed;
                      const hint = () => turnHintMessage(tf()?.hint);
                      return (
                        <View class="px-3.5 py-2.5 rounded-xl border border-bad bg-bad/12 gap-1.5">
                          <View style={{ flexDirection: "row", alignItems: "center", gap: 8 }}>
                            <SmeltIcon path="icons/circle-x.svg" size={14} color={look().palette.bad} />
                            <Text
                              class="flex-1 text-(length:--type-text-small) leading-(--leading-text-small) font-medium text-bad"
                            >
                              {ct("entry.turn_failed")}
                            </Text>
                            <If
                              when={
                                props.supportsRewind() &&
                                props.settled() &&
                                r().globalIndex > (props.latestUserGlobalIndex() ?? -1)
                              }
                            >
                              <SmeltButton
                                variant="quiet"
                                size="sm"
                                label={ct("action.retry_turn")}
                                onPress={props.onRetryTurn}
                              />
                            </If>
                          </View>
                          <If when={Boolean(tf()?.detail)}>
                            <Text class="text-(length:--type-text-small) leading-(--leading-text-small) text-foreground">
                              {tf()?.detail ?? ""}
                            </Text>
                          </If>
                          <If when={Boolean(hint())}>
                            <Text class="text-(length:--type-text-xsmall) text-muted-foreground">
                              {hint()}
                            </Text>
                          </If>
                        </View>
                      );
                    })()}
                  </If>

                  {/* 3f. TaskNote */}
                  <If when={Boolean(entry()?.TaskNote)}>
                    {(() => {
                      const note = () => entry()?.TaskNote;
                      const noteKey = () => r().key;
                      const expanded = () => expandedTaskNotes().has(noteKey());
                      const tail = () => String(note()?.outputTail ?? note()?.output_tail ?? "").trim();
                      const headline = () => {
                        const n = note();
                        if (n?.peer) {
                          const from = n.peer.sourceTitle || n.peer.sourceSessionId || "";
                          return ct("peer.received", { from });
                        }
                        const title = n?.title || n?.id || "";
                        const st = statusLabel(n?.status ?? "");
                        return title ? `${title} · ${st}` : st;
                      };
                      const noteHeaderStyle = { paddingHorizontal: 10, paddingVertical: 6, gap: 6 };
                      const noteHeader = () => (
                        <>
                          <SmeltIcon path="icons/info.svg" size={12} color={look().palette.muted} />
                          <Text class="flex-1 text-(length:--type-text-xsmall) text-muted-foreground">
                            {headline()}
                          </Text>
                          <If when={tail().length > 0}>
                            <SmeltDisclosureChevron open={expanded()} size={12} color={look().palette.faint} />
                          </If>
                        </>
                      );
                      return (
                        <SmeltDisclosure
                          open={expanded() && tail().length > 0}
                          style={{
                            borderRadius: look().radius.md,
                            borderWidth: 1,
                            borderColor: look().palette.hair,
                            backgroundColor: look().palette.surface,
                          }}
                          content={
                            <View style={{ paddingBottom: 6 }}>
                              <Scroll style={{ maxHeight: 140, paddingLeft: 28, paddingRight: 10 }}>
                                <Text
                                  class="text-(length:--type-text-xsmall) font-mono text-muted-foreground"
                                >
                                  {tail()}
                                </Text>
                              </Scroll>
                            </View>
                          }
                        >
                          {/* 有输出尾巴才能点开 */}
                          <If
                            when={tail().length > 0}
                            else={
                              <View class="flex-row items-center" style={noteHeaderStyle}>
                                {noteHeader()}
                              </View>
                            }
                          >
                            <SmeltRow
                              onPress={() => toggleSet(expandedTaskNotes, noteKey())}
                              style={noteHeaderStyle}
                            >
                              {noteHeader()}
                            </SmeltRow>
                          </If>
                        </SmeltDisclosure>
                      );
                    })()}
                  </If>
                </View>
              </If>
            </View>
          );
        }}
      </List>

      {/* 离底时居中浮现「回到最新」浮起胶囊 */}
      <If when={!props.atLatest() && props.rows().length > 0}>
        <View
          style={{
            position: "absolute",
            left: 0,
            right: 0,
            bottom: 14,
            alignItems: "center",
            pointerEvents: "box-none",
          }}
        >
          <SmeltButton
            variant="floating"
            size="sm"
            shape="pill"
            icon="icons/arrow-down.svg"
            label={ct("action.jump_latest")}
            onPress={() => {
              if (props.onJumpToLatest) {
                props.onJumpToLatest();
              } else {
                internalListApi?.scrollToEnd?.({ animated: false });
                props.onScrollAtLatestChange(true);
              }
            }}
          />
        </View>
      </If>
    </View>
  );
}
