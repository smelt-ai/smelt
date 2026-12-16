//! 会话状态通道与 hook/OSC 相位归约。
//!
//! `SessionState` / `Phase` 是守护里几乎所有模块的扇出中心。从 `main.rs` 整块搬出，
//! 让 ACP / 目录 / 总线依赖这一层而不是 crate 根，避免后续再拆时形成 sibling 循环。

use std::sync::atomic::{AtomicU64, Ordering};

use smelt_core::agent_event::{
    AGENT_EVENT_MIN_VERSION, AGENT_EVENT_VERSION, AgentEvent, AgentEventKind, Occupancy,
};
use smelt_core::agent_kind::TerminalAgentKind;
use smelt_core::osc::{ProgramBlockedKind, ProgramState, ProgramStatus};

pub(crate) fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 「待处理」那一行，只存一份：智能体（或终端里的程序）的原话，或运行时自己说的话。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PendingLine {
    /// 原话，各端原样显示。
    Said(String),
    /// 运行时自己说的话的种类和参数，各端按自己的语言说。
    Note(smelt_event_protocol::SessionNote),
}

impl PendingLine {
    pub(crate) fn said(text: Option<String>) -> Option<Self> {
        text.map(Self::Said)
    }

    /// 线上的 `pending_question`：原话，或运行时那句（运行时不设语言，是英文）。不认识
    /// `pending_note` 的旧客户端显示它。
    pub(crate) fn question(&self) -> Option<String> {
        match self {
            Self::Said(text) => Some(text.clone()),
            Self::Note(note) => note.text(),
        }
    }

    pub(crate) fn note(&self) -> Option<&smelt_event_protocol::SessionNote> {
        match self {
            Self::Said(_) => None,
            Self::Note(note) => Some(note),
        }
    }
}

/// 「待处理」拆成线上的两个字段（在 [`SessionState`] 里摊平）：`pending_question` 总有（没有
/// 时为 null），`pending_note` 只有运行时自己说的话才有。
fn serialize_pending<S: serde::Serializer>(
    pending: &Option<PendingLine>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeMap;
    let note = pending.as_ref().and_then(PendingLine::note);
    let mut map = serializer.serialize_map(Some(1 + usize::from(note.is_some())))?;
    map.serialize_entry(
        "pending_question",
        &pending.as_ref().and_then(PendingLine::question),
    )?;
    if let Some(note) = note {
        map.serialize_entry("pending_note", note)?;
    }
    map.end()
}

/// 会话状态通道（见 docs/notification-architecture.md）。只有 hook 事件归约
/// （`agent_event` op）、OSC 7501 程序状态和 ACP 投影能改变 phase。OSC 标题不是会话名，
/// BEL 和 OSC 9/99/777 只作信息通知。schema 定死，字段不够用再加，不删不改类型——远程端/GUI
/// 都按这份 schema 解码。
#[derive(Clone, serde::Serialize)]
pub(crate) struct SessionState {
    pub(crate) id: String,
    /// 仅 daemon 内部使用的 runtime 代际；序列化时不暴露给旧客户端。revision 只能
    /// 解决同一实例的乱序，实例被删除或同 ID 重建后还需要它拒绝迟到事件。
    #[serde(skip)]
    pub(crate) instance: u64,
    pub(crate) cwd: Option<String>,
    /// claude / codex / copilot（来自 spawn 时的 launch 命令）。
    pub(crate) launch: Option<String>,
    /// 结构化 hook 实际上报并经终端 agent 注册表确认的 provider。它描述当前在
    /// shell 中运行的 agent，与不可变的启动命令 `launch` 分开。
    pub(crate) provider: Option<String>,
    /// 会话里的 agent 进程向守护证明身份用的令牌（智能体记忆等 daemon op 要它）。只进
    /// 受控子进程环境和 handoff，不进 list/subscribe，其它 agent 知道 session id 也冒充不了。
    #[serde(skip)]
    pub(crate) agent_token: String,
    /// 会话名。非空的 provider 标题（`SessionTitleChanged`，或 ACP 的
    /// `session_title`）直接替换。还没有名字时，首条能抽出标题的 prompt 写一次。
    /// 已有名字不被后来的 prompt 改掉。换对话时清空。OSC 0/2 不是会话名。
    pub(crate) title: Option<String>,
    /// 该终端绑定的 provider 会话 id（Copilot `sessionId` 等）。由每条 hook 携带，
    /// 因此 TUI 内部 `/resume`、退出重开都会自动改写，不需要另外的握手或代次推断。
    /// None = 这家 provider 的 hook 不带 id，或还没有事件到达。
    ///
    /// 它是「侧栏这条会话对应哪段历史存档」的唯一可信来源：重命名据此写入
    /// 历史标题覆盖层，标题解析、复制会话 id 也据此跟随。CLI 进程退出
    /// （`SessionEnded`）之后 id 仍留着，桌面退出后还要对上这段对话。
    /// 能不能续接不看这里，看 [`Self::cli_exited`]。
    #[serde(default)]
    pub(crate) conversation_id: Option<String>,
    /// 用户给 `conversation_id` 那段对话起的名字。只是 `history_title` 的投影，由
    /// [`crate::terminal_names`] 在换对话、改名时写；`conversation_id` 变了就清掉。
    #[serde(default)]
    pub(crate) custom_title: Option<String>,
    /// 各端显示的这段对话的名字（侧栏的对话行、菜单栏、资源页）。同一段对话里每一格都是
    /// 同一个值。和 [`Self::name`] 一样只由 [`crate::session_names`] 按工作区目录现算后写，
    /// 不在目录里的会话没有。
    #[serde(default)]
    pub(crate) conversation_name: Option<String>,
    /// 各端显示的这一格自己的名字（分屏的子行、手机上的一格）。只有一格时和
    /// [`Self::conversation_name`] 相同。
    #[serde(default)]
    pub(crate) name: Option<String>,
    /// CLI 进程已经退出、终端回到 shell。`SessionEnded` 置位；之后又有
    /// `SessionStarted`，或相位门控放行的活事件，再清掉。对话 id 不受影响。
    /// 为 true 时这条终端不能 `--resume`（见 `resume_of`）。不发 SessionEnd 的
    /// provider 一直是 false。
    #[serde(default)]
    pub(crate) cli_exited: bool,
    pub(crate) phase: Phase,
    /// unix 秒。「空转多久了」靠它算——作战地图用。
    pub(crate) phase_since: u64,
    /// unix 秒，这一轮从什么时候开始忙（见 [`Phase::in_turn`]）；不在一轮里时为 0。
    /// 各端会话列表上的「本轮已运行」都按它算：一轮里思考、跑工具、等审批来回切换
    /// 不重置，回到空闲 / 结束才清掉。`phase_since` 每换一个阶段就变，不能拿来算。
    pub(crate) turn_started_at: u64,
    /// 「待处理」那一行：在问什么、在做什么，或运行时自己要说的话——远程遥控的命脉，
    /// Phase 6 的 action 门闩靠它判断能不能安全写入。上线拆成 `pending_question` 和
    /// `pending_note` 两个字段，见 [`PendingLine`]。
    #[serde(flatten, serialize_with = "serialize_pending")]
    pub(crate) pending: Option<PendingLine>,
    /// 对话会话正在等的那个请求的身份（`permission:<请求 id>` / `elicitation:<卡片 id>`），
    /// 客户端靠它分辨「还是不是同一个请求」。终端会话没有。只属于这个进程里的运行时，不落盘。
    #[serde(skip)]
    pub(crate) pending_request: Option<String>,
    /// 最近结束的那轮对应的外部投递（`conversation.prompt` 的 `delivery_id`）；用户自己
    /// 说的那轮是 `None`。订阅方看到自己的 id 就去 `conversation.turn_result` 取结果。
    /// 只属于这个进程里的运行时，不落盘。
    #[serde(skip)]
    pub(crate) completed_delivery_id: Option<String>,
    /// 累计花费口径（各轮 cache_read 都加了），**不是**上下文占用，不能当余量分母。
    /// 见 session_history::SessionSummary.total_tokens；目前没接，先占位。
    pub(crate) tokens_used: Option<u64>,
    /// 会话目录所在仓库的当前分支，由 [`crate::session_branch`] 维护。
    pub(crate) branch: Option<String>,
    /// 撞车预警要用；目前没接（见 smelt_git::GitStatusData），先占位。
    pub(crate) dirty_files: Vec<String>,
    /// 本 daemon 进程内全局单调递增的状态版本。状态锁只保证修改互斥，修改后的
    /// 广播仍可能被线程调度倒序；订阅端用它拒绝旧快照覆盖新事实。
    pub(crate) revision: u64,
    pub(crate) updated_at: u64,
    /// 已收到 smelt-notify 的结构化 hook 事件或 OSC 7501 程序状态。SessionStart 就会置位，
    /// 用来关掉 OSC/BEL 双通知；单独还不表示相位已经权威。
    pub(crate) structured_events: bool,
    /// 已收到回合级 hook / OSC 7501 / ACP 生命周期事件。
    #[serde(default)]
    pub(crate) turn_events: bool,
    /// 最近收到的归一化 hook 协议版本；尚未收到结构化事件时为 None。
    pub(crate) agent_event_version: Option<u32>,
    /// 等待状态的来源身份，仅供 reducer 防止无关子任务/工具完成误清等待。
    #[serde(skip)]
    pub(crate) active_blocker: Option<AgentBlocker>,
    /// hook 报过开始、还没报完的工具。审批不带 `tool_use_id` 时（Claude 的 PermissionRequest），
    /// 按同一智能体、同名同参数从这里找回它是哪一次调用。回合开始、结束时清空。
    #[serde(skip)]
    pub(crate) hook_tools_running: Vec<RunningHookTool>,
    /// 终端里的程序用 OSC 7501 报出的根记录。活跃时相位以它为准：它自己把后台子智能体、
    /// 自动重试都算进去了，hook 这时只在 `working` 下细分工具名，以及报进程退出。
    /// 根记录被 `clear`、终端 `RIS`、进程退出时清掉；`done` / `error` 跨过新提示符后
    /// 标为 `exited_to_prompt`，让随后新起的 hook 会话接管相位。
    #[serde(skip)]
    pub(crate) program_status: Option<ProgramStatusRecord>,
    /// 来自结构化 hook 的 `structured_events` 基线，用于 7501 撤回时还原而不误删 hook 能力。
    #[serde(skip)]
    pub(crate) hook_structured: bool,
    /// 来自结构化 hook 的 `turn_events` 基线。
    #[serde(skip)]
    pub(crate) hook_turn: bool,
    /// 7501 `working` 期间由 hook 细分出来的当前执行工具及说明；`Some(...)` 表示处于
    /// `ExecutingTool`。
    #[serde(skip)]
    pub(crate) hook_tool: Option<Option<String>>,
    /// 本进程是否仍持有 PTY/ACP 运行时。与客户端是否 attach（list 里的 connected）
    /// 正交。崩溃恢复的幽灵会话为 false；活会话缺省 true。
    pub(crate) runtime: bool,
}

/// 终端程序通过 OSC 7501 报出的根记录（`state` 永不为 `Clear`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProgramStatusRecord {
    pub(crate) state: ProgramState,
    pub(crate) kind: Option<ProgramBlockedKind>,
    pub(crate) message: Option<String>,
    /// 跨过一次新 shell 提示符（OSC 133 `A`）后留存的 `done` / `error` 记录：
    /// 展示相位保留，但不再阻止新起的 hook 会话接管相位。
    pub(crate) exited_to_prompt: bool,
}

impl SessionState {
    /// ACP 会话的状态。相位全由 ACP 投影给出（`update_acp_daemon_state`），从创建那一刻就是权威的。
    /// 新建和升级交接接管都走这里：用 `..Default::default()` 拼会丢掉 `turn_events`，
    /// `effective_phase()` 随之把运行中 / 已完成一律降成 Idle。
    pub(crate) fn acp(
        id: String,
        instance: u64,
        cwd: Option<String>,
        launch: Option<String>,
        agent_token: String,
    ) -> Self {
        Self {
            id,
            instance,
            cwd,
            launch,
            agent_token,
            structured_events: true,
            turn_events: true,
            ..Self::default()
        }
    }
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            id: String::new(),
            instance: 0,
            cwd: None,
            launch: None,
            provider: None,
            agent_token: String::new(),
            title: None,
            conversation_id: None,
            custom_title: None,
            conversation_name: None,
            name: None,
            cli_exited: false,
            phase: Phase::Idle,
            phase_since: 0,
            turn_started_at: 0,
            pending: None,
            pending_request: None,
            completed_delivery_id: None,
            tokens_used: None,
            branch: None,
            dirty_files: Vec::new(),
            revision: 0,
            updated_at: 0,
            structured_events: false,
            turn_events: false,
            agent_event_version: None,
            active_blocker: None,
            hook_tools_running: Vec::new(),
            program_status: None,
            hook_structured: false,
            hook_turn: false,
            hook_tool: None,
            runtime: true,
        }
    }
}

static NEXT_STATE_REVISION: AtomicU64 = AtomicU64::new(1);
static NEXT_SESSION_INSTANCE: AtomicU64 = AtomicU64::new(1);

pub(crate) fn bump_state_revision(state: &mut SessionState) {
    state.revision = NEXT_STATE_REVISION.fetch_add(1, Ordering::SeqCst);
}

pub(crate) fn next_session_instance() -> u64 {
    NEXT_SESSION_INSTANCE.fetch_add(1, Ordering::SeqCst)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct AgentBlocker {
    pub(crate) tool_use_id: Option<String>,
    pub(crate) agent_id: Option<String>,
    pub(crate) tool_name: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct RunningHookTool {
    tool_use_id: String,
    agent_id: Option<String>,
    tool_name: Option<String>,
    input_digest: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Connecting,
    Thinking,
    ExecutingTool,
    AwaitingApproval,
    WaitingForUser,
    Succeeded,
    Failed,
    #[default]
    Idle,
    Dead,
}

impl Phase {
    fn is_dead(self) -> bool {
        matches!(self, Self::Dead)
    }

    fn is_finished(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed)
    }

    /// 回合已关闭：迟到的完成不能重开。新工作仍可重开（Dead 除外）。
    fn turn_closed(self) -> bool {
        self.is_finished() || self.is_dead()
    }

    fn is_waiting(self) -> bool {
        matches!(self, Self::AwaitingApproval | Self::WaitingForUser)
    }

    /// 在一轮里：从开始忙到这一轮结束，中间等审批、等回答也算（这一轮还没完）。
    /// 连接中是会话在起，不是一轮。
    pub(crate) fn in_turn(self) -> bool {
        matches!(
            self,
            Self::Thinking | Self::ExecutingTool | Self::AwaitingApproval | Self::WaitingForUser
        )
    }
}

/// 谁在改 [`SessionState::phase`]。生产路径不得直接赋值。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PhaseSource {
    /// Claude / Codex / Copilot / Antigravity 的归一化 hook。
    Hook,
    /// 终端里的程序用 OSC 7501 报的根记录。
    ProgramStatus,
    /// ACP 归约结果投影到会话相位。
    AcpProjection,
}

/// 会话相位的唯一写入入口。返回是否真的改了 phase。
/// 来源仅做归因，不做门控：门控已收进 [`Occupancy::allows_phase_change`]。
pub(crate) fn commit_session_phase(
    state: &mut SessionState,
    _source: PhaseSource,
    next: Phase,
) -> bool {
    if state.phase == next {
        return false;
    }
    let now = now_unix();
    if !next.in_turn() {
        state.turn_started_at = 0;
    } else if !state.phase.in_turn() {
        state.turn_started_at = now;
    }
    state.phase = next;
    state.phase_since = now;
    true
}

fn event_matches_blocker(blocker: &AgentBlocker, event: &AgentEvent) -> bool {
    if let Some(expected) = blocker.tool_use_id.as_deref() {
        return event.tool_use_id.as_deref() == Some(expected);
    }
    // 认不出具体调用时，带了的身份都要对上。只比智能体不够：smelt-notify 在主智能体上
    // 拿会话 id 当 agent_id，同一回合里任何别的工具都会清掉等待。
    blocker
        .agent_id
        .as_ref()
        .is_none_or(|expected| event.agent_id.as_ref() == Some(expected))
        && blocker
            .tool_name
            .as_ref()
            .is_none_or(|expected| event.tool_name.as_ref() == Some(expected))
}

/// 记下在跑的工具，给只带工具名的审批认身份用。
fn note_running_hook_tool(state: &mut SessionState, event: &AgentEvent, occupancy: Occupancy) {
    match occupancy {
        Occupancy::OpenTurn | Occupancy::Finish { .. } | Occupancy::EndProcess => {
            state.hook_tools_running.clear();
        }
        _ => {}
    }
    let Some(id) = event.tool_use_id.as_deref() else {
        return;
    };
    match event.kind {
        AgentEventKind::ToolStarted => {
            state
                .hook_tools_running
                .retain(|tool| tool.tool_use_id != id);
            state.hook_tools_running.push(RunningHookTool {
                tool_use_id: id.to_string(),
                agent_id: event.agent_id.clone(),
                tool_name: event.tool_name.clone(),
                input_digest: event.tool_input_digest.clone(),
            });
        }
        AgentEventKind::ToolFinished | AgentEventKind::ToolFailed => {
            state
                .hook_tools_running
                .retain(|tool| tool.tool_use_id != id);
        }
        _ => {}
    }
}

/// 这次等待认哪一次工具调用。
///
/// - 带 `tool_use_id` 的直接认。
/// - 只带工具名的（Claude 的 PermissionRequest），按同一智能体、同名同参数从在跑的工具里
///   找回它的 id。审批紧跟在它自己的 PreToolUse 后面，同样的调用有几次时取最近开始的那次。
/// - 什么工具身份都不带的（同一个审批框随后的 Notification(permission_prompt)）沿用已有的
///   等待项，不能把它放宽成同一智能体上的任何事件都算数。
fn wait_blocker(state: &SessionState, event: &AgentEvent) -> AgentBlocker {
    if event.tool_use_id.is_none()
        && event.tool_name.is_none()
        && let Some(blocker) = &state.active_blocker
    {
        return blocker.clone();
    }
    let tool_use_id = event.tool_use_id.clone().or_else(|| {
        let name = event.tool_name.as_deref()?;
        state
            .hook_tools_running
            .iter()
            .rev()
            .find(|tool| {
                tool.agent_id == event.agent_id
                    && tool.tool_name.as_deref() == Some(name)
                    && tool.input_digest == event.tool_input_digest
            })
            .map(|tool| tool.tool_use_id.clone())
    });
    AgentBlocker {
        tool_use_id,
        agent_id: event.agent_id.clone(),
        tool_name: event.tool_name.clone(),
    }
}

/// 对话绑定的切换结果。标题清空只发生在 `Switched` 一处。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BindingTransition {
    Ignored,
    Same,
    Switched,
}

/// 归约当前对话身份。子任务事件不参与：它们可能携带子会话自己的 id，会把
/// 主对话的绑定冲掉。
///
/// 换对话时（id 变了）清掉上一段对话的会话名。
/// 留着就会让侧栏顶着上一段对话的名字。
///
/// 还没有对话 id 时的第一次绑定不清名字：`None` 变成 `Some` 不是换对话。
/// CLI 退出只把 `cli_exited` 置上，id 留着，所以退出后再起一段新对话仍然走
/// 「id 变了」，名字会让位；再 `--resume` 同一段则是 `Same`，名字留着。
fn switch_conversation(state: &mut SessionState, event: &AgentEvent) -> BindingTransition {
    if matches!(
        event.kind,
        AgentEventKind::SubagentStarted | AgentEventKind::SubagentStopped
    ) {
        return BindingTransition::Ignored;
    }
    let Some(id) = event
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return BindingTransition::Ignored;
    };
    if state.conversation_id.as_deref() == Some(id) {
        return BindingTransition::Same;
    }
    if state.conversation_id.is_some() {
        state.title = None;
    }
    // 名字属于上一段对话；这一段的由 `terminal_names::refresh` 随后查上来。
    state.custom_title = None;
    state.conversation_id = Some(id.to_string());
    BindingTransition::Switched
}

/// 还没有会话名时，用这条 prompt 兜底。已有名字保持不变。
/// 显式改名只走 `SessionTitleChanged`。
fn note_prompt_fallback(state: &mut SessionState, event: &AgentEvent) {
    if state.title.is_some() {
        return;
    }
    if let Some(title) = event
        .conversation_title
        .as_deref()
        .and_then(smelt_core::session_title::prompt_title)
    {
        state.title = Some(title);
    }
}

fn project_program_status(
    record: &ProgramStatusRecord,
    hook_tool: Option<&Option<String>>,
) -> (Phase, Option<PendingLine>) {
    match record.state {
        ProgramState::Working => {
            if let Some(tool_msg) = hook_tool {
                (
                    Phase::ExecutingTool,
                    PendingLine::said(tool_msg.clone().or_else(|| record.message.clone())),
                )
            } else {
                (Phase::Thinking, PendingLine::said(record.message.clone()))
            }
        }
        ProgramState::Blocked => {
            let phase = match record.kind {
                Some(ProgramBlockedKind::Permission) => Phase::AwaitingApproval,
                Some(ProgramBlockedKind::Question | ProgramBlockedKind::Auth) | None => {
                    Phase::WaitingForUser
                }
            };
            (phase, PendingLine::said(record.message.clone()))
        }
        ProgramState::Done => (Phase::Succeeded, PendingLine::said(record.message.clone())),
        ProgramState::Error => (Phase::Failed, PendingLine::said(record.message.clone())),
        ProgramState::Idle | ProgramState::Clear => (Phase::Idle, None),
    }
}

/// 活跃 OSC 7501 记录持有相位期间对 hook 事件的归约：回合开始、等待、完成都不再改相位，
/// 只在 7501 报 `working` 时细分工具名，以及在 `SessionEnded` 时退出交还控制权。
fn apply_hook_under_program_status(
    state: &mut SessionState,
    event: &AgentEvent,
    occupancy: Occupancy,
) {
    match occupancy {
        Occupancy::Metadata => {
            if event.kind == AgentEventKind::SessionStarted {
                state.cli_exited = false;
            }
            if event.kind == AgentEventKind::SessionTitleChanged
                && let Some(title) = smelt_core::session_title::provider_session_title(
                    event.conversation_title.as_deref(),
                )
            {
                state.title = Some(title.to_string());
            }
        }
        Occupancy::OpenTurn => {
            state.cli_exited = false;
            note_prompt_fallback(state, event);
        }
        Occupancy::ResumeWork { .. } => {
            state.cli_exited = false;
            if let Some(record) = state
                .program_status
                .as_ref()
                .filter(|record| record.state == ProgramState::Working)
            {
                state.hook_tool = Some(event.message.clone());
                let (next_phase, next_pending) =
                    project_program_status(record, state.hook_tool.as_ref());
                let _ = commit_session_phase(state, PhaseSource::Hook, next_phase);
                state.pending = next_pending;
            }
        }
        Occupancy::Progress { .. } => {
            state.cli_exited = false;
            if let Some(record) = state
                .program_status
                .as_ref()
                .filter(|record| record.state == ProgramState::Working)
            {
                state.hook_tool = None;
                let (next_phase, next_pending) =
                    project_program_status(record, state.hook_tool.as_ref());
                let _ = commit_session_phase(state, PhaseSource::Hook, next_phase);
                state.pending = next_pending;
            }
        }
        Occupancy::Wait { .. } | Occupancy::Finish { .. } => {
            state.cli_exited = false;
        }
        Occupancy::EndProcess => {
            state.cli_exited = true;
            state.program_status = None;
            state.hook_tool = None;
            if !state.phase.is_finished() {
                let _ = commit_session_phase(state, PhaseSource::Hook, Phase::Dead);
                state.pending = None;
                state.active_blocker = None;
            }
            state.agent_token = uuid::Uuid::new_v4().simple().to_string();
        }
    }
}

/// 将 provider 适配器产出的统一事件归约进会话。
///
/// 相位只按 [`Occupancy`] 改：元数据不动，OpenTurn 打开回合，ResumeWork 在
/// 非 Dead 时重开，Progress/Wait/Finish 不能重开已关闭回合。等待粘性由
/// `follow_matched_wait` 表达，不再按 kind 写例外。
pub(crate) fn apply_agent_event(state: &mut SessionState, event: &AgentEvent) -> bool {
    if !(AGENT_EVENT_MIN_VERSION..=AGENT_EVENT_VERSION).contains(&event.version) {
        return false;
    }

    let previous_phase = state.phase;
    let occupancy = event.kind.occupancy();
    state.hook_structured = true;
    if occupancy.records_turn() {
        state.hook_turn = true;
    }

    if let Some(provider) = TerminalAgentKind::from_id(event.provider.trim()) {
        state.provider = Some(provider.id().to_string());
    }
    let _ = switch_conversation(state, event);

    if state
        .program_status
        .as_ref()
        .is_some_and(|record| record.exited_to_prompt)
    {
        state.program_status = None;
        state.hook_tool = None;
    }

    note_running_hook_tool(state, event, occupancy);
    if state.program_status.is_some() {
        apply_hook_under_program_status(state, event, occupancy);
    } else {
        let waiting = state.phase.is_waiting();
        let matching_blocker = state
            .active_blocker
            .as_ref()
            .is_none_or(|blocker| event_matches_blocker(blocker, event));
        let allow = occupancy.allows_phase_change(
            state.phase.is_dead(),
            state.phase.turn_closed(),
            state.phase.is_finished(),
            waiting,
            matching_blocker,
        );

        // 进程退出和对话身份分开。SessionEnded 无条件记下退出，写在相位门控之前：
        // 回合已经 Finished 时 EndProcess 不改相位，退出标记一样要落下。之后
        // `SessionStarted`，或相位门控放行的活事件，说明进程又在跑，再清掉。
        // 回合已关闭之后的迟到进度不放行，也不把退出标记抹掉。
        if occupancy == Occupancy::EndProcess {
            state.cli_exited = true;
        } else if event.kind == AgentEventKind::SessionStarted || allow {
            state.cli_exited = false;
        }

        match occupancy {
            Occupancy::Metadata => {
                if event.kind == AgentEventKind::SessionTitleChanged
                    && let Some(title) = smelt_core::session_title::provider_session_title(
                        event.conversation_title.as_deref(),
                    )
                {
                    state.title = Some(title.to_string());
                }
            }
            Occupancy::OpenTurn => {
                if allow {
                    let _ = commit_session_phase(state, PhaseSource::Hook, Phase::Thinking);
                    state.pending = None;
                    state.active_blocker = None;
                }
                note_prompt_fallback(state, event);
            }
            Occupancy::ResumeWork {
                follow_matched_wait,
            } => {
                if allow {
                    let _ = commit_session_phase(state, PhaseSource::Hook, Phase::ExecutingTool);
                    state.pending = PendingLine::said(event.message.clone());
                    if follow_matched_wait {
                        state.active_blocker = None;
                    }
                }
            }
            Occupancy::Progress {
                follow_matched_wait,
            } => {
                if allow {
                    let _ = commit_session_phase(state, PhaseSource::Hook, Phase::Thinking);
                    if follow_matched_wait {
                        state.pending = PendingLine::said(event.message.clone());
                        state.active_blocker = None;
                    } else {
                        state.pending = None;
                    }
                }
            }
            Occupancy::Wait { approval } => {
                if allow {
                    let next = if approval {
                        Phase::AwaitingApproval
                    } else {
                        Phase::WaitingForUser
                    };
                    let blocker = wait_blocker(state, event);
                    let _ = commit_session_phase(state, PhaseSource::Hook, next);
                    state.pending = PendingLine::said(
                        event.message.clone().or_else(|| event.tool_name.clone()),
                    );
                    state.active_blocker = Some(blocker);
                }
            }
            Occupancy::Finish { failed } => {
                if allow {
                    let next = if failed {
                        Phase::Failed
                    } else {
                        Phase::Succeeded
                    };
                    let _ = commit_session_phase(state, PhaseSource::Hook, next);
                    state.pending = PendingLine::said(event.message.clone());
                    state.active_blocker = None;
                }
            }
            Occupancy::EndProcess => {
                // 退出标记在上面已经落下，对话 id 留着。能不能续接看 `cli_exited`
                // （`resume_of`），不靠把身份清掉。provider 和 title 同样留着。
                // 不发 SessionEnd 的 provider 走不到这里，见 `terminal_resume`。
                if allow {
                    let _ = commit_session_phase(state, PhaseSource::Hook, Phase::Dead);
                    state.pending = None;
                    state.active_blocker = None;
                }
                state.agent_token = uuid::Uuid::new_v4().simple().to_string();
            }
        }
    }

    state.structured_events = true;
    if occupancy.records_turn() {
        state.turn_events = true;
    }
    state.agent_event_version = Some(event.version);
    if state.phase != previous_phase {
        state.phase_since = now_unix();
    }
    state.updated_at = now_unix();
    bump_state_revision(state);
    true
}

fn clear_program_status(state: &mut SessionState) -> bool {
    if state.program_status.is_none() {
        return false;
    }
    let wire_before = (
        state.phase,
        state.pending.clone(),
        state.structured_events,
        state.turn_events,
    );
    state.program_status = None;
    state.hook_tool = None;
    state.active_blocker = None;
    if !state.phase.is_dead() {
        let _ = commit_session_phase(state, PhaseSource::ProgramStatus, Phase::Idle);
    }
    state.pending = None;
    state.structured_events = state.hook_structured;
    state.turn_events = state.hook_turn;
    if wire_before
        == (
            state.phase,
            state.pending.clone(),
            state.structured_events,
            state.turn_events,
        )
    {
        return false;
    }
    state.updated_at = now_unix();
    bump_state_revision(state);
    true
}

/// 将终端里的程序用 OSC 7501 报的根记录归约进会话。返回是否有变化。
///
/// 规范：<https://www.superlogical.com/rex/docs/build/program-status>。报告内容不可信，
/// 只决定显示的状态。`blocked` 会让远程审批快捷操作可用，那只是防误发按键的门闩，不是
/// 权限边界（见 docs/notification-architecture.md）。报过一次之后相位就以它为准，见
/// [`SessionState::program_status`]。
pub(crate) fn apply_program_status(state: &mut SessionState, status: &ProgramStatus) -> bool {
    if status.state == ProgramState::Clear {
        return clear_program_status(state);
    }
    let wire_before = (
        state.phase,
        state.pending.clone(),
        state.structured_events,
        state.turn_events,
    );
    let record = ProgramStatusRecord {
        state: status.state,
        kind: status.kind,
        message: status.message.clone(),
        exited_to_prompt: false,
    };
    if status.state != ProgramState::Working {
        state.hook_tool = None;
    }
    let (next_phase, next_pending) = project_program_status(&record, state.hook_tool.as_ref());
    let _ = commit_session_phase(state, PhaseSource::ProgramStatus, next_phase);
    state.pending = next_pending;
    state.active_blocker = None;
    state.program_status = Some(record);
    // 跟 hook 一样：这是程序明确报出的回合状态，客户端据此判断相位可信、关掉终端通知兜底。
    state.structured_events = true;
    state.turn_events = true;
    if wire_before
        == (
            state.phase,
            state.pending.clone(),
            state.structured_events,
            state.turn_events,
        )
    {
        return false;
    }
    state.updated_at = now_unix();
    bump_state_revision(state);
    true
}

/// 终端收到完整复位（`ESC c`，RIS）时按 OSC 7501 规范清掉所有程序状态记录。
pub(crate) fn apply_terminal_reset(state: &mut SessionState) -> bool {
    clear_program_status(state)
}

/// shell 报出新提示符（OSC 133 `A`）时收敛上一段程序留下的 OSC 7501 记录：
/// `working` / `blocked` / `idle` 立即清理交还控制权；`done` / `error` 按规范跨提示符保留
/// 展示，同时标记 `exited_to_prompt` 让后续新起的 hook 会话接管。
pub(crate) fn apply_prompt_start(state: &mut SessionState) -> bool {
    let Some(record) = state.program_status.as_mut() else {
        return false;
    };
    match record.state {
        ProgramState::Working
        | ProgramState::Blocked
        | ProgramState::Idle
        | ProgramState::Clear => clear_program_status(state),
        ProgramState::Done | ProgramState::Error => {
            record.exited_to_prompt = true;
            state.hook_tool = None;
            false
        }
    }
}

#[cfg(test)]
mod agent_event_reducer_tests {
    use super::*;

    fn event(kind: AgentEventKind) -> AgentEvent {
        AgentEvent::new("codex", kind)
    }

    /// 对话身份跟着 hook 走：同一个 PTY 换一段对话，id 变了就要连带丢掉上一段
    /// 对话的标题，否则侧栏会顶着旧名字。
    #[test]
    fn switching_conversation_replaces_the_binding_and_drops_the_old_title() {
        let mut state = SessionState::default();
        let mut started = event(AgentEventKind::SessionStarted);
        started.conversation_id = Some("conv-1".into());
        apply_agent_event(&mut state, &started);
        assert_eq!(state.conversation_id.as_deref(), Some("conv-1"));

        let mut prompt = event(AgentEventKind::PromptSubmitted);
        prompt.conversation_id = Some("conv-1".into());
        prompt.conversation_title = Some("先问一句".into());
        apply_agent_event(&mut state, &prompt);

        let mut named = event(AgentEventKind::SessionTitleChanged);
        named.conversation_id = Some("conv-1".into());
        named.conversation_title = Some("Compare Pi and Codex".into());
        apply_agent_event(&mut state, &named);

        state.custom_title = Some("用户起的名".into());
        let mut same = event(AgentEventKind::ToolFinished);
        same.conversation_id = Some("conv-1".into());
        apply_agent_event(&mut state, &same);
        assert_eq!(
            state.title.as_deref(),
            Some("Compare Pi and Codex"),
            "同一段对话的后续事件不该清掉标题"
        );
        assert_eq!(state.custom_title.as_deref(), Some("用户起的名"));

        let mut switched = event(AgentEventKind::SessionStarted);
        switched.conversation_id = Some("conv-2".into());
        apply_agent_event(&mut state, &switched);
        assert_eq!(state.conversation_id.as_deref(), Some("conv-2"));
        assert_eq!(state.title, None, "上一段对话的标题必须让位给新对话");
        assert_eq!(state.custom_title, None, "用户给上一段对话起的名字也让位");
    }

    /// 子任务事件可能带子会话自己的 id；让它改写绑定会把主对话冲掉。
    #[test]
    fn subagent_events_never_rebind_the_conversation() {
        let mut state = SessionState::default();
        let mut started = event(AgentEventKind::SessionStarted);
        started.conversation_id = Some("conv-1".into());
        apply_agent_event(&mut state, &started);

        let mut subagent = event(AgentEventKind::SubagentStarted);
        subagent.conversation_id = Some("sub-1".into());
        apply_agent_event(&mut state, &subagent);
        assert_eq!(state.conversation_id.as_deref(), Some("conv-1"));
    }

    /// 不带 id 的 provider 不能把已有绑定清掉——认不出来就维持现状。
    #[test]
    fn events_without_an_id_keep_the_existing_binding() {
        let mut state = SessionState::default();
        let mut started = event(AgentEventKind::SessionStarted);
        started.conversation_id = Some("conv-1".into());
        apply_agent_event(&mut state, &started);

        apply_agent_event(&mut state, &event(AgentEventKind::ToolFinished));
        assert_eq!(state.conversation_id.as_deref(), Some("conv-1"));
    }

    #[test]
    fn normalized_lifecycle_reaches_waiting_then_success() {
        let mut state = SessionState::default();
        assert!(apply_agent_event(
            &mut state,
            &event(AgentEventKind::PromptSubmitted)
        ));
        assert_eq!(state.phase, Phase::Thinking);

        let mut waiting = event(AgentEventKind::InputRequested);
        waiting.tool_use_id = Some("question-1".into());
        waiting.message = Some("选一个".into());
        apply_agent_event(&mut state, &waiting);
        assert_eq!(state.phase, Phase::WaitingForUser);
        assert_eq!(state.pending, Some(PendingLine::Said("选一个".into())));

        let mut answered = event(AgentEventKind::ToolFinished);
        answered.tool_use_id = Some("question-1".into());
        apply_agent_event(&mut state, &answered);
        assert_eq!(state.phase, Phase::Thinking);

        apply_agent_event(&mut state, &event(AgentEventKind::TurnSucceeded));
        assert_eq!(state.phase, Phase::Succeeded);
    }

    /// 「待处理」只存一份：hook 写原话时顶掉运行时那句，不留下对不上的种类。线上拆成两个字段，
    /// 没有时 `pending_question` 是 null。
    #[test]
    fn pending_line_is_stored_once_and_split_on_the_wire() {
        let mut state = SessionState {
            pending: Some(PendingLine::Note(
                smelt_event_protocol::SessionNote::TurnFailed {
                    outcome: smelt_event_protocol::TurnFailure::MaxTokens,
                },
            )),
            ..Default::default()
        };
        let wire = serde_json::to_value(&state).unwrap();
        assert_eq!(wire["pending_question"], "Hit this turn's token limit");
        assert_eq!(wire["pending_note"]["kind"], "turn_failed", "{wire}");

        apply_agent_event(&mut state, &event(AgentEventKind::PromptSubmitted));
        let mut wait = event(AgentEventKind::ApprovalRequested);
        wait.message = Some("rm -rf build".into());
        apply_agent_event(&mut state, &wait);
        assert_eq!(
            state.pending,
            Some(PendingLine::Said("rm -rf build".into()))
        );
        let wire = serde_json::to_value(&state).unwrap();
        assert_eq!(wire["pending_question"], "rm -rf build");
        assert!(wire.get("pending_note").is_none(), "{wire}");

        state.pending = None;
        let wire = serde_json::to_value(&state).unwrap();
        assert!(wire["pending_question"].is_null(), "{wire}");
    }

    #[test]
    fn tool_finished_keeps_optional_progress_detail() {
        let mut state = SessionState::default();
        apply_agent_event(&mut state, &event(AgentEventKind::PromptSubmitted));
        let mut finished = event(AgentEventKind::ToolFinished);
        finished.message = Some("第 5 步 · Bash: cargo test".into());
        apply_agent_event(&mut state, &finished);
        assert_eq!(state.phase, Phase::Thinking);
        assert_eq!(
            state.pending,
            Some(PendingLine::Said("第 5 步 · Bash: cargo test".into()))
        );
    }

    #[test]
    fn unrelated_child_events_do_not_clear_a_sticky_wait() {
        let mut state = SessionState::default();
        let mut waiting = event(AgentEventKind::ApprovalRequested);
        waiting.tool_use_id = Some("approval-1".into());
        waiting.agent_id = Some("lead".into());
        apply_agent_event(&mut state, &waiting);

        let mut child_finished = event(AgentEventKind::ToolFinished);
        child_finished.tool_use_id = Some("child-tool".into());
        child_finished.agent_id = Some("child".into());
        apply_agent_event(&mut state, &child_finished);
        assert_eq!(state.phase, Phase::AwaitingApproval);

        let mut child_stopped = event(AgentEventKind::SubagentStopped);
        child_stopped.agent_id = Some("child".into());
        apply_agent_event(&mut state, &child_stopped);
        assert_eq!(state.phase, Phase::AwaitingApproval);
    }

    #[test]
    fn tool_name_keeps_wait_sticky_when_provider_has_no_call_id() {
        let mut state = SessionState::default();
        let mut waiting = event(AgentEventKind::InputRequested);
        waiting.tool_name = Some("request_user_input".into());
        apply_agent_event(&mut state, &waiting);

        let mut unrelated = event(AgentEventKind::ToolFinished);
        unrelated.tool_name = Some("shell".into());
        apply_agent_event(&mut state, &unrelated);
        assert_eq!(state.phase, Phase::WaitingForUser);

        let mut answered = event(AgentEventKind::ToolFinished);
        answered.tool_name = Some("request_user_input".into());
        apply_agent_event(&mut state, &answered);
        assert_eq!(state.phase, Phase::Thinking);
    }

    #[test]
    fn prompt_and_terminal_events_always_clear_a_wait() {
        for kind in [
            AgentEventKind::PromptSubmitted,
            AgentEventKind::TurnSucceeded,
            AgentEventKind::TurnFailed,
            AgentEventKind::SessionEnded,
        ] {
            let mut state = SessionState::default();
            let mut waiting = event(AgentEventKind::InputRequested);
            waiting.tool_use_id = Some("question-1".into());
            apply_agent_event(&mut state, &waiting);
            apply_agent_event(&mut state, &event(kind));
            assert!(!matches!(
                state.phase,
                Phase::AwaitingApproval | Phase::WaitingForUser
            ));
            assert!(state.active_blocker.is_none());
        }
    }

    #[test]
    fn late_completions_do_not_reopen_a_finished_turn() {
        for terminal in [AgentEventKind::TurnSucceeded, AgentEventKind::TurnFailed] {
            for late in [
                AgentEventKind::ToolFinished,
                AgentEventKind::ToolFailed,
                AgentEventKind::ApprovalRequested,
                AgentEventKind::InputRequested,
                AgentEventKind::SubagentStopped,
                AgentEventKind::TurnSucceeded,
                AgentEventKind::TurnFailed,
            ] {
                let mut state = SessionState::default();
                apply_agent_event(&mut state, &event(terminal));
                let expected = state.phase;
                apply_agent_event(&mut state, &event(late));
                assert_eq!(state.phase, expected, "late event: {late:?}");

                apply_agent_event(&mut state, &event(AgentEventKind::PromptSubmitted));
                assert_eq!(state.phase, Phase::Thinking);
            }
        }
    }

    #[test]
    fn new_work_reopens_a_turn_after_a_premature_stop() {
        // 过早的 Stop / idle 不能把之后真正开始的工具钉死在空闲。
        // 迟到的「完成」仍不能重开；只有新工作边沿可以。
        for terminal in [AgentEventKind::TurnSucceeded, AgentEventKind::TurnFailed] {
            let mut by_tool = SessionState::default();
            apply_agent_event(&mut by_tool, &event(terminal));
            apply_agent_event(&mut by_tool, &event(AgentEventKind::ToolStarted));
            assert_eq!(
                by_tool.phase,
                Phase::ExecutingTool,
                "终态后的 ToolStarted 是新工作，必须重开回合"
            );

            let mut by_subagent = SessionState::default();
            apply_agent_event(&mut by_subagent, &event(terminal));
            apply_agent_event(&mut by_subagent, &event(AgentEventKind::SubagentStarted));
            assert_eq!(
                by_subagent.phase,
                Phase::ExecutingTool,
                "终态后的 SubagentStarted 同样是新工作"
            );
        }
    }

    #[test]
    fn session_start_never_changes_phase() {
        for phase in [
            Phase::Connecting,
            Phase::Idle,
            Phase::Thinking,
            Phase::ExecutingTool,
            Phase::AwaitingApproval,
            Phase::WaitingForUser,
            Phase::Succeeded,
            Phase::Failed,
            Phase::Dead,
        ] {
            let mut state = SessionState {
                phase,
                turn_events: !matches!(phase, Phase::Idle | Phase::Connecting),
                ..Default::default()
            };
            let turn_events = state.turn_events;
            apply_agent_event(&mut state, &event(AgentEventKind::SessionStarted));
            assert_eq!(state.phase, phase, "SessionStart 不是回合边沿：{phase:?}");
            assert_eq!(state.turn_events, turn_events);
            assert!(state.structured_events);
        }
    }

    #[test]
    fn session_end_preserves_a_finished_turn_and_dead_rejects_late_noise() {
        for terminal in [AgentEventKind::TurnSucceeded, AgentEventKind::TurnFailed] {
            let mut state = SessionState::default();
            apply_agent_event(&mut state, &event(terminal));
            let expected = state.phase;
            apply_agent_event(&mut state, &event(AgentEventKind::SessionEnded));
            assert_eq!(state.phase, expected);
        }

        let mut dead = SessionState::default();
        apply_agent_event(&mut dead, &event(AgentEventKind::SessionEnded));
        assert_eq!(dead.phase, Phase::Dead);
        apply_agent_event(&mut dead, &event(AgentEventKind::ToolFinished));
        assert_eq!(dead.phase, Phase::Dead);
        apply_agent_event(&mut dead, &event(AgentEventKind::ToolStarted));
        assert_eq!(dead.phase, Phase::Dead, "已结束的运行时不能被工具开始复活");
        apply_agent_event(&mut dead, &event(AgentEventKind::TurnSucceeded));
        assert_eq!(dead.phase, Phase::Dead);
        apply_agent_event(&mut dead, &event(AgentEventKind::PromptSubmitted));
        assert_eq!(dead.phase, Phase::Thinking);
    }

    /// CLI `/exit` 回到 shell：完成过的回合相位和对话身份都留着，只是进程已经退出，
    /// 停机不续接。零回合退出后再起另一段对话，身份换了，自定义标题让位。
    #[test]
    fn session_end_keeps_the_conversation_and_a_later_start_rebinds() {
        let mut state = SessionState {
            launch: Some("claude".into()),
            title: Some("这段对话".into()),
            ..Default::default()
        };
        let mut started = AgentEvent::new("claude", AgentEventKind::SessionStarted);
        started.conversation_id = Some("conv-1".into());
        apply_agent_event(&mut state, &started);

        let mut done = AgentEvent::new("claude", AgentEventKind::TurnSucceeded);
        done.conversation_id = Some("conv-1".into());
        apply_agent_event(&mut state, &done);
        assert_eq!(state.phase, Phase::Succeeded);
        assert_eq!(state.conversation_id.as_deref(), Some("conv-1"));

        let mut ended = AgentEvent::new("claude", AgentEventKind::SessionEnded);
        ended.conversation_id = Some("conv-1".into());
        apply_agent_event(&mut state, &ended);
        assert_eq!(state.phase, Phase::Succeeded);
        assert_eq!(state.conversation_id.as_deref(), Some("conv-1"));
        assert!(state.cli_exited);
        assert_eq!(state.provider.as_deref(), Some("claude"));
        assert_eq!(state.title.as_deref(), Some("这段对话"));
        assert_eq!(state.launch.as_deref(), Some("claude"));

        // 回合已关闭，迟到的进度不放行，也不能把退出标记抹掉。
        let mut late = AgentEvent::new("claude", AgentEventKind::ToolFinished);
        late.conversation_id = Some("conv-1".into());
        apply_agent_event(&mut state, &late);
        assert!(state.cli_exited);

        let mut again = AgentEvent::new("claude", AgentEventKind::SessionStarted);
        again.conversation_id = Some("conv-2".into());
        apply_agent_event(&mut state, &again);
        assert_eq!(state.conversation_id.as_deref(), Some("conv-2"));
        assert!(!state.cli_exited);
        assert_eq!(state.phase, Phase::Succeeded);
        assert_eq!(state.title, None, "新对话不能顶着上一段的名字");

        let mut fresh = SessionState {
            launch: Some("claude".into()),
            title: Some("自定义标题".into()),
            ..Default::default()
        };
        let mut first = AgentEvent::new("claude", AgentEventKind::SessionStarted);
        first.conversation_id = Some("conv-1".into());
        apply_agent_event(&mut fresh, &first);
        assert_eq!(fresh.conversation_id.as_deref(), Some("conv-1"));
        assert!(!fresh.cli_exited);
        assert!(!fresh.turn_events);
        assert_eq!(fresh.title.as_deref(), Some("自定义标题"));

        let mut ended = AgentEvent::new("claude", AgentEventKind::SessionEnded);
        ended.conversation_id = Some("conv-1".into());
        apply_agent_event(&mut fresh, &ended);
        assert_eq!(fresh.conversation_id.as_deref(), Some("conv-1"));
        assert!(fresh.cli_exited);
        assert_eq!(fresh.title.as_deref(), Some("自定义标题"));

        let mut resumed = fresh.clone();
        let mut same = AgentEvent::new("claude", AgentEventKind::SessionStarted);
        same.conversation_id = Some("conv-1".into());
        apply_agent_event(&mut resumed, &same);
        assert_eq!(resumed.conversation_id.as_deref(), Some("conv-1"));
        assert!(!resumed.cli_exited);
        assert_eq!(resumed.title.as_deref(), Some("自定义标题"));

        let mut next = AgentEvent::new("claude", AgentEventKind::SessionStarted);
        next.conversation_id = Some("conv-2".into());
        apply_agent_event(&mut fresh, &next);
        assert_eq!(fresh.conversation_id.as_deref(), Some("conv-2"));
        assert!(!fresh.cli_exited);
        assert_eq!(fresh.title, None);
    }

    #[test]
    fn session_start_marks_hooks_live_but_not_turn_authority() {
        let mut state = SessionState::default();
        apply_agent_event(&mut state, &event(AgentEventKind::SessionStarted));
        assert!(state.structured_events);
        assert!(!state.turn_events);
        assert_eq!(state.phase, Phase::Idle);

        apply_agent_event(&mut state, &event(AgentEventKind::PromptSubmitted));
        assert!(state.turn_events);
        assert_eq!(state.phase, Phase::Thinking);
    }

    #[test]
    fn prompt_sets_the_session_name_and_opens_a_turn() {
        for provider in ["codex", "claude", "copilot", "grok", "opencode"] {
            let mut state = SessionState::default();
            let mut prompt = AgentEvent::new(provider, AgentEventKind::PromptSubmitted);
            prompt.conversation_title = Some("修一下".into());
            assert!(apply_agent_event(&mut state, &prompt));
            assert_eq!(state.phase, Phase::Thinking);
            assert!(state.turn_events);
            assert_eq!(state.title.as_deref(), Some("修一下"));
        }
    }

    #[test]
    fn title_event_updates_metadata_without_touching_the_turn() {
        let mut state = SessionState {
            phase: Phase::ExecutingTool,
            pending: Some(PendingLine::Said("Bash: cargo test".into())),
            ..Default::default()
        };
        let phase_since = state.phase_since;
        let mut title = AgentEvent::new("opencode", AgentEventKind::SessionTitleChanged);
        title.conversation_title = Some("修复 OpenCode 标题".into());

        assert!(apply_agent_event(&mut state, &title));
        assert_eq!(state.provider.as_deref(), Some("opencode"));
        assert_eq!(state.title.as_deref(), Some("修复 OpenCode 标题"));
        assert_eq!(state.phase, Phase::ExecutingTool);
        assert_eq!(state.phase_since, phase_since);
        assert_eq!(
            state.pending,
            Some(PendingLine::Said("Bash: cargo test".into()))
        );
        assert!(state.structured_events);
        assert!(!state.turn_events);

        let mut blank = AgentEvent::new("opencode", AgentEventKind::SessionTitleChanged);
        blank.conversation_title = Some("   ".into());
        assert!(apply_agent_event(&mut state, &blank));
        assert_eq!(state.title.as_deref(), Some("修复 OpenCode 标题"));
        assert_eq!(state.phase, Phase::ExecutingTool);
    }

    #[test]
    fn every_registered_terminal_provider_is_detected_from_hooks() {
        for provider in TerminalAgentKind::ALL {
            let mut state = SessionState::default();
            apply_agent_event(
                &mut state,
                &AgentEvent::new(provider.id(), AgentEventKind::SessionStarted),
            );
            assert_eq!(state.provider.as_deref(), Some(provider.id()));
        }

        let mut state = SessionState::default();
        apply_agent_event(
            &mut state,
            &AgentEvent::new("unknown-provider", AgentEventKind::SessionStarted),
        );
        assert_eq!(state.provider, None);
    }

    #[test]
    fn unsupported_event_version_is_ignored() {
        let mut state = SessionState::default();
        let mut future = event(AgentEventKind::TurnFailed);
        future.version = AGENT_EVENT_VERSION + 1;
        assert!(!apply_agent_event(&mut state, &future));
        assert_eq!(state.phase, Phase::Idle);
        assert!(!state.structured_events);
    }

    fn prompt_with_title(title: &str) -> AgentEvent {
        let mut event = event(AgentEventKind::PromptSubmitted);
        event.conversation_title = Some(title.to_string());
        event
    }

    #[test]
    fn provider_title_replaces_prompt_and_later_prompts_do_not_rename() {
        let mut state = SessionState {
            cwd: Some("/Users/me/code/smelt".into()),
            launch: Some("codex".into()),
            ..Default::default()
        };
        apply_agent_event(&mut state, &prompt_with_title("第一条需求"));
        assert_eq!(state.title.as_deref(), Some("第一条需求"));

        let mut named = event(AgentEventKind::SessionTitleChanged);
        named.conversation_title = Some("用户显式命名".into());
        apply_agent_event(&mut state, &named);
        assert_eq!(state.title.as_deref(), Some("用户显式命名"));

        apply_agent_event(&mut state, &prompt_with_title("第二条需求"));
        assert_eq!(state.title.as_deref(), Some("用户显式命名"));
    }

    #[test]
    fn later_prompt_does_not_replace_an_existing_title() {
        let mut state = SessionState {
            title: Some("已恢复的名字".into()),
            ..Default::default()
        };
        apply_agent_event(&mut state, &prompt_with_title("新的第一条"));
        assert_eq!(state.title.as_deref(), Some("已恢复的名字"));
    }

    #[test]
    fn established_provider_title_is_not_replaced_by_prompt_fallback() {
        let mut state = SessionState {
            cwd: Some("/Users/me/code/smelt".into()),
            launch: Some("codex".into()),
            ..Default::default()
        };
        let mut named = event(AgentEventKind::SessionTitleChanged);
        named.conversation_title = Some("已有会话名".into());
        apply_agent_event(&mut state, &named);
        apply_agent_event(&mut state, &prompt_with_title("恢复后的新问题"));
        assert_eq!(state.title.as_deref(), Some("已有会话名"));
    }

    #[test]
    fn hook_reopens_after_dead_via_new_prompt() {
        let mut hook = SessionState {
            phase: Phase::Dead,
            ..Default::default()
        };
        assert!(commit_session_phase(
            &mut hook,
            PhaseSource::Hook,
            Phase::Thinking
        ));
        assert_eq!(hook.phase, Phase::Thinking);
    }

    /// 「本轮已运行」的起点：从不忙变忙时记下，一轮里思考、跑工具、等审批来回切换
    /// 不动，回到空闲 / 结束 / 断开就清掉；连接中不算一轮。
    #[test]
    fn turn_start_survives_phase_changes_within_a_turn() {
        let mut state = SessionState::default();
        assert!(commit_session_phase(
            &mut state,
            PhaseSource::AcpProjection,
            Phase::Connecting
        ));
        assert_eq!(state.turn_started_at, 0, "连接中不是一轮");

        commit_session_phase(&mut state, PhaseSource::AcpProjection, Phase::Thinking);
        let started = state.turn_started_at;
        assert!(started > 0);

        // 把起点拨早，确认后面的切换没有把它改成「现在」。
        state.turn_started_at = started - 100;
        for next in [
            Phase::ExecutingTool,
            Phase::AwaitingApproval,
            Phase::Thinking,
            Phase::WaitingForUser,
        ] {
            commit_session_phase(&mut state, PhaseSource::AcpProjection, next);
            assert_eq!(state.turn_started_at, started - 100, "{next:?}");
        }

        for end in [Phase::Succeeded, Phase::Failed, Phase::Idle, Phase::Dead] {
            commit_session_phase(&mut state, PhaseSource::AcpProjection, Phase::Thinking);
            assert!(state.turn_started_at > 0);
            commit_session_phase(&mut state, PhaseSource::AcpProjection, end);
            assert_eq!(state.turn_started_at, 0, "{end:?} 结束了这一轮");
        }
    }

    #[test]
    fn conversation_binding_transition_matrix() {
        // 空 id 维持现状，不清标题。
        let mut state = SessionState {
            conversation_id: Some("conv-1".into()),
            title: Some("旧标题".into()),
            ..Default::default()
        };
        let mut empty = event(AgentEventKind::ToolFinished);
        empty.conversation_id = None;
        assert_eq!(
            switch_conversation(&mut state, &empty),
            BindingTransition::Ignored
        );
        assert_eq!(state.conversation_id.as_deref(), Some("conv-1"));
        assert_eq!(state.title.as_deref(), Some("旧标题"));

        // 同 id 不清标题。
        let mut same = event(AgentEventKind::ToolFinished);
        same.conversation_id = Some("conv-1".into());
        assert_eq!(
            switch_conversation(&mut state, &same),
            BindingTransition::Same
        );
        assert_eq!(state.title.as_deref(), Some("旧标题"));

        // 换 id 清标题，且只清一次。
        let mut switched = event(AgentEventKind::SessionStarted);
        switched.conversation_id = Some("conv-2".into());
        assert_eq!(
            switch_conversation(&mut state, &switched),
            BindingTransition::Switched
        );
        assert_eq!(state.conversation_id.as_deref(), Some("conv-2"));
        assert_eq!(state.title, None);
    }

    // ---- 等待认的是哪一次工具调用。Claude 的 PermissionRequest 不带 tool_use_id，只带工具名
    // 和参数；主智能体上每条 hook 都带会话 id，smelt-notify 把它当 agent_id。 ----

    fn claude_hook(kind: AgentEventKind) -> AgentEvent {
        let mut event = AgentEvent::new("claude", kind);
        event.agent_id = Some("session-1".into());
        event
    }

    fn claude_tool(kind: AgentEventKind, id: &str, name: &str, input: &str) -> AgentEvent {
        let mut event = claude_hook(kind);
        event.tool_use_id = Some(id.into());
        event.tool_name = Some(name.into());
        event.tool_input_digest = Some(input.into());
        event
    }

    fn started(id: &str, name: &str, input: &str) -> AgentEvent {
        claude_tool(AgentEventKind::ToolStarted, id, name, input)
    }

    fn finished(id: &str, name: &str, input: &str) -> AgentEvent {
        claude_tool(AgentEventKind::ToolFinished, id, name, input)
    }

    /// PermissionRequest：只带工具名和参数。
    fn asks(name: &str, input: &str) -> AgentEvent {
        let mut event = claude_hook(AgentEventKind::ApprovalRequested);
        event.tool_name = Some(name.into());
        event.tool_input_digest = Some(input.into());
        event
    }

    fn feed(state: &mut SessionState, events: impl IntoIterator<Item = AgentEvent>) {
        for event in events {
            apply_agent_event(state, &event);
        }
    }

    #[test]
    fn a_parallel_call_of_the_same_tool_does_not_clear_an_approval() {
        use AgentEventKind::PromptSubmitted;
        let mut state = SessionState::default();
        feed(&mut state, [claude_hook(PromptSubmitted)]);
        feed(&mut state, [started("toolu_A", "WebFetch", "a")]);
        feed(&mut state, [started("toolu_B", "WebFetch", "b")]);
        feed(&mut state, [asks("WebFetch", "a")]);
        assert_eq!(state.phase, Phase::AwaitingApproval);

        feed(&mut state, [finished("toolu_B", "WebFetch", "b")]);
        assert_eq!(
            state.phase,
            Phase::AwaitingApproval,
            "toolu_A 的审批框还开着"
        );

        feed(&mut state, [finished("toolu_A", "WebFetch", "a")]);
        assert_eq!(state.phase, Phase::Thinking);
    }

    /// 同一个审批框随后还会来一条 Notification(permission_prompt)，什么工具身份都不带。
    #[test]
    fn the_permission_notification_keeps_the_approval_on_its_tool() {
        use AgentEventKind::{ApprovalRequested, PromptSubmitted};
        let mut state = SessionState::default();
        feed(&mut state, [claude_hook(PromptSubmitted)]);
        feed(&mut state, [started("toolu_A", "Bash", "rm")]);
        feed(&mut state, [asks("Bash", "rm")]);
        feed(&mut state, [claude_hook(ApprovalRequested)]);
        assert_eq!(state.phase, Phase::AwaitingApproval);

        feed(&mut state, [started("toolu_C", "Read", "x")]);
        feed(&mut state, [finished("toolu_C", "Read", "x")]);
        assert_eq!(
            state.phase,
            Phase::AwaitingApproval,
            "Read 跟这个 Bash 审批无关"
        );

        feed(&mut state, [finished("toolu_A", "Bash", "rm")]);
        assert_eq!(state.phase, Phase::Thinking);
    }

    /// 同一条命令先「允许一次」、正在跑，又来一次一样的调用要审批：审批是后开始的那次的。
    #[test]
    fn an_approval_belongs_to_the_latest_matching_call() {
        use AgentEventKind::PromptSubmitted;
        let mut state = SessionState::default();
        feed(&mut state, [claude_hook(PromptSubmitted)]);
        feed(&mut state, [started("toolu_A", "Bash", "make")]);
        feed(&mut state, [started("toolu_B", "Bash", "make")]);
        feed(&mut state, [asks("Bash", "make")]);

        feed(&mut state, [finished("toolu_A", "Bash", "make")]);
        assert_eq!(state.phase, Phase::AwaitingApproval);
        feed(&mut state, [finished("toolu_B", "Bash", "make")]);
        assert_eq!(state.phase, Phase::Thinking);
    }

    /// 认不出具体调用（没见过它开始）时，同一智能体上别的工具也不能清掉等待：工具名要对上。
    #[test]
    fn without_the_call_id_a_wait_still_needs_the_same_tool_name() {
        use AgentEventKind::PromptSubmitted;
        let mut state = SessionState::default();
        feed(&mut state, [claude_hook(PromptSubmitted)]);
        feed(&mut state, [asks("Bash", "rm")]);
        assert_eq!(state.phase, Phase::AwaitingApproval);

        feed(&mut state, [started("toolu_C", "Read", "x")]);
        feed(&mut state, [finished("toolu_C", "Read", "x")]);
        assert_eq!(state.phase, Phase::AwaitingApproval);

        feed(&mut state, [finished("toolu_A", "Bash", "rm")]);
        assert_eq!(state.phase, Phase::Thinking);
    }
}

#[cfg(test)]
mod program_status_tests {
    use super::*;

    fn report(state: ProgramState) -> ProgramStatus {
        ProgramStatus {
            state,
            kind: None,
            progress: None,
            message: None,
        }
    }

    fn report_msg(state: ProgramState, msg: &str) -> ProgramStatus {
        ProgramStatus {
            state,
            kind: None,
            progress: None,
            message: Some(msg.to_string()),
        }
    }

    fn hook(kind: AgentEventKind) -> AgentEvent {
        AgentEvent::new("claude", kind)
    }

    /// 实测 Claude Code 2.1.312 派两个后台子智能体：主回合说完就发 Stop，7501 根记录却一直
    /// working，等子智能体都结束、主回合汇总完才 done。相位跟 7501 走，hook 只细分工具。
    #[test]
    fn claude_background_subagents_stay_running_until_the_program_reports_done() {
        let mut state = SessionState::default();
        assert!(apply_program_status(
            &mut state,
            &report(ProgramState::Idle)
        ));
        assert!(state.program_status.is_some() && state.structured_events && state.turn_events);
        assert_eq!(state.phase, Phase::Idle);

        apply_agent_event(&mut state, &hook(AgentEventKind::PromptSubmitted));
        assert_eq!(state.phase, Phase::Idle, "回合开始由 7501 报");
        apply_program_status(&mut state, &report(ProgramState::Working));
        assert_eq!(state.phase, Phase::Thinking);

        let mut tool = hook(AgentEventKind::ToolStarted);
        tool.message = Some("Agent".into());
        apply_agent_event(&mut state, &tool);
        assert_eq!(state.phase, Phase::ExecutingTool, "hook 细分出执行工具");
        assert_eq!(state.pending, Some(PendingLine::Said("Agent".into())));
        apply_agent_event(&mut state, &hook(AgentEventKind::ToolFinished));
        assert_eq!(state.phase, Phase::Thinking);

        // 主回合 Stop：没带后台快照的 Stop 也不能判完成。
        apply_agent_event(&mut state, &hook(AgentEventKind::TurnSucceeded));
        assert_eq!(state.phase, Phase::Thinking);
        assert!(
            !apply_program_status(&mut state, &report(ProgramState::Working)),
            "同样的报告不重复广播"
        );

        assert!(apply_program_status(
            &mut state,
            &report(ProgramState::Done)
        ));
        assert_eq!(state.phase, Phase::Succeeded);
        apply_agent_event(&mut state, &hook(AgentEventKind::ToolStarted));
        assert_eq!(state.phase, Phase::Succeeded, "迟到的工具事件不重开");
    }

    #[test]
    fn blocked_kinds_map_to_waits_and_keep_the_reason() {
        let mut state = SessionState::default();
        for (kind, phase) in [
            (
                Some(ProgramBlockedKind::Permission),
                Phase::AwaitingApproval,
            ),
            (Some(ProgramBlockedKind::Question), Phase::WaitingForUser),
            (Some(ProgramBlockedKind::Auth), Phase::WaitingForUser),
            (None, Phase::WaitingForUser),
        ] {
            apply_program_status(
                &mut state,
                &ProgramStatus {
                    kind,
                    message: Some("运行 rm -rf build".into()),
                    ..report(ProgramState::Blocked)
                },
            );
            assert_eq!(state.phase, phase, "{kind:?}");
            assert_eq!(
                state.pending,
                Some(PendingLine::Said("运行 rm -rf build".into()))
            );
        }
        // hook 的审批请求不改 7501 报的相位。
        apply_program_status(&mut state, &report(ProgramState::Working));
        apply_agent_event(&mut state, &hook(AgentEventKind::ApprovalRequested));
        assert_eq!(state.phase, Phase::Thinking);
        apply_program_status(&mut state, &report(ProgramState::Error));
        assert_eq!(state.phase, Phase::Failed);
    }

    #[test]
    fn clear_and_process_exit_hand_the_phase_back_to_hooks() {
        let mut state = SessionState::default();
        apply_program_status(&mut state, &report(ProgramState::Working));
        apply_program_status(&mut state, &report(ProgramState::Clear));
        assert!(state.program_status.is_none());
        assert_eq!(state.phase, Phase::Idle);
        apply_agent_event(&mut state, &hook(AgentEventKind::PromptSubmitted));
        assert_eq!(state.phase, Phase::Thinking, "交还后 hook 照旧开回合");

        apply_program_status(&mut state, &report(ProgramState::Working));
        apply_agent_event(&mut state, &hook(AgentEventKind::SessionEnded));
        assert!(state.program_status.is_none());
        assert_eq!(state.phase, Phase::Dead, "进程退出时 working 作废");
        assert!(state.cli_exited);
        assert!(!apply_program_status(
            &mut state,
            &report(ProgramState::Clear)
        ));
        assert_eq!(state.phase, Phase::Dead, "退出后迟到的 clear 不复活");

        apply_program_status(&mut state, &report(ProgramState::Idle));
        assert_eq!(state.phase, Phase::Idle, "同一个 shell 里又起了程序");
        assert!(state.program_status.is_some());
    }

    #[test]
    fn hook_tool_finish_restores_program_status_message_without_losing_hook_baseline() {
        let mut state = SessionState::default();
        apply_agent_event(&mut state, &hook(AgentEventKind::SessionStarted));
        apply_agent_event(&mut state, &hook(AgentEventKind::PromptSubmitted));
        assert!(state.hook_structured && state.hook_turn);

        apply_program_status(
            &mut state,
            &report_msg(ProgramState::Working, "Subagents running"),
        );
        assert_eq!(
            state.pending,
            Some(PendingLine::Said("Subagents running".into()))
        );

        let mut tool = hook(AgentEventKind::ToolStarted);
        tool.message = Some("Bash: cargo test".into());
        apply_agent_event(&mut state, &tool);
        assert_eq!(state.phase, Phase::ExecutingTool);
        assert_eq!(
            state.pending,
            Some(PendingLine::Said("Bash: cargo test".into()))
        );

        apply_agent_event(&mut state, &hook(AgentEventKind::ToolFinished));
        assert_eq!(state.phase, Phase::Thinking);
        assert_eq!(
            state.pending,
            Some(PendingLine::Said("Subagents running".into())),
            "工具结束应恢复 7501 自己的说明，不被普通 Progress 抹成 None"
        );

        // hook 基线仍在：7501 clear 后保留 hook 的 structured_events / turn_events。
        apply_program_status(&mut state, &report(ProgramState::Clear));
        assert!(state.structured_events && state.turn_events);
    }

    #[test]
    fn pure_program_status_restores_unstructured_state_on_clear_and_reset() {
        let mut state = SessionState::default();
        apply_program_status(
            &mut state,
            &report_msg(ProgramState::Working, "brew upgrade"),
        );
        assert!(state.structured_events && state.turn_events);

        assert!(apply_program_status(
            &mut state,
            &report(ProgramState::Clear)
        ));
        assert!(state.program_status.is_none());
        assert_eq!(state.phase, Phase::Idle);
        assert!(!state.structured_events && !state.turn_events);

        // 没有 7501 记录时收到 clear 不应干扰正在跑的 hook 会话。
        apply_agent_event(&mut state, &hook(AgentEventKind::PromptSubmitted));
        assert_eq!(state.phase, Phase::Thinking);
        assert!(!apply_program_status(
            &mut state,
            &report(ProgramState::Clear)
        ));
        assert_eq!(state.phase, Phase::Thinking);
        assert!(state.structured_events && state.turn_events);

        // 纯 7501 会话遇到终端 RIS 复位时清掉状态和权威标记。
        let mut ris_state = SessionState::default();
        apply_program_status(
            &mut ris_state,
            &ProgramStatus {
                kind: Some(ProgramBlockedKind::Permission),
                ..report_msg(ProgramState::Blocked, "Allow?")
            },
        );
        assert_eq!(ris_state.phase, Phase::AwaitingApproval);
        assert!(apply_terminal_reset(&mut ris_state));
        assert_eq!(ris_state.phase, Phase::Idle);
        assert_eq!(ris_state.pending, None);
        assert!(!ris_state.structured_events && !ris_state.turn_events);
    }

    #[test]
    fn osc133_prompt_start_drops_active_states_keeps_finished_and_yields_to_new_hooks() {
        // working / blocked / idle 在新提示符出现时清掉交还控制权。
        for initial in [
            ProgramState::Working,
            ProgramState::Blocked,
            ProgramState::Idle,
        ] {
            let mut state = SessionState::default();
            apply_program_status(&mut state, &report(initial));
            assert!(apply_prompt_start(&mut state), "{initial:?}");
            assert!(state.program_status.is_none());
            assert_eq!(state.phase, Phase::Idle);
            assert!(!state.structured_events && !state.turn_events);
        }

        // done / error 跨提示符保留展示，同时让新起的 hook 会话接管，RIS 可彻底清掉。
        let mut state = SessionState::default();
        apply_program_status(&mut state, &report_msg(ProgramState::Done, "Deployed"));
        assert!(!apply_prompt_start(&mut state));
        assert_eq!(state.phase, Phase::Succeeded);
        assert_eq!(state.pending, Some(PendingLine::Said("Deployed".into())));
        assert!(state.structured_events && state.turn_events);

        apply_agent_event(&mut state, &hook(AgentEventKind::PromptSubmitted));
        assert!(state.program_status.is_none());
        assert_eq!(state.phase, Phase::Thinking, "新 hook 会话接管相位");

        let mut error_state = SessionState::default();
        apply_program_status(&mut error_state, &report_msg(ProgramState::Error, "failed"));
        assert!(!apply_prompt_start(&mut error_state));
        assert_eq!(error_state.phase, Phase::Failed);
        assert!(apply_terminal_reset(&mut error_state));
        assert_eq!(error_state.phase, Phase::Idle);
        assert!(!error_state.structured_events && !error_state.turn_events);
    }

    #[test]
    fn late_title_event_under_program_status_does_not_clear_cli_exited() {
        let mut state = SessionState {
            cli_exited: true,
            ..Default::default()
        };
        apply_program_status(&mut state, &report(ProgramState::Idle));
        let mut title = hook(AgentEventKind::SessionTitleChanged);
        title.conversation_title = Some("late title".into());
        apply_agent_event(&mut state, &title);
        assert!(state.cli_exited);
    }
}
