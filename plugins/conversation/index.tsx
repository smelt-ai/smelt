// 通用 `<SmeltConversation>` 能力组件（通过 `import { SmeltConversation } from "smelt/sdk"` 供所有插件直接嵌入）。
// 零跨 VM 插槽跳转，零 Rust UI 视图；直接对接宿主纯非 UI ACP 订阅中心 `acp.*` 与 `mermaid.render`。
// 状态都在按会话的模型里（`conversation_model.ts`），组件只是它的投影：卸下、重挂、换会话都不丢东西。
import {
  cleanup,
  computed,
  effect,
  Image,
  LayoutAnimation,
  type LayoutAnimationConfig,
  signal,
  Text,
  untracked,
  View,
} from "nsh";
import {
  acpImageUri,
  agentCatalog,
  call,
  clipboardWriteImage,
  DIALOG_SURFACE_CLASS,
  isInterruptMarker,
  pathFileName,
  pathStartsWith,
  pathStyle,
  SmeltButton,
  SmeltDialog,
  SmeltIcon,
  SmeltNativeWindowDrag,
  theme,
  workspaceDirectory,
} from "smelt/sdk";
import { MemoryChangesCard } from "./cards.tsx";
import { Composer } from "./composer.tsx";
import {
  type ConversationModel,
  conversationModel,
  type SmeltConversationSpec,
  type SmeltConversationStart,
} from "./conversation_model.ts";
import { EditDiffDialog, type EditDiffDialogState } from "./edit_diff_dialog.tsx";
import { ct } from "./i18n.ts";
import {
  applyPendingConfigSelection,
  canSwitchProvider,
  providerKey,
  buildConversationLayout,
  buildDisplayRows,
  confirmedConfigValue,
  createBottomStickController,
  entryUserText,
  extractTurnAnswerPreview,
  isTransportEnd,
  isTurnActive,
  isUserEntry,
  launchBringsContent,
  overlayModelState,
  overlaySessionConfigs,
  sessionSkills,
  showsEmptyWelcome,
} from "./model.js";
import { diffPartStats, MessageList } from "./message_list.tsx";
import { PromptRail, type PromptRailItem } from "./prompt_rail.tsx";
import { SubagentDrawer } from "./subagents.tsx";

export { forgetConversation } from "./conversation_model.ts";
export type { SmeltConversationSpec, SmeltConversationStart } from "./conversation_model.ts";

/** `<SmeltConversation>` 的命令式接口（`conversationRef` 给出）。 */
export interface SmeltConversationApi {
  /** 往输入框里追加文本（如 `smelt.sessions/send-text`）：接在草稿后面，光标放到末尾并聚焦输入框。 */
  insertText(text: string): void;
}

export interface SmeltConversationProps {
  machine: string | null;
  sessionId: string;
  /** 工作区目录中的 `WorkspaceAcp` 条目（会话页用）；未传时可走 `spec`。 */
  directoryAcp?: any | null;
  /** 嵌入式场景直传规格（自动化运行现场 / 第三方插件用）。 */
  spec?: SmeltConversationSpec | null;
  /** 新起会话的参数（fork / prefill）：只在建会话时用，会话起来以后再连不带它。 */
  start?: SmeltConversationStart | null;
  /** 按 agent 记住的初始配置项（会话自身配置优先覆盖）。 */
  initialConfig?: Array<[string, string]>;
  /** 尚未连上时的占位提示。 */
  placeholder?: string | null;
  /** 嵌入模式（如自动化运行页）：隐藏浮动标题胶囊。 */
  embedded?: boolean;
  /** 是否可见（非活动页时传 false，暂停所有旋转动画）。 */
  active?: boolean;
  /** 浮动标题胶囊显示的会话名（非嵌入模式使用）。 */
  title?: string | null;
  /** 顶栏安全区信息（非嵌入模式避让窗口按钮/拖曳区）。 */
  safeArea?: {
    title_bar?: boolean;
    top_left?: number;
    top_right?: number;
  } | null;
  /** 递增触发输入框聚焦。 */
  focusSeq?: number;
  /** 挂上时给出命令式接口，卸下时给 `null`。 */
  conversationRef?: (api: SmeltConversationApi | null) => void;
  /** 递增触发模型列表刷新（如 Pi 配置变更时）。 */
  refreshModelsSeq?: number;
  readOnly?: boolean;
  style?: any;
  onAtLatestChange?: (atLatest: boolean) => void;
  onFocusIn?: () => void;
  onFork?: (req: { provider_session_id: string; cut: any; prompt: string }) => void;
  onNewSession?: () => void;
  onOpenConversation?: (sid: string) => void;
  onManageCapabilities?: (byAgent: boolean) => void;
  onOpenAgentMemory?: (agentId: string) => void;
  onConfigSelected?: (agentId: string, configId: string, valueId: string) => void;
  onRevealInList?: () => void;
}

function agentMeta(agentId: string): { label: string; icon: string | null } {
  try {
    const found = agentCatalog().conversation_agents.find((a) => a.id === agentId);
    if (found) {
      return {
        label: found.short_label || found.label,
        icon: found.icon || null,
      };
    }
  } catch {
    // fallback
  }
  return { label: agentId || ct("title"), icon: null };
}

function agentShortLabel(agentId: string): string {
  return agentMeta(agentId).label;
}

/** 空对话居中与消息流互换的过渡：位置先快后慢，不回弹；离开的先淡出，新出现的稍后淡入。 */
const WELCOME_LAYOUT_TRANSITION: LayoutAnimationConfig = {
  duration: 260,
  update: { type: "easeInEaseOut" },
  delete: { type: "easeIn", property: "opacity", duration: 140 },
  create: { type: "easeOut", property: "opacity", delay: 80, duration: 220 },
};

export function SmeltConversation(props: SmeltConversationProps) {
  // 换了会话就换一份界面：状态在各自的模型里，界面里只剩这次挂载的临时东西（弹窗、贴底）。
  const sessionKey = computed(() => `${props.machine ?? ""}\0${props.sessionId}`);
  return (
    <Each of={[sessionKey()]} key={(k: string) => k}>
      {() => (
        <ConversationView
          props={props}
          model={untracked(() => conversationModel(props.machine ?? null, props.sessionId))}
        />
      )}
    </Each>
  );
}

function ConversationView(view: { props: SmeltConversationProps; model: ConversationModel }) {
  // 一份界面只对应一段会话：模型和嵌入方的 props 对象在这次挂载里都不会换（换会话是换一份界面）。
  const { props, model } = view;
  const look = theme;
  const visible = computed(() => props.active !== false);

  cleanup(model.attach());
  // 连接参数跟着嵌入方走；对象引用刷新（标题、状态推送）不会重连，模型只在没连上时用它。
  effect(() => {
    model.setLaunch({
      directoryAcp: props.directoryAcp ?? null,
      spec: props.spec ?? null,
      start: props.start ?? null,
      initialConfig: props.initialConfig ?? [],
    });
  });

  const {
    connectError,
    snapshot,
    turnTimings,
    entriesState,
    streamingText,
    cachedView,
    pendingConfigs,
    permissionSubmitting,
    loadingOlder,
    reconnecting,
    streamClosed,
    expandedTurnFolds,
    expandedProcessGroups,
    dismissedNoticeId,
  } = model;

  /** 界面显示的条目：实时的，还没有时用缓存。 */
  const viewEntries = computed(() => {
    const es = entriesState();
    const cached = cachedView();
    if (cached && es.entries.length === 0) return cached;
    return { entries: es.entries, offset: es.window.offset, turnTimings: turnTimings() };
  });

  // 挂上时回到上次读到的地方：上次翻上去了，就从那一行开始；在最新处就贴底。
  const restoreAnchor = model.reading.atLatest ? null : model.reading.anchorKey;
  const atLatest = signal(restoreAnchor == null);
  const readingGlobalIndex = signal<number | null>(null);
  const pinnedPrompt = signal<string | null>(null);

  // 都是会话自己报的：技能取命令列表里的 `skill:` 条目，MCP 是真正起了连接的服务器。
  const loadedSkills = computed(() => sessionSkills(snapshot()?.available_commands));
  const loadedMcpServers = computed<string[]>(() => snapshot()?.mcp_servers ?? []);
  const diffDialog = signal<EditDiffDialogState | null>(null);
  const inspectedSubagent = signal<{ id: string; title: string } | null>(null);
  const imagePreview = signal<{ uri: string; loading: boolean; img: any } | null>(null);
  const imagePreviewCopied = signal(false);
  let imagePreviewCopyTimer: ReturnType<typeof setTimeout> | null = null;

  let listApi: any = null;
  cleanup(() => props.conversationRef?.(null));

  let lastRefreshModelsSeq = props.refreshModelsSeq ?? 0;
  let lastNotifiedAtLatest = atLatest();
  // 开始显示（刚挂上或换了会话）：报给外面现在是不是在最新处。外面按会话记着谁翻上去了，
  // 不报的话上一次挂载留下的那条没人纠正。
  untracked(() => props.onAtLatestChange?.(lastNotifiedAtLatest));

  const { providerOptions, providerSwitchPending, providerSwitchError } = model;
  const currentProvider = computed(() =>
    snapshot()?.conversation_state?.provider ?? props.directoryAcp ?? props.spec,
  );
  const providerSwitchAllowed = computed(() => canSwitchProvider(snapshot(), {
    readOnly: Boolean(props.readOnly),
    pending: providerSwitchPending(),
    provider: currentProvider(),
  }));
  const switchProvider = (target: string) => {
    if (providerSwitchAllowed()) void model.switchProvider(target);
  };

  const agentId = computed(() => {
    const dir = currentProvider();
    if (dir?.agent) return String(dir.agent);
    if (props.spec?.agent) return String(props.spec.agent);
    return "claude";
  });

  const cwd = computed(() => {
    const dir = props.directoryAcp;
    if (typeof dir?.cwd === "string" && dir.cwd.length > 0) return dir.cwd;
    if (typeof props.spec?.cwd === "string" && props.spec.cwd.length > 0) return props.spec.cwd;
    return null;
  });

  const phase = computed(() => String(snapshot()?.phase ?? "connecting"));
  const connecting = computed(() => phase() === "connecting");
  const turnActive = computed(() => isTurnActive(phase()));
  /** 回合进行中、最后一条是助手正文时，它就是还在流式的那条；回合一结束就没有了。 */
  const streamingGlobalIndex = computed(() => {
    if (!turnActive()) return null;
    const { entries, window } = entriesState();
    return entries[entries.length - 1]?.Assistant ? window.offset + entries.length - 1 : null;
  });
  const settled = computed(() => !connecting() && !turnActive());
  const dead = computed(() => phase() === "dead");
  const capabilitiesByAgent = computed(() => Boolean(currentProvider()?.agent_definition_id));

  const effectiveModel = computed(() =>
    overlayModelState(snapshot()?.model ?? null, pendingConfigs()),
  );
  const effectiveConfigs = computed(() =>
    overlaySessionConfigs(snapshot()?.config_options ?? [], pendingConfigs()),
  );

  const layout = computed(() => {
    const view = viewEntries();
    return buildConversationLayout(view.entries, turnActive(), view.offset, view.turnTimings);
  });

  const displayRows = computed(() => {
    const view = viewEntries();
    return buildDisplayRows(
      view.entries,
      layout(),
      view.offset,
      expandedTurnFolds(),
      expandedProcessGroups(),
      diffPartStats,
    );
  });

  const promptItems = computed<PromptRailItem[]>(() => {
    const es = viewEntries();
    const rows = displayRows();
    const out: PromptRailItem[] = [];
    rows.forEach((row: any, rowIndex: number) => {
      if (row.kind !== "entry" || !isUserEntry(row.entry)) return;
      const text = entryUserText(row.entry).trim();
      if (!text || isInterruptMarker(text)) return;
      out.push({
        globalIndex: row.globalIndex,
        rowIndex,
        text,
        answer: extractTurnAnswerPreview(es.entries, row.entryIndex),
      });
    });
    return out;
  });

  const latestUserGlobalIndex = computed(() => {
    const es = viewEntries();
    let local: number | null = null;
    for (let i = es.entries.length - 1; i >= 0; i--) {
      const entry = es.entries[i];
      if (isUserEntry(entry) && !isInterruptMarker(entryUserText(entry))) {
        local = i;
        break;
      }
    }
    return local != null ? es.offset + local : null;
  });

  const canFork = computed(() =>
    Boolean(props.onFork && snapshot()?.acp_session_id && !props.embedded && !snapshot()?.conversation_state?.provider),
  );

  // 响应外部模型刷新信号（如 Pi 配置变化）
  effect(() => {
    const seq = props.refreshModelsSeq ?? 0;
    if (seq > 0 && seq !== lastRefreshModelsSeq) {
      lastRefreshModelsSeq = seq;
      model.sendAction("RefreshModels");
    }
  });

  const sendAction = (action: unknown, imageRefs?: string[]) => model.sendAction(action, imageRefs);

  const clearImagePreviewCopyTimer = () => {
    if (imagePreviewCopyTimer != null) {
      clearTimeout(imagePreviewCopyTimer);
      imagePreviewCopyTimer = null;
    }
    imagePreviewCopied.set(false);
  };

  cleanup(clearImagePreviewCopyTimer);

  const closeImagePreview = () => {
    clearImagePreviewCopyTimer();
    imagePreview.set(null);
  };

  const handleCopyPreviewImage = () => {
    const preview = imagePreview();
    if (!preview) return;
    const img = preview.img;
    const payload = {
      ref_id: typeof img?.ref_id === "string" && img.ref_id.length > 0 ? img.ref_id : null,
      data_b64: typeof img?.data_b64 === "string" && img.data_b64.length > 0 ? img.data_b64 : null,
      mime: typeof img?.mime === "string" && img.mime.length > 0 ? img.mime : null,
      data_uri: typeof preview.uri === "string" && preview.uri.length > 0 ? preview.uri : null,
    };
    if (!payload.ref_id && !payload.data_b64 && !payload.data_uri) return;
    void clipboardWriteImage(payload)
      .then(() => {
        imagePreviewCopied.set(true);
        if (imagePreviewCopyTimer != null) clearTimeout(imagePreviewCopyTimer);
        imagePreviewCopyTimer = setTimeout(() => {
          imagePreviewCopied.set(false);
          imagePreviewCopyTimer = null;
        }, 1500);
      })
      .catch(() => {});
  };

  const handlePreviewImage = (img: any) => {
    const quick =
      typeof img?.preview_uri === "string" && img.preview_uri.length > 0
        ? img.preview_uri
        : typeof img?.data_b64 === "string" && img.data_b64.length > 0
          ? `data:${img.mime || "image/png"};base64,${img.data_b64}`
          : "";
    if (!quick && !img?.ref_id) return;
    clearImagePreviewCopyTimer();
    imagePreview.set({ uri: quick, loading: Boolean(img?.ref_id), img });
    if (img?.ref_id) {
      acpImageUri(img.ref_id)
        .then((fullUri) => {
          const cur = imagePreview();
          if (cur == null || cur.img !== img) return;
          if (fullUri) {
            imagePreview.set({ uri: fullUri, loading: false, img });
          } else {
            imagePreview.set({ uri: quick, loading: false, img });
          }
        })
        .catch(() => {
          const cur = imagePreview();
          if (cur != null && cur.img === img) imagePreview.set({ uri: quick, loading: false, img });
        });
    }
  };

  const handleSelectConfig = (configId: string, valueId: string, boolVal?: boolean) => {
    const confirmed = confirmedConfigValue(
      configId,
      snapshot()?.config_options ?? [],
      snapshot()?.model ?? null,
    );
    pendingConfigs.set(applyPendingConfigSelection(pendingConfigs(), configId, valueId, confirmed));
    sendAction({
      SetConfigOption: {
        config_id: configId,
        value_id: valueId,
        boolean: boolVal ?? null,
      },
    });
    props.onConfigSelected?.(agentId(), configId, valueId);
  };

  const updateAtLatest = (next: boolean) => {
    if (atLatest() !== next) atLatest.set(next);
    model.reading.atLatest = next;
    if (lastNotifiedAtLatest !== next) {
      lastNotifiedAtLatest = next;
      props.onAtLatestChange?.(next);
    }
  };

  const bottomStick = createBottomStickController({
    scrollToEnd: (opts: { animated?: boolean }) => listApi?.scrollToEnd?.(opts),
    setAtLatest: updateAtLatest,
  });
  cleanup(bottomStick.cancel);

  /** 用户主动发消息后立刻无动画跳到底，并在新气泡/回复落地后的布局帧持续补贴底。 */
  const scrollToBottomAfterSend = () => {
    bottomStick.trigger({ animated: false });
  };

  effect(() => {
    // 订阅行数与流式文本变化：仅在发送后贴底窗口激活时经 rAF 合并补贴底。
    displayRows().length;
    streamingText().length;
    bottomStick.onContentGrew();
  });

  const handleViewableRange = (firstRowIdx: number, _lastRowIdx: number) => {
    const rows = displayRows();
    const firstRow = rows[firstRowIdx];
    model.reading.anchorKey = firstRow?.key ?? null;
    const firstGlobal = firstRow?.globalIndex ?? 0;
    const prompts = promptItems();
    let currentPrompt: PromptRailItem | null = null;
    for (const p of prompts) {
      if (p.globalIndex <= firstGlobal) {
        currentPrompt = p;
      } else {
        break;
      }
    }
    readingGlobalIndex.set(currentPrompt?.globalIndex ?? prompts[0]?.globalIndex ?? null);
    // 当最近的提问已经滚到视口上方时，在顶栏胶囊吸顶显示该提问
    if (currentPrompt && currentPrompt.rowIndex < firstRowIdx) {
      pinnedPrompt.set(currentPrompt.text);
    } else {
      pinnedPrompt.set(null);
    }
  };

  const visibleNotice = computed(() => {
    const n = snapshot()?.notice;
    if (!n || !n.text || n.id === dismissedNoticeId()) return null;
    return n;
  });

  const retryInfo = computed(() => snapshot()?.provider_retry ?? null);

  const showTitlePill = computed(() => !props.embedded && Boolean(props.title));
  const titleBarTopPad = computed(() => (showTitlePill() || props.safeArea?.title_bar ? 48 : 16));
  const currentAgentMeta = computed(() => agentMeta(agentId()));
  // 对话所在的项目名：cwd 落在打开的某个项目里（含它的工作树）才算，取最深的那个根。
  // 智能体自己的目录、工作台对话的托管目录都不是项目，不显示。
  const projectName = computed(() => {
    const dir = cwd();
    if (!dir) return null;
    const style = pathStyle(props.machine);
    const roots: string[] = workspaceDirectory(props.machine)?.projects ?? [];
    let best: string | null = null;
    for (const root of roots) {
      if (!pathStartsWith(style, dir, root)) continue;
      if (best == null || root.length > best.length) best = root;
    }
    return best ? pathFileName(style, best) : null;
  });
  const bringsContent = computed(() =>
    launchBringsContent({ dirAcp: props.directoryAcp, start: props.start }),
  );
  // 空对话：输入框移到中间，上面是标题。
  const showEmptyWelcome = computed(() =>
    showsEmptyWelcome({
      embedded: Boolean(props.embedded),
      phase: phase(),
      replayingHistory: Boolean(snapshot()?.replaying_history),
      bringsContent: bringsContent(),
      connectFailed: connectError() != null,
      loadingOlder: loadingOlder(),
      entryCount: viewEntries().entries.length,
      loadedOffset: entriesState().window.offset,
    }),
  );
  // 居中和消息流之间切换（发出第一条、续接回来是空的、连接失败）不跳：输入框滑到新位置、
  // 收成一行。换会话是新挂一份界面，不过渡；减弱动态时 NSH 直接落位。
  let lastWelcome: boolean | null = null;
  effect(() => {
    const shown = showEmptyWelcome();
    if (lastWelcome != null && lastWelcome !== shown) {
      LayoutAnimation.configureNext(WELCOME_LAYOUT_TRANSITION);
    }
    lastWelcome = shown;
  });
  const noEntries = computed(
    () => entriesState().entries.length === 0 && entriesState().window.offset === 0,
  );
  const showEndedEmpty = computed(() => dead() && !reconnecting() && noEntries());
  /** 结束态的按钮只需重新订阅：流关了且只是连接断了，会话可能还活着，不能杀进程重启。 */
  const reconnectOnly = computed(() => streamClosed() && isTransportEnd(snapshot()));
  const restartOrReconnect = () => {
    if (reconnectOnly()) model.reconnect(true);
    else model.restart();
  };

  return (
    <View
      onPressDown={() => props.onFocusIn?.()}
      style={{
        position: "relative",
        flex: 1,
        width: "100%",
        height: "100%",
        minWidth: 0,
        minHeight: 0,
        flexDirection: "row",
        overflow: "hidden",
        ...(props.style ?? {}),
      }}
    >
      {/* 主对话列 */}
      <View
        style={{
          position: "relative",
          flex: 1,
          minWidth: 0,
          minHeight: 0,
        }}
      >
        {/* 顶栏窗口拖曳带（非嵌入且占顶栏时） */}
        <If when={!props.embedded && Boolean(props.safeArea?.title_bar)}>
          <View
            style={{
              position: "absolute",
              top: 0,
              left: 0,
              right: 0,
              height: 34,
              zIndex: 5,
            }}
          >
            <SmeltNativeWindowDrag style={{ width: "100%", height: "100%" }} />
          </View>
        </If>

        {/* 浮动居中标题 / 吸顶提问胶囊 */}
        <If when={showTitlePill()}>
          <View
            style={{
              position: "absolute",
              top: 10,
              left: 0,
              right: 0,
              height: 28,
              alignItems: "center",
              justifyContent: "center",
              pointerEvents: "box-none",
              zIndex: 10,
            }}
          >
            <SmeltButton
              variant="floating"
              shape="pill"
              label={pinnedPrompt() ?? props.title ?? ct("title")}
              tooltip={
                effectiveModel()?.current_name
                  ? `${props.title ?? ct("title")} · ${effectiveModel().current_name}`
                  : (props.title ?? ct("title"))
              }
              class={pinnedPrompt() ? "max-w-120" : "max-w-60"}
              onPress={() => props.onRevealInList?.()}
            />
          </View>
        </If>

        {/* 空对话：输入框移到中间，标题贴在它上面 */}
        <If when={showEmptyWelcome()}>
          <View
            style={{
              flexGrow: 1,
              flexBasis: 0,
              minHeight: 0,
              alignItems: "center",
              justifyContent: "flex-end",
              paddingTop: titleBarTopPad(),
              paddingHorizontal: 32,
              paddingBottom: 20,
            }}
          >
            <View style={{ flexDirection: "row", alignItems: "center", gap: 12, maxWidth: 736 }}>
              <If when={Boolean(currentAgentMeta().icon)}>
                <SmeltIcon path={currentAgentMeta().icon!} size={26} color={look().palette.text} />
              </If>
              <Text
                class="text-foreground"
                style={{
                  numberOfLines: 1,
                  flexShrink: 1,
                  fontSize: 26,
                  lineHeight: 34,
                  fontWeight: 500,
                }}
              >
                {projectName()
                  ? ct("empty.heading_in", { name: projectName() ?? "" })
                  : ct("empty.heading")}
              </Text>
            </View>
          </View>
        </If>

        {/* 消息流主体或启动 / 结束 */}
        <If when={!showEmptyWelcome()}>
          <If
            when={
              (viewEntries().entries.length > 0 || (snapshot() != null && !reconnecting())) &&
              !showEndedEmpty()
            }
            else={
              <View style={{ flex: 1, alignItems: "center", justifyContent: "center", gap: 12, padding: 24 }}>
                <If
                  when={showEndedEmpty()}
                  else={
                    <If
                      when={connectError() == null}
                      else={
                        <View style={{ alignItems: "center", gap: 12, maxWidth: 420 }}>
                          <View class="w-11 h-11 rounded-full items-center justify-center bg-bad/12 border border-bad">
                            <SmeltIcon path="icons/circle-x.svg" size={20} color={look().palette.bad} />
                          </View>
                          <Text
                            class="text-(length:--type-ui) text-muted-foreground"
                            style={{
                              textAlign: "center",
                            }}
                          >
                            {connectError() ?? ""}
                          </Text>
                          <SmeltButton
                            variant="primary"
                            size="sm"
                            label={ct("action.retry")}
                            onPress={() => model.reconnect()}
                          />
                        </View>
                      }
                    >
                      <SmeltIcon spin={visible()} size={16} color={look().palette.muted} />
                      <Text class="text-(length:--type-ui) text-muted-foreground">
                        {reconnecting()
                          ? ct("status.reconnecting")
                          : props.placeholder || ct("status.opening")}
                      </Text>
                    </If>
                  }
                >
                  <View style={{ alignItems: "center", gap: 12, maxWidth: 420 }}>
                    <View class="w-12 h-12 rounded-full items-center justify-center bg-bad/12 border border-bad">
                      <SmeltIcon path="icons/circle-x.svg" size={22} color={look().palette.bad} />
                    </View>
                    <Text
                      class="text-foreground"
                      style={{
                        fontSize: 18,
                        fontWeight: 600,
                        textAlign: "center",
                      }}
                    >
                      {ct("ended.title")}
                    </Text>
                    <Text
                      class="text-(length:--type-ui) text-muted-foreground"
                      style={{
                        textAlign: "center",
                      }}
                    >
                      {snapshot()?.end_reason || ct("status.disconnected")}
                    </Text>
                    <SmeltButton
                      variant="primary"
                      label={
                        reconnectOnly()
                          ? ct("action.reconnect")
                          : snapshot()?.history_session_id
                            ? ct("ended.resume")
                            : ct("ended.new")
                      }
                      onPress={restartOrReconnect}
                    />
                  </View>
                </If>
              </View>
            }
          >
            <MessageList
              rows={displayRows}
              visible={visible}
              machine={() => props.machine ?? null}
              sessionId={() => props.sessionId}
              cwd={cwd}
              hasOlderHistory={() => entriesState().window.offset > 0}
              loadingOlder={loadingOlder}
              atLatest={atLatest}
              settled={settled}
              streamingGlobalIndex={streamingGlobalIndex}
              streamingText={streamingText}
              latestUserGlobalIndex={latestUserGlobalIndex}
              canFork={canFork}
              supportsRewind={() => Boolean(snapshot()?.supports_rewind)}
              liveSubagents={() => snapshot()?.subagents ?? []}
              topPadding={titleBarTopPad}
              listRef={(api) => {
                listApi = api;
              }}
              onLoadOlder={() => void model.loadOlder()}
              onViewableRange={handleViewableRange}
              onScrollAtLatestChange={(nearEnd) => bottomStick.onViewableAtLatest(nearEnd)}
              onUserScroll={() => bottomStick.cancel()}
              onJumpToLatest={() => bottomStick.trigger({ animated: !turnActive() })}
              expandedTools={model.expandedTools}
              expandedThoughts={model.expandedThoughts}
              expandedTaskNotes={model.expandedTaskNotes}
              initialScrollKey={restoreAnchor}
              onToggleTurnFold={(key) => model.toggleTurnFold(key)}
              onToggleProcessGroup={(key) => model.toggleProcessGroup(key)}
              onOpenDiff={(d) => diffDialog.set(d)}
              onPreviewImage={handlePreviewImage}
              onForkAt={(globalIndex, role) => {
                const acpId = snapshot()?.acp_session_id;
                const onFork = props.onFork;
                if (!acpId || !onFork) return;
                const editing = role === "user";
                if (editing && (!snapshot()?.supports_rewind || latestUserGlobalIndex() === globalIndex)) {
                  return;
                }
                // 同文本提问的序号要数整段对话，手里只有最近几页，切点让运行时算。
                void call(props.machine ?? null, "conversation.fork_cut", {
                  session_id: props.sessionId,
                  entry_index: globalIndex,
                  side: editing ? "before" : "after",
                })
                  .then((res: any) => {
                    const cut = res?.cut ?? null;
                    if (editing && !cut) return;
                    onFork({ provider_session_id: acpId, cut, prompt: editing ? cut.text : "" });
                  })
                  .catch((err) => console.error("[conversation] 算分叉切点失败：", err));
              }}
              onEditResendAt={(globalIndex, _text) => {
                sendAction({ RewindToMessage: { entry_index: globalIndex } });
              }}
              onRetryTurn={() => {
                sendAction("RetryLastTurn");
                scrollToBottomAfterSend();
              }}
              onInspectSubagent={(sub) => inspectedSubagent.set(sub)}
              onOpenConversation={props.onOpenConversation}
            />
          </If>
        </If>

        {/* 左侧提问导航刻度列 */}
        <PromptRail
          prompts={promptItems}
          readingGlobalIndex={readingGlobalIndex}
          onJump={(item) => {
            bottomStick.cancel();
            readingGlobalIndex.set(item.globalIndex);
            listApi?.scrollToIndex?.({ index: item.rowIndex, animated: true });
          }}
          onScrub={(item) => {
            bottomStick.cancel();
            readingGlobalIndex.set(item.globalIndex);
            listApi?.scrollToIndex?.({ index: item.rowIndex, animated: false });
          }}
        />

        {/* 状态横幅（启动进度 / Provider 重试 / 一次性 Notice / 断连重启） */}
        <If when={Boolean(snapshot()?.status_line) && (connecting() || turnActive())}>
          <View
            style={{
              width: "100%",
              maxWidth: 800,
              alignSelf: "center",
              paddingHorizontal: 22,
              paddingBottom: 6,
              flexDirection: "row",
              alignItems: "center",
              gap: 6,
            }}
          >
            <SmeltIcon spin={visible()} size={12} color={look().palette.muted} />
            <Text class="text-(length:--type-text-xsmall) text-muted-foreground">
              {snapshot()?.status_line ?? ""}
            </Text>
          </View>
        </If>

        <If when={retryInfo() != null}>
          <View style={{ width: "100%", alignItems: "center", paddingHorizontal: 16, paddingBottom: 6 }}>
            <View
              class="w-full px-3 py-2 rounded-xl bg-soft border border-border flex-row items-center gap-2"
              style={{ maxWidth: 768 }}
            >
              <SmeltIcon spin={visible()} size={12} color={look().palette.muted} />
              <Text class="flex-1 text-(length:--type-text-xsmall) text-foreground">
                {ct("status.retrying", {
                  attempt: retryInfo()?.attempt ?? 1,
                  max: retryInfo()?.max_attempts ?? 1,
                })}{" "}
                {retryInfo()?.error ?? ""}
              </Text>
            </View>
          </View>
        </If>

        <If when={visibleNotice() != null}>
          <View style={{ width: "100%", alignItems: "center", paddingHorizontal: 16, paddingBottom: 6 }}>
            <View
              class="w-full px-3 py-1.5 rounded-xl bg-need/12 border border-border flex-row items-center gap-2"
              style={{ maxWidth: 768 }}
            >
              <Text class="flex-1 text-(length:--type-text-xsmall) text-need">
                {visibleNotice()?.text ?? ""}
              </Text>
              <SmeltButton
                variant="dismiss"
                size="xs"
                icon="icons/close.svg"
                onPress={() => {
                  const id = visibleNotice()?.id;
                  if (id != null) dismissedNoticeId.set(id);
                }}
              />
            </View>
          </View>
        </If>

        <If when={dead() && !noEntries()}>
          <View style={{ width: "100%", alignItems: "center", paddingHorizontal: 16, paddingBottom: 6 }}>
            <If
              when={!reconnecting()}
              else={
                <View class="w-full px-3.5 py-2 flex-row items-center gap-2.5" style={{ maxWidth: 768 }}>
                  <SmeltIcon spin={visible()} size={14} color={look().palette.muted} />
                  <Text class="flex-1 text-(length:--type-ui) text-muted-foreground">
                    {ct("status.reconnecting")}
                  </Text>
                </View>
              }
            >
              <View
                class="w-full px-3.5 py-2 rounded-xl bg-bad/12 border border-bad flex-row items-center gap-2.5"
                style={{ maxWidth: 768 }}
              >
                <SmeltIcon path="icons/circle-x.svg" size={14} color={look().palette.bad} />
                <Text class="flex-1 text-(length:--type-ui) text-foreground">
                  {snapshot()?.end_reason || ct("status.disconnected")}
                </Text>
                <SmeltButton
                  variant="primary"
                  size="sm"
                  label={reconnectOnly() ? ct("action.reconnect") : ct("action.restart")}
                  onPress={restartOrReconnect}
                />
              </View>
            </If>
          </View>
        </If>

        {/* 本轮记忆变更审核卡 */}
        <MemoryChangesCard
          machine={() => props.machine ?? null}
          changes={() => snapshot()?.memory_changes ?? null}
          onOpenAgentMemory={props.onOpenAgentMemory}
        />

        {/* 底部输入栏 */}
        <Composer
          machine={() => props.machine ?? null}
          cwd={cwd}
          visible={visible}
          readOnly={() => Boolean(props.readOnly) || providerSwitchPending()}
          providerOptions={providerOptions}
          providerKey={() => providerKey(currentProvider())}
          providerLabel={() => providerOptions().find(
            (option) => option.id === providerKey(currentProvider()),
          )?.label ?? agentShortLabel(agentId())}
          providerSwitchAllowed={providerSwitchAllowed}
          providerSwitchPending={providerSwitchPending}
          providerSwitchError={providerSwitchError}
          onSwitchProvider={(target) => void switchProvider(target)}
          turnActive={turnActive}
          dead={dead}
          supportsImage={() => snapshot()?.supports_image !== false}
          supportsCompaction={() => Boolean(snapshot()?.supports_compaction)}
          compacting={() => Boolean(snapshot()?.compacting)}
          fallbackModelLabel={() => agentShortLabel(agentId())}
          model={effectiveModel}
          configs={effectiveConfigs}
          pendingConfigCount={() => pendingConfigs().length}
          availableCommands={() => snapshot()?.available_commands ?? []}
          skills={loadedSkills}
          mcpServers={loadedMcpServers}
          capabilitiesByAgent={capabilitiesByAgent}
          permissions={() => snapshot()?.pending_permissions ?? []}
          permissionSubmitting={permissionSubmitting}
          elicitation={() => snapshot()?.pending_elicitation ?? null}
          plan={() => snapshot()?.plan ?? null}
          pendingPrompts={() => snapshot()?.pending_prompts ?? []}
          queuedSteering={() => snapshot()?.queued_steering ?? []}
          queuedFollowUp={() => snapshot()?.queued_follow_up ?? []}
          subagents={() => snapshot()?.subagents ?? []}
          backgroundTasks={() => snapshot()?.background_tasks ?? []}
          usage={() => snapshot()?.usage ?? null}
          usageBreakdown={() => snapshot()?.usage_breakdown ?? null}
          focusSeq={() => props.focusSeq ?? 0}
          roomy={showEmptyWelcome}
          conversation={model}
          composerRef={(api) => {
            props.conversationRef?.({ insertText: (text) => api.insert(text) });
          }}
          onSend={(text, imageRefs, followUp) => {
            const payload = followUp
              ? { FollowUp: { text, images: [], delivery_id: null } }
              : { Prompt: { text, images: [], delivery_id: null } };
            sendAction(payload, imageRefs);
            scrollToBottomAfterSend();
          }}
          onCancel={() => sendAction("Cancel")}
          onForceRestart={() => model.restart()}
          onSelectConfig={handleSelectConfig}
          onCompact={() => sendAction("Compact")}
          onNewSession={props.onNewSession}
          onPermissionSelect={(toolCallId, optionId) => {
            permissionSubmitting.set(true);
            sendAction({ PermissionSelect: { tool_call_id: toolCallId, option_id: optionId } });
          }}
          onElicitChoose={(fieldIx, optIx) =>
            sendAction({ ElicitationChoose: { field_ix: fieldIx, opt_ix: optIx } })
          }
          onElicitText={(fieldIx, value) =>
            sendAction({ ElicitationText: { field_ix: fieldIx, value } })
          }
          onElicitSubmit={() => sendAction("ElicitationSubmit")}
          onElicitDismiss={() => sendAction("ElicitationDismiss")}
          onDeliverQueuedNow={(text) => {
            sendAction({ DeliverQueuedNow: { text } });
            scrollToBottomAfterSend();
          }}
          onWithdrawPendingPrompt={(id) => sendAction({ WithdrawPendingPrompt: { id } })}
          onClearQueue={() => sendAction("ClearQueue")}
          onStopSubagent={(id) => sendAction({ StopSubagent: { id } })}
          onInspectSubagent={(sub) => inspectedSubagent.set({ id: sub.id, title: sub.title })}
          onStopBackgroundTask={(id) => sendAction({ StopBackgroundTask: { id } })}
          onManageCapabilities={
            props.onManageCapabilities
              ? () => props.onManageCapabilities?.(capabilitiesByAgent())
              : undefined
          }
          onPreviewAttachment={(att) => handlePreviewImage(att)}
          onFocusIn={props.onFocusIn}
        />

        {/* 空对话：和上面的标题区等高，把输入框撑在中间 */}
        <If when={showEmptyWelcome()}>
          <View style={{ flexGrow: 1, flexBasis: 0, minHeight: 0 }} />
        </If>
      </View>

      {/* 子智能体详情侧抽屉 */}
      <SubagentDrawer
        inspected={inspectedSubagent}
        entries={() => entriesState().entries}
        subagents={() => snapshot()?.subagents ?? []}
        cwd={cwd}
        machine={() => props.machine ?? null}
        onClose={() => inspectedSubagent.set(null)}
      />

      {/* 文件差异弹窗 */}
      <EditDiffDialog dialog={diffDialog} onClose={() => diffDialog.set(null)} />

      {/* 大图预览弹窗 */}
      <SmeltDialog
        open={imagePreview() != null}
        onOpenChange={({ open }: any) => {
          if (!open) closeImagePreview();
        }}
        class="m-auto"
      >
        <If when={imagePreview() != null}>
          <View
            class={`${DIALOG_SURFACE_CLASS} p-3.5 gap-2.5`}
            style={{
              width: 860,
              maxWidth: "90%",
              height: 620,
              maxHeight: "84%",
            }}
          >
            <View style={{ flexDirection: "row", alignItems: "center", justifyContent: "space-between" }}>
              <Text class="text-(length:--type-ui) leading-(--leading-ui) text-muted-foreground">
                {ct("image.preview")}
              </Text>
              <View style={{ flexDirection: "row", alignItems: "center", gap: 4 }}>
                <SmeltButton
                  variant="quiet"
                  size="sm"
                  icon={imagePreviewCopied() ? "icons/check.svg" : "icons/copy.svg"}
                  label={imagePreviewCopied() ? ct("action.copied") : ct("action.copy_image")}
                  onPress={handleCopyPreviewImage}
                />
                <SmeltButton variant="quiet" size="sm" icon="icons/close.svg" onPress={closeImagePreview} />
              </View>
            </View>
            <View style={{ flex: 1, minHeight: 0, alignItems: "center", justifyContent: "center" }}>
              <If when={Boolean(imagePreview()?.uri)}>
                <Image
                  src={imagePreview()!.uri}
                  style={{ width: "100%", height: "100%", objectFit: "contain" }}
                />
              </If>
            </View>
          </View>
        </If>
      </SmeltDialog>
    </View>
  );
}
