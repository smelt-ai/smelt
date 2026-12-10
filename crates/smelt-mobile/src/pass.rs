//! 指挥台投影：把所有机器的会话列表拼成单据与灶台。Dart 入口见 `crate::api::pass`。
//!
//! 「谁在等你」由各机器的会话列表直接给出；在等什么（审批、询问）到对话页里看、在那里答，
//! 这里不另取。
//!
//! ```text
//! 各节点 Catalog ──Sessions──> PassHub::update ──> project() ──变了──> Dart 订阅者
//! ```
//!
//! 锁的顺序：会话目录的锁 → 本模块的锁（`update` 在会话目录的监听里调）。持有本模块的锁时
//! 不调会话目录、不做 IO。

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};

use crate::api::catalog::{
    AttentionKind, SessionList, SessionPhase, SessionStatus, SessionSummary,
};
use crate::api::pass::{Pass, PassStation, PassTicket};

/// 灶台「最近跑过」一组最多几条。
pub(crate) const RECENT_LIMIT: usize = 5;

/// Dart 订阅者：返回 false 表示已取消。在本模块的锁里调用，不能阻塞。
pub(crate) type PassListener = Box<dyn Fn(&Pass) -> bool + Send>;

/// `(runtime_id, session_id)`。
type Key = (String, String);

/// 审批、输入、失败是要人处理的事；完成、响铃、通知只是告知。
fn requires_action(kind: AttentionKind) -> bool {
    matches!(
        kind,
        AttentionKind::Approval | AttentionKind::Input | AttentionKind::Failure
    )
}

/// 要你处理：有待处理的提醒，或状态是 `NeedsYou`。
pub(crate) fn needs_action(session: &SessionSummary) -> bool {
    session
        .attention
        .as_ref()
        .is_some_and(|attention| requires_action(attention.kind))
        || session.status == SessionStatus::NeedsYou
}

fn is_running(session: &SessionSummary) -> bool {
    session.status == SessionStatus::Running
}

/// 这台手机上还没读的提醒。
fn unread(session: &SessionSummary) -> bool {
    session.attention.is_some()
}

/// 刚完成：成功结束、还没看过。看过提醒就退出这一组。
fn is_done(session: &SessionSummary) -> bool {
    !needs_action(session)
        && !is_running(session)
        && unread(session)
        && session.phase == SessionPhase::Succeeded
}

/// 最近跑过：动过、又不在单据、在做、刚完成里的会话。接住从这几组里掉出来的，免得跑过的
/// 会话在指挥台上凭空没了。不看相位：`Succeeded` 留不住，ACP 对话被恢复或闲置回收后回到
/// `Idle`，终端里的 CLI 退出后是 `Dead`（守护重启后全是），相位交给行首记号去表达。从没动过
/// 的会话（时间是 0，比如刚开的空终端）不算。
fn is_recent(session: &SessionSummary) -> bool {
    !needs_action(session) && !is_running(session) && !is_done(session) && session.updated_at > 0
}

/// 某一组：按最后活动时间从新到旧，同时间的保持列表次序（运行时按桌面菜单排好的，比
/// 随机顺序有意义）。
fn section(
    sessions: &[SessionSummary],
    predicate: impl Fn(&SessionSummary) -> bool,
) -> Vec<SessionSummary> {
    let mut matched: Vec<SessionSummary> = sessions
        .iter()
        .filter(|session| predicate(session))
        .cloned()
        .collect();
    // 稳定排序：同时间的保持原序。
    matched.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
    matched
}

/// 一次投影的输入。
pub(crate) struct Inputs<'a> {
    /// 机器顺序。
    pub order: &'a [String],
    pub lists: &'a HashMap<String, SessionList>,
    /// 单据第一次出现的时间（unix 毫秒）。新单据记进去，不再是单据的移出去。
    pub first_seen: &'a mut HashMap<Key, i64>,
    pub now_ms: i64,
}

/// 投影出整份指挥台。
pub(crate) fn project(inputs: Inputs<'_>) -> Pass {
    let empty = SessionList {
        sessions: Vec::new(),
        cached: true,
        saved_at_ms: None,
    };
    // 排序键：等待起点，再按机器顺序、列表次序。
    let mut tickets: Vec<((i64, usize, usize), PassTicket)> = Vec::new();
    let mut stations = Vec::with_capacity(inputs.order.len());
    let mut current = HashSet::new();
    for (runtime_index, runtime_id) in inputs.order.iter().enumerate() {
        let list = inputs.lists.get(runtime_id).unwrap_or(&empty);
        if !list.cached {
            for (session_index, session) in list.sessions.iter().enumerate() {
                if !needs_action(session) {
                    continue;
                }
                let key = (runtime_id.clone(), session.id.clone());
                let seen = *inputs
                    .first_seen
                    .entry(key.clone())
                    .or_insert(inputs.now_ms);
                let waiting_since = if session.updated_at > 0 {
                    session.updated_at.saturating_mul(1000)
                } else {
                    seen
                };
                current.insert(key);
                tickets.push((
                    (waiting_since, runtime_index, session_index),
                    PassTicket {
                        runtime_id: runtime_id.clone(),
                        session: session.clone(),
                        waiting_since,
                    },
                ));
            }
        }
        let mut recent = section(&list.sessions, is_recent);
        recent.truncate(RECENT_LIMIT);
        stations.push(PassStation {
            runtime_id: runtime_id.clone(),
            running: section(&list.sessions, is_running),
            done: section(&list.sessions, is_done),
            recent,
            cached: list.cached,
            saved_at_ms: list.saved_at_ms,
        });
    }
    inputs.first_seen.retain(|key, _| current.contains(key));
    tickets.sort_by_key(|(order, _)| *order);
    Pass {
        tickets: tickets.into_iter().map(|(_, ticket)| ticket).collect(),
        stations,
    }
}

/// 进程里一份（挂在机队上），接各节点的会话列表、推给 Dart。
#[derive(Default)]
pub(crate) struct PassHub {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    order: Vec<String>,
    lists: HashMap<String, SessionList>,
    first_seen: HashMap<Key, i64>,
    listeners: Vec<PassListener>,
    last: Option<Pass>,
}

impl PassHub {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 订阅：先推一次当前整份。
    pub(crate) fn subscribe(&self, listener: PassListener) {
        let mut inner = self.lock();
        let pass = refresh(&mut inner);
        if listener(&pass) {
            inner.listeners.push(listener);
        }
    }

    /// 机器顺序变了（配对、忘记、挪动）。不在顺序里的机器的列表一并丢掉。
    pub(crate) fn set_order(&self, order: Vec<String>) {
        let mut inner = self.lock();
        inner
            .lists
            .retain(|runtime_id, _| order.contains(runtime_id));
        inner.order = order;
        refresh(&mut inner);
    }

    /// 一台机器推来新的会话列表。在会话目录的锁里调用：只改内存、推事件。
    pub(crate) fn update(&self, runtime_id: &str, list: SessionList) {
        let mut inner = self.lock();
        if !inner.order.iter().any(|id| id == runtime_id) {
            return;
        }
        inner.lists.insert(runtime_id.to_string(), list);
        refresh(&mut inner);
    }
}

/// 重新投影并推送（和上次一样就不推），返回这次的整份。
fn refresh(inner: &mut Inner) -> Pass {
    let Inner {
        order,
        lists,
        first_seen,
        listeners,
        last,
    } = inner;
    let pass = project(Inputs {
        order,
        lists,
        first_seen,
        now_ms: crate::store::now_ms(),
    });
    if last.as_ref() != Some(&pass) {
        *last = Some(pass.clone());
        listeners.retain(|listener| listener(&pass));
    }
    pass
}

#[cfg(test)]
mod tests;
