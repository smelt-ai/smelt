use super::*;
use agent_client_protocol::v1::schema::StopReason;
use smelt_core::acp_chat::AcpEntry;
use smelt_core::acp_conn::ConversationEvent;
use smelt_core::acp_session::{
    AcpSessionState, ConversationSnapshot, apply_event, note_prompt_sent,
};
use smelt_core::daemon_state::DaemonPhase;
use std::io::{BufRead, BufReader};
use std::time::Duration;

fn open_watch_snapshot(
    acp_sessions: &AcpSessions,
    request: serde_json::Value,
) -> ConversationSnapshot {
    let (server, client) = RuntimeStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let reader = BufReader::new(server.try_clone().unwrap());
    let sessions = Arc::clone(acp_sessions);
    let watch = thread::spawn(move || {
        handle_acp_watch(
            server,
            reader,
            &request,
            &new_sessions(),
            sessions,
            &new_test_workspace_directory(),
            &new_event_hub(),
        );
    });

    let mut lines = BufReader::new(client.try_clone().unwrap());
    let mut line = String::new();
    lines.read_line(&mut line).unwrap();
    let frame: serde_json::Value = serde_json::from_str(&line).unwrap();
    let snapshot: ConversationSnapshot = serde_json::from_value(frame["snapshot"].clone()).unwrap();

    drop(lines);
    drop(client);
    watch.join().unwrap();
    snapshot
}

fn streaming_session_state() -> AcpSessionState {
    let mut reduced = AcpSessionState::default();
    reduced.history_session_id = Some("h1".into());
    note_prompt_sent(&mut reduced, "怎么修？".into(), Vec::new());
    apply_event(
        &mut reduced,
        ConversationEvent::AgentChunk {
            thought: false,
            text: "Topaz Video AI（Proteus / Rhea 模型，顺便".into(),
            parent_id: None,
        },
    );
    reduced
}

fn assistant_text(entry: &AcpEntry) -> &str {
    match entry {
        AcpEntry::Assistant { text, .. } => text,
        other => panic!("expected Assistant entry, got {other:?}"),
    }
}

#[test]
fn watch_reconnect_after_unwatched_streaming_and_turn_end_resends_updated_tail() {
    let id = "acp-watch-unwatched";
    let acp_sessions = new_test_acp_sessions();
    let (slot, _) =
        acp_sessions.reserve_with(id, || make_acp_session_value(id, streaming_session_state()));

    let first = open_watch_snapshot(
        &acp_sessions,
        serde_json::json!({"id": id, "tail_limit": 100}),
    );
    assert_eq!(first.entries_total, 2);
    assert_eq!(first.entries.len(), 2);
    let rev1 = first.snapshot_revision;

    // 所有端都断开后再续写同一条回复并结束回合：push 没有活跃连接可编码，
    // snapshot_revision 仍必须前进，重连才不会跳过已更新的尾部条目。
    {
        let mut st = slot.value.reduced.lock();
        apply_event(
            &mut st,
            ConversationEvent::AgentChunk {
                thought: false,
                text: "还能稳帧或插 60fps）。".into(),
                parent_id: None,
            },
        );
        apply_event(&mut st, ConversationEvent::TurnEnded(StopReason::EndTurn));
    }
    push_acp_snapshot_since(&slot.value, true, Some(1));

    let reconnected = open_watch_snapshot(
        &acp_sessions,
        serde_json::json!({
            "id": id,
            "history_session_id": "h1",
            "snapshot_revision": rev1,
            "known_entries": 2,
            "tail_limit": 100,
        }),
    );
    assert!(
        reconnected.snapshot_revision > rev1,
        "expected revision > {rev1}, got {}",
        reconnected.snapshot_revision
    );
    assert!(!reconnected.entries_reset);
    assert!(reconnected.entries_offset <= 1);
    assert_eq!(reconnected.entries_total, 2);
    assert_eq!(reconnected.phase, DaemonPhase::Idle);
    let idx = 1 - reconnected.entries_offset;
    assert_eq!(
        assistant_text(&reconnected.entries[idx]),
        "Topaz Video AI（Proteus / Rhea 模型，顺便还能稳帧或插 60fps）。"
    );
}

#[test]
fn watch_reconnect_without_state_change_resumes_from_known_entries() {
    let id = "acp-watch-unchanged";
    let acp_sessions = new_test_acp_sessions();
    acp_sessions.reserve_with(id, || make_acp_session_value(id, streaming_session_state()));

    let first = open_watch_snapshot(
        &acp_sessions,
        serde_json::json!({"id": id, "tail_limit": 100}),
    );
    let rev1 = first.snapshot_revision;

    let resumed = open_watch_snapshot(
        &acp_sessions,
        serde_json::json!({
            "id": id,
            "history_session_id": "h1",
            "snapshot_revision": rev1,
            "known_entries": 2,
            "tail_limit": 100,
        }),
    );
    assert_eq!(resumed.entries_offset, 2);
    assert!(resumed.entries.is_empty());
    assert_eq!(resumed.snapshot_revision, rev1);
    assert!(!resumed.entries_reset);
}

#[test]
fn watch_reconnect_when_client_revision_is_ahead_sets_entries_reset() {
    let id = "acp-watch-stale-ahead";
    let acp_sessions = new_test_acp_sessions();
    acp_sessions.reserve_with(id, || make_acp_session_value(id, streaming_session_state()));

    let first = open_watch_snapshot(
        &acp_sessions,
        serde_json::json!({"id": id, "tail_limit": 100}),
    );
    let rev1 = first.snapshot_revision;

    let reset = open_watch_snapshot(
        &acp_sessions,
        serde_json::json!({
            "id": id,
            "history_session_id": "h1",
            "snapshot_revision": rev1 + 500,
            "known_entries": 2,
            "tail_limit": 100,
        }),
    );
    assert!(reset.entries_reset);
    assert_eq!(reset.entries_offset, 0);
    assert_eq!(reset.entries.len(), 2);
    assert_eq!(reset.snapshot_revision, rev1);
}

#[test]
fn watch_reconnect_without_known_entries_respects_tail_limit() {
    let id = "acp-watch-no-known";
    let acp_sessions = new_test_acp_sessions();
    let mut reduced = AcpSessionState::default();
    reduced.history_session_id = Some("h1".into());
    for i in 0..5 {
        reduced.entries_mut().push(AcpEntry::User(format!("m{i}")));
    }
    acp_sessions.reserve_with(id, || make_acp_session_value(id, reduced));

    let first = open_watch_snapshot(
        &acp_sessions,
        serde_json::json!({"id": id, "tail_limit": 2}),
    );
    let rev1 = first.snapshot_revision;
    assert_eq!(first.entries_offset, 3);
    assert_eq!(first.entries.len(), 2);

    let reconnected = open_watch_snapshot(
        &acp_sessions,
        serde_json::json!({
            "id": id,
            "history_session_id": "h1",
            "snapshot_revision": rev1,
            "tail_limit": 2,
        }),
    );
    assert_eq!(reconnected.entries_offset, 3);
    assert_eq!(reconnected.entries.len(), 2);
}

#[test]
fn recreated_sessions_do_not_collide_on_snapshot_revision() {
    let acp_sessions = new_test_acp_sessions();
    let id1 = "acp-recreate-1";
    let id2 = "acp-recreate-2";
    let (slot1, _) = acp_sessions.reserve_with(id1, || {
        crate::acp_host::make_acp_session(id1, None, None, None)
    });
    {
        let mut st = slot1.value.reduced.lock();
        note_prompt_sent(&mut st, "hi".into(), Vec::new());
    }
    for i in 0..50 {
        let mut st = slot1.value.reduced.lock();
        apply_event(
            &mut st,
            ConversationEvent::AgentChunk {
                thought: false,
                text: format!("chunk-{i} "),
                parent_id: None,
            },
        );
    }
    let snap1 = open_watch_snapshot(&acp_sessions, serde_json::json!({"id": id1}));

    let (slot2, _) = acp_sessions.reserve_with(id2, || {
        crate::acp_host::make_acp_session(id2, None, None, None)
    });
    let snap2_initial = open_watch_snapshot(&acp_sessions, serde_json::json!({"id": id2}));
    assert!(
        snap2_initial.snapshot_revision > snap1.snapshot_revision,
        "expected recreated session initial revision ({}) > first after 50-burst ({})",
        snap2_initial.snapshot_revision,
        snap1.snapshot_revision
    );

    {
        let mut st = slot2.value.reduced.lock();
        note_prompt_sent(&mut st, "hi".into(), Vec::new());
        apply_event(
            &mut st,
            ConversationEvent::AgentChunk {
                thought: false,
                text: "two".into(),
                parent_id: None,
            },
        );
    }
    let snap2 = open_watch_snapshot(&acp_sessions, serde_json::json!({"id": id2}));

    assert!(
        snap2.snapshot_revision > snap2_initial.snapshot_revision,
        "expected second session revision ({}) > initial ({})",
        snap2.snapshot_revision,
        snap2_initial.snapshot_revision
    );
}
