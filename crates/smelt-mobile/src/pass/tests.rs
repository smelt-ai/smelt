//! 指挥台投影单测：排序、分段、非实时列表不出单据、推送。

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use super::*;
use crate::api::catalog::{AttentionItem, SessionKind};

fn session(
    id: &str,
    status: SessionStatus,
    phase: SessionPhase,
    updated_at: i64,
) -> SessionSummary {
    SessionSummary {
        id: id.to_string(),
        kind: SessionKind::Acp,
        title: format!("{id} 标题"),
        phase,
        status,
        agent: "claude".to_string(),
        cwd: None,
        project_root: None,
        project_title: None,
        project_order: 0,
        updated_at,
        turn_started_at: 0,
        detail: None,
        attention: None,
        automation: None,
        agent_definition_id: None,
        profile_id: None,
        workset_id: None,
        workset_task: None,
        workset_branch: None,
    }
}

fn with_attention(mut session: SessionSummary, kind: AttentionKind) -> SessionSummary {
    session.attention = Some(AttentionItem {
        session_id: session.id.clone(),
        title: session.title.clone(),
        message: format!("{kind:?}"),
        kind,
    });
    session
}

/// 在等审批的对话会话。
fn waiting(id: &str, updated_at: i64) -> SessionSummary {
    with_attention(
        session(
            id,
            SessionStatus::NeedsYou,
            SessionPhase::AwaitingApproval,
            updated_at,
        ),
        AttentionKind::Approval,
    )
}

fn live(sessions: Vec<SessionSummary>) -> SessionList {
    SessionList {
        sessions,
        cached: false,
        saved_at_ms: None,
    }
}

fn key(runtime: &str, session: &str) -> Key {
    (runtime.to_string(), session.to_string())
}

struct World {
    order: Vec<String>,
    lists: HashMap<String, SessionList>,
    first_seen: HashMap<Key, i64>,
}

impl World {
    fn new(runtimes: &[&str]) -> Self {
        Self {
            order: runtimes.iter().map(|id| id.to_string()).collect(),
            lists: HashMap::new(),
            first_seen: HashMap::new(),
        }
    }

    fn list(&mut self, runtime: &str, list: SessionList) {
        self.lists.insert(runtime.to_string(), list);
    }

    fn project_at(&mut self, now_ms: i64) -> Pass {
        project(Inputs {
            order: &self.order,
            lists: &self.lists,
            first_seen: &mut self.first_seen,
            now_ms,
        })
    }

    fn project(&mut self) -> Pass {
        self.project_at(1)
    }
}

fn ticket_ids(pass: &Pass) -> Vec<(String, String)> {
    pass.tickets
        .iter()
        .map(|ticket| (ticket.runtime_id.clone(), ticket.session.id.clone()))
        .collect()
}

fn ids(sessions: &[SessionSummary]) -> Vec<&str> {
    sessions.iter().map(|session| session.id.as_str()).collect()
}

// ---------------------------------------------------------------------------
// 判定
// ---------------------------------------------------------------------------

#[test]
fn what_needs_action_and_what_is_just_news() {
    let idle = session("s", SessionStatus::Idle, SessionPhase::Idle, 1);
    for kind in [
        AttentionKind::Approval,
        AttentionKind::Input,
        AttentionKind::Failure,
    ] {
        assert!(
            needs_action(&with_attention(idle.clone(), kind)),
            "{kind:?}"
        );
    }
    for kind in [
        AttentionKind::Success,
        AttentionKind::Bell,
        AttentionKind::Notice,
    ] {
        assert!(
            !needs_action(&with_attention(idle.clone(), kind)),
            "{kind:?}"
        );
    }
    assert!(needs_action(&session(
        "s",
        SessionStatus::NeedsYou,
        SessionPhase::Failed,
        1
    )));
    assert!(!needs_action(&idle));
}

// ---------------------------------------------------------------------------
// 单据
// ---------------------------------------------------------------------------

#[test]
fn tickets_from_every_runtime_oldest_first() {
    let mut world = World::new(&["a", "b"]);
    world.list(
        "a",
        live(vec![
            waiting("a-new", 300),
            session("a-run", SessionStatus::Running, SessionPhase::Thinking, 400),
            waiting("a-old", 100),
        ]),
    );
    world.list(
        "b",
        live(vec![
            waiting("b-mid", 200),
            with_attention(
                session("b-fail", SessionStatus::Idle, SessionPhase::Failed, 100),
                AttentionKind::Failure,
            ),
        ]),
    );
    let pass = world.project();
    assert_eq!(
        ticket_ids(&pass),
        [
            key("a", "a-old"),
            key("b", "b-fail"),
            key("b", "b-mid"),
            key("a", "a-new"),
        ],
        "先来先处理；同时间按机器顺序、再按列表次序"
    );
    assert_eq!(pass.tickets[0].waiting_since, 100_000, "unix 秒换成毫秒");
}

#[test]
fn a_ticket_without_activity_time_waits_since_it_was_first_seen() {
    let mut world = World::new(&["a"]);
    world.list("a", live(vec![waiting("s", 0)]));
    assert_eq!(world.project_at(5_000).tickets[0].waiting_since, 5_000);
    assert_eq!(
        world.project_at(9_000).tickets[0].waiting_since,
        5_000,
        "还在等就不变"
    );
    world.list("a", live(Vec::new()));
    world.project_at(10_000);
    world.list("a", live(vec![waiting("s", 0)]));
    assert_eq!(
        world.project_at(12_000).tickets[0].waiting_since,
        12_000,
        "处理完又来的是新单据"
    );
}

/// 终端会话也一样出单据：在等什么由摘要说明。
#[test]
fn terminal_sessions_get_tickets_too() {
    let mut world = World::new(&["a"]);
    let mut terminal = session(
        "t",
        SessionStatus::NeedsYou,
        SessionPhase::AwaitingApproval,
        100,
    );
    terminal.kind = SessionKind::Terminal;
    world.list("a", live(vec![terminal]));
    assert_eq!(ticket_ids(&world.project()), [key("a", "t")]);
}

#[test]
fn a_list_that_is_not_live_gives_no_tickets() {
    let mut world = World::new(&["a"]);
    world.list(
        "a",
        SessionList {
            sessions: vec![waiting("s", 100)],
            cached: true,
            saved_at_ms: Some(42),
        },
    );
    let pass = world.project();
    assert!(pass.tickets.is_empty());
    assert!(pass.stations[0].cached);
    assert_eq!(pass.stations[0].saved_at_ms, Some(42));
}

// ---------------------------------------------------------------------------
// 灶台
// ---------------------------------------------------------------------------

#[test]
fn stations_split_running_done_and_recent() {
    let mut world = World::new(&["a", "b"]);
    let succeeded =
        |id: &str, at: i64| session(id, SessionStatus::Idle, SessionPhase::Succeeded, at);
    let mut sessions = vec![
        session(
            "run-old",
            SessionStatus::Running,
            SessionPhase::Thinking,
            10,
        ),
        session(
            "run-new",
            SessionStatus::Running,
            SessionPhase::ExecutingTool,
            20,
        ),
        with_attention(succeeded("done", 30), AttentionKind::Success),
        waiting("needs", 40),
        // 成功但要处理的失败提醒：算单据，不算刚完成。
        with_attention(succeeded("failed-later", 41), AttentionKind::Failure),
        session("idle", SessionStatus::Idle, SessionPhase::Idle, 50),
        session("dead", SessionStatus::Idle, SessionPhase::Dead, 60),
    ];
    for i in 0..7 {
        sessions.push(succeeded(&format!("read-{i}"), 100 + i));
    }
    // 从没动过的：时间是 0，不进最近跑过。
    sessions.push(session(
        "untouched",
        SessionStatus::Idle,
        SessionPhase::Idle,
        0,
    ));
    world.list("a", live(sessions));

    let pass = world.project();
    assert_eq!(pass.stations.len(), 2, "每台登记的机器一组，没有列表也占位");
    let a = &pass.stations[0];
    assert_eq!(a.runtime_id, "a");
    assert_eq!(ids(&a.running), ["run-new", "run-old"]);
    assert_eq!(ids(&a.done), ["done"]);
    assert_eq!(
        ids(&a.recent),
        ["read-6", "read-5", "read-4", "read-3", "read-2"],
        "最近跑过最多 5 条，新的在前"
    );
    assert!(!a.cached);
    assert_eq!(
        ticket_ids(&pass),
        [key("a", "needs"), key("a", "failed-later")]
    );

    let b = &pass.stations[1];
    assert_eq!(b.runtime_id, "b");
    assert!(b.running.is_empty() && b.done.is_empty() && b.recent.is_empty());
    assert!(b.cached);
    assert_eq!(b.saved_at_ms, None);

    let mut world = World::new(&["a"]);
    world.list(
        "a",
        live(vec![succeeded("same-1", 7), succeeded("same-2", 7)]),
    );
    assert_eq!(
        ids(&world.project().stations[0].recent),
        ["same-1", "same-2"],
        "同时间保持列表次序"
    );
}

/// 守护重启后：ACP 对话恢复回 `Idle`，终端里的 CLI 退出成 `Dead`，看过的失败也不再是单据。
/// 它们都跑过，得留在最近跑过里，不能只剩重启后才跑完的那一条。
#[test]
fn recent_keeps_sessions_that_left_succeeded() {
    let mut world = World::new(&["a"]);
    world.list(
        "a",
        live(vec![
            session("acp-restored", SessionStatus::Idle, SessionPhase::Idle, 10),
            session("cli-exited", SessionStatus::Idle, SessionPhase::Dead, 20),
            session("failed-read", SessionStatus::Idle, SessionPhase::Failed, 30),
            session(
                "succeeded",
                SessionStatus::Idle,
                SessionPhase::Succeeded,
                40,
            ),
            session("empty-terminal", SessionStatus::Idle, SessionPhase::Idle, 0),
        ]),
    );
    assert_eq!(
        ids(&world.project().stations[0].recent),
        ["succeeded", "failed-read", "cli-exited", "acp-restored"]
    );
}

// ---------------------------------------------------------------------------
// PassHub：推送
// ---------------------------------------------------------------------------

struct Recorded(Arc<Mutex<Vec<Pass>>>);

impl Recorded {
    fn last(&self) -> Pass {
        self.0
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("推过至少一次")
    }

    fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

fn record(hub: &PassHub) -> Recorded {
    let passes = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&passes);
    hub.subscribe(Box::new(move |pass| {
        sink.lock().unwrap().push(pass.clone());
        true
    }));
    Recorded(passes)
}

#[test]
fn changes_are_pushed_once_each() {
    let hub = PassHub::default();
    let passes = record(&hub);
    assert_eq!(passes.count(), 1, "订阅时先推一次");
    hub.set_order(vec!["a".to_string()]);
    hub.update("a", live(vec![waiting("s", 100)]));
    assert_eq!(ticket_ids(&passes.last()), [key("a", "s")]);
    let before = passes.count();
    hub.update("a", live(vec![waiting("s", 100)]));
    assert_eq!(passes.count(), before, "一样的不再推");
}

#[test]
fn order_changes_and_unknown_runtimes() {
    let hub = PassHub::default();
    let passes = record(&hub);
    hub.update("a", live(vec![waiting("s", 1)]));
    assert!(passes.last().stations.is_empty(), "没登记的机器不算");

    hub.set_order(vec!["a".to_string(), "b".to_string()]);
    hub.update("a", live(vec![waiting("s", 1)]));
    hub.update("b", live(vec![waiting("t", 2)]));
    let order = |pass: &Pass| -> Vec<String> {
        pass.stations.iter().map(|s| s.runtime_id.clone()).collect()
    };
    assert_eq!(order(&passes.last()), ["a", "b"]);

    hub.set_order(vec!["b".to_string(), "a".to_string()]);
    assert_eq!(order(&passes.last()), ["b", "a"]);

    hub.set_order(vec!["b".to_string()]);
    let pass = passes.last();
    assert_eq!(order(&pass), ["b"]);
    assert_eq!(ticket_ids(&pass), [key("b", "t")], "忘记的机器的单据跟着走");

    let before = passes.count();
    hub.set_order(vec!["b".to_string()]);
    assert_eq!(passes.count(), before, "没变化不推");
}

#[test]
fn a_cancelled_subscriber_is_dropped() {
    let hub = PassHub::default();
    let (tx, rx) = mpsc::channel();
    hub.subscribe(Box::new(move |pass| tx.send(pass.clone()).is_ok()));
    rx.recv_timeout(Duration::from_secs(1)).unwrap();
    drop(rx);
    hub.set_order(vec!["a".to_string()]);
    hub.set_order(vec!["b".to_string()]);
    assert!(hub.lock().listeners.is_empty());
}
