//! ACP 事件归约：`ConversationEvent` → 会话投影。
//!
//! `apply_event` 只做分发；有实质逻辑的臂是 `apply_*`。类型、快照和用户动作
//! 仍在父模块，这里不碰 GPUI、也不持有跨进程句柄。

use std::collections::{BTreeMap, BTreeSet};

use agent_client_protocol::v1::schema::{Plan, SessionId, StopReason, ToolCall, ToolCallUpdate};

use super::{
    AcpEndKind, AcpNoticeKind, AcpSessionState, AcpTurnOutcome, ConversationEndReason,
    LiveElicitation, LivePermission,
};
use crate::acp_chat::AcpEntry;
use crate::acp_conn::{
    ConversationEvent, ConversationRestoreFailure, ElicitField, ElicitationResponder, FailedTurn,
    PromptImage, ReadyKind,
};
use crate::daemon_state::DaemonPhase;

pub fn acknowledge_composer_restore(state: &mut AcpSessionState, revision: u64) -> bool {
    if revision != state.composer_restore_revision {
        return false;
    }
    if state.composer_restore_texts.is_empty() && state.composer_restore_images.is_empty() {
        return false;
    }
    state.composer_restore_texts.clear();
    state.composer_restore_images.clear();
    true
}

/// 立即发送已经认领了这一条。`clear_queue` 还回来的原文里拿掉一次出现，连同它的
/// 附图，不能再进输入框；拿掉的附图交给调用方随这一条发出。`None` 说明没还回来：
/// provider 已经把它吃掉或根本没进队列，调用方不得再发。
pub fn take_claimed_queue_text(
    texts: &mut Vec<String>,
    images: &mut Vec<Vec<PromptImage>>,
    claimed: &str,
) -> Option<Vec<PromptImage>> {
    let ix = texts.iter().position(|text| text == claimed)?;
    texts.remove(ix);
    Some(if ix < images.len() {
        images.remove(ix)
    } else {
        Vec::new()
    })
}

/// 活队列里第一次出现的文本。steering 附图跟着走；follow-up 没有附图。
pub fn queued_item_images(
    state: &AcpSessionState,
    text: &str,
) -> Option<(Vec<crate::acp_chat::AcpImage>, bool)> {
    if let Some(ix) = state.queued_steering.iter().position(|item| item == text) {
        return Some((
            state
                .queued_steering_images
                .get(ix)
                .cloned()
                .unwrap_or_default(),
            false,
        ));
    }
    if state.queued_follow_up.iter().any(|item| item == text) {
        return Some((Vec::new(), true));
    }
    None
}

/// 把没被收下的草稿还回输入框。文本和图片是同一份，revision 单调增加。
/// 只有图、没有字也要还回去。
pub fn queue_composer_restore(
    state: &mut AcpSessionState,
    texts: Vec<String>,
    images: Vec<crate::acp_chat::AcpImage>,
) {
    let texts: Vec<_> = texts
        .into_iter()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .collect();
    let images: Vec<_> = images
        .into_iter()
        .filter(|image| !image.data_b64.is_empty())
        .collect();
    if texts.is_empty() && images.is_empty() {
        return;
    }
    state.composer_restore_revision = state.composer_restore_revision.saturating_add(1);
    state.composer_restore_texts = texts;
    state.composer_restore_images = images;
}

/// `apply_event` 的旁路效果：归约函数本身不广播、不落盘，交给调用方（smeltd）
/// 根据这份结果自己决定。要不要提醒由 smeltd 按相位变化判断。
#[derive(Default)]
pub struct ApplyOutcome {
    /// 值得持久化（entries 有实质变化，排除逐块流式增量）。
    pub should_persist: bool,
    /// 本次事件修改 entries 的最早位置。daemon 从这里发送尾部快照；`None`
    /// 表示 entries 未变化，只需同步 phase / permission 等旁路状态。
    pub entries_offset: Option<usize>,
    /// 本次事件替换了大体积 runtime debug sidecar。实时广播只在该位为真时携带
    /// sidecar，避免完整 provider payload 随每个流式 token 重复传输。
    pub runtime_debug_changed: bool,
    /// 命令、配置、计划、队列、计时等会话信封变了。正文流式帧为 false，
    /// 调用方省略信封，接收方保留上一份。
    pub envelope_changed: bool,
}

/// 还挂着没人处理的卡片时对应的相位。审批优先于选择题，跟 `Ready` 分支里
/// 那段判断同序。
pub(super) fn pending_action_phase(state: &AcpSessionState) -> Option<DaemonPhase> {
    if !state.permissions.is_empty() {
        Some(DaemonPhase::AwaitingApproval)
    } else if state.elicitation.is_some() {
        Some(DaemonPhase::WaitingForUser)
    } else {
        None
    }
}

/// 流式事件（AgentChunk/ToolCall/Plan…）把相位推回 `Running` 时用这个，
/// 而不是直接赋值：卡片没被回答之前，会话对外必须一直是「等你操作」。
///
/// 否则 agent 在发出审批请求后继续推任何一条 update（并行的另一个工具、
/// 一段 thought、一次 plan 刷新都算），相位就会从 `AwaitingApproval` 掉回
/// `Running`，smeltd 的四色相位跟着变成 Thinking/ExecutingTool，
/// `attention::apply_daemon_transition` 便把这条会话的行动项判成"已解决"，
/// 移动端的提醒闪一下就消失——可请求其实还挂着，重新进入会话又能看到。
///
/// 卡片都处理完、又没有开着的回合（回合外来的审批、会话恢复出来的提问），回 `Idle`：
/// `Thinking` 必须有回合，否则界面一直转圈、停不下，排队的消息也没有回合结束来放。
pub(super) fn resume_running(state: &mut AcpSessionState) {
    state.phase = pending_action_phase(state).unwrap_or(if state.turn_started_at_ms.is_some() {
        DaemonPhase::Thinking
    } else {
        DaemonPhase::Idle
    });
}

/// 事件归约：entries 合并 + phase 机。跟旧版 `AcpView::apply_event` 逐行对应，
/// 唯一的行为差异是旁路效果收进返回值而不是直接执行。
///
/// `match` 只做分发；每条有实质逻辑的臂是 `apply_*`。流式增量等一行赋值仍留在
/// 分发里，避免为赋值再套一层函数。
pub fn apply_event(state: &mut AcpSessionState, ev: ConversationEvent) -> ApplyOutcome {
    let mut outcome = ApplyOutcome::default();
    let envelope_changed = !is_transcript_delta(&ev);
    let mut skip_persist = is_streaming_event(&ev);
    if clears_user_echo(&ev) {
        state.awaiting_user_echo = false;
    }

    match ev {
        ConversationEvent::AvailableCommands(list) => state.available_commands = list,
        ConversationEvent::McpServers(servers) => state.mcp_servers = servers,
        ConversationEvent::Usage {
            used,
            size,
            cached_read,
            cost,
            breakdown,
        } => apply_usage(state, used, size, cached_read, cost, breakdown),
        ConversationEvent::SessionControls {
            compaction,
            native_queue,
            rewind,
        } => {
            state.supports_compaction = compaction;
            state.supports_native_queue = native_queue;
            state.supports_rewind = rewind;
        }
        ConversationEvent::Compaction {
            running,
            used,
            size,
        } => super::apply_compaction(state, running, used, size),
        ConversationEvent::PromptQueue {
            steering,
            follow_up,
        } => {
            if apply_prompt_queue(state, &mut outcome, steering, follow_up) {
                skip_persist = false;
            }
        }
        ConversationEvent::QueuedInputSettled {
            lane,
            text,
            images,
            outcome: settled,
        } => {
            if apply_queued_input_settled(state, &mut outcome, lane, text, images, settled) {
                skip_persist = false;
            }
        }
        ConversationEvent::ComposerRestore {
            revision,
            texts,
            images,
        } => {
            state.queued_steering.clear();
            state.queued_steering_images.clear();
            state.queued_follow_up.clear();
            if revision > state.composer_restore_revision {
                state.composer_restore_revision = revision;
                // 只有图的那条文字是空串，输入框里不能多出空段。
                state.composer_restore_texts = texts
                    .into_iter()
                    .filter(|text| !text.trim().is_empty())
                    .collect();
                state.composer_restore_images = images.into_iter().flatten().collect();
            }
        }
        ConversationEvent::StartupProgress(msg) => state.status_line = Some(msg),
        ConversationEvent::Notice(msg) => {
            super::raise_notice(state, AcpNoticeKind::Info, msg, None)
        }
        ConversationEvent::RuntimeNotice(note) => {
            super::raise_notice(state, AcpNoticeKind::Info, note.fallback_text(), Some(note))
        }
        ConversationEvent::ConfigRejected(note) => super::raise_notice(
            state,
            AcpNoticeKind::ConfigRejected,
            note.fallback_text(),
            Some(note),
        ),
        ConversationEvent::ProviderRetry(retry) => state.provider_retry = retry,
        ConversationEvent::SessionTitle(title) => state.protocol_title = title,
        ConversationEvent::HistoryReplayStarted => {
            apply_history_replay_started(state, &mut outcome)
        }
        ConversationEvent::HistoryReplayFinished => {
            state.commit_replay();
            // 提交换上的是整份正文。和回退一样，只有从 0 重发才能让窗口对齐。
            // 从新长度发一帧空尾，窗口会把已有对话换成空的。
            outcome.entries_offset = Some(0);
        }
        ConversationEvent::RestoreFailed(failure) => apply_restore_failed(state, failure),
        ConversationEvent::UserChunk(text) => apply_user_chunk(state, &mut outcome, text),
        ConversationEvent::UserImage(image) => apply_user_image(state, &mut outcome, image),
        ConversationEvent::Ready {
            session_id,
            kind,
            supports_image,
        } => apply_ready(state, &mut outcome, session_id, kind, supports_image),
        ConversationEvent::AgentChunk {
            thought,
            text,
            parent_id,
        } => apply_agent_chunk(state, &mut outcome, thought, text, parent_id),
        ConversationEvent::TerminalOutput {
            terminal_id,
            output,
            truncated,
            exit_code,
            signal,
        } => apply_terminal_output(state, terminal_id, output, truncated, exit_code, signal),
        ConversationEvent::ToolCall(tc) => apply_tool_call(state, &mut outcome, tc),
        ConversationEvent::ToolCallUpdate(update) => {
            apply_tool_call_update(state, &mut outcome, update)
        }
        ConversationEvent::ToolDebug {
            id,
            name,
            raw_input,
        } => apply_tool_debug(state, id, name, raw_input),
        ConversationEvent::RuntimeDebug(debug) => {
            state.runtime_debug = *debug;
            outcome.runtime_debug_changed = true;
        }
        ConversationEvent::ToolStarted { id, title, kind } => {
            apply_tool_started(state, &mut outcome, id, title, kind);
        }
        ConversationEvent::ToolOutputDelta { id, delta } => {
            // 取消后的迟到增量必须在设置 should_persist 之前返回，保持「不落盘」。
            if is_late_tool_after_cancel(state, &id) {
                return outcome;
            }
            apply_tool_output_delta(state, &mut outcome, id, delta);
        }
        ConversationEvent::ToolFinished { id, status, output } => {
            apply_tool_finished(state, &mut outcome, id, status, output)
        }
        ConversationEvent::ToolChildren {
            id,
            children,
            debug,
        } => apply_tool_children(state, &mut outcome, id, children, debug),
        ConversationEvent::SubagentRuns { id, runs } => {
            apply_subagent_runs(state, &mut outcome, id, runs)
        }
        ConversationEvent::PeerSend { id, send } => apply_peer_send(state, &mut outcome, id, send),
        ConversationEvent::AskRecord { id, record } => {
            apply_ask_record(state, &mut outcome, id, record)
        }
        ConversationEvent::Model(model) => state.model = Some(model),
        ConversationEvent::ConfigOptions(options) => state.config_options = options,
        ConversationEvent::Plan(plan) => apply_plan(state, plan),
        ConversationEvent::BackgroundTasks(tasks) => apply_background_tasks(state, tasks),
        ConversationEvent::Subagents(subagents) => apply_subagents(state, subagents),
        ConversationEvent::PeerInbox(messages) => state.peer_inbox = messages,
        ConversationEvent::Permission {
            question,
            tool_call_id,
            pub_options,
            responder,
            details,
            raw_request_line,
        } => {
            let tool_call_id = tool_call_id.to_string();
            // 审批请求里的 tool_call 是稀疏的，常常只有标题。认不出对象时，拿之前那条
            // tool_call 记下的参数再认一次，卡片才看得出要批的是哪个网址、哪条命令。
            let (question, details) = match details {
                crate::acp_session::ApprovalDetailsView::Generic => crate::acp_conn::permission_view(
                    Some(&question),
                    &tool_call_id,
                    None,
                    state
                        .tool_debug
                        .get(&tool_call_id)
                        .and_then(|debug| debug.raw_input.as_ref()),
                    &[],
                ),
                details => (question, details),
            };
            apply_permission(
                state,
                LivePermission {
                    id: uuid::Uuid::new_v4().simple().to_string(),
                    question,
                    tool_call_id,
                    options: pub_options,
                    details,
                    responder: Some(responder),
                    raw_request_line,
                },
            )
        }
        ConversationEvent::Elicitation {
            message,
            fields,
            responder,
            raw_request_line,
        } => apply_elicitation(state, message, fields, responder, raw_request_line),
        ConversationEvent::BackgroundNotice(note) => {
            // 状态行不是一轮对话。相位、回合序号和用户回显都保持原样。
            outcome.entries_offset =
                settle_dispatched_subagents(state, &note).or(Some(state.entries.len()));
            state.entries.push(AcpEntry::TaskNote(note));
        }
        ConversationEvent::PeerMessage(delivery) => {
            // 进的是正在跑（或 Pi 刚为它起）的这一轮。
            outcome.entries_offset = Some(state.entries.len());
            super::take_input(state, super::TurnInput::Peer(delivery));
        }
        ConversationEvent::ProviderTurnStarted => apply_provider_turn_started(state, &mut outcome),
        ConversationEvent::PromptAccepted
        | ConversationEvent::PromptNotAccepted
        | ConversationEvent::ProviderIdle => {
            // 发送闸门由 daemon 处理。归约不改投影，否则会和回显各记一份。
            skip_persist = true;
        }
        ConversationEvent::TurnEnded(reason) => outcome.entries_offset = finish_turn(state, reason),
        ConversationEvent::TurnFailed(failed) => apply_turn_failed(state, &mut outcome, failed),
        ConversationEvent::Rewound { truncate_from, .. } => {
            apply_rewound(state, &mut outcome, truncate_from)
        }
        ConversationEvent::ProviderSessionIdChanged(session_id) => {
            apply_provider_session_id_changed(state, session_id)
        }
        ConversationEvent::Fatal(msg) => super::force_end(state, AcpEndKind::ProviderFailed, msg),
        ConversationEvent::SignInRequired { agent, detail } => super::force_end_because(
            state,
            AcpEndKind::ProviderFailed,
            ConversationEndReason::SignInRequired { agent },
            detail,
        ),
        ConversationEvent::DriverCrashed(message) => super::force_end_because(
            state,
            AcpEndKind::ProviderFailed,
            ConversationEndReason::DriverCrashed,
            message,
        ),
    }

    outcome.should_persist = !skip_persist;
    outcome.envelope_changed = envelope_changed;
    outcome
}

/// Pi 的 steering 队列是 FIFO。新列表若是旧列表的后缀，前缀就是已经插入当前
/// 回合的消息，这时才写入会话；还在队列里的不得出现用户气泡。
fn apply_prompt_queue(
    state: &mut AcpSessionState,
    outcome: &mut ApplyOutcome,
    steering: Vec<String>,
    follow_up: Vec<String>,
) -> bool {
    let old = std::mem::take(&mut state.queued_steering);
    let old_images = std::mem::take(&mut state.queued_steering_images);
    let consumed = consumed_from_front(&old, &steering);
    let first_new = state.entries.len();
    let mut old_images = old_images.into_iter();
    for text in old.into_iter().take(consumed) {
        let images = old_images.next().unwrap_or_default();
        super::take_input(state, super::TurnInput::User { text, images });
    }
    let mut remain_images: Vec<_> = old_images.collect();
    remain_images.resize(steering.len(), Vec::new());
    state.queued_steering = steering;
    state.queued_steering_images = remain_images;
    // 排队的后续消息没有附图。
    let old_follow_up = std::mem::replace(&mut state.queued_follow_up, follow_up);
    let follow_up_consumed = consumed_from_front(&old_follow_up, &state.queued_follow_up);
    for text in old_follow_up.into_iter().take(follow_up_consumed) {
        super::take_input(
            state,
            super::TurnInput::User {
                text,
                images: Vec::new(),
            },
        );
    }
    if consumed == 0 && follow_up_consumed == 0 {
        return false;
    }
    outcome.entries_offset = Some(first_new);
    true
}

/// 一条插话 / 排队没进 provider 的队列。宿主发出时把它挂在输入框上方，这里撤掉：
/// 开了新一轮就按新回合写气泡，拒收的还回输入框，被扩展接走的就此结束。
fn apply_queued_input_settled(
    state: &mut AcpSessionState,
    outcome: &mut ApplyOutcome,
    lane: crate::acp_conn::InputLane,
    text: String,
    images: Vec<crate::acp_chat::AcpImage>,
    settled: crate::acp_conn::QueuedInputOutcome,
) -> bool {
    match lane {
        crate::acp_conn::InputLane::Steering => {
            if let Some(ix) = state
                .queued_steering
                .iter()
                .position(|queued| *queued == text)
            {
                state.queued_steering.remove(ix);
                if ix < state.queued_steering_images.len() {
                    state.queued_steering_images.remove(ix);
                }
            }
        }
        crate::acp_conn::InputLane::FollowUp => {
            if let Some(ix) = state
                .queued_follow_up
                .iter()
                .position(|queued| *queued == text)
            {
                state.queued_follow_up.remove(ix);
            }
        }
    }
    match settled {
        crate::acp_conn::QueuedInputOutcome::StartedTurn => {
            let first_new = state.entries.len();
            super::note_prompt_sent(state, text, images);
            outcome.entries_offset = Some(first_new);
            true
        }
        crate::acp_conn::QueuedInputOutcome::Rejected(_) => {
            queue_composer_restore(state, vec![text], images);
            false
        }
        crate::acp_conn::QueuedInputOutcome::Handled => false,
    }
}

/// Pi 的两条队列都先进先出：新列表是旧列表的后缀时，前面少掉的那几条进了模型。
fn consumed_from_front(old: &[String], new: &[String]) -> usize {
    if new.len() <= old.len() && old.ends_with(new) {
        old.len() - new.len()
    } else {
        0
    }
}

fn is_transcript_delta(ev: &ConversationEvent) -> bool {
    matches!(
        ev,
        ConversationEvent::AgentChunk { .. }
            | ConversationEvent::ToolOutputDelta { .. }
            | ConversationEvent::TerminalOutput { .. }
            | ConversationEvent::ToolCall(_)
            | ConversationEvent::ToolCallUpdate(_)
            | ConversationEvent::ToolStarted { .. }
            | ConversationEvent::ToolFinished { .. }
            | ConversationEvent::ToolChildren { .. }
            | ConversationEvent::SubagentRuns { .. }
            | ConversationEvent::PeerSend { .. }
            | ConversationEvent::AskRecord { .. }
            | ConversationEvent::ToolDebug { .. }
            | ConversationEvent::UserChunk(_)
            | ConversationEvent::UserImage(_)
            | ConversationEvent::BackgroundNotice(_)
            | ConversationEvent::PeerMessage(_)
    )
}

fn is_streaming_event(ev: &ConversationEvent) -> bool {
    matches!(
        ev,
        ConversationEvent::AgentChunk { .. }
            | ConversationEvent::TerminalOutput { .. }
            | ConversationEvent::ToolOutputDelta { .. }
            | ConversationEvent::Plan(_)
            | ConversationEvent::BackgroundTasks(_)
            | ConversationEvent::McpServers(_)
            | ConversationEvent::Subagents(_)
            | ConversationEvent::PeerInbox(_)
            | ConversationEvent::Model(_)
            | ConversationEvent::ConfigOptions(_)
            | ConversationEvent::Usage { .. }
            | ConversationEvent::RuntimeDebug(_)
            | ConversationEvent::SessionControls { .. }
            | ConversationEvent::Compaction { .. }
            | ConversationEvent::ProviderRetry(_)
            | ConversationEvent::Notice(_)
            | ConversationEvent::RuntimeNotice(_)
            | ConversationEvent::ConfigRejected(_)
            | ConversationEvent::PromptQueue { .. }
            | ConversationEvent::ComposerRestore { .. }
    )
}

fn clears_user_echo(ev: &ConversationEvent) -> bool {
    !matches!(
        ev,
        ConversationEvent::UserChunk(_)
            | ConversationEvent::UserImage(_)
            | ConversationEvent::StartupProgress(_)
            | ConversationEvent::Notice(_)
            | ConversationEvent::RuntimeNotice(_)
            | ConversationEvent::ConfigRejected(_)
            | ConversationEvent::AvailableCommands(_)
            | ConversationEvent::McpServers(_)
            | ConversationEvent::Usage { .. }
            | ConversationEvent::RuntimeDebug(_)
            | ConversationEvent::SessionControls { .. }
            | ConversationEvent::Compaction { .. }
            | ConversationEvent::ProviderRetry(_)
            | ConversationEvent::QueuedInputSettled { .. }
            | ConversationEvent::PromptQueue { .. }
            | ConversationEvent::ComposerRestore { .. }
            | ConversationEvent::Plan(_)
            | ConversationEvent::BackgroundTasks(_)
            | ConversationEvent::Subagents(_)
            | ConversationEvent::PeerInbox(_)
            | ConversationEvent::BackgroundNotice(_)
            | ConversationEvent::PeerMessage(_)
            | ConversationEvent::PromptAccepted
            | ConversationEvent::PromptNotAccepted
            | ConversationEvent::ProviderIdle
            | ConversationEvent::Model(_)
            | ConversationEvent::ConfigOptions(_)
            | ConversationEvent::SessionTitle(_)
            | ConversationEvent::Ready { .. }
    )
}

fn apply_history_replay_started(state: &mut AcpSessionState, outcome: &mut ApplyOutcome) {
    outcome.entries_offset = Some(0);
    // 草稿必须从空缓冲重建，否则重放会追加到旧正文上。已发布的那份留在
    // baseline，这一帧不能把 history_len 报成 0。
    if state.replay_baseline.is_none() {
        state.replay_baseline = Some(std::mem::take(&mut state.entries));
    } else {
        state.entries.clear();
    }
    state.tool_debug.clear();
    state.note_tool_debug_changed();
    state.replaying_history = true;
    state.cancelled_tool_call_ids.clear();
    state.cancelled_turn_seq = None;
    state.tool_turn_seq.clear();
}

fn apply_restore_failed(state: &mut AcpSessionState, failure: ConversationRestoreFailure) {
    state.abandon_replay_scratch();
    let (reason, detail) = match failure {
        ConversationRestoreFailure::HistoryMissing => {
            (ConversationEndReason::HistoryMissing, String::new())
        }
        ConversationRestoreFailure::UnsupportedLoad => {
            (ConversationEndReason::RestoreUnsupported, String::new())
        }
        ConversationRestoreFailure::SignInRequired { agent, detail } => {
            (ConversationEndReason::SignInRequired { agent }, detail)
        }
        ConversationRestoreFailure::Failed(message) => {
            (ConversationEndReason::RestoreFailed, message)
        }
    };
    super::force_end_because(state, AcpEndKind::RestoreFailed, reason, detail);
}

fn apply_user_chunk(state: &mut AcpSessionState, outcome: &mut ApplyOutcome, text: String) {
    clear_recovered_elicitation_after_replayed_user_message(state);
    if state.awaiting_user_echo {
        // 自己刚发那条的回声——本地已经在 apply_user_action(Prompt) 时显示过了。
        return;
    }
    outcome.entries_offset = Some(state.entries.len().saturating_sub(1));
    match state.entries.last_mut() {
        Some(AcpEntry::User(existing)) => existing.push_str(&text),
        Some(AcpEntry::UserWithImages { text: existing, .. }) => existing.push_str(&text),
        _ => {
            outcome.entries_offset = Some(state.entries.len());
            state.entries.push(AcpEntry::User(text));
        }
    }
    if let Some(AcpEntry::User(existing)) = state.entries.last()
        && existing.trim_end().ends_with("</peer-message>")
        && let Some(note) = crate::acp_chat::parse_peer_message_envelope(existing)
        && let Some(last) = state.entries.last_mut()
    {
        *last = AcpEntry::TaskNote(note);
    }
}

fn apply_user_image(state: &mut AcpSessionState, outcome: &mut ApplyOutcome, image: PromptImage) {
    if state.awaiting_user_echo {
        return;
    }
    outcome.entries_offset = Some(state.entries.len().saturating_sub(1));
    match state.entries.last_mut() {
        Some(AcpEntry::UserWithImages { images, .. }) => images.push(image),
        Some(AcpEntry::User(_)) => {
            let Some(AcpEntry::User(text)) = state.entries.pop() else {
                unreachable!();
            };
            state.entries.push(AcpEntry::UserWithImages {
                text,
                images: vec![image],
            });
        }
        _ => {
            outcome.entries_offset = Some(state.entries.len());
            state.entries.push(AcpEntry::UserWithImages {
                text: String::new(),
                images: vec![image],
            });
        }
    }
}

fn apply_ready(
    state: &mut AcpSessionState,
    outcome: &mut ApplyOutcome,
    session_id: SessionId,
    kind: ReadyKind,
    supports_image: bool,
) {
    // 首条 prompt 可以在 `session/new` 完成前先入命令通道。Ready 到达时
    // 它已经本地回显并开始计时，不能把这轮回合重置成 Idle，也不能为
    // 它插入“新会话”分隔线。
    let has_active_turn = state.turn_started_at_ms.is_some();
    state.acp_session_id = Some(session_id.to_string());
    // Fresh session/new 只有在已经有消息（或首条 prompt 已经排队）时
    // 才具备可恢复的历史身份。空白会话的运行时 id 不能拿去走
    // session/load，否则冷恢复会把一个从未产生历史的会话当成旧会话。
    if state.history_session_id.is_none()
        && (!matches!(kind, ReadyKind::Fresh) || !state.entries.is_empty())
    {
        state.history_session_id = Some(session_id.to_string());
        state.history_abandoned = false;
    }
    state.supports_image = supports_image;
    if !matches!(kind, ReadyKind::ResumedWithReplay) {
        state.abandon_replay_scratch();
    }
    match kind {
        ReadyKind::ResumedWithReplay => {}
        ReadyKind::ResumedKeepHistory => {}
        ReadyKind::Fresh if !state.entries.is_empty() && !has_active_turn => {
            outcome.entries_offset = Some(state.entries.len());
            state.entries.push(AcpEntry::NewSession {
                at_ms: chrono::Utc::now().timestamp_millis(),
            });
        }
        ReadyKind::Fresh => {}
    }
    state.phase = if !state.permissions.is_empty() {
        DaemonPhase::AwaitingApproval
    } else if state.elicitation.is_some() {
        DaemonPhase::WaitingForUser
    } else if has_active_turn {
        DaemonPhase::Thinking
    } else {
        DaemonPhase::Idle
    };
    state.status_line = None;
}

fn apply_agent_chunk(
    state: &mut AcpSessionState,
    outcome: &mut ApplyOutcome,
    thought: bool,
    text: String,
    parent_id: Option<String>,
) {
    if is_cancelled_generation(state) {
        // 仍停在已取消世代上：迟到正文不能长进消息流，也不能污染下一轮。
        return;
    }
    outcome.entries_offset = push_agent_text_inner(state, text, thought, parent_id);
    if !state.replaying_history && state.turn_started_at_ms.is_some() {
        resume_running(state);
    }
}

/// 后台任务快照。压着的完成在这里放出来：后台都结束了，且这次结束的全是被停掉的。
fn apply_background_tasks(
    state: &mut AcpSessionState,
    tasks: Vec<crate::acp_session::BackgroundTaskView>,
) {
    use crate::acp_session::BackgroundTaskStatus;
    let finished: Vec<BackgroundTaskStatus> = state
        .background_tasks
        .iter()
        .filter(|old| old.status == BackgroundTaskStatus::Running)
        .map(|old| {
            tasks
                .iter()
                .find(|new| new.id == old.id)
                .map_or(BackgroundTaskStatus::Stopped, |new| new.status)
        })
        .filter(|status| *status != BackgroundTaskStatus::Running)
        .collect();
    state.background_tasks = tasks;
    release_withheld_completion(state, &finished, |status| {
        *status == BackgroundTaskStatus::Stopped
    });
}

/// 子智能体快照。后台派发的子智能体和后台任务一样压着完成：全停掉了才在这里放出来，
/// 正常结束的会把结果交回会话、叫醒 Provider 再跑一轮。
fn apply_subagents(state: &mut AcpSessionState, subagents: Vec<crate::acp_session::SubagentView>) {
    use crate::acp_session::SubagentStatus;
    let finished: Vec<SubagentStatus> = state
        .subagents
        .iter()
        .filter(|old| old.background && old.status.is_running())
        .map(|old| {
            subagents
                .iter()
                .find(|new| new.id == old.id)
                .map_or(SubagentStatus::Interrupted, |new| new.status)
        })
        .filter(|status| !status.is_running())
        .collect();
    state.subagents = subagents;
    release_withheld_completion(state, &finished, |status| {
        matches!(
            status,
            SubagentStatus::Stopped | SubagentStatus::Interrupted
        )
    });
}

/// 刚结束的后台工作全是被停掉（或没了下文）的，且已经没有在跑的：压着的完成放出来。
/// 有正常结束的，它的结果会叫醒 Provider 再跑一轮，完成交给那一轮。
fn release_withheld_completion<S>(
    state: &mut AcpSessionState,
    finished: &[S],
    stopped: impl Fn(&S) -> bool,
) {
    if finished.is_empty() || !state.completion_withheld() || state.background_work_running() {
        return;
    }
    if finished.iter().all(stopped) {
        state.completed_unread = true;
    }
}

/// Provider 自己开的一轮。没有用户消息，也就没有回显和计时条目，其余照新回合开。
/// 必须新开一代：上一轮若是被停掉的，不开新代这一轮的正文会被当成停止后的迟到内容丢掉。
fn apply_provider_turn_started(state: &mut AcpSessionState, outcome: &mut ApplyOutcome) {
    if state.replaying_history
        || state.turn_started_at_ms.is_some()
        || !matches!(state.phase, DaemonPhase::Idle)
    {
        return;
    }
    outcome.entries_offset = finalize_dangling_tool_calls(state);
    state.turn_seq = state.turn_seq.saturating_add(1);
    state.peer_hops.turn_started();
    state.cancel_requested = false;
    state.turn_started_at_ms = Some(super::unix_time_ms());
    resume_running(state);
    state.end_reason.clear();
    state.end_code = None;
    state.active_delivery_id = None;
    state.completed_unread = false;
    state.turn_outcome = None;
    state.provider_retry = None;
}

fn apply_terminal_output(
    state: &mut AcpSessionState,
    terminal_id: String,
    output: String,
    truncated: bool,
    exit_code: Option<i32>,
    signal: Option<String>,
) {
    let snapshot = crate::acp_terminal::TerminalSnapshot {
        output,
        truncated,
        exit_code,
        signal,
    };
    apply_terminal_snapshot(state, &terminal_id, &snapshot);
    state.terminal_buffers.insert(terminal_id, snapshot);
}

fn apply_tool_call(state: &mut AcpSessionState, outcome: &mut ApplyOutcome, tc: ToolCall) {
    let tool_call_id = tc.tool_call_id.to_string();
    apply_tool_debug(state, tool_call_id.clone(), None, tc.raw_input.clone());
    let incoming_status = crate::acp_conn::tool_status_from_acp(tc.status);
    let tool_kind = crate::acp_conn::tool_kind_from_acp_call(&tc);
    let parent_id = crate::acp_conn::parent_tool_id_from_meta(tc.meta.as_ref());
    remember_tool_turn_seq(state, &tool_call_id);
    let late_after_cancel = is_late_tool_after_cancel(state, &tool_call_id);
    if late_after_cancel {
        state.cancelled_tool_call_ids.insert(tool_call_id.clone());
    }
    let tool_status = if late_after_cancel {
        crate::acp_chat::ToolCallStatus::Failed
    } else {
        incoming_status
    };
    let replayed_elicitation = matches!(
        tool_status,
        crate::acp_chat::ToolCallStatus::Pending | crate::acp_chat::ToolCallStatus::InProgress
    )
    .then(|| recovered_elicitation(&tc.title, tc.raw_input.as_ref(), &tool_call_id))
    .flatten();
    let mut output = if late_after_cancel {
        cancelled_tool_output(crate::acp_conn::tool_content_parts(&tc.content))
    } else {
        crate::acp_conn::tool_content_parts(&tc.content)
    };
    hydrate_terminal_output(&state.terminal_buffers, &mut output);
    let title = if tool_kind == crate::acp_chat::ToolKind::Collaborate {
        crate::acp_chat::subagent_display_title(&tc.title, tc.raw_input.as_ref())
    } else {
        tc.title
    };
    let mut entry = AcpEntry::tool_call(tool_call_id.clone(), title, tool_kind, tool_status, output);
    maybe_attach_acp_peer_send(&mut entry, tc.raw_input.as_ref(), tc.raw_output.as_ref());
    outcome.entries_offset = push_tool_entry(state, entry, parent_id.as_deref(), &tool_call_id);
    if let Some(elicitation) = replayed_elicitation {
        state.elicitation = Some(elicitation);
        state.phase = DaemonPhase::WaitingForUser;
    } else if !state.replaying_history && state.turn_started_at_ms.is_some() {
        resume_running(state);
    }
}

fn apply_tool_call_update(
    state: &mut AcpSessionState,
    outcome: &mut ApplyOutcome,
    update: ToolCallUpdate,
) {
    let update_id = update.tool_call_id.to_string();
    apply_tool_debug(
        state,
        update_id.clone(),
        None,
        update.fields.raw_input.clone(),
    );
    remember_tool_turn_seq(state, &update_id);
    let update_status = update
        .fields
        .status
        .map(crate::acp_conn::tool_status_from_acp);
    let update_kind = crate::acp_conn::tool_kind_from_acp_fields(
        update.fields.kind,
        update.fields.title.as_deref(),
        update.fields.raw_input.as_ref(),
        update.meta.as_ref(),
    );
    let accepts_update = !is_late_tool_after_cancel(state, &update_id);
    let remains_pending = update_status.is_none_or(|status| {
        matches!(
            status,
            crate::acp_chat::ToolCallStatus::Pending | crate::acp_chat::ToolCallStatus::InProgress
        )
    });
    let replayed_elicitation = (accepts_update && remains_pending)
        .then_some(update.fields.raw_input.as_ref())
        .flatten()
        .and_then(|raw_input| {
            let title = update.fields.title.clone().or_else(|| {
                crate::acp_chat::find_tool_call_mut(&mut state.entries, &update_id).and_then(
                    |entry| match entry {
                        AcpEntry::ToolCall { title, .. } => Some(title.clone()),
                        _ => None,
                    },
                )
            })?;
            recovered_elicitation(&title, Some(raw_input), &update_id)
        });
    let parent_id = crate::acp_conn::parent_tool_id_from_meta(update.meta.as_ref());
    outcome.entries_offset = crate::acp_chat::find_tool_top_level_index(&state.entries, &update_id);
    let raw_input_for_peer = state
        .tool_debug
        .get(&update_id)
        .and_then(|debug| debug.raw_input.clone())
        .or_else(|| update.fields.raw_input.clone());
    let raw_output_for_peer = update.fields.raw_output.clone();
    if let Some(entry) = crate::acp_chat::find_tool_call_mut(&mut state.entries, &update_id) {
        if let AcpEntry::ToolCall {
            title,
            kind,
            status,
            output,
            ..
        } = entry
        {
            if let Some(k) = update_kind {
                *kind = k;
            }
            if *kind == crate::acp_chat::ToolKind::Collaborate {
                if let Some(t) = update.fields.title {
                    *title = crate::acp_chat::subagent_display_title(
                        &t,
                        update.fields.raw_input.as_ref(),
                    );
                } else if let Some(args) = update.fields.raw_input.as_ref() {
                    let next = crate::acp_chat::subagent_display_title(title.as_str(), Some(args));
                    *title = next;
                }
            } else if let Some(t) = update.fields.title {
                *title = t;
            }
            if accepts_update {
                if let Some(s) = update_status {
                    *status = s;
                }
                if let Some(c) = update.fields.content {
                    *output = crate::acp_conn::tool_content_parts(&c);
                    hydrate_terminal_output(&state.terminal_buffers, output);
                }
            }
        }
        maybe_attach_acp_peer_send(
            entry,
            raw_input_for_peer.as_ref(),
            raw_output_for_peer.as_ref(),
        );
    } else if accepts_update {
        let mut output = update
            .fields
            .content
            .as_ref()
            .map(|c| crate::acp_conn::tool_content_parts(c))
            .unwrap_or_default();
        hydrate_terminal_output(&state.terminal_buffers, &mut output);
        let kind = update_kind.unwrap_or(crate::acp_chat::ToolKind::Other);
        let raw_title = update.fields.title.clone().unwrap_or_default();
        let title = if kind == crate::acp_chat::ToolKind::Collaborate {
            crate::acp_chat::subagent_display_title(&raw_title, update.fields.raw_input.as_ref())
        } else {
            raw_title
        };
        let mut entry = AcpEntry::tool_call(
            update_id.clone(),
            title,
            kind,
            update_status.unwrap_or(crate::acp_chat::ToolCallStatus::InProgress),
            output,
        );
        maybe_attach_acp_peer_send(
            &mut entry,
            raw_input_for_peer.as_ref(),
            raw_output_for_peer.as_ref(),
        );
        outcome.entries_offset = push_tool_entry(state, entry, parent_id.as_deref(), &update_id);
    }
    if let Some(elicitation) = replayed_elicitation {
        state.elicitation = Some(elicitation);
        state.phase = DaemonPhase::WaitingForUser;
    } else if update_status.is_some_and(|status| {
        matches!(
            status,
            crate::acp_chat::ToolCallStatus::Completed | crate::acp_chat::ToolCallStatus::Failed
        )
    }) {
        clear_recovered_elicitation(state, &update_id);
    }
}

/// 第三方 ACP 经 MCP 调用 `session_send` / `session_spawn` 时，根据工具名、参数和结果
/// 补上 `peer: Some(PeerSend)`，与 Pi 扩展发出的事件行保持统一展示。
fn maybe_attach_acp_peer_send(
    entry: &mut AcpEntry,
    raw_input: Option<&serde_json::Value>,
    raw_output: Option<&serde_json::Value>,
) {
    let AcpEntry::ToolCall {
        title,
        status,
        output,
        peer,
        ..
    } = entry
    else {
        return;
    };
    if crate::acp_chat::peer_tool_base_name(title).is_none() {
        return;
    }
    let output_text = || {
        output.iter().find_map(|part| match part {
            crate::acp_chat::ToolOutputPart::Text(text) if !text.trim().is_empty() => {
                Some(text.as_str())
            }
            _ => None,
        })
    };
    let details = raw_output
        .and_then(|value| {
            if let Some(structured) = value.get("structuredContent") {
                return Some(structured.clone());
            }
            if let Some(items) = value.get("content").and_then(serde_json::Value::as_array) {
                for item in items {
                    if let Some(text) = item.get("text").and_then(serde_json::Value::as_str)
                        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(text)
                    {
                        return Some(parsed);
                    }
                }
            }
            if value.get("ok").is_some() || value.get("to").is_some() {
                return Some(value.clone());
            }
            None
        })
        .or_else(|| {
            output_text().and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        });
    let details_error = details
        .as_ref()
        .and_then(|value| value.get("error"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let failure = if *status == crate::acp_chat::ToolCallStatus::Failed {
        details_error.or_else(|| output_text().map(str::to_string))
    } else if details
        .as_ref()
        .and_then(|value| value.get("ok"))
        .and_then(serde_json::Value::as_bool)
        == Some(false)
    {
        details_error.or_else(|| output_text().map(str::to_string))
    } else {
        None
    };
    if let Some(send) =
        crate::acp_chat::peer_send_from_tool(title, raw_input, details.as_ref(), failure.as_deref())
    {
        *peer = Some(send);
    }
}

fn apply_usage(
    state: &mut AcpSessionState,
    used: u64,
    size: u64,
    cached_read: Option<u64>,
    cost: Option<f64>,
    breakdown: Option<crate::acp_conn::ContextUsageBreakdown>,
) {
    if size > 0 {
        if used > 0 {
            state.usage = Some((used, size));
        } else if let Some((_, window)) = &mut state.usage {
            // used == 0 means this event only carries billing metadata or an
            // explicitly unknown Pi context size. Preserve the last authority.
            *window = size;
        }
    }
    if cached_read.is_some() {
        state.usage_cached_read = cached_read;
    }
    if cost.is_some() {
        state.usage_cost = cost;
    }
    if breakdown.is_some() {
        state.usage_breakdown = breakdown;
    }
}

fn apply_tool_debug(
    state: &mut AcpSessionState,
    id: String,
    name: Option<String>,
    raw_input: Option<serde_json::Value>,
) {
    if name.is_none() && raw_input.is_none() {
        return;
    }
    state.note_tool_debug_changed();
    let debug = state.tool_debug.entry(id).or_default();
    if name.is_some() {
        debug.name = name;
    }
    if raw_input.is_some() {
        debug.raw_input = raw_input;
    }
}

fn apply_tool_started(
    state: &mut AcpSessionState,
    outcome: &mut ApplyOutcome,
    id: String,
    title: String,
    kind: crate::acp_chat::ToolKind,
) {
    remember_tool_turn_seq(state, &id);
    let late_after_cancel = is_late_tool_after_cancel(state, &id);
    if late_after_cancel {
        state.cancelled_tool_call_ids.insert(id.clone());
    }
    if crate::acp_chat::contains_tool_call(&state.entries, &id) {
        outcome.entries_offset = crate::acp_chat::find_tool_top_level_index(&state.entries, &id);
        if !late_after_cancel
            && let Some(crate::acp_chat::AcpEntry::ToolCall {
                title: current_title,
                kind: current_kind,
                ..
            }) = crate::acp_chat::find_tool_call_mut(&mut state.entries, &id)
        {
            if !title.is_empty() {
                *current_title = title;
            }
            *current_kind = kind;
        }
        return;
    }
    outcome.entries_offset = Some(state.entries.len());
    state.entries.push(AcpEntry::tool_call(
        id,
        title,
        kind,
        if late_after_cancel {
            crate::acp_chat::ToolCallStatus::Failed
        } else {
            crate::acp_chat::ToolCallStatus::InProgress
        },
        if late_after_cancel {
            cancelled_tool_output(Vec::new())
        } else {
            Vec::new()
        },
    ));
    if !state.replaying_history && state.turn_started_at_ms.is_some() {
        resume_running(state);
    }
}

fn apply_tool_output_delta(
    state: &mut AcpSessionState,
    outcome: &mut ApplyOutcome,
    id: String,
    delta: String,
) {
    outcome.entries_offset = crate::acp_chat::find_tool_top_level_index(&state.entries, &id);
    if let Some(AcpEntry::ToolCall { output, .. }) =
        crate::acp_chat::find_tool_call_mut(&mut state.entries, &id)
    {
        match output.last_mut() {
            Some(crate::acp_chat::ToolOutputPart::Text(text)) => text.push_str(&delta),
            _ => output.push(crate::acp_chat::ToolOutputPart::Text(delta)),
        }
    }
}

fn apply_tool_children(
    state: &mut AcpSessionState,
    outcome: &mut ApplyOutcome,
    id: String,
    children: Vec<AcpEntry>,
    debug: std::collections::BTreeMap<String, super::ToolCallDebug>,
) {
    outcome.entries_offset = crate::acp_chat::find_tool_top_level_index(&state.entries, &id);
    let mut replaced_ids = std::collections::BTreeSet::new();
    let mut next_ids = std::collections::BTreeSet::new();
    collect_tool_ids(&children, &mut next_ids);
    let mut replaced = false;
    if let Some(AcpEntry::ToolCall {
        children: current, ..
    }) = crate::acp_chat::find_tool_call_mut(&mut state.entries, &id)
    {
        collect_tool_ids(current, &mut replaced_ids);
        *current = children;
        replaced = true;
    }
    if !replaced {
        return;
    }
    state
        .tool_debug
        .retain(|tool_id, _| !replaced_ids.contains(tool_id));
    state
        .tool_debug
        .extend(debug.into_iter().filter(|(id, _)| next_ids.contains(id)));
    state.note_tool_debug_changed();
}

/// 后台子智能体派发交回了结果：把派发卡片里各子智能体的状态定下来。卡片只看自己的条目，
/// 重放历史时也一样得到最终状态。返回改动的那条卡片的位置。
fn settle_dispatched_subagents(
    state: &mut AcpSessionState,
    note: &crate::acp_chat::TaskNote,
) -> Option<usize> {
    if note.kind != crate::acp_chat::TaskNoteKind::Subagent || note.runs.is_empty() {
        return None;
    }
    let index = crate::acp_chat::find_tool_top_level_index(&state.entries, &note.id);
    let Some(AcpEntry::ToolCall { subagents, .. }) =
        crate::acp_chat::find_tool_call_mut(&mut state.entries, &note.id)
    else {
        return None;
    };
    for run in subagents.iter_mut() {
        if let Some(settled) = note.runs.iter().find(|settled| settled.id == run.id) {
            run.status = settled.status;
        }
    }
    index
}

fn apply_subagent_runs(
    state: &mut AcpSessionState,
    outcome: &mut ApplyOutcome,
    id: String,
    runs: Vec<crate::acp_chat::SubagentRun>,
) {
    outcome.entries_offset = crate::acp_chat::find_tool_top_level_index(&state.entries, &id);
    if let Some(AcpEntry::ToolCall { subagents, .. }) =
        crate::acp_chat::find_tool_call_mut(&mut state.entries, &id)
    {
        *subagents = runs;
    }
}

fn apply_peer_send(
    state: &mut AcpSessionState,
    outcome: &mut ApplyOutcome,
    id: String,
    send: crate::acp_chat::PeerSend,
) {
    outcome.entries_offset = crate::acp_chat::find_tool_top_level_index(&state.entries, &id);
    if let Some(AcpEntry::ToolCall { peer, .. }) =
        crate::acp_chat::find_tool_call_mut(&mut state.entries, &id)
    {
        *peer = Some(send);
    }
}

fn apply_ask_record(
    state: &mut AcpSessionState,
    outcome: &mut ApplyOutcome,
    id: String,
    record: crate::acp_chat::AskRecord,
) {
    outcome.entries_offset = crate::acp_chat::find_tool_top_level_index(&state.entries, &id);
    if let Some(AcpEntry::ToolCall { asked, .. }) =
        crate::acp_chat::find_tool_call_mut(&mut state.entries, &id)
    {
        *asked = Some(record);
    }
}

fn apply_tool_finished(
    state: &mut AcpSessionState,
    outcome: &mut ApplyOutcome,
    id: String,
    status: crate::acp_chat::ToolCallStatus,
    output: Vec<crate::acp_chat::ToolOutputPart>,
) {
    let cancelled = is_late_tool_after_cancel(state, &id);
    outcome.entries_offset = crate::acp_chat::find_tool_top_level_index(&state.entries, &id);
    if let Some(AcpEntry::ToolCall {
        status: current,
        output: current_output,
        ..
    }) = crate::acp_chat::find_tool_call_mut(&mut state.entries, &id)
        && !cancelled
    {
        *current = status;
        *current_output = output;
    }
}

fn apply_plan(state: &mut AcpSessionState, plan: Plan) {
    if is_cancelled_generation(state) {
        return;
    }
    state.plan = if plan.entries.is_empty() {
        None
    } else {
        Some(super::plan_view_from_acp(&plan))
    };
    if !state.replaying_history && state.turn_started_at_ms.is_some() {
        resume_running(state);
    }
}

fn apply_permission(state: &mut AcpSessionState, permission: LivePermission) {
    if should_ignore_late_interactive_request(state, Some(&permission.tool_call_id)) {
        // responder 在此 drop → Cancelled，避免旧审批挂到下一回合。
        return;
    }
    state.permissions.push(permission);
    state.phase = DaemonPhase::AwaitingApproval;
}

fn apply_elicitation(
    state: &mut AcpSessionState,
    message: String,
    fields: Vec<ElicitField>,
    responder: ElicitationResponder,
    raw_request_line: Option<String>,
) {
    if should_ignore_late_interactive_request(state, None) {
        // 同上：取消窗口内的迟到选择题直接回 Cancel。
        return;
    }
    let card = LiveElicitation {
        id: uuid::Uuid::new_v4().simple().to_string(),
        message,
        raw_fields: fields,
        chosen: Default::default(),
        text_values: Default::default(),
        responder: Some(responder),
        recovered_tool_call_id: None,
        raw_request_line,
    };
    if state.elicitation.is_some() {
        state.queued_elicitations.push_back(card);
        return;
    }
    state.elicitation = Some(card);
    state.phase = DaemonPhase::WaitingForUser;
}

fn apply_turn_failed(state: &mut AcpSessionState, outcome: &mut ApplyOutcome, failed: FailedTurn) {
    // 单独一条，不并进助手正文：它是状态，各端按语言说，不当回答复制、不进交接。
    let offset = Some(state.entries.len());
    state.entries.push(AcpEntry::TurnFailed {
        detail: failed.detail,
        hint: failed.hint,
    });
    let tool_offset = finish_turn_with(state, AcpTurnOutcome::Failed);
    outcome.entries_offset = match (offset, tool_offset) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
}

/// 回合已经结束、但仍有工具调用停在 Pending/InProgress 时的收尾。
///
/// 正常情况下这些工具的终态只是晚到几毫秒；GUI 保留真实 Idle/结果，只用独立
/// settling gate 阻止新 prompt 抢跑。可某些 adapter 会彻底不补发终态——比如
/// shell 输出读取被中断。这时挂在上面的 controller 任务仍无法安全收尾；宽限期过后
/// 强制把工具收敛成终态，让完成边沿一定能出现。
///
/// 返回被改写的最小 entry 下标（用于增量广播）；没有可收尾的工具时返回 `None`。
pub fn finalize_dangling_tool_calls(state: &mut AcpSessionState) -> Option<usize> {
    // 还有人在等（待批权限 / 待答选择题）说明回合并没有真的结束，此时的
    // 未结束工具是合理状态，不能收尾。
    if !state.permissions.is_empty() || state.elicitation.is_some() {
        return None;
    }
    if !matches!(state.phase, DaemonPhase::Idle) || state.replaying_history {
        return None;
    }
    let mut first_changed = None;
    for (index, entry) in state.entries.iter_mut().enumerate() {
        if finalize_dangling_entry(entry, true) {
            first_changed.get_or_insert(index);
        }
    }
    first_changed
}

/// 后台协作代理及其嵌套工具在 idle 后继续跑，不能收成 Failed。
fn finalize_dangling_entry(entry: &mut AcpEntry, skip_active_agents: bool) -> bool {
    let AcpEntry::ToolCall {
        kind,
        status,
        children,
        ..
    } = entry
    else {
        return false;
    };
    if skip_active_agents && crate::acp_chat::is_active_agent_tool(*kind, *status, children) {
        return false;
    }
    if skip_active_agents && *kind == crate::acp_chat::ToolKind::Collaborate {
        return children
            .iter_mut()
            .any(|child| finalize_dangling_entry(child, true));
    }
    let mut changed = false;
    if is_unfinished_tool_status(*status) {
        *status = crate::acp_chat::ToolCallStatus::Failed;
        changed = true;
    }
    for child in children {
        changed |= finalize_dangling_entry(child, skip_active_agents);
    }
    changed
}

/// Agent 按 ACP 语义确认取消后，不会保证再为每个已启动工具发送终态更新。
///
/// 取消必须让会话回到可派发：历史里未收尾的工具已经不是活跃回合，继续
/// `InProgress` 会让 daemon 握着 prompt 闸门，而 GUI 分页尾页又看不见它们，
/// 「立即发送」后的下一条就会进 `pending_prompts` 且等不到 Running 回执。
fn finish_cancelled_turn_tools(state: &mut AcpSessionState) -> Option<usize> {
    let mut first_changed = None;
    for (index, entry) in state.entries.iter_mut().enumerate() {
        if finish_cancelled_entry(entry, &mut state.cancelled_tool_call_ids) {
            first_changed.get_or_insert(index);
        }
    }
    first_changed
}

fn finish_cancelled_entry(entry: &mut AcpEntry, cancelled_ids: &mut BTreeSet<String>) -> bool {
    let AcpEntry::ToolCall {
        id,
        status,
        output,
        children,
        ..
    } = entry
    else {
        return false;
    };
    let mut changed = false;
    if is_unfinished_tool_status(*status) {
        *status = crate::acp_chat::ToolCallStatus::Failed;
        output.extend(cancelled_tool_output(Vec::new()));
        cancelled_ids.insert(id.clone());
        changed = true;
    }
    for child in children {
        changed |= finish_cancelled_entry(child, cancelled_ids);
    }
    changed
}

fn is_unfinished_tool_status(status: crate::acp_chat::ToolCallStatus) -> bool {
    matches!(
        status,
        crate::acp_chat::ToolCallStatus::Pending | crate::acp_chat::ToolCallStatus::InProgress
    )
}

fn cancelled_tool_output(
    mut output: Vec<crate::acp_chat::ToolOutputPart>,
) -> Vec<crate::acp_chat::ToolOutputPart> {
    output.push(crate::acp_chat::ToolOutputPart::Text(
        "Cancelled because the turn was stopped".to_string(),
    ));
    output
}

fn finish_turn(state: &mut AcpSessionState, reason: StopReason) -> Option<usize> {
    let outcome = AcpTurnOutcome::from_stop_reason(reason, state.cancel_requested);
    finish_turn_with(state, outcome)
}

/// 重放结束或守护停机时，把还没收到终态的那一轮收成「中断」。
/// 用户已经点过停止的，仍记成取消。没有未完成回合时什么都不改。
pub fn interrupt_open_turn(state: &mut AcpSessionState) -> bool {
    if !turn_is_open(state) {
        return false;
    }
    if state.cancel_requested {
        let _ = finish_turn_with(state, AcpTurnOutcome::Cancelled);
    } else {
        finish_interrupted_turn(state);
    }
    true
}

/// 只有最后一轮可能还没写完：从最后一条用户消息到末尾，和 `open_turn_range` 同一个边界。
/// 更早几轮里没收尾的工具是 adapter 重放时没补终态，那几轮早就结束了。
fn last_turn_start(entries: &[AcpEntry]) -> usize {
    super::last_user_index(entries).unwrap_or(0)
}

fn turn_is_open(state: &AcpSessionState) -> bool {
    let entries = state.entries();
    state.turn_started_at_ms.is_some()
        || matches!(
            state.phase,
            DaemonPhase::Thinking
                | DaemonPhase::ExecutingTool
                | DaemonPhase::AwaitingApproval
                | DaemonPhase::WaitingForUser
        )
        || crate::acp_chat::has_unfinished_tool_call(&entries[last_turn_start(entries)..])
}

fn finish_interrupted_turn(state: &mut AcpSessionState) {
    let _ = finish_interrupted_turn_tools(state);
    state.cancel_requested = false;
    state.permissions.clear();
    super::drop_elicitations(state);
    state.phase = DaemonPhase::Idle;
    state.end_reason.clear();
    state.end_code = None;
    state.provider_retry = None;
    state.completed_delivery_id = state.active_delivery_id.take();
    state.completed_unread = true;
    state.turn_outcome = Some(AcpTurnOutcome::Interrupted);
    let ended_at_ms = super::unix_time_ms();
    if let Some(timing) = state.turn_timings.last_mut()
        && timing.ended_at_ms.is_none()
    {
        timing.ended_at_ms = Some(ended_at_ms);
    }
    state.turn_started_at_ms = None;
}

fn finish_interrupted_turn_tools(state: &mut AcpSessionState) -> Option<usize> {
    let start = last_turn_start(&state.entries);
    let mut first_changed = None;
    for (index, entry) in state.entries.iter_mut().enumerate().skip(start) {
        if finish_interrupted_entry(entry) {
            first_changed.get_or_insert(index);
        }
    }
    first_changed
}

fn finish_interrupted_entry(entry: &mut AcpEntry) -> bool {
    let AcpEntry::ToolCall {
        status,
        output,
        children,
        ..
    } = entry
    else {
        return false;
    };
    let mut changed = false;
    if is_unfinished_tool_status(*status) {
        *status = crate::acp_chat::ToolCallStatus::Failed;
        output.push(crate::acp_chat::ToolOutputPart::Text(
            "Interrupted because the runtime restarted".to_string(),
        ));
        changed = true;
    }
    for child in children.iter_mut() {
        changed |= finish_interrupted_entry(child);
    }
    changed
}

/// 回退落地：把目标用户消息及其之后的所有条目从投影里丢掉。发起方（daemon
/// 的用户动作臂）已确认过相位是 Idle，这里不再重复闸门检查，但游标可能因
/// 极端时序超出本地投影范围，超出时按“无变化”处理，别把会话清空。
fn apply_rewound(state: &mut AcpSessionState, outcome: &mut ApplyOutcome, truncate_from: usize) {
    if truncate_from >= state.entries.len() {
        return;
    }
    state.entries.truncate(truncate_from);
    let mut remaining_tool_ids = std::collections::BTreeSet::new();
    collect_tool_ids(&state.entries, &mut remaining_tool_ids);
    state
        .tool_debug
        .retain(|id, _| remaining_tool_ids.contains(id));
    state.note_tool_debug_changed();
    // fork 已把 provider 侧队列一并作废（teardown 会 abort），本地镜像同步清空。
    state.queued_steering.clear();
    state.queued_steering_images.clear();
    state.queued_follow_up.clear();
    // 被截掉的回合没有“未读完成”可言；计时也只保留仍存在的那部分。
    state.completed_unread = false;
    state.completed_delivery_id = None;
    state.turn_outcome = None;
    state
        .turn_timings
        .retain(|timing| timing.user_index < truncate_from);
    // 全量快照重发：截断是“变短”，增量协议只描述“变长/改写”，
    // offset=0 是唯一能让所有消费者对齐的传播方式。
    outcome.entries_offset = Some(0);
}

/// Pi fork 之后 provider 侧身份换了新 session 文件。恢复 / 续接必须认新 id，
/// 否则下次重连会把被丢弃的旧分支重新放出来。
fn collect_tool_ids(entries: &[AcpEntry], ids: &mut std::collections::BTreeSet<String>) {
    for entry in entries {
        if let AcpEntry::ToolCall { id, children, .. } = entry {
            ids.insert(id.clone());
            collect_tool_ids(children, ids);
        }
    }
}

fn apply_provider_session_id_changed(state: &mut AcpSessionState, session_id: SessionId) {
    let session_id = session_id.to_string();
    if session_id.is_empty() {
        return;
    }
    state.acp_session_id = Some(session_id.clone());
    state.history_session_id = Some(session_id);
    state.history_abandoned = false;
}

/// 把一段 agent 正文/思考文本落进消息流：跟上一条同类 entry 合并，否则新起
/// 一条。返回受影响的最小 entry 下标（增量广播用）。
fn push_agent_text_inner(
    state: &mut AcpSessionState,
    text: String,
    thought: bool,
    parent_id: Option<String>,
) -> Option<usize> {
    if let Some(parent_id) = parent_id.as_deref() {
        let offset = crate::acp_chat::find_tool_top_level_index(&state.entries, parent_id);
        if let Some(AcpEntry::ToolCall { children, .. }) =
            crate::acp_chat::find_tool_call_mut(&mut state.entries, parent_id)
        {
            append_agent_text(children, text, thought);
            return offset;
        }
    }
    append_agent_text(&mut state.entries, text, thought);
    Some(state.entries.len().saturating_sub(1))
}

fn append_agent_text(entries: &mut Vec<AcpEntry>, text: String, thought: bool) {
    match entries.last_mut() {
        Some(AcpEntry::Assistant {
            text: t,
            thought: th,
        }) if *th == thought => t.push_str(&text),
        _ => entries.push(AcpEntry::Assistant { text, thought }),
    }
}

fn push_tool_entry(
    state: &mut AcpSessionState,
    entry: AcpEntry,
    parent_id: Option<&str>,
    tool_id: &str,
) -> Option<usize> {
    if let Some(parent_id) = parent_id {
        let offset = crate::acp_chat::find_tool_top_level_index(&state.entries, parent_id);
        if let Some(AcpEntry::ToolCall { children, .. }) =
            crate::acp_chat::find_tool_call_mut(&mut state.entries, parent_id)
        {
            children.push(entry);
            return offset;
        }
    }
    if crate::acp_chat::contains_tool_call(&state.entries, tool_id) {
        return crate::acp_chat::find_tool_top_level_index(&state.entries, tool_id);
    }
    let at = state.entries.len();
    state.entries.push(entry);
    Some(at)
}

fn hydrate_terminal_output(
    buffers: &BTreeMap<String, crate::acp_terminal::TerminalSnapshot>,
    output: &mut Vec<crate::acp_chat::ToolOutputPart>,
) {
    for part in output {
        if let crate::acp_chat::ToolOutputPart::Terminal {
            id,
            output,
            truncated,
            exit_code,
            signal,
        } = part
            && let Some(snapshot) = buffers.get(id)
        {
            *output = snapshot.output.clone();
            *truncated = snapshot.truncated;
            *exit_code = snapshot.exit_code;
            *signal = snapshot.signal.clone();
        }
    }
}

fn apply_terminal_snapshot(
    state: &mut AcpSessionState,
    terminal_id: &str,
    snapshot: &crate::acp_terminal::TerminalSnapshot,
) {
    fn visit(
        entries: &mut [AcpEntry],
        terminal_id: &str,
        snapshot: &crate::acp_terminal::TerminalSnapshot,
    ) {
        for entry in entries {
            if let AcpEntry::ToolCall {
                output, children, ..
            } = entry
            {
                for part in output {
                    if let crate::acp_chat::ToolOutputPart::Terminal {
                        id,
                        output,
                        truncated,
                        exit_code,
                        signal,
                    } = part
                        && id == terminal_id
                    {
                        *output = snapshot.output.clone();
                        *truncated = snapshot.truncated;
                        *exit_code = snapshot.exit_code;
                        *signal = snapshot.signal.clone();
                    }
                }
                visit(children, terminal_id, snapshot);
            }
        }
    }
    visit(&mut state.entries, terminal_id, snapshot);
}

/// `finish_turn` 的下层：回合终态已经定好时直接收尾。回合以 agent 明确回的
/// 错误收场时没有 `StopReason` 可映射，走这条。
fn finish_turn_with(state: &mut AcpSessionState, outcome: AcpTurnOutcome) -> Option<usize> {
    let outcome = if state.cancel_requested {
        AcpTurnOutcome::Cancelled
    } else {
        outcome
    };
    let cancelled = outcome == AcpTurnOutcome::Cancelled;
    state.cancel_requested = false;
    if cancelled {
        state.cancelled_turn_seq = Some(state.turn_seq);
    }
    let tool_offset = cancelled
        .then(|| finish_cancelled_turn_tools(state))
        .flatten();
    let turn_open = state.turn_started_at_ms.is_some()
        || matches!(
            state.phase,
            DaemonPhase::Thinking
                | DaemonPhase::AwaitingApproval
                | DaemonPhase::WaitingForUser
                | DaemonPhase::ExecutingTool
        );
    state.permissions.clear();
    super::drop_elicitations(state);
    state.phase = DaemonPhase::Idle;
    state.end_reason.clear();
    state.end_code = None;
    // 回合结束，重试也就结束了。Provider 漏发重试结束时不能一直挂着。
    state.provider_retry = None;
    state.completed_delivery_id = state.active_delivery_id.take();
    if turn_open {
        // 后台还在跑就报「完成」，用户点开发现它还在干。失败、截断照常立刻报；
        // 取消是用户自己停的，本来就不提醒。
        state.completed_unread = !(outcome.is_success() && state.background_work_running());
    }
    state.turn_outcome = Some(outcome);
    let ended_at_ms = super::unix_time_ms();
    if let Some(timing) = state.turn_timings.last_mut()
        && timing.ended_at_ms.is_none()
    {
        timing.ended_at_ms = Some(ended_at_ms);
    }
    state.turn_started_at_ms = None;
    tool_offset
}

/// Some agents replay an unfinished AskUserQuestion as a pending tool call but do not recreate
/// the ACP elicitation responder. The raw tool input still contains the questions and choices, so
/// keep them actionable through a prompt-backed elicitation (`responder: None`).
pub(super) fn recovered_elicitation(
    title: &str,
    raw_input: Option<&serde_json::Value>,
    tool_call_id: &str,
) -> Option<LiveElicitation> {
    let questions = raw_input?.get("questions")?.as_array()?;
    let mut fields = Vec::new();
    for (ix, question) in questions.iter().enumerate() {
        let prompt = question.get("question")?.as_str()?.trim();
        let options = question.get("options")?.as_array()?;
        let options: Vec<crate::acp_conn::ElicitOption> = options
            .iter()
            .filter_map(|option| {
                let label = option.get("label")?.as_str()?;
                let description = option
                    .get("description")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_string);
                Some(crate::acp_conn::ElicitOption {
                    value: agent_client_protocol::v1::schema::ElicitationContentValue::String(
                        label.to_string(),
                    ),
                    label: label.to_string(),
                    description,
                })
            })
            .collect();
        if options.is_empty() {
            return None;
        }
        let kind = if question
            .get("multiSelect")
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
        {
            crate::acp_conn::ElicitFieldKind::MultiSelect(options)
        } else {
            crate::acp_conn::ElicitFieldKind::Select(options)
        };
        fields.push(crate::acp_conn::ElicitField {
            key: format!("question_{ix}"),
            title: prompt.to_string(),
            required: true,
            // 恢复的也是题目卡：答案同样允许在选项之外自己写。
            allow_custom_input: true,
            kind,
        });
    }
    (!fields.is_empty()).then(|| LiveElicitation {
        // 恢复的卡跟着工具调用走，工具调用每更新一次就重建一次：身份取工具调用 id 才稳定。
        id: format!("tool-{tool_call_id}"),
        message: title.to_string(),
        raw_fields: fields,
        chosen: Default::default(),
        text_values: Default::default(),
        responder: None,
        recovered_tool_call_id: Some(tool_call_id.to_string()),
        raw_request_line: None,
    })
}

fn clear_recovered_elicitation(state: &mut AcpSessionState, tool_call_id: &str) {
    let matches_completed_tool = state
        .elicitation
        .as_ref()
        .is_some_and(|card| card.recovered_tool_call_id.as_deref() == Some(tool_call_id));
    if !matches_completed_tool {
        return;
    }
    super::advance_elicitation(state);
    state.phase = if let Some(waiting) = pending_action_phase(state) {
        waiting
    } else if !state.replaying_history && state.turn_started_at_ms.is_some() {
        DaemonPhase::Thinking
    } else {
        DaemonPhase::Idle
    };
}

fn clear_recovered_elicitation_after_replayed_user_message(state: &mut AcpSessionState) {
    if !state.replaying_history {
        return;
    }
    let recovered_tool_call_id = state
        .elicitation
        .as_ref()
        .and_then(|card| card.recovered_tool_call_id.clone());
    if let Some(tool_call_id) = recovered_tool_call_id {
        clear_recovered_elicitation(state, &tool_call_id);
    }
}

fn is_cancelled_generation(state: &AcpSessionState) -> bool {
    state
        .cancelled_turn_seq
        .is_some_and(|seq| seq == state.turn_seq)
}

fn remember_tool_turn_seq(state: &mut AcpSessionState, tool_id: &str) {
    state
        .tool_turn_seq
        .entry(tool_id.to_string())
        .or_insert(state.turn_seq);
}

fn is_late_tool_after_cancel(state: &AcpSessionState, tool_id: &str) -> bool {
    if state.cancelled_tool_call_ids.contains(tool_id) || is_cancelled_generation(state) {
        return true;
    }
    state
        .cancelled_turn_seq
        .is_some_and(|cancelled| state.tool_turn_seq.get(tool_id) == Some(&cancelled))
}

fn should_ignore_late_interactive_request(
    state: &AcpSessionState,
    tool_call_id: Option<&str>,
) -> bool {
    if state.cancel_requested || is_cancelled_generation(state) {
        return true;
    }
    let Some(tool_id) = tool_call_id else {
        return false;
    };
    if is_late_tool_after_cancel(state, tool_id) {
        return true;
    }
    // 已经进入比取消世代更新的回合，却来一张从未见过的工具审批：
    // 协议里审批跟在 tool_call 后面，这更像旧世代迟到请求。
    // 首轮、或从未取消过时，审批可以是某工具的第一次出现。
    state.cancelled_turn_seq.is_some()
        && !is_cancelled_generation(state)
        && state.turn_started_at_ms.is_some()
        && !state.tool_turn_seq.contains_key(tool_id)
        && !state
            .entries
            .iter()
            .any(|entry| matches!(entry, AcpEntry::ToolCall { id, .. } if id == tool_id))
}
