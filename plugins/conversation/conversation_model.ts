// 对话状态：每段会话（机器 + 会话 id）一份，不跟着界面生灭。`<SmeltConversation>` 只是它的投影：
// 挂上 attach、卸下 detach；同一段会话可以同时挂在几处，看的是同一份。
//
// 三类状态各管各的寿命：
// - 输入（草稿、附图）和看到哪（展开了什么、读到哪一条）：会话在就一直留着，只在内存里；
//   嵌入方知道会话没了时调 `forgetConversation` 丢掉。
// - 对话流（订阅、快照、条目）：有界面挂着才连。最后一个界面卸下、同一轮 JS 里又没有挂上
//   （分屏重排就是先卸后挂）就退订，最后一段放进尾部缓存（按字节封顶），下次挂上先显示它。
// - 启动参数 `start`（分叉、预填）只管建这段会话：收到第一帧以后再连不带它，预填只放一次。
import { batch, signal, untracked } from "nsh";
import {
  acpAction,
  acpHistory,
  acpRestart,
  acpSubscribe,
  acpUnsubscribe,
  call,
  type EntryWindow,
  mergeEntryWindow,
  newSessionId,
  onAcpEvent,
  waitOnline,
} from "smelt/sdk";
import {
  buildAcpLaunchPayload,
  canSwitchProvider,
  providerKey,
  cacheConversationTail,
  consumeComposerRestore,
  EMPTY_ENTRY_WINDOW,
  entryWindowOf,
  isStreamingMetaUnchanged,
  isTransportEnd,
  isTurnActive,
  mergeEnvelope,
  reconcilePendingConfigValues,
  reconnectAttempt,
  spliceEntries,
  takeCachedConversation,
  turnTimingsEqual,
} from "./model.js";

export interface SmeltConversationStart {
  fork?: {
    provider_session_id: string;
    cut?: any;
  } | null;
  prefill?: string | null;
}

export interface SmeltConversationSpec {
  agent: string;
  cwd: string;
  binding?: any;
}

export interface AttachedImage {
  ref_id: string;
  mime: string;
  preview_uri: string;
  width: number;
  height: number;
}

/** 缓存里的一段对话：最后几条条目、第一条的全局下标、各轮用时。 */
export type CachedConversation = { entries: any[]; offset: number; turnTimings: any[] };

/** 怎么连这段会话：界面每次给最新的，连的时候用。 */
export interface ConversationLaunch {
  directoryAcp: any | null;
  spec: SmeltConversationSpec | null;
  start: SmeltConversationStart | null;
  initialConfig: Array<[string, string]>;
}

type EntriesState = { entries: any[]; window: EntryWindow };

/** 一次订阅：重连、退订都换一个新的。 */
interface Subscription {
  id: string;
  cancelled: boolean;
  firstFrame: boolean;
  unsubEvent: () => void;
}

/** 打开过的对话最后一段（键是 `机器\0会话`）：再挂上时连上之前先显示它，不等远端。 */
const tailCache = new Map<string, CachedConversation>();
const models = new Map<string, ConversationModel>();

function modelKey(machine: string | null, sessionId: string) {
  return `${machine ?? ""}\0${sessionId}`;
}

function defaultLaunchCommandFor(agentId: string): string {
  switch (agentId) {
    case "claude":
    case "codex":
    case "copilot":
    case "antigravity":
    case "pi":
      return agentId;
    default:
      return agentId || "claude";
  }
}

function toggled(set: Set<string>, key: string): Set<string> {
  const next = new Set(set);
  if (!next.delete(key)) next.add(key);
  return next;
}

/** 这段会话的模型：没有就建一个。 */
export function conversationModel(machine: string | null, sessionId: string): ConversationModel {
  const key = modelKey(machine, sessionId);
  let model = models.get(key);
  if (!model) {
    model = new ConversationModel(machine, sessionId);
    models.set(key, model);
  }
  return model;
}

/** 会话没了（删掉、归档、机器移除）：丢掉它的草稿和界面状态。还挂着的等卸下时再丢。 */
export function forgetConversation(machine: string | null, sessionId: string) {
  const model = models.get(modelKey(machine, sessionId));
  model?.forget();
}

export class ConversationModel {
  readonly key: string;
  readonly machine: string | null;
  readonly sessionId: string;

  // ---- 对话流：有界面挂着才有 ----
  readonly subId = signal<string | null>(null);
  readonly connectError = signal<string | null>(null);
  readonly snapshot = signal<any | null>(null);
  readonly turnTimings = signal<any[]>([]);
  /** 手里连续的一段条目和它的窗口（`window.offset` 是第一条的全局下标）。 */
  readonly entriesState = signal<EntriesState>({ entries: [], window: EMPTY_ENTRY_WINDOW });
  /** 还在流式的那条正文：快路径只写它，不重算行。 */
  readonly streamingText = signal("");
  /** 上次缓存的最后一段：实时条目到手之前先显示它，到手就丢掉。 */
  readonly cachedView = signal<CachedConversation | null>(null);
  readonly providerOptions = signal<any[]>([]);
  readonly providerSwitchPending = signal(false);
  readonly providerSwitchError = signal<string | null>(null);
  readonly pendingConfigs = signal<Array<[string, string]>>([]);
  readonly permissionSubmitting = signal(false);
  readonly loadingOlder = signal(false);
  /** 对话流断了，正在等机器上线后自动重新订阅。 */
  readonly reconnecting = signal(false);
  /** 当前这条对话流已经关了：要再连上得重新订阅。 */
  readonly streamClosed = signal(false);

  // ---- 输入 ----
  readonly draft = signal("");
  readonly attachments = signal<AttachedImage[]>([]);
  /** 递增：输入框该拿焦点了（草稿被放回来时）。 */
  readonly focusRequest = signal(0);

  // ---- 看到哪 ----
  readonly expandedTurnFolds = signal<Set<string>>(new Set());
  readonly expandedProcessGroups = signal<Set<string>>(new Set());
  readonly expandedTools = signal<Set<string>>(new Set());
  readonly expandedThoughts = signal<Set<string>>(new Set());
  readonly expandedTaskNotes = signal<Set<string>>(new Set());
  readonly dismissedNoticeId = signal<number | null>(null);
  readonly planExpanded = signal(false);
  /** 读到哪：停在最新处，或者翻上去时视口里第一行的 key。界面挂上时按它定位，平时只写不读。 */
  reading: { atLatest: boolean; anchorKey: string | null } = { atLatest: true, anchorKey: null };

  private views = 0;
  private launch: ConversationLaunch | null = null;
  private sub: Subscription | null = null;
  /** 每次丢掉对话流加一：丢之前发出去、丢之后才回来的请求（翻页）作废。 */
  private dataGen = 0;
  private latestSnapshot: any | null = null;
  private startConsumed = false;
  private prefillApplied = false;
  private forgotten = false;
  private lastRestoreRev = 0;
  private backfilledAt: number | null = null;
  private lastRejectedNoticeId: number | null = null;
  private lastInitialPromptText: string | null = null;
  /** 自动重连连续失败的次数，和这条流第一次收到活帧的时间（判断撑没撑过稳定期）。 */
  private reconnectFailures = 0;
  private usableSince: number | null = null;

  constructor(machine: string | null, sessionId: string) {
    this.machine = machine;
    this.sessionId = sessionId;
    this.key = modelKey(machine, sessionId);
  }

  /** 界面挂上。返回卸下函数。 */
  attach(): () => void {
    this.views += 1;
    let attached = true;
    return () => {
      if (!attached) return;
      attached = false;
      this.views -= 1;
      if (this.views > 0) return;
      // 同一轮里先卸后挂（分屏重排）不断流：等这一轮跑完还没人挂上再退。
      queueMicrotask(() => {
        if (this.views === 0) this.release();
      });
    };
  }

  /** 界面给出最新的连接参数；挂着且能连时连上。 */
  setLaunch(launch: ConversationLaunch) {
    this.launch = launch;
    this.sync();
  }

  forget() {
    this.forgotten = true;
    if (this.views === 0 && !this.sub) models.delete(this.key);
  }

  sendAction(action: unknown, imageRefs?: string[]) {
    const sid = untracked(this.subId);
    if (!sid) return;
    void acpAction(sid, action, imageRefs).catch((err) => {
      console.error("[SmeltConversation] acpAction failed:", err);
    });
  }

  /** 重新订阅（断流后、用户点重连）。`manual` 是用户点的：之前自动重连的失败不再算数。 */
  reconnect(manual = false) {
    if (manual) this.reconnectFailures = 0;
    if (!this.sub) return;
    this.teardown();
    this.sync();
  }

  restart() {
    acpRestart(this.machine, this.sessionId)
      .catch(() => {})
      .finally(() => this.reconnect());
  }

  async switchProvider(target: string) {
    const provider = untracked(this.snapshot)?.conversation_state?.provider
      ?? this.launch?.directoryAcp ?? this.launch?.spec;
    const expected = providerKey(provider);
    if (expected === target || !canSwitchProvider(untracked(this.snapshot), {
      pending: untracked(this.providerSwitchPending), provider,
    })) return;
    this.providerSwitchPending.set(true);
    this.providerSwitchError.set(null);
    try {
      await call(this.machine, "conversation.switch_provider", {
        session_id: this.sessionId, expected_provider: expected, agent_option_id: target,
      }, 60_000);
      // The subscription owns the active provider and its model/configuration.
      this.pendingConfigs.set([]);
    } catch (error) {
      this.providerSwitchError.set(String(error));
    } finally {
      this.providerSwitchPending.set(false);
    }
  }

  /** 把没发出去的东西放回输入框：文字放在现有草稿前面，图片接在已有附件后面，并要焦点。 */
  restoreInput(text: string, images: AttachedImage[]) {
    if (text) {
      const cur = untracked(this.draft).trim();
      this.draft.set(cur ? `${text}\n${cur}` : text);
    }
    if (images.length > 0) {
      this.attachments.set([...untracked(this.attachments), ...images]);
    }
    this.focusRequest.set(untracked(this.focusRequest) + 1);
  }

  toggleTurnFold(key: string) {
    this.expandedTurnFolds.set(toggled(untracked(this.expandedTurnFolds), key));
  }

  toggleProcessGroup(key: string) {
    this.expandedProcessGroups.set(toggled(untracked(this.expandedProcessGroups), key));
  }

  async loadOlder() {
    const es = untracked(this.entriesState);
    if (untracked(this.loadingOlder) || es.window.offset <= 0) return;
    const gen = this.dataGen;
    this.loadingOlder.set(true);
    try {
      const older = await acpHistory(this.machine, this.sessionId, es.window.offset, 100);
      if (gen !== this.dataGen) return;
      if (older && Array.isArray(older.entries)) {
        const current = untracked(this.entriesState);
        const plan = mergeEntryWindow(current.window, entryWindowOf(older));
        // 拉页期间对话重新开始了（`conversation_changed`）：这页属于旧对话，丢掉。
        if (plan.changed_from !== null && !plan.conversation_changed) {
          this.setEntries({
            entries: spliceEntries(current.entries, plan, older.entries),
            window: plan.window,
          });
        } else if (!plan.conversation_changed) {
          current.window = plan.window;
        }
      }
    } catch (err) {
      console.error("[SmeltConversation] loadOlder failed:", err);
    } finally {
      if (gen === this.dataGen) this.loadingOlder.set(false);
    }
  }

  private hasSource() {
    const launch = this.launch;
    return this.sessionId !== "" && launch != null && (launch.directoryAcp != null || launch.spec != null);
  }

  private sync() {
    const want = this.views > 0 && this.hasSource();
    if (want && !this.sub) this.connect();
    else if (!want && this.sub && this.views > 0) this.teardown();
  }

  private setEntries(next: EntriesState) {
    this.entriesState.set(next);
    if (next.entries.length > 0 && untracked(this.cachedView)) this.cachedView.set(null);
  }

  private connect() {
    const launch = this.launch;
    if (!launch) return;
    const sub: Subscription = {
      id: `sub-${newSessionId()}`,
      cancelled: false,
      firstFrame: true,
      unsubEvent: () => {},
    };
    this.sub = sub;
    this.subId.set(sub.id);
    this.connectError.set(null);
    this.streamClosed.set(false);
    this.usableSince = null;
    if (untracked(this.entriesState).entries.length === 0 && !untracked(this.cachedView)) {
      this.cachedView.set(takeCachedConversation(tailCache, this.key));
    }

    sub.unsubEvent = onAcpEvent((ev: any) => {
      if (sub.cancelled || !ev || ev.sub_id !== sub.id) return;
      if (ev.kind === "snapshot" && ev.snapshot) {
        // 一帧一次生效：阶段已新、条目还旧这种半截状态不渲染出去。
        batch(() => {
          this.applyIncomingSnapshot(ev.snapshot, sub.firstFrame);
          // 会话已经建起来了：之后再连就是接回它，不再分叉、不再当新会话。
          this.startConsumed = true;
          if (this.latestSnapshot?.phase !== "dead") {
            this.usableSince ??= Date.now();
            this.reconnecting.set(false);
          } else if (!isTransportEnd(this.latestSnapshot)) {
            this.reconnecting.set(false);
          }
        });
        sub.firstFrame = false;
      } else if (ev.kind === "closed") {
        this.streamClosed.set(true);
        const attempt = reconnectAttempt(
          this.latestSnapshot,
          this.reconnectFailures,
          this.usableSince,
          Date.now(),
        );
        if (attempt == null) {
          this.reconnecting.set(false);
          return;
        }
        this.reconnectFailures = attempt + 1;
        this.reconnecting.set(true);
        void waitOnline(this.machine, attempt).then((online) => {
          if (sub.cancelled) return;
          if (online) this.reconnect();
          else this.reconnecting.set(false);
        });
      } else if (ev.kind === "initial_prompt_unsupported" && this.lastInitialPromptText) {
        const text = this.lastInitialPromptText;
        this.lastInitialPromptText = null;
        this.restoreInput(text, []);
      }
    });

    void call(this.machine, "new_session.catalog", {}).then((catalog) => {
      if (!sub.cancelled) this.providerOptions.set(catalog?.agents ?? []);
    }).catch((error) => {
      if (!sub.cancelled) this.providerSwitchError.set(String(error));
    });
    void this.startLaunch(sub, launch);
  }

  private async startLaunch(sub: Subscription, launch: ConversationLaunch) {
    const machine = this.machine;
    const dirAcp = this.latestSnapshot?.conversation_state?.provider ?? launch.directoryAcp;
    const directSpec = launch.spec;
    const start = this.startConsumed ? null : launch.start;
    try {
      const agent = dirAcp?.agent
        ? String(dirAcp.agent)
        : directSpec?.agent
          ? String(directSpec.agent)
          : "claude";
      const cwd =
        typeof dirAcp?.cwd === "string" && dirAcp.cwd.length > 0
          ? dirAcp.cwd
          : typeof directSpec?.cwd === "string" && directSpec.cwd.length > 0
            ? directSpec.cwd
            : null;
      let launchSpec = dirAcp?.launch
        ? { command: String(dirAcp.launch.command ?? ""), env: dirAcp.launch.env ?? {} }
        : { command: defaultLaunchCommandFor(agent), env: {} };

      if (dirAcp) {
        try {
          const prepared = await call(machine, "session.launch.prepare", {
            launch: launchSpec,
            prep: {
              agent_definition_id: dirAcp.agent_definition_id ?? null,
              restore: !start,
              restart: null,
            },
          });
          if (sub.cancelled) return;
          if (prepared?.launch) launchSpec = prepared.launch;
        } catch {
          // 旧运行时或离线时直接沿用原始 launchSpec
        }
      }
      if (sub.cancelled) return;

      if (start?.prefill && !this.prefillApplied) {
        this.prefillApplied = true;
        this.restoreInput(start.prefill, []);
      }

      const payload = buildAcpLaunchPayload({
        sessionId: this.sessionId,
        cwd,
        launchSpec,
        agentId: agent,
        dirAcp,
        directSpec,
        start,
        initialConfig: launch.initialConfig,
      });
      this.lastInitialPromptText = payload.initial_prompt?.text ?? null;
      await acpSubscribe({ subId: sub.id, machine, launch: payload });
    } catch (err: any) {
      if (!sub.cancelled) this.connectError.set(err?.message ?? String(err));
    }
  }

  /** 停掉当前订阅，手里的条目和快照留着（重连接着用）。 */
  private teardown() {
    const sub = this.sub;
    if (!sub) return;
    this.sub = null;
    sub.cancelled = true;
    sub.unsubEvent();
    if (untracked(this.subId) === sub.id) this.subId.set(null);
    void acpUnsubscribe(sub.id).catch(() => {});
  }

  /** 没人看了：退订，最后一段进尾部缓存，对话流的状态清空；输入和看到哪留着。 */
  private release() {
    this.teardown();
    const es = untracked(this.entriesState);
    cacheConversationTail(tailCache, this.key, es.entries, es.window, untracked(this.turnTimings));
    this.dataGen += 1;
    this.latestSnapshot = null;
    batch(() => {
      this.connectError.set(null);
      this.snapshot.set(null);
      this.turnTimings.set([]);
      this.entriesState.set({ entries: [], window: EMPTY_ENTRY_WINDOW });
      this.streamingText.set("");
      this.cachedView.set(null);
      this.pendingConfigs.set([]);
      this.permissionSubmitting.set(false);
      this.loadingOlder.set(false);
      this.reconnecting.set(false);
      this.streamClosed.set(false);
    });
    this.lastRestoreRev = 0;
    this.backfilledAt = null;
    this.lastRejectedNoticeId = null;
    this.lastInitialPromptText = null;
    this.reconnectFailures = 0;
    this.usableSince = null;
    if (this.forgotten) models.delete(this.key);
  }

  private applyIncomingSnapshot(rawSnap: any, initial: boolean) {
    const prevSnap = this.latestSnapshot;
    const merged = mergeEnvelope(prevSnap, rawSnap);
    this.latestSnapshot = merged;
    if (untracked(this.permissionSubmitting)) this.permissionSubmitting.set(false);

    // 热路径快判：流式阶段绝大多数帧只更新最后一条活跃 Assistant 正文；
    // 先在 JS 侧确认单条尾部补丁，直接跳过 `mergeEntryWindow` 同步 FFI 与 `spliceEntries` 整表拷贝。
    const prevEs = untracked(this.entriesState);
    const prevLen = prevEs.entries.length;
    const prevWin = prevEs.window;
    const incomingEntries = merged.entries ?? [];
    const incWin = entryWindowOf(merged);
    const active = isTurnActive(String(merged.phase ?? ""));
    const prevLast = prevLen > 0 ? prevEs.entries[prevLen - 1] : null;
    const incLast = incomingEntries.length > 0 ? incomingEntries[incomingEntries.length - 1] : null;
    const tailGlobalIndex = prevWin.offset + prevLen - 1;
    const fastTailOnly =
      !initial &&
      !incWin.reset &&
      active &&
      prevLen > 0 &&
      incWin.history_session_id === prevWin.history_session_id &&
      incWin.acp_session_id === prevWin.acp_session_id &&
      incWin.revision >= prevWin.revision &&
      incomingEntries.length === 1 &&
      incWin.offset === tailGlobalIndex &&
      incWin.total === prevWin.offset + prevLen &&
      Boolean(prevLast?.Assistant) &&
      Boolean(incLast?.Assistant) &&
      Boolean(prevLast.Assistant.thought) === Boolean(incLast.Assistant.thought);

    let nextEs: { entries: any[]; window: any; dirtyFrom: number | null };
    if (fastTailOnly) {
      prevEs.entries[prevLen - 1] = incLast;
      prevEs.window = {
        ...prevWin,
        total: incWin.total,
        revision: incWin.revision,
      };
      nextEs = { entries: prevEs.entries, window: prevEs.window, dirtyFrom: prevLen - 1 };
      this.streamingText.set(String(incLast.Assistant.text ?? ""));
      if (!(rawSnap?.envelope_omitted && isStreamingMetaUnchanged(prevSnap, merged))) {
        this.snapshot.set(merged);
      }
    } else {
      // 合并条目窗口（规则和手机端同一份，见 SDK `mergeEntryWindow`）
      const plan = mergeEntryWindow(prevEs.window, incWin);
      nextEs = {
        entries: spliceEntries(prevEs.entries, plan, incomingEntries),
        window: plan.window,
        dirtyFrom: plan.changed_from,
      };

      // 兜底热路径：整窗重推但仅最后一条活跃 Assistant 正文增长时同样只写 `streamingText`。
      const nextLast = nextEs.entries[nextEs.entries.length - 1];
      const sameShapeTailOnly =
        !initial &&
        active &&
        nextEs.window.offset === prevEs.window.offset &&
        nextEs.entries.length === prevEs.entries.length &&
        nextEs.entries.length > 0 &&
        nextEs.dirtyFrom === nextEs.entries.length - 1 &&
        Boolean(prevLast?.Assistant) &&
        Boolean(nextLast?.Assistant) &&
        Boolean(prevLast.Assistant.thought) === Boolean(nextLast.Assistant.thought);

      if (sameShapeTailOnly) {
        prevEs.entries[prevEs.entries.length - 1] = nextLast;
        prevEs.window = nextEs.window;
        this.streamingText.set(String(nextLast.Assistant.text ?? ""));
        if (!(rawSnap?.envelope_omitted && isStreamingMetaUnchanged(prevSnap, merged))) {
          this.snapshot.set(merged);
        }
      } else {
        this.snapshot.set(merged);
        const nextTimings = merged.turn_timings ?? [];
        if (!turnTimingsEqual(untracked(this.turnTimings), nextTimings)) {
          this.turnTimings.set(nextTimings);
        }
        if (nextEs.dirtyFrom !== null || initial) {
          this.setEntries({ entries: nextEs.entries, window: nextEs.window });
          if (active && nextLast?.Assistant) {
            this.streamingText.set(String(nextLast.Assistant.text ?? ""));
          }
        } else {
          // 条目没变：总数、修订号照样要记，下一帧和翻页按它合并；不触发重画。
          prevEs.window = nextEs.window;
        }
      }
    }

    // 窗口停在末尾却是空的（`acp_open` 默认 `omit_history: true` 的首帧、对面回退到窗口之前、
    // 整份正文换过后的整窗替换），自动向守护拉一页历史，避免空白。每个起点只补一次，拉不到也不
    // 反复拉；整窗替换后手里的都作废了，同一起点也要重新补。
    if (incWin.reset) this.backfilledAt = null;
    if (
      !merged.replaying_history &&
      nextEs.window.offset > 0 &&
      nextEs.entries.length === 0 &&
      this.backfilledAt !== nextEs.window.offset
    ) {
      this.backfilledAt = nextEs.window.offset;
      void this.loadOlder();
    }

    // 协调待生效配置覆盖层（同一条 config_rejected notice 只触发一次，避免 envelope_omitted 帧反复清空）
    const pending = untracked(this.pendingConfigs);
    if (
      !rawSnap?.envelope_omitted &&
      merged.notice?.kind === "config_rejected" &&
      merged.notice?.id !== this.lastRejectedNoticeId
    ) {
      this.lastRejectedNoticeId = merged.notice?.id ?? null;
      this.pendingConfigs.set([]);
    } else if (pending.length > 0) {
      const reconciled = reconcilePendingConfigValues(
        pending,
        merged.config_options ?? [],
        merged.model ?? null,
      );
      if (reconciled.length !== pending.length) {
        this.pendingConfigs.set(reconciled);
      }
    }

    // 处理 clear_queue 还回输入框的草稿
    const restored = consumeComposerRestore(
      this.lastRestoreRev,
      merged.composer_restore_revision ?? 0,
      merged.composer_restore_texts,
      merged.composer_restore_images,
    );
    if (restored.lastRevision !== this.lastRestoreRev) {
      this.lastRestoreRev = restored.lastRevision;
      const texts = restored.restoreTexts ?? [];
      const imgs: AttachedImage[] = (restored.restoreImages ?? [])
        .map((img: any) =>
          img?.ref_id && img?.preview_uri
            ? {
                ref_id: img.ref_id,
                mime: img.mime || "image/png",
                preview_uri: img.preview_uri,
                width: img.width ?? 0,
                height: img.height ?? 0,
              }
            : null,
        )
        .filter(Boolean) as AttachedImage[];
      if (texts.length > 0 || imgs.length > 0) {
        this.restoreInput(texts.join("\n"), imgs);
      }
      const sid = untracked(this.subId);
      if (sid) {
        void acpAction(sid, {
          AcknowledgeComposerRestore: { revision: this.lastRestoreRev },
        }).catch(() => {});
      }
    }
  }
}
