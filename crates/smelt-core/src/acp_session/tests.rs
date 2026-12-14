use super::apply::recovered_elicitation;
use super::*;
use crate::acp_chat::{ToolCallStatus, ToolKind, ToolOutputPart};
use crate::acp_conn::{ConversationEvent, ElicitFieldKind, QueuedPrompt, ReadyKind};
use agent_client_protocol::v1::schema::{
    StopReason, ToolCall, ToolCallStatus as AcpToolCallStatus, ToolCallUpdate,
    ToolCallUpdateFields, ToolKind as AcpToolKind,
};

fn fresh_state() -> AcpSessionState {
    AcpSessionState::default()
}

#[test]
fn background_task_updates_replace_the_list_without_persisting_or_clearing_echo() {
    let mut state = fresh_state();
    state.awaiting_user_echo = true;
    let tasks = vec![BackgroundTaskView {
        id: "bg-1".into(),
        title: "测试".into(),
        command: "npm test".into(),
        status: BackgroundTaskStatus::Running,
        exit_code: None,
        output: "running".into(),
        started_at_ms: 10,
        finished_at_ms: None,
    }];
    let outcome = apply_event(
        &mut state,
        ConversationEvent::BackgroundTasks(tasks.clone()),
    );
    assert!(!outcome.should_persist);
    assert!(state.awaiting_user_echo);
    assert_eq!(state.background_tasks, tasks);
    assert_eq!(state.to_snapshot(false).background_tasks, tasks);

    let outcome = apply_event(&mut state, ConversationEvent::BackgroundTasks(Vec::new()));
    assert!(!outcome.should_persist);
    assert!(state.background_tasks.is_empty());
}

#[test]
fn protocol_title_overrides_prompt_fallback_and_clear_restores_it() {
    let mut state = fresh_state();
    note_prompt_sent(&mut state, "帮我排查登录接口为什么超时".into(), Vec::new());
    assert_eq!(
        state.to_snapshot(false).session_title.as_deref(),
        Some("帮我排查登录接口为什么超时")
    );

    apply_event(
        &mut state,
        ConversationEvent::SessionTitle(Some("定位登录接口超时".into())),
    );
    assert_eq!(
        state.to_snapshot(false).session_title.as_deref(),
        Some("定位登录接口超时"),
        "Agent 通过通用 ACP 上报的标题应优先于本地首条消息兜底"
    );
    apply_event(
        &mut state,
        ConversationEvent::UserChunk("帮我排查登录接口为什么超时".into()),
    );
    assert_eq!(
        state.entries.len(),
        1,
        "标题更新不能关闭 prompt 回声窗口，否则用户消息会重复"
    );

    apply_event(&mut state, ConversationEvent::SessionTitle(None));
    assert_eq!(
        state.to_snapshot(false).session_title.as_deref(),
        Some("帮我排查登录接口为什么超时"),
        "Agent 清空协议标题后仍应有稳定的本地兜底"
    );
}

#[test]
fn agent_chunk_appends_and_merges_consecutive_same_kind() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "hi".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::AgentChunk {
            thought: false,
            text: "he".into(),
            parent_id: None,
        },
    );
    apply_event(
        &mut s,
        ConversationEvent::AgentChunk {
            thought: false,
            text: "llo".into(),
            parent_id: None,
        },
    );
    assert_eq!(s.entries.len(), 2);
    assert!(
        matches!(&s.entries[1], AcpEntry::Assistant { text, thought: false } if text == "hello")
    );
    assert!(matches!(s.phase, DaemonPhase::Thinking));
}

#[test]
fn tool_started_with_the_same_id_updates_the_existing_card() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "run it".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "call-1".into(),
            title: "bash".into(),
            kind: ToolKind::Execute,
        },
    );
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "call-1".into(),
            title: "git status".into(),
            kind: ToolKind::Execute,
        },
    );

    assert_eq!(s.entries.len(), 2);
    assert!(matches!(
        &s.entries[1],
        AcpEntry::ToolCall {
            id,
            title,
            kind: ToolKind::Execute,
            status: ToolCallStatus::InProgress,
            ..
        } if id == "call-1" && title == "git status"
    ));
}

#[test]
fn usage_keeps_tokens_when_only_cost_arrives() {
    let mut s = fresh_state();
    apply_event(
        &mut s,
        ConversationEvent::Usage {
            used: 60_000,
            size: 200_000,
            cached_read: Some(10_000),
            cost: None,
            breakdown: None,
        },
    );
    apply_event(
        &mut s,
        ConversationEvent::Usage {
            used: 0,
            size: 200_000,
            cached_read: Some(40_000),
            cost: Some(0.45),
            breakdown: None,
        },
    );
    assert_eq!(s.usage, Some((60_000, 200_000)));
    assert_eq!(s.usage_cached_read, Some(40_000));
    assert_eq!(s.usage_cost, Some(0.45));
}

#[test]
fn unknown_context_usage_does_not_invent_an_empty_context() {
    let mut s = fresh_state();
    apply_event(
        &mut s,
        ConversationEvent::Usage {
            used: 0,
            size: 128_000,
            cached_read: Some(31_000_000),
            cost: Some(1.25),
            breakdown: None,
        },
    );
    assert_eq!(s.usage, None);
    assert_eq!(s.usage_cached_read, Some(31_000_000));
    assert_eq!(s.usage_cost, Some(1.25));
}

#[test]
fn usage_breakdown_is_kept_when_totals_arrive_separately() {
    let mut s = fresh_state();
    let breakdown = crate::acp_conn::ContextUsageBreakdown {
        system_prompt: 2_000,
        tools_definition: 5_000,
        rules: 1_000,
        skills: 1_500,
        mcp_dynamic: 0,
        subagent: 0,
        summarized: 0,
        conversation: 1_500,
    };
    apply_event(
        &mut s,
        ConversationEvent::Usage {
            used: 0,
            size: 0,
            cached_read: None,
            cost: None,
            breakdown: Some(breakdown.clone()),
        },
    );
    apply_event(
        &mut s,
        ConversationEvent::Usage {
            used: 12_000,
            size: 1_000_000,
            cached_read: None,
            cost: None,
            breakdown: None,
        },
    );
    assert_eq!(s.usage, Some((12_000, 1_000_000)));
    assert_eq!(s.usage_breakdown, Some(breakdown));
}

#[test]
fn user_echo_suppressed_once_after_prompt_sent() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "hi".into(), Vec::new());
    assert!(s.awaiting_user_echo);
    // 回声窗口内收到 UserChunk：吞掉，不重复追加。
    apply_event(&mut s, ConversationEvent::UserChunk("hi".into()));
    assert_eq!(s.entries.len(), 1);
    // 任何非 UserChunk/Status/AvailableCommands/Usage 事件都清掉等回声窗口。
    apply_event(
        &mut s,
        ConversationEvent::AgentChunk {
            thought: false,
            text: "ok".into(),
            parent_id: None,
        },
    );
    assert!(!s.awaiting_user_echo);
    // 窗口关闭后再来的 UserChunk 是重放历史，正常追加。
    apply_event(&mut s, ConversationEvent::UserChunk("old question".into()));
    assert_eq!(s.entries.len(), 3);
    assert!(matches!(&s.entries[2], AcpEntry::User(t) if t == "old question"));
}

#[test]
fn replayed_user_image_is_kept_with_its_text() {
    let mut s = fresh_state();
    apply_event(&mut s, ConversationEvent::UserChunk("看这里".into()));
    apply_event(
        &mut s,
        ConversationEvent::UserImage(crate::acp_chat::AcpImage::new("image/png", "QUJD")),
    );

    assert!(matches!(
        &s.entries[..],
        [AcpEntry::UserWithImages { text, images }]
            if text == "看这里" && images.len() == 1
    ));
}

#[test]
fn ready_does_not_erase_replay_started_before_buffered_updates() {
    let mut s = fresh_state();
    s.entries.push(AcpEntry::User("old".into()));
    s.history_session_id = Some("canonical-history".into());
    apply_event(&mut s, ConversationEvent::HistoryReplayStarted);
    assert!(s.entries.is_empty());
    apply_event(
        &mut s,
        ConversationEvent::Ready {
            session_id: agent_client_protocol::v1::schema::SessionId::new("runtime-session"),
            kind: ReadyKind::ResumedWithReplay,
            supports_image: true,
        },
    );
    apply_event(
        &mut s,
        ConversationEvent::UserChunk("replayed question".into()),
    );
    assert!(matches!(
        &s.entries[..],
        [AcpEntry::User(text)] if text == "replayed question"
    ));
    assert_eq!(s.acp_session_id.as_deref(), Some("runtime-session"));
    assert_eq!(s.history_session_id.as_deref(), Some("canonical-history"));
}

#[test]
fn replayed_agent_updates_do_not_leave_session_running() {
    let mut s = fresh_state();
    apply_event(&mut s, ConversationEvent::HistoryReplayStarted);
    apply_event(
        &mut s,
        ConversationEvent::Ready {
            session_id: agent_client_protocol::v1::schema::SessionId::new("sid-1"),
            kind: ReadyKind::ResumedWithReplay,
            supports_image: true,
        },
    );
    apply_event(
        &mut s,
        ConversationEvent::AgentChunk {
            text: "old answer".into(),
            thought: false,
            parent_id: None,
        },
    );

    assert!(matches!(s.phase, DaemonPhase::Idle));

    note_prompt_sent(&mut s, "continue".into(), Vec::new());
    assert!(matches!(s.phase, DaemonPhase::Thinking));
    assert!(!s.replaying_history);
}

#[test]
fn load_replay_rebuilds_legacy_projection_without_duplicates() {
    let mut s = fresh_state();
    s.entries.push(AcpEntry::User("old question".into()));
    s.entries.push(AcpEntry::Assistant {
        text: "old answer".into(),
        thought: false,
    });

    apply_event(&mut s, ConversationEvent::HistoryReplayStarted);
    apply_event(&mut s, ConversationEvent::UserChunk("old question".into()));
    apply_event(
        &mut s,
        ConversationEvent::AgentChunk {
            text: "old answer".into(),
            thought: false,
            parent_id: None,
        },
    );
    apply_event(
        &mut s,
        ConversationEvent::Ready {
            session_id: agent_client_protocol::v1::schema::SessionId::new("sid-1"),
            kind: ReadyKind::ResumedWithReplay,
            supports_image: true,
        },
    );

    assert_eq!(s.entries.len(), 2);
    assert!(matches!(&s.entries[0], AcpEntry::User(text) if text == "old question"));
    assert!(matches!(
        &s.entries[1],
        AcpEntry::Assistant { text, thought: false } if text == "old answer"
    ));
}

/// 重放开始时归约器必须清空草稿，避免把协议通知再追加到旧正文上。
/// 但这份草稿还不是会话：清空那一帧若把 `history_len` 报成 0，桌面长连接
/// 会把窗口里已经翻出来的历史整段截掉，舞台回到「想让它做什么？」。
/// 对外发布的正文要停在重放前的那一份，直到重放结束再一次性换上。
#[test]
fn history_replay_does_not_publish_the_empty_scratch_buffer() {
    let mut state = fresh_state();
    state.phase = DaemonPhase::Idle;
    state.entries.push(AcpEntry::User("看看这个仓库".into()));
    state.entries.push(AcpEntry::Assistant {
        text: "仓库结构如下".into(),
        thought: false,
    });

    apply_event(&mut state, ConversationEvent::HistoryReplayStarted);

    assert!(state.entries.is_empty(), "归约草稿从空缓冲重建");
    assert!(state.replaying_history);
    let live = super::live_from_state(&state);
    assert_eq!(live.history_len, Some(2));
    assert!(
        live.open_turn.is_empty(),
        "空闲会话的活帧不能把已提交正文说成不存在"
    );
    let published = state.to_snapshot(false);
    assert_eq!(published.entries_total, 2);
    assert_eq!(published.entries.len(), 2);
    assert!(published.replaying_history);

    apply_event(
        &mut state,
        ConversationEvent::UserChunk("看看这个仓库".into()),
    );
    assert_eq!(state.entries.len(), 1, "草稿只累积已经重放的条目");
    assert_eq!(super::live_from_state(&state).history_len, Some(2));
    assert_eq!(state.to_snapshot(false).entries.len(), 2);

    apply_event(
        &mut state,
        ConversationEvent::AgentChunk {
            text: "仓库结构如下".into(),
            thought: false,
            parent_id: None,
        },
    );
    apply_event(&mut state, ConversationEvent::HistoryReplayFinished);

    assert!(!state.replaying_history);
    assert_eq!(state.entries.len(), 2);
    let done = super::live_from_state(&state);
    assert_eq!(done.history_len, Some(2));
    assert_eq!(state.to_snapshot(false).entries.len(), 2);
}

/// 重放提交换成了整份正文。快照必须从 0 重发；从新长度发一帧空尾，窗口会把对话清空。
#[test]
fn replay_commit_publishes_the_transcript_from_the_start() {
    let mut state = fresh_state();
    state.phase = DaemonPhase::Idle;
    state.entries.push(AcpEntry::User("A".into()));
    state.entries.push(AcpEntry::Assistant {
        text: "之前的回复".into(),
        thought: false,
    });
    apply_event(&mut state, ConversationEvent::HistoryReplayStarted);
    apply_event(&mut state, ConversationEvent::UserChunk("A".into()));
    apply_event(
        &mut state,
        ConversationEvent::AgentChunk {
            text: "重放后的回复".into(),
            thought: false,
            parent_id: None,
        },
    );

    let finished = apply_event(&mut state, ConversationEvent::HistoryReplayFinished);

    assert_eq!(finished.entries_offset, Some(0));
    assert_eq!(
        state.turn_outcome, None,
        "重放出来的完整回合没有未结束的工具，不能标成中断"
    );
    let published = state.to_snapshot_since(false, finished.entries_offset.unwrap_or(99));
    assert_eq!(published.entries_offset, 0);
    assert_eq!(published.entries_total, 2);
    assert!(matches!(
        published.entries.as_slice(),
        [AcpEntry::User(user), AcpEntry::Assistant { text, .. }]
            if user == "A" && text == "重放后的回复"
    ));
}

#[test]
fn replay_commit_marks_a_trailing_open_turn_interrupted() {
    let mut state = fresh_state();
    state.replaying_history = true;
    state.phase = DaemonPhase::ExecutingTool;
    state.turn_started_at_ms = Some(1);
    state.entries.push(AcpEntry::User("继续".into()));
    state.entries.push(AcpEntry::ToolCall {
        id: "tool-open".into(),
        title: "Read".into(),
        kind: ToolKind::Read,
        status: ToolCallStatus::InProgress,
        output: Vec::new(),
        children: Vec::new(),
        subagents: Vec::new(),
        peer: None,
        asked: None,
    });

    state.commit_replay();

    assert!(!state.replaying_history);
    assert_eq!(state.phase, DaemonPhase::Idle);
    assert_eq!(state.turn_outcome, Some(AcpTurnOutcome::Interrupted));
    assert!(state.turn_started_at_ms.is_none());
    match state.entries.last() {
        Some(AcpEntry::ToolCall { status, output, .. }) => {
            assert_eq!(*status, ToolCallStatus::Failed);
            assert!(output.iter().any(|part| matches!(
                part,
                ToolOutputPart::Text(text) if text.contains("Interrupted")
            )));
        }
        other => panic!("未完成工具应留在末尾，实际 {other:?}"),
    }
}

/// adapter 重放时没给早几轮的工具补终态。那几轮早就结束了，重放完不能把已结束的
/// 对话标成中断、未读，也不改写那几轮的工具。
#[test]
fn replay_commit_ignores_dangling_tools_in_earlier_turns() {
    let mut state = fresh_state();
    state.replaying_history = true;
    state.entries.push(AcpEntry::User("第一轮".into()));
    state.entries.push(AcpEntry::ToolCall {
        id: "tool-old".into(),
        title: "Read".into(),
        kind: ToolKind::Read,
        status: ToolCallStatus::InProgress,
        output: Vec::new(),
        children: Vec::new(),
        subagents: Vec::new(),
        peer: None,
        asked: None,
    });
    state.entries.push(AcpEntry::User("第二轮".into()));
    state.entries.push(AcpEntry::Assistant {
        text: "好了".into(),
        thought: false,
    });

    state.commit_replay();

    assert_eq!(state.turn_outcome, None);
    assert!(!state.completed_unread);
    assert!(matches!(
        &state.entries[1],
        AcpEntry::ToolCall { status: ToolCallStatus::InProgress, output, .. } if output.is_empty()
    ));
}

/// 重放恢复出来的问题卡片重启后还能答，重放结束不能把它当成没写完的一轮清掉。
#[test]
fn replay_commit_keeps_a_recovered_question_answerable() {
    let raw_input = serde_json::json!({
        "questions": [{
            "question": "Choose",
            "options": [{"label": "A"}]
        }]
    });
    let mut state = fresh_state();
    state.replaying_history = true;
    state.entries.push(AcpEntry::User("问我".into()));
    state.entries.push(AcpEntry::ToolCall {
        id: "ask-1".into(),
        title: "AskUserQuestion".into(),
        kind: ToolKind::Other,
        status: ToolCallStatus::Pending,
        output: Vec::new(),
        children: Vec::new(),
        subagents: Vec::new(),
        peer: None,
        asked: None,
    });
    state.elicitation = recovered_elicitation("Choose", Some(&raw_input), "ask-1");
    state.phase = DaemonPhase::WaitingForUser;

    state.commit_replay();

    assert!(state.elicitation.is_some());
    assert_eq!(state.phase, DaemonPhase::WaitingForUser);
    assert_eq!(state.turn_outcome, None);
    assert!(matches!(
        state.entries.last(),
        Some(AcpEntry::ToolCall {
            status: ToolCallStatus::Pending,
            ..
        })
    ));
}

#[test]
fn replay_commit_keeps_a_user_cancel_as_cancelled() {
    let mut state = fresh_state();
    state.replaying_history = true;
    state.cancel_requested = true;
    state.phase = DaemonPhase::Thinking;
    state.turn_started_at_ms = Some(1);
    state.entries.push(AcpEntry::User("停".into()));

    state.commit_replay();

    assert_eq!(state.turn_outcome, Some(AcpTurnOutcome::Cancelled));
}

#[test]
fn commit_replay_does_not_interrupt_a_live_turn() {
    let mut state = fresh_state();
    state.phase = DaemonPhase::Thinking;
    state.turn_started_at_ms = Some(1);
    state.entries.push(AcpEntry::User("还在跑".into()));

    state.commit_replay();

    assert_eq!(state.phase, DaemonPhase::Thinking);
    assert_eq!(state.turn_outcome, None);
    assert_eq!(state.turn_started_at_ms, Some(1));
}

/// 重放开始后、第一条历史还没回来时用户又发了一条。新消息接在仍发布的旧正文上，
/// 不能落在那份空草稿上把会话截成只有这一条。
#[test]
fn prompt_during_empty_replay_appends_to_the_published_transcript() {
    let mut state = fresh_state();
    state.phase = DaemonPhase::Idle;
    state.entries.push(AcpEntry::User("看看这个仓库".into()));
    apply_event(&mut state, ConversationEvent::HistoryReplayStarted);

    note_prompt_sent(&mut state, "继续".into(), Vec::new());

    assert!(!state.replaying_history);
    assert!(matches!(
        &state.entries[..],
        [AcpEntry::User(first), AcpEntry::User(second)]
            if first == "看看这个仓库" && second == "继续"
    ));
    assert_eq!(super::live_from_state(&state).history_len, Some(1));
}

/// 重放失败时草稿是空的或不完整的。失败不能把上一份已发布正文换成这份草稿。
#[test]
fn failed_history_replay_keeps_the_transcript_that_was_already_published() {
    let mut state = fresh_state();
    state.phase = DaemonPhase::Idle;
    state.entries.push(AcpEntry::User("看看这个仓库".into()));
    apply_event(&mut state, ConversationEvent::HistoryReplayStarted);
    apply_event(
        &mut state,
        ConversationEvent::RestoreFailed(crate::acp_conn::ConversationRestoreFailure::Failed(
            "session/load 中断".into(),
        )),
    );

    assert!(!state.replaying_history);
    assert!(matches!(state.phase, DaemonPhase::Dead));
    assert!(matches!(&state.entries[..], [AcpEntry::User(text)] if text == "看看这个仓库"));
    assert_eq!(super::live_from_state(&state).history_len, Some(1));
}

/// 恢复后用户不再发消息时，`replaying_history` 必须靠显式的结束信号收尾。
/// 之前只有「下一条 prompt」会复位它，于是一条恢复后就闲置的会话会永远
/// 挂着「重放中」，把是否有活跃回合、是否在执行工具和 GUI 的列表高度提示
/// 一起拖成失真。
#[test]
fn replay_finished_clears_replaying_without_a_new_prompt() {
    let mut s = fresh_state();
    apply_event(&mut s, ConversationEvent::HistoryReplayStarted);
    assert!(s.replaying_history);

    apply_event(&mut s, ConversationEvent::HistoryReplayFinished);
    assert!(!s.replaying_history);

    // Ready 仍然不负责收尾：ACP 的 session/load 在 Ready 之后还会继续推历史。
    apply_event(&mut s, ConversationEvent::HistoryReplayStarted);
    apply_event(
        &mut s,
        ConversationEvent::Ready {
            session_id: agent_client_protocol::v1::schema::SessionId::new("sid-1"),
            kind: ReadyKind::ResumedWithReplay,
            supports_image: true,
        },
    );
    assert!(s.replaying_history);
}

#[test]
fn ready_resumed_keep_history_preserves_local_entries() {
    let mut s = fresh_state();
    s.entries.push(AcpEntry::User("old".into()));
    apply_event(
        &mut s,
        ConversationEvent::Ready {
            session_id: agent_client_protocol::v1::schema::SessionId::new("sid-1"),
            kind: ReadyKind::ResumedKeepHistory,
            supports_image: true,
        },
    );
    assert_eq!(s.entries.len(), 1);
}

#[test]
fn ready_fresh_replaces_id_and_preserves_legacy_history_with_divider() {
    let mut s = fresh_state();
    s.entries.push(AcpEntry::User("old".into()));
    s.acp_session_id = Some("old-sid".into());
    apply_event(
        &mut s,
        ConversationEvent::StartupProgress("正在恢复".into()),
    );
    assert_eq!(s.acp_session_id.as_deref(), Some("old-sid"));
    s.history_abandoned = true;

    apply_event(
        &mut s,
        ConversationEvent::Ready {
            session_id: agent_client_protocol::v1::schema::SessionId::new("new-sid"),
            kind: ReadyKind::Fresh,
            supports_image: true,
        },
    );
    assert_eq!(s.acp_session_id.as_deref(), Some("new-sid"));
    assert_eq!(s.history_session_id.as_deref(), Some("new-sid"));
    assert!(!s.history_abandoned);
    assert!(s.status_line.is_none());
    assert_eq!(s.entries.len(), 2);
    assert!(matches!(&s.entries[0], AcpEntry::User(text) if text == "old"));
    assert!(matches!(s.entries[1], AcpEntry::NewSession { .. }));
}

#[test]
fn ready_fresh_blank_session_does_not_create_history_id() {
    let mut s = fresh_state();
    s.history_abandoned = true;

    apply_event(
        &mut s,
        ConversationEvent::Ready {
            session_id: agent_client_protocol::v1::schema::SessionId::new("new-sid"),
            kind: ReadyKind::Fresh,
            supports_image: true,
        },
    );

    assert_eq!(s.acp_session_id.as_deref(), Some("new-sid"));
    assert!(s.history_session_id.is_none());
    assert!(s.history_abandoned);
}

#[test]
fn first_prompt_after_ready_makes_blank_session_resumable() {
    let mut s = fresh_state();
    apply_event(
        &mut s,
        ConversationEvent::Ready {
            session_id: agent_client_protocol::v1::schema::SessionId::new("new-sid"),
            kind: ReadyKind::Fresh,
            supports_image: true,
        },
    );

    s.history_abandoned = true;
    note_prompt_sent(&mut s, "hello".into(), Vec::new());

    assert_eq!(s.history_session_id.as_deref(), Some("new-sid"));
    assert!(!s.history_abandoned);
}

#[test]
fn ready_keeps_a_pre_ready_prompt_running_without_a_divider() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "你好".into(), Vec::new());
    let started_at = s.turn_started_at_ms;

    apply_event(
        &mut s,
        ConversationEvent::Ready {
            session_id: agent_client_protocol::v1::schema::SessionId::new("new-sid"),
            kind: ReadyKind::Fresh,
            supports_image: true,
        },
    );

    assert!(matches!(s.phase, DaemonPhase::Thinking));
    assert_eq!(s.turn_started_at_ms, started_at);
    assert!(s.awaiting_user_echo);
    assert!(matches!(&s.entries[..], [AcpEntry::User(text)] if text == "你好"));

    // session/new 完成后才出现的用户回声也必须吞掉，不能把首条消息重复一遍。
    apply_event(&mut s, ConversationEvent::UserChunk("你好".into()));
    assert!(matches!(&s.entries[..], [AcpEntry::User(text)] if text == "你好"));
}

#[test]
fn ready_fresh_does_not_replace_preseeded_history_id() {
    let mut s = fresh_state();
    s.history_session_id = Some("canonical-history".into());

    apply_event(
        &mut s,
        ConversationEvent::Ready {
            session_id: agent_client_protocol::v1::schema::SessionId::new("new-runtime"),
            kind: ReadyKind::Fresh,
            supports_image: true,
        },
    );

    assert_eq!(s.acp_session_id.as_deref(), Some("new-runtime"));
    assert_eq!(s.history_session_id.as_deref(), Some("canonical-history"));
}

#[test]
fn acp_subagent_tool_shapes_are_normalized_to_collaboration() {
    let codex_meta = serde_json::json!({
        "codex": {
            "subagent": {
                "threadId": "child-1",
                "path": "/root/explorer"
            }
        }
    })
    .as_object()
    .expect("meta fixture should be an object")
    .clone();
    let calls = [
        ToolCall::new("subagent-1", "Start subagent explorer")
            .kind(AcpToolKind::Other)
            .meta(codex_meta.clone()),
        ToolCall::new("subagent-2", "Task")
            .kind(AcpToolKind::Other)
            .raw_input(serde_json::json!({
                "subagent_type": "Explore",
                "description": "Inspect the ACP pipeline",
                "prompt": "Find where updates are dropped"
            })),
    ];

    for call in calls {
        let mut state = fresh_state();
        apply_event(&mut state, ConversationEvent::ToolCall(call));
        assert!(matches!(
            state.entries.as_slice(),
            [AcpEntry::ToolCall {
                kind: ToolKind::Collaborate,
                ..
            }]
        ));
    }

    let mut described = fresh_state();
    apply_event(
        &mut described,
        ConversationEvent::ToolCall(
            ToolCall::new("subagent-2", "Task")
                .kind(AcpToolKind::Other)
                .raw_input(serde_json::json!({
                    "subagent_type": "Explore",
                    "description": "Inspect the ACP pipeline",
                    "prompt": "Find where updates are dropped"
                })),
        ),
    );
    match described.entries.as_slice() {
        [
            AcpEntry::ToolCall {
                title,
                kind: ToolKind::Collaborate,
                ..
            },
        ] => assert_eq!(title, "Inspect the ACP pipeline"),
        other => panic!("expected described subagent title, got {other:?}"),
    }

    let mut ordinary = fresh_state();
    apply_event(
        &mut ordinary,
        ConversationEvent::ToolCall(
            ToolCall::new("ordinary", "Query agent record")
                .kind(AcpToolKind::Other)
                .raw_input(serde_json::json!({"agent_id": "record-1"})),
        ),
    );
    assert!(matches!(
        ordinary.entries.as_slice(),
        [AcpEntry::ToolCall {
            kind: ToolKind::Other,
            ..
        }]
    ));

    let mut updated = fresh_state();
    apply_event(
        &mut updated,
        ConversationEvent::ToolCall(
            ToolCall::new("subagent-update", "background task").kind(AcpToolKind::Other),
        ),
    );
    apply_event(
        &mut updated,
        ConversationEvent::ToolCallUpdate(
            ToolCallUpdate::new(
                "subagent-update",
                ToolCallUpdateFields::new().status(AcpToolCallStatus::Completed),
            )
            .meta(codex_meta),
        ),
    );
    assert!(matches!(
        updated.entries.as_slice(),
        [AcpEntry::ToolCall {
            kind: ToolKind::Collaborate,
            status: ToolCallStatus::Completed,
            ..
        }]
    ));
}

#[test]
fn nested_subagent_updates_attach_to_parent_tool() {
    let mut parent_meta = serde_json::Map::new();
    let mut claude = serde_json::Map::new();
    claude.insert("subagent".into(), serde_json::Value::Bool(true));
    parent_meta.insert("claudeCode".into(), serde_json::Value::Object(claude));

    let mut child_meta = serde_json::Map::new();
    let mut child_claude = serde_json::Map::new();
    child_claude.insert(
        "parentToolUseId".into(),
        serde_json::Value::String("agent-1".into()),
    );
    child_meta.insert("claudeCode".into(), serde_json::Value::Object(child_claude));

    let mut s = fresh_state();
    note_prompt_sent(&mut s, "explore".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::ToolCall(
            ToolCall::new("agent-1", "Task")
                .kind(AcpToolKind::Other)
                .meta(parent_meta),
        ),
    );
    apply_event(
        &mut s,
        ConversationEvent::AgentChunk {
            thought: true,
            text: "先看目录".into(),
            parent_id: Some("agent-1".into()),
        },
    );
    apply_event(
        &mut s,
        ConversationEvent::ToolCall(
            ToolCall::new("read-1", "Read README")
                .kind(AcpToolKind::Read)
                .meta(child_meta),
        ),
    );
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));

    assert_eq!(s.entries.len(), 2, "子代理事件不应顶到主对话");
    let AcpEntry::ToolCall {
        id, kind, children, ..
    } = &s.entries[1]
    else {
        panic!("parent should be a tool call");
    };
    assert_eq!(id, "agent-1");
    assert_eq!(*kind, ToolKind::Collaborate);
    assert!(matches!(
        children.as_slice(),
        [
            AcpEntry::Assistant {
                thought: true,
                ..
            },
            AcpEntry::ToolCall { id, .. }
        ] if id == "read-1"
    ));
    assert!(crate::acp_chat::has_unfinished_tool_call(&s.entries));
    assert_eq!(finalize_dangling_tool_calls(&mut s), None);
    assert!(crate::acp_chat::has_unfinished_tool_call(&s.entries));
}

#[test]
fn tool_children_replace_the_nested_transcript() {
    let mut s = fresh_state();
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "sa-1".into(),
            title: "scout".into(),
            kind: ToolKind::Collaborate,
        },
    );
    apply_event(
        &mut s,
        ConversationEvent::ToolChildren {
            id: "sa-1".into(),
            children: vec![AcpEntry::Assistant {
                text: "looking".into(),
                thought: true,
            }],
            debug: Default::default(),
        },
    );
    let AcpEntry::ToolCall { children, .. } = &s.entries[0] else {
        panic!("parent should be a tool call");
    };
    assert!(matches!(
        children.as_slice(),
        [AcpEntry::Assistant {
            thought: true,
            text
        }] if text == "looking"
    ));
}

/// 提问记录挂到发起它的那次工具调用上，答完整份替换。
#[test]
fn ask_record_lands_on_its_tool_call() {
    let mut s = fresh_state();
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "ask-1".into(),
            title: "smelt_ask_user".into(),
            kind: ToolKind::Other,
        },
    );
    apply_event(
        &mut s,
        ConversationEvent::AskRecord {
            id: "ask-1".into(),
            record: Default::default(),
        },
    );
    let answered = crate::acp_chat::AskRecord {
        answers: vec![crate::acp_chat::AskAnswer {
            question: "按哪个方案做？".into(),
            answer: vec!["推荐".into()],
        }],
        skipped: false,
    };
    apply_event(
        &mut s,
        ConversationEvent::AskRecord {
            id: "ask-1".into(),
            record: answered.clone(),
        },
    );
    let AcpEntry::ToolCall { asked, .. } = &s.entries[0] else {
        panic!("should be a tool call");
    };
    assert_eq!(asked.as_ref(), Some(&answered));
}

#[test]
fn tool_children_atomically_replace_nested_debug_metadata() {
    let mut s = fresh_state();
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "sa-1".into(),
            title: "scout".into(),
            kind: ToolKind::Collaborate,
        },
    );
    apply_event(
        &mut s,
        ConversationEvent::ToolChildren {
            id: "sa-1".into(),
            children: vec![AcpEntry::tool_call(
                "sa-1-child-1",
                "README.md",
                ToolKind::Read,
                ToolCallStatus::InProgress,
                Vec::new(),
            )],
            debug: BTreeMap::from([
                (
                    "sa-1-child-1".into(),
                    ToolCallDebug {
                        name: Some("read".into()),
                        raw_input: Some(serde_json::json!({"path": "README.md"})),
                    },
                ),
                (
                    "orphan".into(),
                    ToolCallDebug {
                        name: Some("bash".into()),
                        raw_input: None,
                    },
                ),
            ]),
        },
    );
    assert!(s.tool_debug.contains_key("sa-1-child-1"));
    assert!(!s.tool_debug.contains_key("orphan"));

    apply_event(
        &mut s,
        ConversationEvent::ToolChildren {
            id: "sa-1".into(),
            children: vec![AcpEntry::tool_call(
                "sa-1-child-2",
                "src/lib.rs",
                ToolKind::Read,
                ToolCallStatus::Completed,
                Vec::new(),
            )],
            debug: BTreeMap::from([(
                "sa-1-child-2".into(),
                ToolCallDebug {
                    name: Some("read".into()),
                    raw_input: Some(serde_json::json!({"path": "src/lib.rs"})),
                },
            )]),
        },
    );
    assert!(!s.tool_debug.contains_key("sa-1-child-1"));
    assert_eq!(
        s.tool_debug["sa-1-child-2"].raw_input,
        Some(serde_json::json!({"path": "src/lib.rs"}))
    );

    let entries_before = serde_json::to_value(&s.entries).unwrap();
    let debug_before = s.tool_debug.clone();
    apply_event(
        &mut s,
        ConversationEvent::ToolChildren {
            id: "missing-parent".into(),
            children: vec![AcpEntry::tool_call(
                "missing-parent-child-1",
                "secret.rs",
                ToolKind::Read,
                ToolCallStatus::Completed,
                Vec::new(),
            )],
            debug: BTreeMap::from([(
                "missing-parent-child-1".into(),
                ToolCallDebug {
                    name: Some("read".into()),
                    raw_input: Some(serde_json::json!({"path": "secret.rs"})),
                },
            )]),
        },
    );
    assert_eq!(serde_json::to_value(&s.entries).unwrap(), entries_before);
    assert_eq!(s.tool_debug, debug_before);
}

#[test]
fn dangling_tool_calls_are_finalized_after_turn_ended() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "do it".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "shell".into(),
            title: "Reading shell output".into(),
            kind: ToolKind::Execute,
        },
    );
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));
    assert!(crate::acp_chat::has_unfinished_tool_call(&s.entries));

    assert_eq!(finalize_dangling_tool_calls(&mut s), Some(1));
    assert!(!crate::acp_chat::has_unfinished_tool_call(&s.entries));
    assert!(s.completed_unread);
    // 已经收尾过就没有可改的了，重复调用不再产生广播。
    assert_eq!(finalize_dangling_tool_calls(&mut s), None);
}

#[test]
fn running_turn_keeps_its_unfinished_tool_calls() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "do it".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "shell".into(),
            title: "Reading shell output".into(),
            kind: ToolKind::Execute,
        },
    );

    assert_eq!(finalize_dangling_tool_calls(&mut s), None);
    assert!(crate::acp_chat::has_unfinished_tool_call(&s.entries));
}

#[test]
fn pending_permission_defers_dangling_tool_finalization() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "do it".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "shell".into(),
            title: "Reading shell output".into(),
            kind: ToolKind::Execute,
        },
    );
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));
    s.permissions.push(LivePermission {
        id: "p1".into(),
        tool_call_id: "shell".into(),
        question: "允许执行？".into(),
        options: Vec::new(),
        details: ApprovalDetailsView::default(),
        responder: None,
        raw_request_line: None,
    });

    assert_eq!(finalize_dangling_tool_calls(&mut s), None);
}

#[test]
fn turn_ended_clears_pending_cards_and_marks_unread() {
    let mut s = fresh_state();
    s.phase = DaemonPhase::Thinking;
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));
    assert!(matches!(s.phase, DaemonPhase::Idle));
    assert!(s.completed_unread);
    assert_eq!(s.turn_outcome, Some(AcpTurnOutcome::Succeeded));
}

#[test]
fn delivery_identity_follows_turn_end_and_handoff_snapshot() {
    let mut state = fresh_state();
    state.accepted_delivery_ids.insert("run-1".into());
    begin_turn(
        &mut state,
        TurnInput::User {
            text: "do it".into(),
            images: Vec::new(),
        },
        Some("run-1".into()),
    );
    assert_eq!(state.active_delivery_id.as_deref(), Some("run-1"));
    assert!(state.completed_delivery_id.is_none());

    apply_event(
        &mut state,
        ConversationEvent::TurnEnded(StopReason::EndTurn),
    );
    assert!(state.active_delivery_id.is_none());
    assert_eq!(state.completed_delivery_id.as_deref(), Some("run-1"));

    let snapshot: ConversationSnapshot =
        serde_json::from_str(&serde_json::to_string(&state.to_snapshot(true)).unwrap()).unwrap();
    let restored = AcpSessionState::from_snapshot(snapshot);
    assert!(restored.accepted_delivery_ids.contains("run-1"));
    assert!(restored.active_delivery_id.is_none());
    assert_eq!(restored.completed_delivery_id.as_deref(), Some("run-1"));
}

#[test]
fn missing_turn_outcome_is_not_success() {
    assert!(AcpTurnOutcome::Succeeded.is_success());
    assert!(!AcpTurnOutcome::Cancelled.is_success());
    assert!(!AcpTurnOutcome::Failed.is_success());
    assert!(!AcpTurnOutcome::MaxTokens.is_success());
    assert!(!AcpTurnOutcome::MaxTurnRequests.is_success());
    assert!(!AcpTurnOutcome::Refused.is_success());
    assert!(!AcpTurnOutcome::Interrupted.is_success());
    assert_eq!(
        AcpTurnOutcome::Interrupted.failure(),
        Some(TurnFailure::Interrupted)
    );
    assert_eq!(AcpTurnOutcome::Cancelled.failure(), None);
}

#[test]
fn idle_session_keeps_history_out_of_the_open_turn() {
    let mut state = AcpSessionState::default();
    state.phase = DaemonPhase::Idle;
    state.entries = vec![
        AcpEntry::User("以前".into()),
        AcpEntry::Assistant {
            text: "好".into(),
            thought: false,
        },
    ];
    let (start, end) = state.open_turn_range();
    assert_eq!((start, end), (2, 2));
    let live = super::live_from_state(&state);
    assert_eq!(live.history_len, Some(2));
    assert!(live.open_turn.is_empty());

    state.phase = DaemonPhase::Thinking;
    state.turn_started_at_ms = Some(1);
    state.entries.push(AcpEntry::User("现在".into()));
    let snapshot = state.to_snapshot_range(false, state.open_turn_range().0, state.entries.len());
    assert_eq!(snapshot.entries.len(), 1);
    assert!(matches!(snapshot.entries[0], AcpEntry::User(ref text) if text == "现在"));
}

#[test]
fn snapshot_phase_round_trips_daemon_phase() {
    for phase in [
        DaemonPhase::Connecting,
        DaemonPhase::Thinking,
        DaemonPhase::ExecutingTool,
        DaemonPhase::AwaitingApproval,
        DaemonPhase::WaitingForUser,
        DaemonPhase::Succeeded,
        DaemonPhase::Failed,
        DaemonPhase::Idle,
        DaemonPhase::Dead,
    ] {
        let mut state = AcpSessionState::default();
        state.phase = phase;
        if phase == DaemonPhase::Dead {
            state.end_reason = "超时".into();
        }
        let value = serde_json::to_value(state.to_snapshot(true)).unwrap();
        let parsed: ConversationSnapshot = serde_json::from_value(value).unwrap();
        assert_eq!(parsed.phase, phase, "{phase:?} 不能在快照往返后改名");
        if phase == DaemonPhase::Dead {
            assert_eq!(parsed.end_reason, "超时");
        }
    }

    let mut executing = AcpSessionState::default();
    executing.phase = DaemonPhase::ExecutingTool;
    let wire = serde_json::to_value(executing.to_snapshot(true)).unwrap();
    assert_eq!(wire["phase"], "executing_tool");

    let mut ended = AcpSessionState::default();
    force_end(
        &mut ended,
        AcpEndKind::TransportDisconnected,
        "连接意外中断",
    );
    let ended_wire = serde_json::to_value(ended.to_snapshot(true)).unwrap();
    assert_eq!(ended_wire["phase"], "dead");
    assert_eq!(ended_wire["end_reason"], "连接意外中断");

    let legacy = serde_json::json!({
        "entries": [],
        "pending_elicitation": null,
        "supports_image": true,
        "available_commands": [],
        "config_options": [],
        "completed_unread": false,
        "should_persist": true,
    });
    let mut current = legacy.clone();
    current["phase"] = serde_json::json!("idle");
    let parsed: ConversationSnapshot = serde_json::from_value(current).unwrap();
    assert!(matches!(parsed.phase, DaemonPhase::Idle));
    for wire in ["Starting", "Idle", "Running", "AwaitingChoice"] {
        let mut value = legacy.clone();
        value["phase"] = serde_json::json!(wire);
        assert!(
            serde_json::from_value::<ConversationSnapshot>(value).is_err(),
            "{wire} 不能再进快照"
        );
    }
    let mut ended = legacy;
    ended["phase"] = serde_json::json!({"Ended": "握手超时"});
    assert!(serde_json::from_value::<ConversationSnapshot>(ended).is_err());
}

#[test]
fn runtime_debug_event_round_trips_through_authoritative_snapshots() {
    let mut state = fresh_state();
    let debug = RuntimeDebug {
        version: 3,
        source: "pi_runtime_debug".into(),
        system_prompt: Some("exact system prompt".into()),
        tools: vec![RuntimeDebugTool {
            name: "bash".into(),
            description: "Run a shell command".into(),
            parameters: serde_json::json!({
                "type": "object",
                "required": ["command"]
            }),
            source: Some("builtin".into()),
        }],
        model_calls: vec![RuntimeDebugModelCall {
            sequence: 4,
            turn: Some(2),
            compaction_sequence: None,
            captured_at_ms: 1_725_000_000_000,
            source: "pi_context_with_system".into(),
            model: RuntimeDebugModel {
                provider: Some("openai".into()),
                id: Some("gpt-test".into()),
                api: Some("responses".into()),
                thinking_level: Some("high".into()),
            },
            request_config: RuntimeDebugRequestConfig {
                system_prompt: "exact system prompt".into(),
                tools: vec![RuntimeDebugTool {
                    name: "bash".into(),
                    description: "Run a shell command".into(),
                    parameters: serde_json::json!({"type": "object"}),
                    source: Some("builtin".into()),
                }],
            },
            payload: serde_json::json!({
                "model": "gpt-test",
                "messages": [{"role": "user", "content": "hello"}],
                "api_key": "[REDACTED]"
            }),
            response: None,
            response_captured_at_ms: None,
            response_redacted_paths: None,
            redacted_paths: vec!["$.payload.api_key".into()],
            ..RuntimeDebugModelCall::default()
        }],
        model_calls_omitted: 0,
        compactions: Vec::new(),
        compactions_omitted: 0,
        model_call: None,
    };

    let outcome = apply_event(
        &mut state,
        ConversationEvent::RuntimeDebug(Box::new(debug.clone())),
    );
    assert!(
        !outcome.should_persist,
        "大体积审计事件不应单独触发流式落盘"
    );
    assert!(
        outcome.runtime_debug_changed,
        "实时快照必须知道本帧需要携带更新后的 sidecar"
    );
    assert_eq!(state.runtime_debug, debug);

    let snapshot = state.to_snapshot(false);
    assert_eq!(snapshot.runtime_debug.as_ref(), Some(&debug));
    let restored = AcpSessionState::from_snapshot(snapshot);
    assert_eq!(restored.runtime_debug, debug);
}

#[test]
fn old_snapshot_does_not_clear_known_runtime_debug_during_hosted_merge() {
    let mut state = fresh_state();
    state.runtime_debug = RuntimeDebug {
        version: 1,
        source: "pi_before_agent_start".into(),
        system_prompt: Some("known prompt".into()),
        ..RuntimeDebug::default()
    };
    let mut old_snapshot = state.to_snapshot(false);
    old_snapshot.runtime_debug = None;
    old_snapshot.entries_total = old_snapshot.entries.len();

    state.merge_hosted_snapshot(old_snapshot).unwrap();
    assert_eq!(
        state.runtime_debug.system_prompt.as_deref(),
        Some("known prompt")
    );
    assert_eq!(state.runtime_debug.version, 1);
}

#[test]
fn cancelled_turn_finishes_its_unfinished_tools() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "ask another agent".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "ask-agent".into(),
            title: "smelt-ask-agent".into(),
            kind: ToolKind::Wait,
        },
    );

    let outcome = apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::Cancelled));

    assert_eq!(outcome.entries_offset, Some(1));
    assert!(matches!(s.phase, DaemonPhase::Idle));
    assert_eq!(s.turn_outcome, Some(AcpTurnOutcome::Cancelled));
    assert!(matches!(
        &s.entries[1],
        AcpEntry::ToolCall {
            status: ToolCallStatus::Failed,
            output,
            ..
        } if matches!(output.last(), Some(ToolOutputPart::Text(text)) if text == "Cancelled because the turn was stopped")
    ));
}

#[test]
fn cancelled_turn_does_not_reopen_for_a_late_tool_notification() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "stop it".into(), Vec::new());
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::Cancelled));

    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "late-tool".into(),
            title: "smelt-ask-agent".into(),
            kind: ToolKind::Wait,
        },
    );

    assert!(matches!(s.phase, DaemonPhase::Idle));
    assert!(matches!(
        &s.entries[1],
        AcpEntry::ToolCall {
            status: ToolCallStatus::Failed,
            ..
        }
    ));
}

#[test]
fn next_turn_can_start_a_new_tool_after_the_previous_turn_was_cancelled() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "stop it".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "old-tool".into(),
            title: "smelt-ask-agent".into(),
            kind: ToolKind::Wait,
        },
    );
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::Cancelled));

    note_prompt_sent(&mut s, "continue".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "new-tool".into(),
            title: "read_file".into(),
            kind: ToolKind::Read,
        },
    );

    assert!(matches!(
        s.entries.last(),
        Some(AcpEntry::ToolCall {
            id,
            status: ToolCallStatus::InProgress,
            ..
        }) if id == "new-tool"
    ));
    assert_eq!(s.turn_seq, 2);
    assert_eq!(s.cancelled_turn_seq, Some(1));
}

#[test]
fn turn_seq_increments_on_each_prompt() {
    let mut s = fresh_state();
    assert_eq!(s.turn_seq, 0);
    note_prompt_sent(&mut s, "one".into(), Vec::new());
    assert_eq!(s.turn_seq, 1);
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));
    note_prompt_sent(&mut s, "two".into(), Vec::new());
    assert_eq!(s.turn_seq, 2);
}

#[test]
fn finish_turn_records_elapsed_against_the_prompt_user_entry() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "hello".into(), Vec::new());
    assert_eq!(s.turn_timings.len(), 1);
    assert_eq!(s.turn_timings[0].user_index, 0);
    assert!(s.turn_timings[0].ended_at_ms.is_none());

    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));

    assert!(s.turn_timings[0].ended_at_ms.is_some());
    assert!(s.turn_timings[0].completed_elapsed_ms().is_some());
    assert!(s.turn_started_at_ms.is_none());
}

#[test]
fn unknown_tool_permission_after_next_turn_is_ignored() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "stop it".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "old-tool".into(),
            title: "write".into(),
            kind: ToolKind::Edit,
        },
    );
    note_cancel_requested(&mut s);
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::Cancelled));
    note_prompt_sent(&mut s, "continue".into(), Vec::new());

    apply_event(&mut s, late_permission_event("ghost-tool"));

    assert!(matches!(s.phase, DaemonPhase::Thinking));
    assert!(s.permissions.is_empty());
}

#[test]
fn cancelled_turn_finishes_leftover_tools_from_earlier_turns() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "first".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "old-tool".into(),
            title: "stale".into(),
            kind: ToolKind::Wait,
        },
    );
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));
    assert!(crate::acp_chat::has_unfinished_tool_call(&s.entries));

    note_prompt_sent(&mut s, "second".into(), Vec::new());
    note_cancel_requested(&mut s);
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::Cancelled));

    assert!(!crate::acp_chat::has_unfinished_tool_call(&s.entries));
    assert!(matches!(
        &s.entries[1],
        AcpEntry::ToolCall {
            id,
            status: ToolCallStatus::Failed,
            ..
        } if id == "old-tool"
    ));
}

#[test]
fn next_prompt_finalizes_leftover_tools_from_the_previous_turn() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "first".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "stale".into(),
            title: "read".into(),
            kind: ToolKind::Read,
        },
    );
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));
    assert!(crate::acp_chat::has_unfinished_tool_call(&s.entries));

    note_prompt_sent(&mut s, "second".into(), Vec::new());

    assert!(matches!(
        &s.entries[1],
        AcpEntry::ToolCall {
            id,
            status: ToolCallStatus::Failed,
            ..
        } if id == "stale"
    ));
    assert!(matches!(s.entries.last(), Some(AcpEntry::User(text)) if text == "second"));
}

#[test]
fn requested_cancel_finishes_tools_even_when_adapter_reports_end_turn() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "stop it".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "ask-agent".into(),
            title: "smelt-ask-agent".into(),
            kind: ToolKind::Wait,
        },
    );
    note_cancel_requested(&mut s);

    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));

    assert_eq!(s.turn_outcome, Some(AcpTurnOutcome::Cancelled));

    assert!(matches!(
        &s.entries[1],
        AcpEntry::ToolCall {
            status: ToolCallStatus::Failed,
            ..
        }
    ));
}

fn late_permission_event(tool_call_id: &str) -> ConversationEvent {
    ConversationEvent::Permission {
        question: "允许执行？".into(),
        tool_call_id: agent_client_protocol::v1::schema::ToolCallId::new(tool_call_id),
        pub_options: vec![PermissionOptionView {
            option_id: "allow".into(),
            name: "Allow".into(),
            kind: PermissionOptionKindView::AllowOnce,
        }],
        responder: PermissionResponder::external(|_| {}),
        details: ApprovalDetailsView::Generic,
        raw_request_line: None,
    }
}

#[test]
fn cancelled_turn_does_not_accept_another_steer() {
    let mut running = fresh_state();
    note_prompt_sent(&mut running, "问一句".into(), Vec::new());
    assert_eq!(running.phase, DaemonPhase::Thinking);
    assert!(accepts_mid_turn_steer(&running));

    note_cancel_requested(&mut running);
    assert!(!accepts_mid_turn_steer(&running));

    let mut settled = fresh_state();
    settled.phase = DaemonPhase::Idle;
    settled.turn_outcome = Some(AcpTurnOutcome::Cancelled);
    assert!(
        !accepts_mid_turn_steer(&settled),
        "界面已停、Pi 闸门还没放开时不能再插入当前回合"
    );
}

/// 审批请求只带了标题时，用之前那条 tool_call 的参数认出对象，卡片上看得到网址。
#[test]
fn a_bare_permission_names_its_target_from_the_earlier_tool_call() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "look it up".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::ToolDebug {
            id: "fetch-1".into(),
            name: None,
            raw_input: Some(serde_json::json!({"url": "https://example.com/docs"})),
        },
    );
    let ConversationEvent::Permission {
        tool_call_id,
        pub_options,
        responder,
        details,
        raw_request_line,
        ..
    } = late_permission_event("fetch-1")
    else {
        unreachable!();
    };
    apply_event(
        &mut s,
        ConversationEvent::Permission {
            question: "Fetch URL".into(),
            tool_call_id,
            pub_options,
            responder,
            details,
            raw_request_line,
        },
    );
    assert_eq!(s.permissions.len(), 1);
    assert_eq!(
        s.permissions[0].question,
        "Fetch URL: https://example.com/docs"
    );
}

#[test]
fn cancel_request_dismisses_pending_approval_cards() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "do it".into(), Vec::new());
    apply_event(&mut s, late_permission_event("tool-1"));
    assert!(matches!(s.phase, DaemonPhase::AwaitingApproval));
    assert_eq!(s.permissions.len(), 1);

    note_cancel_requested(&mut s);

    assert!(s.permissions.is_empty());
    assert!(s.elicitation.is_none());
    assert!(matches!(s.phase, DaemonPhase::Thinking));
}

#[test]
fn late_permission_after_cancel_does_not_reopen_approval() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "do it".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "tool-1".into(),
            title: "write".into(),
            kind: ToolKind::Edit,
        },
    );
    note_cancel_requested(&mut s);
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::Cancelled));

    apply_event(&mut s, late_permission_event("tool-1"));

    assert!(matches!(s.phase, DaemonPhase::Idle));
    assert!(s.permissions.is_empty());
    assert_eq!(s.turn_outcome, Some(AcpTurnOutcome::Cancelled));
}

#[test]
fn late_permission_for_cancelled_tool_does_not_attach_to_next_turn() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "stop it".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "tool-1".into(),
            title: "write".into(),
            kind: ToolKind::Edit,
        },
    );
    note_cancel_requested(&mut s);
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::Cancelled));

    note_prompt_sent(&mut s, "continue".into(), Vec::new());
    apply_event(&mut s, late_permission_event("tool-1"));

    assert!(matches!(s.phase, DaemonPhase::Thinking));
    assert!(s.permissions.is_empty());
}

#[test]
fn late_agent_chunk_after_cancel_is_dropped_before_next_prompt() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "stop it".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::AgentChunk {
            thought: false,
            text: "先说一半".into(),
            parent_id: None,
        },
    );
    note_cancel_requested(&mut s);
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::Cancelled));

    apply_event(
        &mut s,
        ConversationEvent::AgentChunk {
            thought: false,
            text: "取消后的迟到正文".into(),
            parent_id: None,
        },
    );

    assert!(matches!(s.phase, DaemonPhase::Idle));
    assert!(matches!(
        &s.entries[1],
        AcpEntry::Assistant { text, thought: false } if text == "先说一半"
    ));
}

#[test]
fn a_turn_the_provider_starts_itself_runs_and_completes_even_after_a_stop() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "跑测试".into(), Vec::new());
    note_cancel_requested(&mut s);
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::Cancelled));
    let entries_before = s.entries.len();

    // 后台任务结束，Pi 自己起了一轮。
    apply_event(&mut s, ConversationEvent::ProviderTurnStarted);
    assert!(matches!(s.phase, DaemonPhase::Thinking));
    assert!(s.turn_started_at_ms.is_some());
    apply_event(
        &mut s,
        ConversationEvent::AgentChunk {
            thought: false,
            text: "后台测试过了".into(),
            parent_id: None,
        },
    );
    assert!(
        matches!(
            s.entries.get(entries_before),
            Some(AcpEntry::Assistant { text, thought: false }) if text == "后台测试过了"
        ),
        "停过的回合之后，Pi 自己起的这一轮不能被当成迟到正文丢掉"
    );
    assert_eq!(s.turn_timings.len(), 1, "没有用户消息，不记计时条目");

    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));
    assert!(matches!(s.phase, DaemonPhase::Idle));
    assert!(s.completed_unread);
    assert_eq!(s.turn_outcome, Some(AcpTurnOutcome::Succeeded));
}

fn background_task(id: &str, status: BackgroundTaskStatus) -> BackgroundTaskView {
    BackgroundTaskView {
        id: id.into(),
        title: "测试".into(),
        command: "npm test".into(),
        status,
        exit_code: None,
        output: String::new(),
        started_at_ms: 10,
        finished_at_ms: None,
    }
}

#[test]
fn completion_waits_until_background_work_is_stopped() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "后台跑测试".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::BackgroundTasks(vec![background_task(
            "bg-1",
            BackgroundTaskStatus::Running,
        )]),
    );
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));

    assert!(matches!(s.phase, DaemonPhase::Idle), "用户仍能接着发");
    assert!(!s.completed_unread, "后台还在跑，不能报完成");
    assert!(s.completion_waits_on_background());

    apply_event(
        &mut s,
        ConversationEvent::BackgroundTasks(vec![background_task(
            "bg-1",
            BackgroundTaskStatus::Stopped,
        )]),
    );
    assert!(s.completed_unread, "停掉的不会叫醒 Pi，完成就在这时报");
    assert!(!s.completion_waits_on_background());
}

#[test]
fn a_finished_background_task_leaves_completion_to_the_turn_it_wakes() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "后台跑测试".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::BackgroundTasks(vec![background_task(
            "bg-1",
            BackgroundTaskStatus::Running,
        )]),
    );
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));
    apply_event(
        &mut s,
        ConversationEvent::BackgroundTasks(vec![background_task(
            "bg-1",
            BackgroundTaskStatus::Completed,
        )]),
    );
    assert!(
        !s.completed_unread,
        "结果马上会叫醒 Pi 再跑一轮，这时报完成会紧接着又开始干活"
    );
    assert!(!s.completion_waits_on_background());

    apply_event(&mut s, ConversationEvent::ProviderTurnStarted);
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));
    assert!(s.completed_unread);
}

#[test]
fn a_failed_turn_is_reported_even_while_background_work_runs() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "后台跑测试".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::BackgroundTasks(vec![background_task(
            "bg-1",
            BackgroundTaskStatus::Running,
        )]),
    );
    apply_event(&mut s, ConversationEvent::TurnFailed("模型请求失败".into()));

    assert!(s.completed_unread, "失败要立刻让人看到");
    assert!(!s.completion_waits_on_background());
}

/// 自动重试的状态跟着这一轮走：开始时挂上，重试结束、回合结束、开新一轮都清掉。
#[test]
fn provider_retry_lives_only_while_the_turn_retries() {
    let retry = crate::acp_session::ProviderRetryView {
        attempt: 1,
        max_attempts: 3,
        delay_ms: 2_000,
        started_at_ms: 1_000,
        error: "overloaded".into(),
    };
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "跑一下".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::ProviderRetry(Some(retry.clone())),
    );
    assert_eq!(s.to_snapshot(false).provider_retry, Some(retry.clone()));
    apply_event(&mut s, ConversationEvent::ProviderRetry(None));
    assert_eq!(s.provider_retry, None);

    apply_event(
        &mut s,
        ConversationEvent::ProviderRetry(Some(retry.clone())),
    );
    apply_event(&mut s, ConversationEvent::TurnFailed("重试用完了".into()));
    assert_eq!(s.provider_retry, None, "回合结束时不能留着正在重试");

    s.provider_retry = Some(retry);
    note_prompt_sent(&mut s, "再来".into(), Vec::new());
    assert_eq!(s.provider_retry, None);
}

/// 插话、压缩这类失败要让用户看见。`status_line` 只在启动横幅里显示，提示不能走它。
#[test]
fn notice_is_not_startup_status_and_clears_when_the_user_starts_a_turn() {
    let mut s = fresh_state();
    s.phase = DaemonPhase::Idle;
    let outcome = apply_event(
        &mut s,
        ConversationEvent::RuntimeNotice(RuntimeNote::CompactFailed {
            detail: "busy".into(),
        }),
    );
    assert!(outcome.envelope_changed, "提示在信封里，这一帧必须带上");
    let snap = s.to_snapshot(false);
    assert_eq!(snap.status_line, None);
    let first = snap.notice.expect("提示要进快照");
    assert_eq!(
        first.note,
        Some(RuntimeNote::CompactFailed {
            detail: "busy".into()
        })
    );
    assert_eq!(
        first.text, "Couldn't compact the context: busy",
        "旧客户端读 text，运行时按英文写兜底"
    );

    // 智能体自己的原话没有种类，原样显示。
    apply_event(
        &mut s,
        ConversationEvent::Notice("MCP servers need attention".into()),
    );
    let second = s.notice.clone().unwrap();
    assert_eq!(second.note, None);
    assert_eq!(second.display_text(), "MCP servers need attention");
    assert!(
        second.id > first.id,
        "客户端关掉旧提示不能连新提示一起藏起来"
    );

    // Provider 自己开的一轮不是用户的下一步，提示留着。
    apply_event(&mut s, ConversationEvent::ProviderTurnStarted);
    assert_eq!(s.notice, Some(second));
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));

    note_prompt_sent(&mut s, "再来".into(), Vec::new());
    assert_eq!(s.notice, None, "用户开了新一轮，上一轮的失败提示收起");

    apply_event(
        &mut s,
        ConversationEvent::RuntimeNotice(RuntimeNote::StopTaskFailed {
            detail: "gone".into(),
        }),
    );
    reset_for_restart(&mut s);
    assert_eq!(s.notice, None);
}

/// 省略信封的帧清掉的字段，必须都在 `ENVELOPE_KEYS` 里；`keep_envelope` 必须把它们原样补回。
/// 客户端（手机、桌面 hub）只认这一张表，出帧这边多省一个字段就会在这里失败。
#[test]
fn envelope_keys_match_what_omitted_frames_drop() {
    let mut s = fresh_state();
    apply_event(&mut s, ConversationEvent::UserChunk("标题来自这里".into()));
    apply_event(
        &mut s,
        ConversationEvent::RuntimeNotice(RuntimeNote::SteerFailed { detail: "x".into() }),
    );
    s.available_commands.push(("plan".into(), "Plan".into()));
    s.status_line = Some("状态".into());
    s.queued_steering = vec!["转向".into()];
    s.queued_follow_up = vec!["跟进".into()];
    s.pending_prompts = vec![PendingPromptView {
        id: 7,
        text: "下一句".into(),
        image_count: 0,
        withdrawable: true,
    }];
    s.turn_started_at_ms = Some(5);
    s.composer_restore_revision = 3;
    s.composer_restore_texts = vec!["还回来".into()];
    s.usage = Some((1, 2));

    let total = s.entries_total();
    let full = s.to_snapshot_range_selective(false, 0, total, false, false, true);
    let omitted = s.to_snapshot_range_selective(false, 0, total, false, false, false);
    assert!(omitted.envelope_omitted);
    let full_json = serde_json::to_value(&full).unwrap();
    let omitted_json = serde_json::to_value(&omitted).unwrap();
    let null = serde_json::Value::Null;
    let dropped: Vec<&String> = full_json
        .as_object()
        .unwrap()
        .keys()
        .filter(|key| key.as_str() != "envelope_omitted")
        .filter(|key| full_json[key.as_str()] != *omitted_json.get(key.as_str()).unwrap_or(&null))
        .collect();
    assert!(!dropped.is_empty());
    for key in dropped {
        assert!(
            ConversationSnapshot::ENVELOPE_KEYS.contains(&key.as_str()),
            "省略信封的帧清掉了 {key}，它却不在 ENVELOPE_KEYS 里"
        );
    }

    let mut restored = omitted;
    restored.keep_envelope(full);
    assert_eq!(serde_json::to_value(&restored).unwrap(), full_json);
}

#[test]
fn hosted_mirror_keeps_queue_and_notice_through_envelope_omitted_frames() {
    let mut host = fresh_state();
    host.phase = DaemonPhase::Idle;
    host.pending_prompts = vec![PendingPromptView {
        id: 7,
        text: "下一句".into(),
        image_count: 2,
        withdrawable: true,
    }];
    apply_event(
        &mut host,
        ConversationEvent::RuntimeNotice(RuntimeNote::SteerFailed { detail: "x".into() }),
    );

    let mut mirror = fresh_state();
    mirror
        .merge_hosted_snapshot(host.to_snapshot(false))
        .unwrap();
    assert_eq!(mirror.pending_prompts, host.pending_prompts);
    assert_eq!(mirror.notice, host.notice);

    let total = host.entries_total();
    let tail = host.to_snapshot_range_selective(false, total, total, false, false, false);
    assert!(tail.envelope_omitted);
    mirror.merge_hosted_snapshot(tail).unwrap();
    assert_eq!(
        mirror.pending_prompts, host.pending_prompts,
        "正文帧不能清掉排队"
    );
    assert_eq!(mirror.notice, host.notice);

    // 队列本体不随进程交接，换进程后的投影从空开始，不能留幽灵条目。
    let restored = AcpSessionState::from_snapshot(host.to_snapshot(false));
    assert!(restored.pending_prompts.is_empty());
}

#[test]
fn snapshot_from_an_older_daemon_has_no_queue_or_notice() {
    let mut value = serde_json::to_value(fresh_state().to_snapshot(false)).unwrap();
    let object = value.as_object_mut().unwrap();
    assert!(object.remove("pending_prompts").is_some());
    assert!(object.remove("notice").is_some());
    let snap: ConversationSnapshot = serde_json::from_value(value).unwrap();
    assert!(snap.pending_prompts.is_empty());
    assert_eq!(snap.notice, None);
}

#[test]
fn provider_turn_start_does_not_restart_an_open_turn() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "做吧".into(), Vec::new());
    let seq = s.turn_seq;
    let started = s.turn_started_at_ms;

    apply_event(&mut s, ConversationEvent::ProviderTurnStarted);

    assert_eq!(s.turn_seq, seq);
    assert_eq!(s.turn_started_at_ms, started);
}

#[test]
fn stop_reasons_preserve_success_cancel_and_failure_semantics() {
    for (reason, expected) in [
        (StopReason::EndTurn, AcpTurnOutcome::Succeeded),
        (StopReason::Cancelled, AcpTurnOutcome::Cancelled),
        (StopReason::MaxTokens, AcpTurnOutcome::MaxTokens),
        (StopReason::MaxTurnRequests, AcpTurnOutcome::MaxTurnRequests),
        (StopReason::Refusal, AcpTurnOutcome::Refused),
    ] {
        let mut state = fresh_state();
        note_prompt_sent(&mut state, "run".into(), Vec::new());
        apply_event(&mut state, ConversationEvent::TurnEnded(reason));
        assert_eq!(state.turn_outcome, Some(expected));
        assert!(state.completed_unread);
    }
}

#[test]
fn late_task_complete_after_turn_ended_does_not_reopen_turn() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "do it".into(), Vec::new());
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));
    assert!(matches!(s.phase, DaemonPhase::Idle));

    apply_event(
        &mut s,
        ConversationEvent::ToolCall(
            agent_client_protocol::v1::schema::ToolCall::new("done", "task_complete")
                .kind(agent_client_protocol::v1::schema::ToolKind::Other)
                .status(agent_client_protocol::v1::schema::ToolCallStatus::Completed),
        ),
    );

    assert!(matches!(s.phase, DaemonPhase::Idle));
    assert!(s.completed_unread);
}

#[test]
fn ordinary_tool_during_active_turn_keeps_turn_running() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "read it".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "read".into(),
            title: "read_file".into(),
            kind: ToolKind::Read,
        },
    );

    apply_event(
        &mut s,
        ConversationEvent::ToolFinished {
            id: "read".into(),
            status: ToolCallStatus::Completed,
            output: Vec::new(),
        },
    );

    assert!(matches!(s.phase, DaemonPhase::Thinking));
    assert!(!s.completed_unread);
}

#[test]
fn snapshot_restore_repairs_running_without_an_active_turn() {
    let mut s = fresh_state();
    s.phase = DaemonPhase::Thinking;
    s.turn_started_at_ms = None;
    s.completed_unread = true;

    let restored = AcpSessionState::from_snapshot(s.to_snapshot(false));

    assert!(matches!(restored.phase, DaemonPhase::Idle));
    assert!(restored.completed_unread);
}

#[test]
fn selecting_one_permission_keeps_other_requests_visible() {
    let mut s = fresh_state();
    s.permissions = vec![
        LivePermission {
            id: "p1".into(),
            question: "first".into(),
            tool_call_id: "tool-1".into(),
            options: vec![PermissionOptionView {
                option_id: "allow-first".into(),
                name: "Allow".into(),
                kind: PermissionOptionKindView::AllowOnce,
            }],
            details: ApprovalDetailsView::Generic,
            responder: None,
            raw_request_line: None,
        },
        LivePermission {
            id: "p1".into(),
            question: "second".into(),
            tool_call_id: "tool-2".into(),
            options: vec![PermissionOptionView {
                option_id: "allow-second".into(),
                name: "Allow".into(),
                kind: PermissionOptionKindView::AllowOnce,
            }],
            details: ApprovalDetailsView::Generic,
            responder: None,
            raw_request_line: None,
        },
    ];
    s.phase = DaemonPhase::AwaitingApproval;

    select_permission(&mut s, "tool-1", "allow-first");

    assert_eq!(s.permissions.len(), 1);
    assert_eq!(s.permissions[0].tool_call_id, "tool-2");
    assert!(matches!(s.phase, DaemonPhase::AwaitingApproval));
}

#[test]
fn permission_selection_needs_the_matching_tool_call() {
    let mut s = fresh_state();
    for tool_call_id in ["tool-1", "tool-2"] {
        s.permissions.push(LivePermission {
            id: "p1".into(),
            question: tool_call_id.into(),
            tool_call_id: tool_call_id.into(),
            options: vec![PermissionOptionView {
                option_id: "allow".into(),
                name: "Allow".into(),
                kind: PermissionOptionKindView::AllowOnce,
            }],
            details: ApprovalDetailsView::Generic,
            responder: None,
            raw_request_line: None,
        });
    }

    select_permission(&mut s, "tool-2", "allow");

    assert_eq!(s.permissions.len(), 1);
    assert_eq!(s.permissions[0].tool_call_id, "tool-1");
}

#[test]
fn streaming_updates_keep_awaiting_approval_while_a_card_is_pending() {
    // 回归：agent 在发出审批请求后继续推流（并行工具、思考片段、plan 刷新
    // 都会），相位一旦掉回 Running，smeltd 的四色相位就变成
    // Thinking/ExecutingTool，移动端会把这条会话的行动项判成已解决，
    // 提醒闪一下就没了——但请求其实还挂着。
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "hi".into(), Vec::new());
    s.permissions.push(LivePermission {
        id: "p1".into(),
        question: "允许写文件？".into(),
        tool_call_id: "tool-1".into(),
        options: vec![PermissionOptionView {
            option_id: "allow".into(),
            name: "Allow".into(),
            kind: PermissionOptionKindView::AllowOnce,
        }],
        details: ApprovalDetailsView::Generic,
        responder: None,
        raw_request_line: None,
    });
    s.phase = DaemonPhase::AwaitingApproval;

    apply_event(
        &mut s,
        ConversationEvent::AgentChunk {
            thought: false,
            text: "还在想".into(),
            parent_id: None,
        },
    );
    assert!(matches!(s.phase, DaemonPhase::AwaitingApproval));

    apply_event(
        &mut s,
        ConversationEvent::ToolStarted {
            id: "tool-2".into(),
            title: "并行工具".into(),
            kind: crate::acp_chat::ToolKind::Other,
        },
    );
    assert!(matches!(s.phase, DaemonPhase::AwaitingApproval));

    select_permission(&mut s, "tool-1", "allow");
    assert!(matches!(s.phase, DaemonPhase::Thinking));
}

#[test]
fn background_notice_is_a_status_line_and_not_a_user_turn() {
    let mut state = fresh_state();
    state.phase = DaemonPhase::Idle;
    state.awaiting_user_echo = true;
    let note = crate::acp_chat::TaskNote {
        kind: crate::acp_chat::TaskNoteKind::BackgroundTask,
        id: "bg-1".into(),
        title: "编译".into(),
        status: "failed".into(),
        exit_code: Some(1),
        output_tail: "error: boom".into(),
        runs: Vec::new(),
        peer: None,
    };
    let outcome = apply_event(
        &mut state,
        ConversationEvent::BackgroundNotice(note.clone()),
    );
    assert!(outcome.should_persist);
    assert!(state.awaiting_user_echo);
    assert!(matches!(state.phase, DaemonPhase::Idle));
    assert!(state.turn_started_at_ms.is_none());
    assert_eq!(state.turn_seq, 0);
    match state.entries.last() {
        Some(AcpEntry::TaskNote(saved)) => {
            assert_eq!(saved, &note);
            assert!(saved.summary().contains("exit code 1"));
            assert!(saved.summary().contains("failed"));
        }
        other => panic!("结束说明必须是状态行，不能是用户气泡：{other:?}"),
    }
    assert!(
        state
            .entries
            .iter()
            .all(|entry| !matches!(entry, AcpEntry::User(_) | AcpEntry::UserWithImages { .. }))
    );
    assert!(crate::acp_chat::auto_title(&state.entries).is_none());
}

/// 回合失败 != 会话结束。曾经 `session/prompt` 的错误响应会一路拖垮连接，
/// 「没配 API key」这种一句话能改好的问题直接表现为会话猝死、输入框消失。
#[test]
fn turn_failed_keeps_session_alive_and_shows_reason() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "你好".into(), Vec::new());
    assert!(matches!(s.phase, DaemonPhase::Thinking));

    apply_event(
        &mut s,
        ConversationEvent::TurnFailed("llm-deepseek: no API key".into()),
    );

    assert!(
        matches!(s.phase, DaemonPhase::Idle),
        "回合失败后会话必须还能继续用，不能进 Ended：{:?}",
        s.phase
    );
    assert_eq!(s.turn_outcome, Some(AcpTurnOutcome::Failed));
    let last = s.entries.last().expect("失败原因必须留在消息流里");
    match last {
        // 单独一条：不能藏进思考块（默认折叠就等于没显示），也不能混进助手的回答。
        AcpEntry::TurnFailed { detail, .. } => {
            assert_eq!(
                detail, "llm-deepseek: no API key",
                "错误原文必须原样带给用户"
            );
        }
        other => panic!("失败原因没落进消息流：{other:?}"),
    }
    // 失败要能作为提醒冒出来，不能静默。
    assert!(s.turn_outcome.unwrap().failure().is_some());
}

/// 失败的回合不能把「等回合结束」的闸门永久卡住——下一条 prompt 要能发。
#[test]
fn turn_failed_allows_the_next_prompt() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "第一次".into(), Vec::new());
    apply_event(&mut s, ConversationEvent::TurnFailed("boom".into()));

    note_prompt_sent(&mut s, "重试".into(), Vec::new());
    assert!(matches!(s.phase, DaemonPhase::Thinking));
    apply_event(
        &mut s,
        ConversationEvent::AgentChunk {
            thought: false,
            text: "好的".into(),
            parent_id: None,
        },
    );
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));
    assert_eq!(s.turn_outcome, Some(AcpTurnOutcome::Succeeded));
}

/// 用户已经按了取消，之后才收到 agent 的错误响应：那是取消的副作用，
/// 不该报成一次失败。
#[test]
fn turn_failed_after_cancel_counts_as_cancelled() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "你好".into(), Vec::new());
    s.cancel_requested = true;

    apply_event(&mut s, ConversationEvent::TurnFailed("aborted".into()));

    assert_eq!(s.turn_outcome, Some(AcpTurnOutcome::Cancelled));
    assert!(matches!(s.phase, DaemonPhase::Idle));
}

#[test]
fn fatal_ends_session_and_keeps_reason() {
    let mut s = fresh_state();
    s.acp_session_id = Some("old-sid".into());
    s.entries.push(AcpEntry::User("old".into()));
    let message = "恢复失败，可重试：temporary failure";

    apply_event(&mut s, ConversationEvent::Fatal(message.into()));

    assert_eq!(s.acp_session_id.as_deref(), Some("old-sid"));
    assert_eq!(s.entries.len(), 1);
    assert!(matches!(&s.entries[0], AcpEntry::User(text) if text == "old"));
    assert_eq!(s.phase, DaemonPhase::Dead);
    assert_eq!(s.end_reason, message);
    assert_eq!(s.end_kind, AcpEndKind::ProviderFailed);
    assert_eq!(s.end_code, None, "连接自己报的错没有种类，原话就是原因");
}

/// 驱动线程 panic：原因归「驱动异常退出」，panic 原话当细节。
#[test]
fn driver_crash_ends_with_its_reason() {
    let mut s = fresh_state();
    apply_event(
        &mut s,
        ConversationEvent::DriverCrashed("index out of bounds".into()),
    );
    assert_eq!(s.phase, DaemonPhase::Dead);
    assert_eq!(s.end_code, Some(ConversationEndReason::DriverCrashed));
    assert_eq!(s.end_reason, "index out of bounds");
    assert_eq!(s.end_kind, AcpEndKind::ProviderFailed);
}

#[test]
fn force_end_sets_kind_and_clears_pending_cards() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "hi".into(), Vec::new());
    s.permissions.push(LivePermission {
        id: "p1".into(),
        tool_call_id: "tool".into(),
        question: "允许？".into(),
        options: Vec::new(),
        details: ApprovalDetailsView::Generic,
        responder: None,
        raw_request_line: None,
    });
    s.elicitation = Some(LiveElicitation {
        id: "q1".into(),
        message: "选一个".into(),
        raw_fields: Vec::new(),
        chosen: BTreeMap::new(),
        text_values: BTreeMap::new(),
        responder: None,
        recovered_tool_call_id: None,
        raw_request_line: None,
    });

    force_end(&mut s, AcpEndKind::SessionOwnershipConflict, "会话已被占用");

    assert_eq!(s.phase, DaemonPhase::Dead);
    assert_eq!(s.end_reason, "会话已被占用");
    assert_eq!(s.end_kind, AcpEndKind::SessionOwnershipConflict);
    assert!(s.permissions.is_empty());
    assert!(s.elicitation.is_none());
    assert!(matches!(&s.entries[0], AcpEntry::User(text) if text == "hi"));
}

#[test]
fn force_end_keeps_each_end_kind() {
    for kind in [
        AcpEndKind::Unknown,
        AcpEndKind::TransportDisconnected,
        AcpEndKind::ProviderFailed,
        AcpEndKind::RestoreFailed,
        AcpEndKind::SessionOwnershipConflict,
        AcpEndKind::SessionTerminated,
    ] {
        let mut s = fresh_state();
        force_end(&mut s, kind, "x");
        assert_eq!(s.end_kind, kind, "{kind:?}");
        assert_eq!(s.phase, DaemonPhase::Dead);
        assert_eq!(s.end_reason, "x");
    }
}

/// 删除会话必须是不可重连的终态：客户端一旦把它当成“传输抖动”，就会用
/// 同一个 sid 重新 acp_open，把刚被删掉的会话复活。
#[test]
fn terminated_sessions_are_never_reconnected() {
    assert!(!AcpEndKind::SessionTerminated.is_transient());
}

#[test]
fn history_missing_marks_restore_failure_without_erasing_identity() {
    let mut s = fresh_state();
    s.history_session_id = Some("missing-history".into());

    apply_event(
        &mut s,
        ConversationEvent::RestoreFailed(
            crate::acp_conn::ConversationRestoreFailure::HistoryMissing,
        ),
    );

    assert_eq!(s.history_session_id.as_deref(), Some("missing-history"));
    assert_eq!(s.phase, DaemonPhase::Dead);
    assert_eq!(s.end_code, Some(ConversationEndReason::HistoryMissing));
    assert_eq!(s.end_reason, "");
}

#[test]
fn should_persist_excludes_streaming_and_ephemeral_events() {
    let mut s = fresh_state();
    let o = apply_event(
        &mut s,
        ConversationEvent::AgentChunk {
            thought: false,
            text: "x".into(),
            parent_id: None,
        },
    );
    assert!(!o.should_persist);
    assert!(!o.envelope_changed);
    let o = apply_event(
        &mut s,
        ConversationEvent::ToolOutputDelta {
            id: "tool".into(),
            delta: "out".into(),
        },
    );
    assert!(!o.should_persist);
    assert!(!o.envelope_changed);
    let o = apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));
    assert!(o.should_persist);
    assert!(o.envelope_changed);
    let o = apply_event(
        &mut s,
        ConversationEvent::Usage {
            used: 1,
            size: 2,
            cached_read: None,
            cost: None,
            breakdown: None,
        },
    );
    assert!(o.envelope_changed);
    s.available_commands.push(("plan".into(), "Plan".into()));
    let omitted = s.to_snapshot_range_selective(false, 0, s.entries_total(), false, false, false);
    assert!(omitted.envelope_omitted);
    assert!(omitted.available_commands.is_empty());
    let full = s.to_snapshot(false);
    assert!(!full.envelope_omitted);
    assert_eq!(full.available_commands.len(), 1);
}

#[test]
fn live_header_matches_snapshot_without_entry_payload() {
    let mut state = fresh_state();
    apply_event(
        &mut state,
        ConversationEvent::UserChunk("标题来自这里".into()),
    );
    apply_event(
        &mut state,
        ConversationEvent::AgentChunk {
            thought: false,
            text: "正文".into(),
            parent_id: None,
        },
    );
    state.tool_debug.insert(
        "tool".into(),
        ToolCallDebug {
            name: Some("bash".into()),
            raw_input: None,
        },
    );
    let header = super::live_header_from_state(&state);
    let via_snapshot = SessionLive::from_snapshot(&state.to_snapshot(false));
    assert_eq!(header.phase, via_snapshot.phase);
    assert_eq!(header.end_reason, via_snapshot.end_reason);
    assert_eq!(header.end_kind, via_snapshot.end_kind);
    assert_eq!(header.acp_session_id, via_snapshot.acp_session_id);
    assert_eq!(header.history_session_id, via_snapshot.history_session_id);
    assert_eq!(header.session_title, via_snapshot.session_title);
    assert_eq!(header.status_line, via_snapshot.status_line);
    assert_eq!(header.history_len, None);
    assert!(header.open_turn.is_empty());
    let live = super::live_from_state(&state);
    assert_eq!(live.session_title, header.session_title);
    assert!(live.history_len.is_some());
    assert!(
        live.open_turn.is_empty(),
        "活状态不复制当前回合，正文只在快照里"
    );
}

#[test]
fn parallel_tool_completion_reports_the_matching_entry_offset() {
    let mut s = fresh_state();
    for id in ["tool-a", "tool-b"] {
        apply_event(
            &mut s,
            ConversationEvent::ToolStarted {
                id: id.into(),
                title: id.into(),
                kind: ToolKind::Execute,
            },
        );
    }

    let outcome = apply_event(
        &mut s,
        ConversationEvent::ToolFinished {
            id: "tool-a".into(),
            status: ToolCallStatus::Completed,
            output: vec![ToolOutputPart::Text("done".into())],
        },
    );

    assert_eq!(outcome.entries_offset, Some(0));
    assert!(matches!(
        &s.entries[0],
        AcpEntry::ToolCall {
            status: ToolCallStatus::Completed,
            ..
        }
    ));
    assert!(matches!(
        &s.entries[1],
        AcpEntry::ToolCall {
            status: ToolCallStatus::InProgress,
            ..
        }
    ));
}

#[test]
fn incremental_snapshot_contains_only_requested_tail() {
    let mut state = fresh_state();
    state.entries = vec![
        AcpEntry::User("one".into()),
        AcpEntry::User("two".into()),
        AcpEntry::User("three".into()),
    ];
    let snapshot = state.to_snapshot_since(false, 2);
    assert_eq!(snapshot.entries_offset, 2);
    assert_eq!(snapshot.entries.len(), 1);
    assert!(matches!(&snapshot.entries[0], AcpEntry::User(text) if text == "three"));
}

#[test]
fn snapshot_replay_flag_is_preserved() {
    let mut state = fresh_state();
    state.replaying_history = true;
    let snapshot = state.to_snapshot(false);
    assert!(snapshot.replaying_history);
}

#[test]
fn legacy_elicitation_field_without_required_stays_required() {
    let legacy: ElicitFieldView = serde_json::from_value(serde_json::json!({
        "key": "scope",
        "title": "Scope",
        "kind": { "Text": { "secret": false } }
    }))
    .expect("legacy elicitation field should deserialize");
    assert!(legacy.required);

    let optional: ElicitFieldView = serde_json::from_value(serde_json::json!({
        "key": "notes",
        "title": "Notes",
        "required": false,
        "kind": { "Text": { "secret": false } }
    }))
    .expect("new optional elicitation field should deserialize");
    assert!(!optional.required);
}

#[test]
fn choose_elicitation_single_select_signals_auto_submit() {
    use agent_client_protocol::v1::schema::ElicitationContentValue as V;
    let mut s = fresh_state();
    s.elicitation = Some(LiveElicitation {
        id: "q1".into(),
        message: "pick one".into(),
        raw_fields: vec![ElicitField {
            key: "k".into(),
            title: "t".into(),
            required: true,
            allow_custom_input: false,
            kind: ElicitFieldKind::Select(vec![
                crate::acp_conn::ElicitOption {
                    value: V::String("a".into()),
                    label: "A".into(),
                    description: None,
                },
                crate::acp_conn::ElicitOption {
                    value: V::String("b".into()),
                    label: "B".into(),
                    description: None,
                },
            ]),
        }],
        chosen: Default::default(),
        text_values: Default::default(),
        responder: None,
        recovered_tool_call_id: None,
        raw_request_line: None,
    });
    let auto_submit = choose_elicitation(&mut s, 0, 1);
    assert!(auto_submit);
    assert_eq!(
        s.elicitation.as_ref().unwrap().chosen.get(&0),
        Some(&vec![1])
    );
}

#[test]
fn choose_elicitation_multi_select_toggles() {
    use agent_client_protocol::v1::schema::ElicitationContentValue as V;
    let mut s = fresh_state();
    s.elicitation = Some(LiveElicitation {
        id: "q1".into(),
        message: "pick many".into(),
        raw_fields: vec![ElicitField {
            key: "k".into(),
            title: "t".into(),
            required: true,
            allow_custom_input: false,
            kind: ElicitFieldKind::MultiSelect(vec![
                crate::acp_conn::ElicitOption {
                    value: V::String("a".into()),
                    label: "A".into(),
                    description: None,
                },
                crate::acp_conn::ElicitOption {
                    value: V::String("b".into()),
                    label: "B".into(),
                    description: None,
                },
            ]),
        }],
        chosen: Default::default(),
        text_values: Default::default(),
        responder: None,
        recovered_tool_call_id: None,
        raw_request_line: None,
    });
    let auto_submit = choose_elicitation(&mut s, 0, 0);
    assert!(!auto_submit); // multi-select 从不自动提交
    assert_eq!(
        s.elicitation.as_ref().unwrap().chosen.get(&0),
        Some(&vec![0])
    );
    choose_elicitation(&mut s, 0, 0); // 再点一次 = 取消
    assert_eq!(
        s.elicitation.as_ref().unwrap().chosen.get(&0),
        Some(&vec![])
    );
}

/// 题目卡的「自己写答案」：提交时自定义文本优先于已选选项；多选则追加在末尾。
#[test]
fn submit_elicitation_custom_answer_wins_over_chosen_option() {
    use agent_client_protocol::v1::schema::ElicitationContentValue as V;
    use std::sync::mpsc;

    let (select_tx, select_rx) = mpsc::channel();
    let mut s = fresh_state();
    s.elicitation = Some(LiveElicitation {
        id: "q1".into(),
        message: "两道题".into(),
        raw_fields: vec![
            ElicitField {
                key: "one".into(),
                title: "单选".into(),
                required: true,
                allow_custom_input: true,
                kind: ElicitFieldKind::Select(vec![
                    crate::acp_conn::ElicitOption {
                        value: V::String("a".into()),
                        label: "A".into(),
                        description: None,
                    },
                    crate::acp_conn::ElicitOption {
                        value: V::String("b".into()),
                        label: "B".into(),
                        description: None,
                    },
                ]),
            },
            ElicitField {
                key: "many".into(),
                title: "多选".into(),
                required: true,
                allow_custom_input: true,
                kind: ElicitFieldKind::MultiSelect(vec![crate::acp_conn::ElicitOption {
                    value: V::String("x".into()),
                    label: "X".into(),
                    description: None,
                }]),
            },
        ],
        chosen: std::collections::BTreeMap::from([(0, vec![0]), (1, vec![0])]),
        text_values: std::collections::BTreeMap::from([
            (0, "自己写的答案".into()),
            (1, "补充项".into()),
        ]),
        responder: Some(ElicitationResponder::external(move |content| {
            select_tx.send(content).unwrap();
        })),
        recovered_tool_call_id: None,
        raw_request_line: None,
    });
    submit_elicitation(&mut s);
    let content = select_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap()
        .expect("custom answer should not cancel");
    // 单选：自定义文本覆盖已选的 A。
    assert_eq!(content.get("one"), Some(&V::String("自己写的答案".into())));
    // 多选：选中的 x + 自定义「补充项」。
    assert_eq!(
        content.get("many"),
        Some(&V::StringArray(vec!["x".to_string(), "补充项".to_string()]))
    );
    assert!(s.elicitation.is_none());
}

/// 没开启自定义输入的字段，text_values 写不进去，提交仍走选项。
#[test]
fn set_elicitation_text_rejects_fields_without_custom_input() {
    let mut s = fresh_state();
    s.elicitation = Some(LiveElicitation {
        id: "q1".into(),
        message: "普通单选".into(),
        raw_fields: vec![ElicitField {
            key: "k".into(),
            title: "t".into(),
            required: true,
            allow_custom_input: false,
            kind: ElicitFieldKind::Select(vec![crate::acp_conn::ElicitOption {
                value: agent_client_protocol::v1::schema::ElicitationContentValue::String(
                    "a".into(),
                ),
                label: "A".into(),
                description: None,
            }]),
        }],
        chosen: Default::default(),
        text_values: Default::default(),
        responder: None,
        recovered_tool_call_id: None,
        raw_request_line: None,
    });
    set_elicitation_text(&mut s, 0, "强塞的答案".into());
    assert!(s.elicitation.as_ref().unwrap().text_values.is_empty());
    // 开启后能写进去。
    s.elicitation.as_mut().unwrap().raw_fields[0].allow_custom_input = true;
    set_elicitation_text(&mut s, 0, "自己写".into());
    assert_eq!(
        s.elicitation.as_ref().unwrap().text_values.get(&0),
        Some(&"自己写".to_string())
    );
}

/// 恢复卡（responder 已丢）的自定义答案也要拼进纯文本回答。
#[test]
fn recovered_elicitation_answer_appends_custom_text() {
    let mut s = fresh_state();
    s.elicitation = Some(LiveElicitation {
        id: "q1".into(),
        message: "恢复的题".into(),
        raw_fields: vec![ElicitField {
            key: "k".into(),
            title: "t".into(),
            required: true,
            allow_custom_input: true,
            kind: ElicitFieldKind::Select(vec![crate::acp_conn::ElicitOption {
                value: agent_client_protocol::v1::schema::ElicitationContentValue::String(
                    "a".into(),
                ),
                label: "A".into(),
                description: None,
            }]),
        }],
        chosen: std::collections::BTreeMap::from([(0, vec![0])]),
        text_values: std::collections::BTreeMap::from([(0, "外加一句".into())]),
        responder: None,
        recovered_tool_call_id: None,
        raw_request_line: None,
    });
    assert_eq!(
        recovered_elicitation_answer(&s),
        Some("A, 外加一句".to_string())
    );
    // 只写自定义答案、不点选项：回答就是那段自定义文本。
    s.elicitation.as_mut().unwrap().chosen.clear();
    assert_eq!(
        recovered_elicitation_answer(&s),
        Some("外加一句".to_string())
    );
    // 什么都没选也没写：不算完成。
    s.elicitation.as_mut().unwrap().text_values.clear();
    assert_eq!(recovered_elicitation_answer(&s), None);
}

#[test]
fn unfinished_ask_user_question_rebuilds_a_prompt_backed_elicitation() {
    let raw_input = serde_json::json!({
        "questions": [{
            "question": "提醒走哪个渠道？",
            "multiSelect": false,
            "options": [
                {"label": "Gitea Issue", "description": "仓库待办"},
                {"label": "Bark", "description": "手机推送"}
            ]
        }]
    });

    let card = recovered_elicitation("提醒走哪个渠道？", Some(&raw_input), "ask-1")
        .expect("replayed AskUserQuestion should remain actionable");
    assert!(card.responder.is_none());
    assert_eq!(card.recovered_tool_call_id.as_deref(), Some("ask-1"));
    assert_eq!(card.raw_fields.len(), 1);
    let ElicitFieldKind::Select(options) = &card.raw_fields[0].kind else {
        panic!("single-select question should remain a select");
    };
    assert_eq!(options[1].label, "Bark");

    let mut state = fresh_state();
    state.elicitation = Some(card);
    assert!(choose_elicitation(&mut state, 0, 1));
    assert_eq!(
        recovered_elicitation_answer(&state).as_deref(),
        Some("Bark")
    );

    dismiss_elicitation(&mut state);
    assert!(matches!(state.phase, DaemonPhase::Idle));
}

#[test]
fn unfinished_multiselect_ask_user_question_joins_chosen_labels() {
    let raw_input = serde_json::json!({
        "questions": [{
            "question": "提醒走哪个渠道？",
            "multiSelect": true,
            "options": [
                {"label": "Gitea Issue"},
                {"label": "Bark"},
                {"label": "邮件"}
            ]
        }]
    });

    let card = recovered_elicitation("提醒走哪个渠道？", Some(&raw_input), "ask-2")
        .expect("replayed multi-select should remain actionable");
    assert!(matches!(
        card.raw_fields[0].kind,
        ElicitFieldKind::MultiSelect(_)
    ));

    let mut state = fresh_state();
    state.elicitation = Some(card);
    assert!(!choose_elicitation(&mut state, 0, 0));
    assert!(!choose_elicitation(&mut state, 0, 1));
    assert_eq!(
        recovered_elicitation_answer(&state).as_deref(),
        Some("Gitea Issue, Bark")
    );
}

#[test]
fn completed_replayed_question_does_not_rebuild_an_elicitation() {
    let raw_input = serde_json::json!({
        "questions": [{
            "question": "Already answered?",
            "options": [{"label": "Yes"}, {"label": "No"}]
        }]
    });
    let mut state = fresh_state();
    apply_event(&mut state, ConversationEvent::HistoryReplayStarted);

    apply_event(
        &mut state,
        ConversationEvent::ToolCall(
            agent_client_protocol::v1::schema::ToolCall::new("ask-1", "Already answered?")
                .status(agent_client_protocol::v1::schema::ToolCallStatus::Completed)
                .raw_input(raw_input),
        ),
    );

    assert!(state.elicitation.is_none());
    assert!(matches!(state.phase, DaemonPhase::Connecting));
}

#[test]
fn terminal_tool_update_clears_recovered_elicitation() {
    let raw_input = serde_json::json!({
        "questions": [{
            "question": "Already answered?",
            "options": [{"label": "Yes"}, {"label": "No"}]
        }]
    });
    let mut state = fresh_state();
    apply_event(&mut state, ConversationEvent::HistoryReplayStarted);
    apply_event(
        &mut state,
        ConversationEvent::ToolCall(
            agent_client_protocol::v1::schema::ToolCall::new("ask-1", "Already answered?")
                .status(agent_client_protocol::v1::schema::ToolCallStatus::Pending)
                .raw_input(raw_input),
        ),
    );
    assert!(matches!(state.phase, DaemonPhase::WaitingForUser));

    apply_event(
        &mut state,
        ConversationEvent::ToolCallUpdate(agent_client_protocol::v1::schema::ToolCallUpdate::new(
            "ask-1",
            agent_client_protocol::v1::schema::ToolCallUpdateFields::new()
                .status(agent_client_protocol::v1::schema::ToolCallStatus::Completed),
        )),
    );

    assert!(state.elicitation.is_none());
    assert!(matches!(state.phase, DaemonPhase::Idle));
    assert!(matches!(
        state.entries.last(),
        Some(AcpEntry::ToolCall {
            status: ToolCallStatus::Completed,
            ..
        })
    ));
}

#[test]
fn replayed_user_answer_clears_question_without_a_terminal_tool_update() {
    let raw_input = serde_json::json!({
        "questions": [{
            "question": "Fix it now?",
            "options": [{"label": "Fix"}, {"label": "Later"}]
        }]
    });
    let mut state = fresh_state();
    apply_event(&mut state, ConversationEvent::HistoryReplayStarted);
    apply_event(
        &mut state,
        ConversationEvent::ToolCall(
            agent_client_protocol::v1::schema::ToolCall::new("ask-1", "Fix it now?")
                .status(agent_client_protocol::v1::schema::ToolCallStatus::Pending)
                .raw_input(raw_input),
        ),
    );
    assert!(matches!(state.phase, DaemonPhase::WaitingForUser));

    apply_event(&mut state, ConversationEvent::UserChunk("Fix".into()));

    assert!(state.elicitation.is_none());
    assert!(matches!(state.phase, DaemonPhase::Idle));
    assert!(matches!(
        state.entries.last(),
        Some(AcpEntry::User(answer)) if answer == "Fix"
    ));
}

#[test]
fn ready_does_not_overwrite_a_recovered_choice_phase() {
    let raw_input = serde_json::json!({
        "questions": [{
            "question": "Choose",
            "options": [{"label": "A"}]
        }]
    });
    let mut state = fresh_state();
    state.elicitation = recovered_elicitation("Choose", Some(&raw_input), "ask-1");

    apply_event(
        &mut state,
        ConversationEvent::Ready {
            session_id: agent_client_protocol::v1::schema::SessionId::new("session"),
            kind: ReadyKind::ResumedKeepHistory,
            supports_image: true,
        },
    );

    assert!(matches!(state.phase, DaemonPhase::WaitingForUser));
    assert!(state.elicitation.is_some());
}

#[test]
fn compaction_and_native_queue_events_update_the_snapshot() {
    let mut state = fresh_state();
    apply_event(
        &mut state,
        ConversationEvent::SessionControls {
            compaction: true,
            native_queue: true,
            rewind: true,
        },
    );
    apply_event(
        &mut state,
        ConversationEvent::Compaction {
            running: true,
            used: None,
            size: None,
        },
    );
    assert!(state.supports_compaction);
    assert!(state.supports_native_queue);
    assert!(state.compacting);
    assert_eq!(state.status_line, None, "压缩进度只看 compacting");

    apply_event(
        &mut state,
        ConversationEvent::Compaction {
            running: false,
            used: Some(32_000),
            size: Some(200_000),
        },
    );
    assert!(!state.compacting);
    assert_eq!(state.usage, Some((32_000, 200_000)));
    assert_eq!(state.status_line, None);

    apply_event(
        &mut state,
        ConversationEvent::PromptQueue {
            steering: vec!["换方向".into()],
            follow_up: vec!["总结".into()],
        },
    );
    apply_event(
        &mut state,
        ConversationEvent::ComposerRestore {
            revision: 1,
            texts: vec!["换方向".into(), "总结".into()],
            images: Vec::new(),
        },
    );
    let snap = state.to_snapshot(false);
    assert!(snap.queued_steering.is_empty());
    assert!(snap.queued_follow_up.is_empty());
    assert_eq!(snap.composer_restore_revision, 1);
    assert_eq!(snap.composer_restore_texts, ["换方向", "总结"]);
    assert!(
        !state
            .entries
            .iter()
            .any(|entry| matches!(entry, AcpEntry::User(text) if text == "换方向")),
        "撤回排队不得把中途插入写进会话"
    );
}

#[test]
fn compaction_end_without_a_window_keeps_the_known_one() {
    let mut state = fresh_state();
    state.usage = Some((579_000, 1_000_000));
    apply_event(
        &mut state,
        ConversationEvent::Compaction {
            running: false,
            used: Some(30_782),
            size: None,
        },
    );
    assert_eq!(
        state.usage,
        Some((30_782, 1_000_000)),
        "驱动不知道模型窗口时沿用已知窗口，不能停在压缩前的用量"
    );
}

/// 压缩中途进程没了，`compaction_end` 不会再来。转圈不能留到下一个进程。
#[test]
fn provider_gone_mid_compaction_stops_compacting() {
    let compacting = || {
        let mut state = fresh_state();
        apply_event(
            &mut state,
            ConversationEvent::Compaction {
                running: true,
                used: None,
                size: None,
            },
        );
        assert!(state.compacting);
        state
    };

    let mut state = compacting();
    apply_event(
        &mut state,
        ConversationEvent::Fatal("Pi RPC 进程已关闭 stdout".into()),
    );
    assert!(!state.compacting, "进程异常退出");

    let mut state = compacting();
    force_end(
        &mut state,
        AcpEndKind::TransportDisconnected,
        "连接意外中断",
    );
    assert!(!state.compacting, "连接断开");

    let mut state = compacting();
    reset_for_restart(&mut state);
    assert!(!state.compacting, "重新开始换了新进程");
}

/// 改配置失败是一次性提示，带类别；不进状态行，不然下一轮一直挂着。
/// 同一句失败连着来两次，两次都要认得出来。
#[test]
fn config_rejection_is_a_kinded_notice_not_a_status() {
    let mut s = fresh_state();
    s.phase = DaemonPhase::Idle;
    let rejected = || {
        ConversationEvent::ConfigRejected(RuntimeNote::ConfigUpdateFailed {
            detail: "timeout".into(),
        })
    };
    apply_event(&mut s, rejected());
    assert_eq!(s.status_line, None);
    let first = s.notice.clone().expect("失败要进提示");
    assert_eq!(first.kind, AcpNoticeKind::ConfigRejected);
    assert_eq!(first.text, "Couldn't update the session setting: timeout");

    apply_event(&mut s, rejected());
    let second = s.notice.clone().unwrap();
    assert!(second.id > first.id);

    apply_event(
        &mut s,
        ConversationEvent::RuntimeNotice(RuntimeNote::ExtensionFailed {
            detail: "boom".into(),
        }),
    );
    assert_eq!(s.notice.unwrap().kind, AcpNoticeKind::Info);
}

#[test]
fn claimed_queue_text_is_removed_once_and_only_if_returned() {
    let image = |data: &str| crate::acp_chat::AcpImage::new("image/png", data);
    let mut texts = vec![
        "别的".to_string(),
        "但是我想字数一致".to_string(),
        "但是我想字数一致".to_string(),
    ];
    let mut images = vec![Vec::new(), vec![image("a")], vec![image("b")]];
    assert!(
        take_claimed_queue_text(&mut texts, &mut images, "但是我想字数一致"),
        "认领的那一条连同自己的附图拿走"
    );
    assert_eq!(
        texts,
        vec!["别的".to_string(), "但是我想字数一致".to_string()]
    );
    assert_eq!(images, vec![Vec::new(), vec![image("b")]]);
    assert!(!take_claimed_queue_text(&mut texts, &mut images, "没有"));

    let mut state = fresh_state();
    let shot = crate::acp_chat::AcpImage::new("image/png", "aGk=");
    state.queued_steering = vec![QueuedPrompt::new("带图", vec![shot.clone()])];
    state.queued_follow_up = vec![QueuedPrompt::new("下一回合", vec![shot.clone()])];
    let (images, follow_up) = queued_item_images(&state, "带图").unwrap();
    assert!(!follow_up);
    assert_eq!(images, [shot.clone()]);
    let (images, follow_up) = queued_item_images(&state, "下一回合").unwrap();
    assert!(follow_up);
    assert_eq!(images, [shot]);
    assert!(queued_item_images(&state, "没有").is_none());
}

#[test]
fn composer_restore_acknowledgement_is_idempotent_and_revision_safe() {
    let mut state = fresh_state();
    apply_event(
        &mut state,
        ConversationEvent::ComposerRestore {
            revision: 1,
            texts: vec!["旧草稿".into()],
            images: Vec::new(),
        },
    );

    assert!(acknowledge_composer_restore(&mut state, 1));
    assert_eq!(state.composer_restore_revision, 1);
    assert!(state.composer_restore_texts.is_empty());
    assert!(!acknowledge_composer_restore(&mut state, 1));

    apply_event(
        &mut state,
        ConversationEvent::ComposerRestore {
            revision: 2,
            texts: vec!["新草稿".into()],
            images: Vec::new(),
        },
    );
    assert!(
        !acknowledge_composer_restore(&mut state, 1),
        "迟到的旧确认不能清除新 revision"
    );
    assert_eq!(state.composer_restore_revision, 2);
    assert_eq!(state.composer_restore_texts, ["新草稿"]);

    let image = crate::acp_chat::AcpImage::new("image/png", "aGk=");
    apply_event(
        &mut state,
        ConversationEvent::ComposerRestore {
            revision: 3,
            texts: vec![String::new()],
            images: vec![vec![image.clone()]],
        },
    );
    assert!(
        state.composer_restore_texts.is_empty(),
        "只有图的那条不能在输入框里留空段"
    );
    assert_eq!(state.composer_restore_images, vec![image]);
    assert!(acknowledge_composer_restore(&mut state, 3));
    assert!(state.composer_restore_images.is_empty());
    assert_eq!(state.composer_restore_revision, 3);
}

#[test]
fn mid_turn_steer_stays_in_queue_until_consumed() {
    let mut state = fresh_state();
    note_prompt_sent(&mut state, "先做这个".into(), Vec::new());
    apply_event(
        &mut state,
        ConversationEvent::AgentChunk {
            thought: false,
            text: "好".into(),
            parent_id: None,
        },
    );

    queue_mid_turn_input(&mut state, "打算".into(), Vec::new());
    assert_eq!(queued_texts(&state.queued_steering), ["打算"]);
    assert!(
        !state
            .entries
            .iter()
            .any(|entry| matches!(entry, AcpEntry::User(text) if text == "打算")),
        "刚发出的中途插入只应在队列里"
    );

    apply_event(
        &mut state,
        ConversationEvent::PromptQueue {
            steering: vec!["打算".into()],
            follow_up: Vec::new(),
        },
    );
    assert_eq!(queued_texts(&state.queued_steering), ["打算"]);
    assert!(
        !state
            .entries
            .iter()
            .any(|entry| matches!(entry, AcpEntry::User(text) if text == "打算")),
        "Pi 确认入队仍未插入，不得进会话"
    );

    let outcome = apply_event(
        &mut state,
        ConversationEvent::PromptQueue {
            steering: Vec::new(),
            follow_up: Vec::new(),
        },
    );
    assert!(state.queued_steering.is_empty());
    assert!(
        matches!(state.entries.last(), Some(AcpEntry::User(text)) if text == "打算"),
        "Pi 从队列里吃掉之后才应出现会话气泡"
    );
    assert_eq!(outcome.entries_offset, Some(state.entries.len() - 1));
    assert!(outcome.should_persist);
}

/// Pi 排着的后续消息和插话一样：开始进模型时 Pi 先把它从队列里拿掉、报 `queue_update`，
/// 再发 `message_start`。这时才写成用户气泡。
#[test]
fn a_queued_follow_up_becomes_a_user_bubble_once_pi_takes_it() {
    let mut state = fresh_state();
    note_prompt_sent(&mut state, "先做这个".into(), Vec::new());
    apply_event(
        &mut state,
        ConversationEvent::PromptQueue {
            steering: Vec::new(),
            follow_up: vec!["然后总结".into()],
        },
    );
    assert!(
        !state
            .entries
            .iter()
            .any(|entry| matches!(entry, AcpEntry::User(text) if text == "然后总结")),
        "还在排队的后续消息不进会话"
    );

    let outcome = apply_event(
        &mut state,
        ConversationEvent::PromptQueue {
            steering: Vec::new(),
            follow_up: Vec::new(),
        },
    );
    assert!(state.queued_follow_up.is_empty());
    assert!(
        matches!(state.entries.last(), Some(AcpEntry::User(text)) if text == "然后总结"),
        "Pi 吃掉之后应出现会话气泡"
    );
    assert_eq!(outcome.entries_offset, Some(state.entries.len() - 1));
    assert!(outcome.should_persist);
}

/// 复现：排着的后续消息带图，Pi 吃掉后实时对话里那条只剩文字，纯图那条只剩空串。
#[test]
fn a_queued_follow_up_keeps_its_images_once_pi_takes_it() {
    let mut state = fresh_state();
    note_prompt_sent(&mut state, "先做这个".into(), Vec::new());
    let shot = crate::acp_chat::AcpImage::new("image/png", "aGk=");
    apply_event(
        &mut state,
        ConversationEvent::PromptQueue {
            steering: Vec::new(),
            follow_up: vec![
                QueuedPrompt::new("看这张", vec![shot.clone()]),
                QueuedPrompt::new("", vec![shot.clone()]),
            ],
        },
    );
    apply_event(
        &mut state,
        ConversationEvent::PromptQueue {
            steering: Vec::new(),
            follow_up: Vec::new(),
        },
    );

    let last_two = &state.entries[state.entries.len() - 2..];
    assert!(
        matches!(
            last_two,
            [
                AcpEntry::UserWithImages { text: first, images: first_images },
                AcpEntry::UserWithImages { text: second, images: second_images },
            ] if first == "看这张" && second.is_empty()
                && *first_images == [shot.clone()] && *second_images == [shot.clone()]
        ),
        "{last_two:?}"
    );
}

#[test]
fn withdrawing_steering_does_not_leave_a_user_bubble() {
    let mut state = fresh_state();
    note_prompt_sent(&mut state, "先做这个".into(), Vec::new());
    queue_mid_turn_input(&mut state, "打算".into(), Vec::new());

    apply_event(
        &mut state,
        ConversationEvent::ComposerRestore {
            revision: 1,
            texts: vec!["打算".into()],
            images: Vec::new(),
        },
    );

    assert!(state.queued_steering.is_empty());
    assert_eq!(state.composer_restore_texts, ["打算"]);
    assert!(
        !state
            .entries
            .iter()
            .any(|entry| matches!(entry, AcpEntry::User(text) if text == "打算")),
        "撤回必须把字还回输入框，不能在会话里留下气泡"
    );
}

#[test]
fn consuming_the_first_steering_item_keeps_the_rest_queued() {
    let mut state = fresh_state();
    queue_mid_turn_input(&mut state, "先改测试".into(), Vec::new());
    queue_mid_turn_input(&mut state, "再提交".into(), Vec::new());

    apply_event(
        &mut state,
        ConversationEvent::PromptQueue {
            steering: vec!["再提交".into()],
            follow_up: Vec::new(),
        },
    );

    assert_eq!(queued_texts(&state.queued_steering), ["再提交"]);
    assert!(matches!(state.entries.last(), Some(AcpEntry::User(text)) if text == "先改测试"));
    assert_eq!(
        state
            .entries
            .iter()
            .filter(|entry| matches!(entry, AcpEntry::User(_)))
            .count(),
        1
    );
}

#[test]
fn snapshot_round_trip_keeps_abandoned_history_identity() {
    let mut state = fresh_state();
    state.history_abandoned = true;
    let snapshot = state.to_snapshot(false);
    assert!(snapshot.history_abandoned);
    assert!(snapshot.history_session_id.is_none());

    let mut mirror = fresh_state();
    mirror.history_session_id = Some("old".into());
    mirror
        .merge_hosted_snapshot(snapshot)
        .expect("空快照应能合并");
    assert!(mirror.history_session_id.is_none());
    assert!(mirror.history_abandoned);

    let mut bound = fresh_state();
    bound.history_session_id = Some("pi-next".into());
    let snapshot = bound.to_snapshot(false);
    mirror
        .merge_hosted_snapshot(snapshot)
        .expect("带新身份的空快照应能合并");
    assert_eq!(mirror.history_session_id.as_deref(), Some("pi-next"));
    assert!(!mirror.history_abandoned);
}

#[test]
fn restart_clears_old_runtime_id_but_keeps_history_identity() {
    let mut s = fresh_state();
    s.acp_session_id = Some("runtime".into());
    s.history_session_id = Some("history".into());

    reset_for_restart(&mut s);

    assert!(s.acp_session_id.is_none());
    assert_eq!(s.history_session_id.as_deref(), Some("history"));
}

#[test]
fn hosted_snapshot_merge_replaces_incremental_tail_and_runtime_state() {
    let mut state = AcpSessionState {
        entries: vec![
            AcpEntry::User("first".into()),
            AcpEntry::Assistant {
                text: "old tail".into(),
                thought: false,
            },
        ],
        ..Default::default()
    };

    let mut snapshot = state.to_snapshot(false);
    snapshot.entries_offset = 1;
    snapshot.entries_total = 3;
    snapshot.entries = vec![
        AcpEntry::Assistant {
            text: "new tail".into(),
            thought: false,
        },
        AcpEntry::User("next".into()),
    ];
    snapshot.phase = DaemonPhase::Thinking;
    snapshot.turn_started_at_ms = Some(123);

    let changed_from = state
        .merge_hosted_snapshot(snapshot)
        .expect("连续的 host 增量快照应能合并")
        .changed_from;

    assert_eq!(changed_from, 1);
    assert_eq!(state.entries_total(), 3);
    assert_eq!(state.entries_base(), 2);
    assert!(matches!(
        state.entries(),
        [AcpEntry::User(text)] if text == "next"
    ));
    assert_eq!(state.phase, DaemonPhase::Thinking);
    assert_eq!(state.turn_started_at_ms, Some(123));
}

#[test]
fn trimming_to_the_current_turn_drops_the_committed_prefix() {
    let mut state = AcpSessionState {
        entries: vec![
            AcpEntry::User("第一轮".into()),
            AcpEntry::Assistant {
                text: "旧回答".into(),
                thought: false,
            },
            AcpEntry::User("第二轮".into()),
            AcpEntry::Assistant {
                text: "刚结束的回答".into(),
                thought: false,
            },
        ],
        phase: DaemonPhase::Idle,
        ..Default::default()
    };
    state.trim_to_current_turn();
    assert_eq!(state.entries_base(), 2);
    assert_eq!(state.entries_total(), 4);
    assert!(matches!(
        state.entries(),
        [AcpEntry::User(user), AcpEntry::Assistant { text, thought: false }]
            if user == "第二轮" && text == "刚结束的回答"
    ));

    let mut single = AcpSessionState {
        entries: vec![AcpEntry::User("只有一轮".into())],
        phase: DaemonPhase::Idle,
        ..Default::default()
    };
    single.trim_to_current_turn();
    assert_eq!(single.entries_base(), 0);
    assert_eq!(single.entries().len(), 1);
}

#[test]
fn hosted_snapshot_merge_rejects_a_missing_prefix() {
    let mut state = AcpSessionState::default();
    state.entries.push(AcpEntry::User("only".into()));
    let mut snapshot = state.to_snapshot(false);
    snapshot.entries_offset = 2;
    snapshot.entries_total = 3;
    snapshot.entries = vec![AcpEntry::User("gap".into())];

    assert!(state.merge_hosted_snapshot(snapshot).is_err());
    assert!(matches!(
        state.entries.as_slice(),
        [AcpEntry::User(text)] if text == "only"
    ));
}

#[test]
fn hosted_mirror_drops_committed_history_and_keeps_the_open_turn() {
    let mut state = AcpSessionState {
        entries: vec![
            AcpEntry::User("first".into()),
            AcpEntry::Assistant {
                text: "done".into(),
                thought: false,
            },
        ],
        ..Default::default()
    };
    let mut snapshot = state.to_snapshot(false);
    snapshot.entries_offset = 0;
    snapshot.entries_total = 4;
    snapshot.entries = vec![
        AcpEntry::User("first".into()),
        AcpEntry::Assistant {
            text: "done".into(),
            thought: false,
        },
        AcpEntry::User("next".into()),
        AcpEntry::Assistant {
            text: "streaming".into(),
            thought: false,
        },
    ];
    snapshot.phase = DaemonPhase::Thinking;
    snapshot.turn_started_at_ms = Some(50);

    state
        .merge_hosted_snapshot(snapshot)
        .expect("完整宿主快照应能合并");

    assert_eq!(state.entries_total(), 4);
    assert_eq!(state.entries_base(), 2);
    assert!(matches!(
        state.entries().first(),
        Some(AcpEntry::User(text)) if text == "next"
    ));
    assert_eq!(state.entries().len(), 2);
    let (history_len, end) = state.open_turn_range();
    assert_eq!((history_len, end), (2, 4));

    // 下一帧只改开放回合的尾巴，绝对下标仍然接得上。
    let mut tail = state.to_snapshot(false);
    tail.entries_offset = 3;
    tail.entries_total = 4;
    tail.entries = vec![AcpEntry::Assistant {
        text: "streaming more".into(),
        thought: false,
    }];
    tail.phase = DaemonPhase::Thinking;
    tail.turn_started_at_ms = Some(50);
    state
        .merge_hosted_snapshot(tail)
        .expect("落在保留窗口里的增量应能合并");
    assert_eq!(state.entries_base(), 2);
    assert!(matches!(
        state.entries().last(),
        Some(AcpEntry::Assistant { text, .. }) if text == "streaming more"
    ));
}

#[test]
fn hosted_mirror_keeps_protocol_title_when_a_streaming_frame_omits_it() {
    let mut state = AcpSessionState::default();
    let mut snapshot = state.to_snapshot(false);
    snapshot.entries_offset = 0;
    snapshot.entries_total = 2;
    snapshot.entries = vec![
        AcpEntry::User("帮我修 UAT 上的登录失败".into()),
        AcpEntry::Assistant {
            text: "正在看".into(),
            thought: false,
        },
    ];
    snapshot.session_title = Some("UAT 问题修复".into());
    snapshot.phase = DaemonPhase::Thinking;
    state
        .merge_hosted_snapshot(snapshot)
        .expect("带标题的宿主快照应能合并");
    assert_eq!(
        state.resolved_session_title().as_deref(),
        Some("UAT 问题修复")
    );

    let mut tail = state.to_snapshot(false);
    tail.entries_offset = 1;
    tail.entries_total = 2;
    tail.entries = vec![AcpEntry::Assistant {
        text: "正在看日志".into(),
        thought: false,
    }];
    tail.session_title = None;
    tail.phase = DaemonPhase::Thinking;
    state
        .merge_hosted_snapshot(tail)
        .expect("只改正文的流式帧应能合并");
    assert_eq!(
        state.resolved_session_title().as_deref(),
        Some("UAT 问题修复"),
        "流式帧没带标题不能把协议标题盖成空，否则侧栏会落到当前回合的提问"
    );

    let mut renamed = state.to_snapshot(false);
    renamed.session_title = Some("登录失败定位".into());
    state
        .merge_hosted_snapshot(renamed)
        .expect("带新标题的帧应能合并");
    assert_eq!(
        state.resolved_session_title().as_deref(),
        Some("登录失败定位"),
        "新的非空标题仍然要换上"
    );
}

#[test]
fn hosted_mirror_keeps_the_last_turn_when_idle() {
    let mut state = AcpSessionState::default();
    let mut snapshot = state.to_snapshot(false);
    snapshot.phase = DaemonPhase::Idle;
    snapshot.entries_offset = 0;
    snapshot.entries_total = 4;
    snapshot.entries = vec![
        AcpEntry::User("first".into()),
        AcpEntry::Assistant {
            text: "old".into(),
            thought: false,
        },
        AcpEntry::User("latest".into()),
        AcpEntry::Assistant {
            text: "answer".into(),
            thought: false,
        },
    ];
    snapshot.session_title = Some("来自宿主的标题".into());

    state
        .merge_hosted_snapshot(snapshot)
        .expect("空闲会话也应合并");

    assert_eq!(state.entries_total(), 4);
    assert_eq!(state.entries_base(), 2);
    assert!(
        !state.entries().is_empty(),
        "留着上一轮，恢复才知道这不是空会话"
    );
    assert_eq!(
        state.resolved_session_title().as_deref(),
        Some("来自宿主的标题")
    );
    let live = super::live_from_state(&state);
    assert_eq!(live.history_len, Some(4));
    assert!(live.open_turn.is_empty());

    // 快照下标是绝对坐标。用本地长度当终点会把这一截发成空的。
    let snapshot = state.to_snapshot(false);
    assert_eq!(snapshot.entries_offset, 2);
    assert_eq!(snapshot.entries_total, 4);
    assert_eq!(snapshot.entries.len(), 2);
    let tail = state.to_snapshot_since(false, 3);
    assert_eq!(tail.entries_offset, 3);
    assert_eq!(tail.entries_total, 4);
    assert_eq!(tail.entries.len(), 1);
}

/// 死亡宿主没法再要全文。种子只能是父镜像留下的这一截，但绝对长度必须还在，
/// 否则新宿主的第一帧会把父镜像和 GUI 一起截短。重放提交的是从 0 开始的完整投影，
/// 这时前缀下标必须清掉，避免和草稿长度加两次。
#[test]
fn suffix_seed_keeps_absolute_length_until_replay_commits() {
    let mut snapshot = AcpSessionState::default().to_snapshot(false);
    snapshot.entries_offset = 2;
    snapshot.entries_total = 4;
    snapshot.entries = vec![
        AcpEntry::User("latest".into()),
        AcpEntry::Assistant {
            text: "answer".into(),
            thought: false,
        },
    ];

    let mut state = AcpSessionState::from_snapshot(snapshot);
    assert_eq!(state.entries_base(), 2);
    assert_eq!(state.entries_total(), 4);
    let published = state.to_snapshot(false);
    assert_eq!(published.entries_offset, 2);
    assert_eq!(published.entries_total, 4);
    assert_eq!(published.entries.len(), 2);

    apply_event(&mut state, ConversationEvent::HistoryReplayStarted);
    assert_eq!(
        state.entries_total(),
        4,
        "重放完成前发布的仍是后缀，绝对长度不能缩成这一截"
    );
    apply_event(&mut state, ConversationEvent::UserChunk("replayed".into()));
    apply_event(&mut state, ConversationEvent::HistoryReplayFinished);

    assert_eq!(state.entries_base(), 0);
    assert_eq!(state.entries_total(), 1);
    assert!(matches!(
        state.entries().first(),
        Some(AcpEntry::User(text)) if text == "replayed"
    ));
}

/// 重放还没开始就发出的消息，接在后缀后面。不能把这一截当成全文，否则绝对长度会缩短。
#[test]
fn prompt_on_a_suffix_seed_keeps_the_absolute_length() {
    let mut snapshot = AcpSessionState::default().to_snapshot(false);
    snapshot.entries_offset = 2;
    snapshot.entries_total = 4;
    snapshot.entries = vec![
        AcpEntry::User("latest".into()),
        AcpEntry::Assistant {
            text: "answer".into(),
            thought: false,
        },
    ];
    let mut state = AcpSessionState::from_snapshot(snapshot);

    note_prompt_sent(&mut state, "继续".into(), Vec::new());

    assert_eq!(state.entries_base(), 2);
    assert_eq!(state.entries_total(), 5);
    assert!(matches!(
        state.entries().last(),
        Some(AcpEntry::User(text)) if text == "继续"
    ));
}

#[test]
fn failed_replay_of_a_suffix_seed_keeps_the_absolute_length() {
    let mut snapshot = AcpSessionState::default().to_snapshot(false);
    snapshot.entries_offset = 2;
    snapshot.entries_total = 4;
    snapshot.entries = vec![
        AcpEntry::User("latest".into()),
        AcpEntry::Assistant {
            text: "answer".into(),
            thought: false,
        },
    ];
    let mut state = AcpSessionState::from_snapshot(snapshot);

    apply_event(&mut state, ConversationEvent::HistoryReplayStarted);
    apply_event(
        &mut state,
        ConversationEvent::RestoreFailed(crate::acp_conn::ConversationRestoreFailure::Failed(
            "session/load 中断".into(),
        )),
    );

    assert_eq!(state.entries_base(), 2);
    assert_eq!(state.entries_total(), 4);
    assert!(matches!(
        state.entries().first(),
        Some(AcpEntry::User(text)) if text == "latest"
    ));
}

/// 旁观首帧向宿主要前缀时，开放回合可能已经又写进了父镜像。
/// 宿主页只补已经丢掉的前缀，不能把更新的后缀盖回旧文本。
#[test]
fn older_page_fills_the_dropped_prefix_without_replacing_the_fresh_suffix() {
    let mut snapshot = AcpSessionState::default().to_snapshot(false);
    snapshot.phase = DaemonPhase::Idle;
    snapshot.entries_offset = 2;
    snapshot.entries_total = 4;
    snapshot.entries = vec![
        AcpEntry::User("latest".into()),
        AcpEntry::Assistant {
            text: "fresh".into(),
            thought: false,
        },
    ];
    let state = AcpSessionState::from_snapshot(snapshot);

    let mut page = state.to_snapshot(false);
    page.phase = DaemonPhase::Thinking;
    page.entries_offset = 0;
    page.entries_total = 4;
    page.entries = vec![
        AcpEntry::User("first".into()),
        AcpEntry::Assistant {
            text: "old".into(),
            thought: false,
        },
        AcpEntry::User("latest".into()),
        AcpEntry::Assistant {
            text: "stale".into(),
            thought: false,
        },
    ];

    let watched = state.snapshot_with_older_page(0, Some(&page));
    assert_eq!(watched.phase, DaemonPhase::Idle);
    assert_eq!(watched.entries_offset, 0);
    assert_eq!(watched.entries_total, 4);
    assert_eq!(watched.entries.len(), 4);
    assert!(matches!(
        watched.entries.first(),
        Some(AcpEntry::User(text)) if text == "first"
    ));
    assert!(matches!(
        watched.entries.last(),
        Some(AcpEntry::Assistant { text, .. }) if text == "fresh"
    ));

    page.entries_total = 5;
    let fallback = state.snapshot_with_older_page(0, Some(&page));
    assert_eq!(fallback.entries_offset, 2);
    assert_eq!(fallback.entries.len(), 2);
    assert!(matches!(
        fallback.entries.last(),
        Some(AcpEntry::Assistant { text, .. }) if text == "fresh"
    ));
}

#[test]
fn hosted_mirror_stores_runtime_debug_ledger_not_payloads() {
    let mut state = AcpSessionState::default();
    let mut snapshot = state.to_snapshot(false);
    snapshot.entries_total = snapshot.entries.len();
    snapshot.runtime_debug = Some(RuntimeDebug {
        version: 3,
        source: "pi".into(),
        system_prompt: Some("secret system".into()),
        tools: vec![RuntimeDebugTool {
            name: "bash".into(),
            ..RuntimeDebugTool::default()
        }],
        model_calls: vec![RuntimeDebugModelCall {
            sequence: 7,
            pi_context: serde_json::json!({ "messages": ["huge"] }),
            payload: serde_json::json!({ "input": "huge" }),
            response: Some(serde_json::json!({ "output": "huge" })),
            request_config: RuntimeDebugRequestConfig {
                system_prompt: "secret".into(),
                tools: vec![RuntimeDebugTool {
                    name: "bash".into(),
                    ..RuntimeDebugTool::default()
                }],
            },
            ..RuntimeDebugModelCall::default()
        }],
        compactions: vec![RuntimeDebugCompaction {
            sequence: 1,
            status: "done".into(),
            reason: "auto".into(),
            summary: Some("short".into()),
            source_messages: vec![RuntimeDebugCompactionMessage {
                segment: "s".into(),
                role: "user".into(),
                preview: "full text".into(),
                truncated: false,
            }],
            ..RuntimeDebugCompaction::default()
        }],
        ..RuntimeDebug::default()
    });

    let merged = state
        .merge_hosted_snapshot(snapshot)
        .expect("带调试体的快照应能合并");
    let full = merged
        .runtime_debug
        .expect("调用方还要把完整调试体写进这一帧");
    assert_eq!(full.model_calls[0].payload["input"], "huge");
    assert!(state.runtime_debug.system_prompt.is_none());
    assert!(state.runtime_debug.tools.is_empty());
    assert!(state.runtime_debug.model_calls[0].pi_context.is_null());
    assert!(state.runtime_debug.model_calls[0].payload.is_null());
    assert!(state.runtime_debug.model_calls[0].response.is_none());
    assert!(
        state.runtime_debug.model_calls[0]
            .request_config
            .system_prompt
            .is_empty()
    );
    assert!(
        state.runtime_debug.model_calls[0]
            .request_config
            .tools
            .is_empty()
    );
    assert_eq!(state.runtime_debug.model_calls[0].sequence, 7);
    assert!(
        state.runtime_debug.compactions[0]
            .source_messages
            .is_empty()
    );
    assert_eq!(
        state.runtime_debug.compactions[0].source_messages_omitted,
        1
    );
    assert_eq!(
        state.runtime_debug.compactions[0].summary.as_deref(),
        Some("short")
    );
}

#[test]
fn rewind_truncates_projection_and_adopts_the_new_provider_identity() {
    let mut state = fresh_state();
    // 三轮对话，回退到第 2 条用户消息（下标 2）之后全部丢弃。
    state.entries.push(AcpEntry::User("one".into()));
    state.entries.push(AcpEntry::Assistant {
        text: "a1".into(),
        thought: false,
    });
    state.entries.push(AcpEntry::User("two".into()));
    state.entries.push(AcpEntry::Assistant {
        text: "a2".into(),
        thought: false,
    });
    state.entries.push(AcpEntry::User("three".into()));
    state.entries.push(AcpEntry::Assistant {
        text: "a3".into(),
        thought: false,
    });
    state.queued_steering.push("排队中".into());
    state.queued_follow_up.push("后续".into());
    state.turn_timings.push(TurnTiming {
        user_index: 4,
        started_at_ms: 1,
        ended_at_ms: Some(2),
        outcome: None,
    });
    state.turn_timings.push(TurnTiming {
        user_index: 0,
        started_at_ms: 3,
        ended_at_ms: None,
        outcome: None,
    });
    state.completed_unread = true;
    state.completed_delivery_id = Some("delivery-9".into());
    state.acp_session_id = Some("old-branch".into());
    state.history_session_id = Some("old-branch".into());

    let outcome = apply_event(
        &mut state,
        ConversationEvent::Rewound {
            truncate_from: 2,
            then: crate::acp_conn::AfterRewind::RestoreComposer,
        },
    );

    assert_eq!(state.entries.len(), 2);
    assert!(matches!(
        &state.entries[1],
        AcpEntry::Assistant { text, .. } if text == "a1"
    ));
    assert!(state.queued_steering.is_empty());
    assert!(state.queued_follow_up.is_empty());
    assert!(state.turn_timings.iter().all(|t| t.user_index < 2));
    assert!(!state.completed_unread);
    assert_eq!(state.completed_delivery_id, None);
    // 截断是“变短”，必须走 offset=0 的全量快照广播。
    assert_eq!(outcome.entries_offset, Some(0));
    assert!(outcome.should_persist);

    // fork 之后 provider 侧换了新 session 文件，旧 id 必须被覆盖，
    // 否则重连会把被丢弃的旧分支恢复出来。
    state.history_abandoned = true;
    apply_event(
        &mut state,
        ConversationEvent::ProviderSessionIdChanged(
            agent_client_protocol::v1::schema::SessionId::from("new-branch"),
        ),
    );
    assert_eq!(state.acp_session_id.as_deref(), Some("new-branch"));
    assert_eq!(state.history_session_id.as_deref(), Some("new-branch"));
    assert!(!state.history_abandoned);

    // 游标越界（极端时序下投影还没追上）不能把会话清空。
    let outcome = apply_event(
        &mut state,
        ConversationEvent::Rewound {
            truncate_from: 99,
            then: crate::acp_conn::AfterRewind::RestoreComposer,
        },
    );
    assert_eq!(state.entries.len(), 2);
    assert_eq!(outcome.entries_offset, None);
}

#[test]
fn session_controls_rewind_flag_reaches_the_snapshot() {
    let mut state = fresh_state();
    assert!(!state.supports_rewind);
    apply_event(
        &mut state,
        ConversationEvent::SessionControls {
            compaction: false,
            native_queue: false,
            rewind: true,
        },
    );
    assert!(state.supports_rewind);
    let snap = state.to_snapshot(false);
    assert!(snap.supports_rewind);
    // round-trip：老 daemon 的缺省值是 false，新快照往返必须保住 true。
    let wire = crate::acp_session::ConversationSnapshotDe::from(snap);
    assert!(wire.supports_rewind);
}

/// 认识的动作照常解析，wire 形状不能因为加了兜底而改变。
#[test]
fn known_actions_still_parse() {
    let action = crate::acp_session::parse_user_action(serde_json::json!("RefreshModels"))
        .expect("本版认识 RefreshModels");
    assert!(matches!(
        action,
        crate::acp_session::AcpUserAction::RefreshModels
    ));

    let action = crate::acp_session::parse_user_action(serde_json::json!({
        "SetSessionTitle": { "title": "x" }
    }))
    .expect("带数据的变体也要照常解析");
    assert!(matches!(
        action,
        crate::acp_session::AcpUserAction::SetSessionTitle { .. }
    ));
}

/// 旧 daemon 收到新客户端的动作：要能认出是版本落后，而不是报一句看不懂的
/// 「无效动作」。这正是 `RefreshModels` 这类新增变体的处境。
#[test]
fn an_action_from_a_newer_peer_is_reported_as_a_version_gap() {
    let unknown = crate::acp_session::parse_user_action(serde_json::json!("SomeFutureAction"))
        .expect_err("本版不该认识未来的动作");

    assert!(unknown.newer_peer);
    assert_eq!(unknown.name.as_deref(), Some("SomeFutureAction"));
    assert!(unknown.message().contains("older than the client"));
}

#[test]
fn a_newer_peer_action_with_payload_is_also_detected() {
    let unknown = crate::acp_session::parse_user_action(serde_json::json!({
        "SomeFutureAction": { "whatever": 1 }
    }))
    .expect_err("本版不该认识未来的动作");

    assert!(unknown.newer_peer);
    assert_eq!(unknown.name.as_deref(), Some("SomeFutureAction"));
}

/// 认识的动作但负载不对，是真的坏消息，不能甩锅给版本差异。
#[test]
fn a_malformed_payload_is_not_blamed_on_the_peer_version() {
    let unknown = crate::acp_session::parse_user_action(serde_json::json!({
        "SetSessionTitle": { "title": 42 }
    }))
    .expect_err("标题不是字符串，解析必须失败");

    assert!(!unknown.newer_peer);
    assert_eq!(unknown.name.as_deref(), Some("SetSessionTitle"));
    assert!(!unknown.message().contains("older than the client"));
}

#[test]
fn garbage_has_no_action_name() {
    let unknown = crate::acp_session::parse_user_action(serde_json::json!([1, 2, 3]))
        .expect_err("数组不是动作");

    assert_eq!(unknown.name, None);
    assert!(!unknown.newer_peer);
}

/// 撤回要把 `note_prompt_sent` 留下的回合痕迹一起收走：条目、计时、等回声窗口。
/// 只收掉条目会让 `turn_timings` 指向不存在的下标，按下标取正文的地方全部错位。
#[test]
fn undo_prompt_sent_rolls_back_the_turn_it_opened() {
    let mut state = AcpSessionState::default();
    state.phase = DaemonPhase::Idle;
    let image = crate::acp_chat::AcpImage::new("image/png", "aGk=");
    crate::acp_session::begin_turn(
        &mut state,
        TurnInput::User {
            text: "发出去了".to_string(),
            images: vec![image.clone()],
        },
        Some("delivery-1".to_string()),
    );
    assert_eq!(state.entries().len(), 1);

    let (text, images) =
        crate::acp_session::undo_prompt_sent(&mut state).expect("刚写下的那条必须可撤回");

    assert_eq!(text, "发出去了");
    assert_eq!(images, vec![image]);
    assert!(state.entries().is_empty());
    assert!(state.turn_timings.is_empty());
    assert_eq!(state.turn_seq, 0);
    assert!(!state.awaiting_user_echo);
    assert!(state.turn_started_at_ms.is_none());
    assert!(state.active_delivery_id.is_none());
    assert!(matches!(state.phase, DaemonPhase::Idle));
}

/// 正文已经长进来了就不能再撤：那条用户消息不再是最后一条，删它会错位。
#[test]
fn undo_prompt_sent_refuses_once_the_answer_started() {
    let mut state = AcpSessionState::default();
    crate::acp_session::note_prompt_sent(&mut state, "发出去了".to_string(), Vec::new());
    crate::acp_session::apply_event(
        &mut state,
        crate::acp_conn::ConversationEvent::AgentChunk {
            text: "开始回答".to_string(),
            thought: false,
            parent_id: None,
        },
    );

    assert!(crate::acp_session::undo_prompt_sent(&mut state).is_none());
    assert_eq!(state.entries().len(), 2);
}

/// 上一轮已经收尾的用户消息是历史，不是「还没送出去的那条」，一律不动。
#[test]
fn undo_prompt_sent_refuses_a_finished_turn() {
    let mut state = AcpSessionState::default();
    crate::acp_session::note_prompt_sent(&mut state, "上一轮".to_string(), Vec::new());
    crate::acp_session::apply_event(
        &mut state,
        crate::acp_conn::ConversationEvent::TurnEnded(
            agent_client_protocol::v1::schema::StopReason::EndTurn,
        ),
    );

    assert!(crate::acp_session::undo_prompt_sent(&mut state).is_none());
    assert_eq!(state.entries().len(), 1);
}

/// 挂起裁掉已提交前缀后（`entries_base > 0`），新回合计时必须记绝对下标，撤回也按绝对下标对齐。
#[test]
fn turn_timing_uses_global_index_when_entries_base_is_nonzero() {
    let mut state = AcpSessionState::default();
    state.phase = DaemonPhase::Idle;
    state.entries_mut().extend([
        AcpEntry::User("第一问".into()),
        AcpEntry::Assistant {
            text: "第一答".into(),
            thought: false,
        },
        AcpEntry::User("第二问".into()),
        AcpEntry::Assistant {
            text: "第二答".into(),
            thought: false,
        },
    ]);
    state.trim_to_current_turn();
    assert_eq!(state.entries_base(), 2);
    assert_eq!(state.entries().len(), 2);

    crate::acp_session::note_prompt_sent(&mut state, "第三问".into(), Vec::new());
    assert_eq!(state.turn_timings.last().map(|t| t.user_index), Some(4));

    let (text, _) =
        crate::acp_session::undo_prompt_sent(&mut state).expect("刚写下的第三问必须可撤回");
    assert_eq!(text, "第三问");
    assert!(state.turn_timings.is_empty());
}

fn memory_change(
    layer: crate::control_api::AgentMemoryLayer,
    file: &str,
    created: bool,
    pending: Option<&str>,
) -> MemoryChangeView {
    MemoryChangeView {
        layer,
        file_name: file.into(),
        name: file.trim_end_matches(".md").into(),
        description: String::new(),
        created,
        pending_reason: pending.map(str::to_string),
        body: "正文".into(),
    }
}

#[test]
fn memory_writes_in_a_turn_share_one_card_row_per_file_and_keep_created() {
    use crate::control_api::AgentMemoryLayer::{Agent, User};
    let mut state = fresh_state();
    note_memory_write(&mut state, "a1", memory_change(Agent, "x.md", true, Some("外部内容")));
    let first_id = state.memory_changes.as_ref().unwrap().id;
    // 同一轮里又改了一次：仍是一行，「新建」保留，状态取最新。
    note_memory_write(&mut state, "a1", memory_change(Agent, "x.md", false, None));
    note_memory_write(&mut state, "a1", memory_change(User, "x.md", false, None));
    let changes = state.memory_changes.as_ref().unwrap();
    assert!(changes.id > first_id, "新写入要换更大的 id，关掉的卡片才会重新出现");
    assert_eq!(changes.agent_id, "a1");
    assert_eq!(changes.entries.len(), 2, "两层同名是两条记忆");
    assert!(changes.entries[0].created);
    assert_eq!(changes.entries[0].pending_reason, None);
    assert!(!changes.entries[1].created);

    assert_eq!(state.to_snapshot(false).memory_changes.as_ref(), Some(changes));
    // 流式正文帧不带信封，卡片不跟着来回拷。
    let total = state.entries_total();
    let body_only = state.to_snapshot_range_selective(false, 0, total, false, false, false);
    assert_eq!(body_only.memory_changes, None);
    // 快照恢复（交接、重连）后卡片还在。
    let restored = AcpSessionState::from_snapshot(state.to_snapshot(false));
    assert_eq!(restored.memory_changes.as_ref(), Some(changes));
}

#[test]
fn resolved_memory_leaves_the_card_without_reshowing_it() {
    use crate::control_api::AgentMemoryLayer::{Agent, User};
    let mut state = fresh_state();
    note_memory_write(
        &mut state,
        "a1",
        memory_change(Agent, "x.md", true, Some("外部内容")),
    );
    note_memory_write(
        &mut state,
        "a1",
        memory_change(User, "u.md", true, Some("外部内容")),
    );
    note_memory_write(
        &mut state,
        "a1",
        memory_change(Agent, "seen.md", true, None),
    );
    let id = state.memory_changes.as_ref().unwrap().id;

    // 别的智能体自己的层同名文件不相干；用户全局层谁的卡片上有都同步。
    assert!(!resolve_memory_change(
        &mut state,
        "a2",
        Agent,
        "x.md",
        MemoryResolution::Approved
    ));
    assert!(resolve_memory_change(
        &mut state,
        "a2",
        User,
        "U.md",
        MemoryResolution::Approved
    ));
    // 采纳了就办完了，那一行离开卡片；再采纳一次没东西可变。
    assert!(resolve_memory_change(
        &mut state,
        "a1",
        Agent,
        "x.md",
        MemoryResolution::Approved
    ));
    assert!(!resolve_memory_change(
        &mut state,
        "a1",
        Agent,
        "x.md",
        MemoryResolution::Approved
    ));
    // 已经生效的不用采纳，留着当告知。
    assert!(!resolve_memory_change(
        &mut state,
        "a1",
        Agent,
        "seen.md",
        MemoryResolution::Approved
    ));
    let changes = state.memory_changes.as_ref().unwrap();
    assert_eq!(changes.id, id, "处理不换 id");
    let left: Vec<_> = changes
        .entries
        .iter()
        .map(|entry| entry.file_name.as_str())
        .collect();
    assert_eq!(left, vec!["seen.md"]);

    assert!(resolve_memory_change(
        &mut state,
        "a1",
        Agent,
        "seen.md",
        MemoryResolution::Deleted
    ));
    assert_eq!(state.memory_changes, None, "行都没了卡片就收起");
}

#[test]
fn approving_the_only_pending_memory_closes_the_card() {
    use crate::control_api::AgentMemoryLayer::Agent;
    let mut state = fresh_state();
    note_memory_write(
        &mut state,
        "a1",
        memory_change(Agent, "x.md", true, Some("外部内容")),
    );
    assert!(resolve_memory_change(
        &mut state,
        "a1",
        Agent,
        "x.md",
        MemoryResolution::Approved
    ));
    assert_eq!(state.memory_changes, None);
}

#[test]
fn a_new_prompt_clears_the_memory_card() {
    use crate::control_api::AgentMemoryLayer::Agent;
    let mut state = fresh_state();
    note_memory_write(&mut state, "a1", memory_change(Agent, "x.md", true, None));
    note_prompt_sent(&mut state, "下一轮".into(), Vec::new());
    assert_eq!(state.memory_changes, None);
}

#[test]
fn a_letter_starting_a_turn_records_task_note_instead_of_user_bubble() {
    let mut state = fresh_state();
    let delivery = crate::acp_session::PeerDelivery {
        id: "pm-112233445566".into(),
        source_session_id: "acp-from".into(),
        source_title: "主控".into(),
        kind: crate::acp_session::PeerMessageKind::Task,
        hops: 7,
        reply_to: None,
        text: "实现刷新逻辑".into(),
    };
    begin_turn(
        &mut state,
        TurnInput::Peer(delivery.clone()),
        Some(delivery.id.clone()),
    );
    assert_eq!(state.entries().len(), 1);
    match &state.entries()[0] {
        AcpEntry::TaskNote(note) => {
            assert_eq!(note.kind, crate::acp_chat::TaskNoteKind::PeerMessage);
            assert_eq!(note.id, "pm-112233445566");
            assert_eq!(note.output_tail, "实现刷新逻辑");
            assert_eq!(note.peer.as_ref().unwrap().source_session_id, "acp-from");
        }
        other => panic!("expected TaskNote, got {other:?}"),
    }
    assert_eq!(state.active_delivery_id.as_deref(), Some("pm-112233445566"));
    assert_eq!(state.phase, DaemonPhase::Thinking);
}

/// Pi 把别的对话的信写成自定义消息，`message_end` 时驱动报这个事件。
fn pi_letter(id: &str, kind: crate::acp_session::PeerMessageKind, hops: u32) -> ConversationEvent {
    ConversationEvent::PeerMessage(crate::acp_session::PeerDelivery {
        id: id.into(),
        source_session_id: "acp-peer".into(),
        source_title: "对方".into(),
        kind,
        hops,
        reply_to: None,
        text: "正文".into(),
    })
}

/// 跳数跟着回合的输入走：来信开的一轮取信上的数，上一条链剩多少不管；一轮里后来插进来的
/// 信只往下压；用户说话给满。
#[test]
fn peer_hops_follow_the_input_of_each_turn() {
    use crate::acp_session::PeerMessageKind;
    let mut s = fresh_state();
    assert_eq!(s.peer_hops(), PEER_INITIAL_HOPS);

    // 上一条链快用完时来的信开了一轮。
    apply_event(&mut s, ConversationEvent::ProviderTurnStarted);
    apply_event(&mut s, pi_letter("pm-old", PeerMessageKind::Message, 1));
    assert_eq!(s.peer_hops(), 1);
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));

    // 新链的信开的一轮不被旧链卡住。
    apply_event(&mut s, ConversationEvent::ProviderTurnStarted);
    apply_event(&mut s, pi_letter("pm-new", PeerMessageKind::Task, 6));
    assert_eq!(s.peer_hops(), 6);
    // 同一轮里插进来的信只能往下压，剩得多的也不能把预算刷回去。
    apply_event(&mut s, pi_letter("pm-more", PeerMessageKind::Message, 7));
    assert_eq!(s.peer_hops(), 6);
    apply_event(&mut s, pi_letter("pm-less", PeerMessageKind::Message, 3));
    assert_eq!(s.peer_hops(), 3);
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));

    // 用户说话给满；之后插进来的信照样往下压。
    note_prompt_sent(&mut s, "继续".into(), Vec::new());
    assert_eq!(s.peer_hops(), PEER_INITIAL_HOPS);
    apply_event(&mut s, pi_letter("pm-mid", PeerMessageKind::Message, 4));
    assert_eq!(s.peer_hops(), 4);
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));

    // 非 Pi：来信直接开一轮。
    let delivery = |kind, hops| crate::acp_session::PeerDelivery {
        id: format!("pm-non-pi-{hops}"),
        source_session_id: "acp-peer".into(),
        source_title: "对方".into(),
        kind,
        hops,
        reply_to: None,
        text: "正文".into(),
    };
    let letter = delivery(PeerMessageKind::Message, 5);
    let id = letter.id.clone();
    begin_turn(&mut s, TurnInput::Peer(letter), Some(id));
    assert_eq!(s.peer_hops(), 5);
}

/// 没有新因果来源的一轮（后台任务、子智能体交回结果）沿用上一轮剩的；退信和别的信一样带着
/// 原信剩的跳数；用户插话、Pi 排着的后续消息进了模型才算用户说话，还在队列里的不算。
#[test]
fn peer_hops_carry_over_without_a_new_source_and_refill_once_the_user_input_is_read() {
    use crate::acp_session::PeerMessageKind;
    let mut s = fresh_state();
    apply_event(&mut s, ConversationEvent::ProviderTurnStarted);
    apply_event(&mut s, pi_letter("pm-1", PeerMessageKind::Message, 2));
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));

    // 后台任务结束，Pi 自己起了一轮。
    apply_event(&mut s, ConversationEvent::ProviderTurnStarted);
    assert_eq!(s.peer_hops(), 2);
    // 这一轮发出去一封（带 1 跳）没送到：退信带回 1 跳，因为它再发就只能带 0 跳。
    apply_event(&mut s, pi_letter("pm-0-bounce", PeerMessageKind::Bounce, 1));
    assert_eq!(s.peer_hops(), 1);

    // 用户插话：进了 Pi 的 steering 队列还不算，被模型读到才算。
    queue_mid_turn_input(&mut s, "先停一下".into(), Vec::new());
    apply_event(
        &mut s,
        ConversationEvent::PromptQueue {
            steering: vec!["先停一下".into()],
            follow_up: Vec::new(),
        },
    );
    assert_eq!(s.peer_hops(), 1);
    apply_event(
        &mut s,
        ConversationEvent::PromptQueue {
            steering: Vec::new(),
            follow_up: Vec::new(),
        },
    );
    assert_eq!(s.peer_hops(), PEER_INITIAL_HOPS);

    // Pi 自己排着的后续消息同理。
    apply_event(&mut s, pi_letter("pm-2", PeerMessageKind::Message, 1));
    apply_event(
        &mut s,
        ConversationEvent::PromptQueue {
            steering: Vec::new(),
            follow_up: vec!["然后总结".into()],
        },
    );
    assert_eq!(s.peer_hops(), 1);
    apply_event(
        &mut s,
        ConversationEvent::PromptQueue {
            steering: Vec::new(),
            follow_up: Vec::new(),
        },
    );
    assert_eq!(s.peer_hops(), PEER_INITIAL_HOPS);
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));

    // 非 Pi：退信开的一轮取退信带回的跳数。
    let bounce = crate::acp_session::PeerDelivery {
        id: "pm-4-bounce".into(),
        source_session_id: "acp-peer".into(),
        source_title: "对方".into(),
        kind: PeerMessageKind::Bounce,
        hops: 5,
        reply_to: Some("pm-4".into()),
        text: "没送到".into(),
    };
    begin_turn(&mut s, TurnInput::Peer(bounce), Some("pm-4-bounce".into()));
    assert_eq!(s.peer_hops(), 5);
}

/// 重放历史里的信是早就处理过的，不能拿来重算这一轮的跳数。
#[test]
fn replayed_peer_messages_leave_the_hops_alone() {
    use crate::acp_session::PeerMessageKind;
    let mut s = fresh_state();
    apply_event(&mut s, ConversationEvent::HistoryReplayStarted);
    apply_event(&mut s, pi_letter("pm-old", PeerMessageKind::Message, 0));
    apply_event(&mut s, ConversationEvent::HistoryReplayFinished);
    assert_eq!(s.peer_hops(), PEER_INITIAL_HOPS);
}

#[test]
fn history_replay_converts_peer_message_user_chunks_into_task_note() {
    let mut state = fresh_state();
    let delivery = crate::acp_session::PeerDelivery {
        id: "pm-aabbccddeeff".into(),
        source_session_id: "acp-claude".into(),
        source_title: "Claude".into(),
        kind: crate::acp_session::PeerMessageKind::Task,
        hops: 6,
        reply_to: None,
        text: "跑一下测试".into(),
    };
    let text = crate::acp_chat::format_peer_message_text(
        &delivery,
        Some("Claude Code"),
        crate::acp_chat::PeerReplyChannel::Tool,
    );
    let mid = text
        .char_indices()
        .nth(text.chars().count() / 2)
        .expect("non-empty envelope")
        .0;
    let (head, tail) = text.split_at(mid);
    apply_event(&mut state, ConversationEvent::HistoryReplayStarted);
    apply_event(&mut state, ConversationEvent::UserChunk(head.to_string()));
    apply_event(&mut state, ConversationEvent::UserChunk(tail.to_string()));
    apply_event(&mut state, ConversationEvent::HistoryReplayFinished);
    assert_eq!(state.entries().len(), 1);
    match &state.entries()[0] {
        AcpEntry::TaskNote(note) => {
            assert_eq!(note.kind, crate::acp_chat::TaskNoteKind::PeerMessage);
            assert_eq!(note.id, "pm-aabbccddeeff");
            assert_eq!(note.output_tail, "跑一下测试");
            assert_eq!(note.peer.as_ref().unwrap().source_session_id, "acp-claude");
        }
        other => panic!("expected TaskNote after replay, got {other:?}"),
    }
}

#[test]
fn mcp_session_send_tool_call_attaches_peer_send_projection() {
    use agent_client_protocol::v1::schema::{ToolCall, ToolCallId, ToolCallStatus};
    let mut state = fresh_state();
    let mut tc = ToolCall::new(ToolCallId::new("call-1"), "mcp__smelt-peers__session_send");
    tc.status = ToolCallStatus::InProgress;
    tc.raw_input = Some(serde_json::json!({
        "to": "acp-codex",
        "text": "请帮我实现这个接口",
        "kind": "task"
    }));
    apply_event(&mut state, ConversationEvent::ToolCall(tc));
    match &state.entries()[0] {
        AcpEntry::ToolCall { peer, .. } => {
            let send = peer.as_ref().expect("MCP session_send should populate peer");
            assert_eq!(send.to_id, "acp-codex");
            assert_eq!(send.kind, crate::acp_session::PeerMessageKind::Task);
            assert_eq!(send.text, "请帮我实现这个接口");
        }
        other => panic!("expected ToolCall, got {other:?}"),
    }
}

/// 回合刚结束时回车：宿主以为还在跑，挂成插话；Pi 其实空了，直接开了新一轮。
/// 输入框上方那条要撤掉，按新回合只写一个气泡，之后的队列快照也不能再补一个。
#[test]
fn a_steer_pi_started_as_a_new_turn_moves_from_the_queue_to_one_bubble() {
    let mut state = fresh_state();
    state.phase = DaemonPhase::Thinking;
    queue_mid_turn_input(&mut state, "补一句".into(), Vec::new());
    let turn_seq = state.turn_seq;

    apply_event(
        &mut state,
        ConversationEvent::QueuedInputSettled {
            lane: crate::acp_conn::InputLane::Steering,
            text: "补一句".into(),
            images: Vec::new(),
            outcome: crate::acp_conn::QueuedInputOutcome::StartedTurn,
        },
    );
    apply_event(
        &mut state,
        ConversationEvent::PromptQueue {
            steering: Vec::new(),
            follow_up: Vec::new(),
        },
    );

    assert!(state.queued_steering.is_empty());
    assert_eq!(state.turn_seq, turn_seq + 1);
    let bubbles = state
        .entries()
        .iter()
        .filter(|entry| matches!(entry, AcpEntry::User(text) if text == "补一句"))
        .count();
    assert_eq!(bubbles, 1);
}

/// 排队的后续消息被 Pi 直接开成新一轮：回执先把它撤出队列，之后的队列快照不能再当成
/// 被吃掉补一个气泡。
#[test]
fn a_follow_up_pi_started_as_a_new_turn_leaves_one_bubble() {
    let mut state = fresh_state();
    state.phase = DaemonPhase::Thinking;
    apply_event(
        &mut state,
        ConversationEvent::PromptQueue {
            steering: Vec::new(),
            follow_up: vec!["做完再总结".into()],
        },
    );

    apply_event(
        &mut state,
        ConversationEvent::QueuedInputSettled {
            lane: crate::acp_conn::InputLane::FollowUp,
            text: "做完再总结".into(),
            images: Vec::new(),
            outcome: crate::acp_conn::QueuedInputOutcome::StartedTurn,
        },
    );
    apply_event(
        &mut state,
        ConversationEvent::PromptQueue {
            steering: Vec::new(),
            follow_up: Vec::new(),
        },
    );

    let bubbles = state
        .entries()
        .iter()
        .filter(|entry| matches!(entry, AcpEntry::User(text) if text == "做完再总结"))
        .count();
    assert_eq!(bubbles, 1);
}

#[test]
fn a_rejected_steer_returns_to_the_composer_without_a_bubble() {
    let mut state = fresh_state();
    queue_mid_turn_input(&mut state, "没登录".into(), Vec::new());

    apply_event(
        &mut state,
        ConversationEvent::QueuedInputSettled {
            lane: crate::acp_conn::InputLane::Steering,
            text: "没登录".into(),
            images: Vec::new(),
            outcome: crate::acp_conn::QueuedInputOutcome::Rejected("No API key".into()),
        },
    );

    assert!(state.queued_steering.is_empty());
    assert_eq!(state.composer_restore_texts, ["没登录"]);
    assert!(state.entries().is_empty());
}

// ---- 回合外的卡片：会话恢复出来的提问、后台来的审批。不会有 TurnEnded 来收尾。 ----

fn restored_question_state() -> AcpSessionState {
    let raw_input = serde_json::json!({
        "questions": [{"question": "Choose", "options": [{"label": "A"}, {"label": "B"}]}]
    });
    let mut state = fresh_state();
    state.replaying_history = true;
    state.entries.push(AcpEntry::User("问我".into()));
    state.entries.push(AcpEntry::ToolCall {
        id: "ask-1".into(),
        title: "AskUserQuestion".into(),
        kind: ToolKind::Other,
        status: ToolCallStatus::Pending,
        output: Vec::new(),
        children: Vec::new(),
        subagents: Vec::new(),
        peer: None,
        asked: None,
    });
    state.elicitation = recovered_elicitation("Choose", Some(&raw_input), "ask-1");
    state.phase = DaemonPhase::WaitingForUser;
    state.commit_replay();
    assert!(state.elicitation.is_some());
    assert_eq!(state.phase, DaemonPhase::WaitingForUser);
    assert_eq!(state.turn_started_at_ms, None);
    state
}

fn idle_state() -> AcpSessionState {
    let mut state = fresh_state();
    state.phase = DaemonPhase::Idle;
    state
}

/// 恢复出来的提问什么都没选就点「提交」：没有答案可发，卡片留着让用户接着答。
#[test]
fn submitting_an_unanswered_restored_question_keeps_the_card() {
    let mut state = restored_question_state();
    assert_eq!(recovered_elicitation_answer(&state), None);
    submit_elicitation(&mut state);
    assert!(state.elicitation.is_some());
    assert_eq!(state.phase, DaemonPhase::WaitingForUser);
}

#[test]
fn stopping_with_a_restored_question_returns_to_idle() {
    let mut state = restored_question_state();
    note_cancel_requested(&mut state);
    assert!(state.elicitation.is_none());
    assert_eq!(state.phase, DaemonPhase::Idle);
}

#[test]
fn answering_an_out_of_turn_approval_returns_to_idle() {
    let mut state = idle_state();
    apply_event(&mut state, late_permission_event("bg-1"));
    assert_eq!(state.phase, DaemonPhase::AwaitingApproval);
    select_permission(&mut state, "bg-1", "allow");
    assert!(state.permissions.is_empty());
    assert_eq!(state.phase, DaemonPhase::Idle);
}

#[test]
fn skipping_an_out_of_turn_question_returns_to_idle() {
    let mut state = idle_state();
    apply_event(
        &mut state,
        ConversationEvent::Elicitation {
            message: "后台的提问".into(),
            fields: Vec::new(),
            responder: ElicitationResponder::external(|_| {}),
            raw_request_line: None,
        },
    );
    assert_eq!(state.phase, DaemonPhase::WaitingForUser);
    dismiss_elicitation(&mut state);
    assert_eq!(state.phase, DaemonPhase::Idle);
}

/// 停掉回合外的审批只是收卡片。之后再来一张回合外的审批，照样要显示出来。
#[test]
fn stopping_an_out_of_turn_approval_returns_to_idle_and_keeps_later_ones() {
    let mut state = idle_state();
    apply_event(&mut state, late_permission_event("bg-1"));
    note_cancel_requested(&mut state);
    assert!(state.permissions.is_empty());
    assert_eq!(state.phase, DaemonPhase::Idle);

    apply_event(&mut state, late_permission_event("bg-2"));
    assert_eq!(
        state.permissions.len(),
        1,
        "下一张审批被当成取消后的迟到请求丢掉了"
    );
    assert_eq!(state.phase, DaemonPhase::AwaitingApproval);
}

// ---- 几张提问卡同时来（后台任务随时会问）：一张张答，后来的不顶掉先来的 ----

type Answer = std::sync::Arc<std::sync::Mutex<Option<bool>>>;

/// 一道文本题。回执记下是答了（`Some(true)`）还是取消了（`Some(false)`）。
fn question(message: &str) -> (ConversationEvent, Answer) {
    let answer = Answer::default();
    let seen = std::sync::Arc::clone(&answer);
    let event = ConversationEvent::Elicitation {
        message: message.into(),
        fields: vec![ElicitField {
            key: "a".into(),
            title: message.into(),
            required: true,
            kind: ElicitFieldKind::Text { secret: false },
            allow_custom_input: false,
        }],
        responder: ElicitationResponder::external(move |content| {
            *seen.lock().unwrap() = Some(content.is_some());
        }),
        raw_request_line: None,
    };
    (event, answer)
}

fn answered(answer: &Answer) -> Option<bool> {
    *answer.lock().unwrap()
}

fn shown_question(state: &AcpSessionState) -> Option<&str> {
    state.elicitation.as_ref().map(|card| card.message.as_str())
}

#[test]
fn a_second_question_waits_behind_the_first() {
    let mut state = fresh_state();
    note_prompt_sent(&mut state, "问两个问题".into(), Vec::new());
    let (first, first_answer) = question("第一题");
    let (second, second_answer) = question("第二题");
    apply_event(&mut state, first);
    apply_event(&mut state, second);
    assert_eq!(
        answered(&first_answer),
        None,
        "第一题在用户作答前被回了取消"
    );
    assert_eq!(shown_question(&state), Some("第一题"));

    set_elicitation_text(&mut state, 0, "甲".into());
    submit_elicitation(&mut state);
    assert_eq!(answered(&first_answer), Some(true));
    assert_eq!(shown_question(&state), Some("第二题"));
    assert_eq!(state.phase, DaemonPhase::WaitingForUser);

    dismiss_elicitation(&mut state);
    assert_eq!(answered(&second_answer), Some(false));
    assert_eq!(shown_question(&state), None);
    assert_eq!(state.phase, DaemonPhase::Thinking);
}

#[test]
fn stopping_cancels_the_waiting_questions_too() {
    let mut state = fresh_state();
    note_prompt_sent(&mut state, "问两个问题".into(), Vec::new());
    let (first, first_answer) = question("第一题");
    let (second, second_answer) = question("第二题");
    apply_event(&mut state, first);
    apply_event(&mut state, second);

    note_cancel_requested(&mut state);
    assert_eq!(answered(&first_answer), Some(false));
    assert_eq!(answered(&second_answer), Some(false));
    assert_eq!(shown_question(&state), None);
}

#[test]
fn turn_timings_record_and_preserve_per_turn_outcome() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "/compact".into(), Vec::new());
    note_cancel_requested(&mut s);
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::Cancelled));
    assert_eq!(s.turn_timings[0].outcome, Some(AcpTurnOutcome::Cancelled));

    note_prompt_sent(&mut s, "/compact".into(), Vec::new());
    apply_event(&mut s, ConversationEvent::TurnEnded(StopReason::EndTurn));
    assert_eq!(s.turn_timings[1].outcome, Some(AcpTurnOutcome::Succeeded));
    assert_eq!(s.turn_timings[0].outcome, Some(AcpTurnOutcome::Cancelled));

    note_prompt_sent(&mut s, "/compact".into(), Vec::new());
    assert!(interrupt_open_turn(&mut s));
    assert_eq!(s.turn_timings[2].outcome, Some(AcpTurnOutcome::Interrupted));
}

#[test]
fn force_end_and_reset_for_restart_mark_open_turn_timing_as_interrupted() {
    let mut s = fresh_state();
    note_prompt_sent(&mut s, "/compact".into(), Vec::new());
    apply_event(&mut s, ConversationEvent::Fatal("crash".into()));
    assert!(s.turn_timings[0].ended_at_ms.is_some());
    assert_eq!(s.turn_timings[0].outcome, Some(AcpTurnOutcome::Interrupted));

    let mut idle = fresh_state();
    note_prompt_sent(&mut idle, "/compact".into(), Vec::new());
    apply_event(&mut idle, ConversationEvent::TurnEnded(StopReason::EndTurn));
    apply_event(
        &mut idle,
        ConversationEvent::Fatal("crash while idle".into()),
    );
    assert_eq!(
        idle.turn_timings[0].outcome,
        Some(AcpTurnOutcome::Succeeded)
    );

    let mut restarting = fresh_state();
    note_prompt_sent(&mut restarting, "/compact".into(), Vec::new());
    reset_for_restart(&mut restarting);
    assert!(restarting.turn_timings[0].ended_at_ms.is_some());
    assert_eq!(
        restarting.turn_timings[0].outcome,
        Some(AcpTurnOutcome::Interrupted)
    );

    let mut cancelled = fresh_state();
    note_prompt_sent(&mut cancelled, "/compact".into(), Vec::new());
    note_cancel_requested(&mut cancelled);
    apply_event(&mut cancelled, ConversationEvent::Fatal("crash".into()));
    assert!(cancelled.turn_timings[0].ended_at_ms.is_some());
    assert_eq!(
        cancelled.turn_timings[0].outcome,
        Some(AcpTurnOutcome::Cancelled)
    );
}
