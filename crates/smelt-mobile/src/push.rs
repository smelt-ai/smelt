//! 推送登记：把这台手机的推送设置同步到每台机器（`push.register` / `push.unregister`）。
//!
//! 运行时把登记存进库，手机断开后照样按它推送；登记以运行时那份为准，手机不记它登记到了哪一版，
//! 只记「那边可能不是最新的」：新连上一台机器（运行时可能重装过、登记被清过）或推送设置变了时
//! 置上，发出去时清掉。每台机器同时只有一个请求在途，做完时又被置上就接着发最新的，所以重连、
//! 改设置赶上在途请求也不会漏。失败不立刻重试，等下次连上。Dart 每次启动都会设一次（推送句柄
//! 可能换了），之前不知道设置时什么都不发。旧运行时没有这两个方法：记成不支持，机器详情里提示
//! 升级。
//!
//! 忘记一台机器时撤销的是这台手机在那边的配对，登记跟着配对删（见 `Fleet::forget`），不经过这里。
//!
//! 这里只是状态，挂在机队的视图上，在视图锁里改；真正的网络调用在机队起的线程上做。

use std::collections::HashMap;
use std::time::Duration;

use smelt_model::remote_config::PushRegisterParams;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Timing {
    pub call_timeout: Duration,
}

impl Timing {
    pub(crate) const PRODUCTION: Self = Self {
        call_timeout: Duration::from_secs(10),
    };
}

/// 手机想要的推送设置。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Desired {
    /// Dart 还没设：这次启动还不知道开没开，不动运行时上的登记。
    #[default]
    Unknown,
    Off,
    On(PushRegisterParams),
}

/// 发给运行时的请求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Request {
    Register(PushRegisterParams),
    Unregister,
}

/// 一次同步要做的事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SyncJob {
    pub runtime_id: String,
    /// 节点序号：节点被替换后，旧节点的同步结果作废。
    pub serial: u64,
    pub request: Request,
}

/// 一次同步的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyncResult {
    Done,
    /// 运行时没有 `push.*`：太旧。
    Unsupported,
    /// 网络等失败：等下次连上再同步。
    Failed,
}

#[derive(Default)]
struct NodeState {
    serial: u64,
    connected: bool,
    /// 运行时上的登记可能不是最新设置：连上过还没发，或发出后设置又变了、又重连过。
    stale: bool,
    in_flight: bool,
    /// 运行时最近一次回答的支不支持推送；还没问过是 `None`。
    supported: Option<bool>,
}

#[derive(Default)]
pub(crate) struct PushState {
    desired: Desired,
    nodes: HashMap<String, NodeState>,
}

impl PushState {
    /// 改设置。返回这时就该同步的机器。
    pub(crate) fn set(&mut self, desired: Desired) -> Vec<SyncJob> {
        if self.desired == desired {
            return Vec::new();
        }
        self.desired = desired;
        for node in self.nodes.values_mut() {
            node.stale = true;
        }
        let ids: Vec<String> = self.nodes.keys().cloned().collect();
        ids.into_iter()
            .filter_map(|runtime_id| self.claim(&runtime_id))
            .collect()
    }

    /// 一台机器的连接状态变了。新连上时（含重连）重新同步一次：运行时可能重装过、登记被清过。
    pub(crate) fn on_connection(
        &mut self,
        runtime_id: &str,
        serial: u64,
        connected: bool,
    ) -> Option<SyncJob> {
        let node = self.nodes.entry(runtime_id.to_string()).or_default();
        if node.serial != serial {
            *node = NodeState {
                serial,
                ..NodeState::default()
            };
        }
        if connected && !node.connected {
            node.stale = true;
        }
        node.connected = connected;
        self.claim(runtime_id)
    }

    /// 同步做完。期间重连过或设置又变了就返回下一次要做的。
    pub(crate) fn finish(&mut self, job: &SyncJob, result: SyncResult) -> Option<SyncJob> {
        let node = self.nodes.get_mut(&job.runtime_id)?;
        if node.serial != job.serial {
            return None;
        }
        node.in_flight = false;
        match result {
            SyncResult::Done => node.supported = Some(true),
            SyncResult::Unsupported => node.supported = Some(false),
            SyncResult::Failed => {}
        }
        self.claim(&job.runtime_id)
    }

    pub(crate) fn remove(&mut self, runtime_id: &str) {
        self.nodes.remove(runtime_id);
    }

    pub(crate) fn supported(&self, runtime_id: &str) -> Option<bool> {
        self.nodes.get(runtime_id).and_then(|node| node.supported)
    }

    fn claim(&mut self, runtime_id: &str) -> Option<SyncJob> {
        let node = self.nodes.get_mut(runtime_id)?;
        if !node.connected || node.in_flight || !node.stale {
            return None;
        }
        let request = match &self.desired {
            // 还不知道设置：不动运行时上的登记，`stale` 留着，设了再发。
            Desired::Unknown => return None,
            Desired::Off => Request::Unregister,
            Desired::On(params) => Request::Register(params.clone()),
        };
        node.stale = false;
        node.in_flight = true;
        Some(SyncJob {
            runtime_id: runtime_id.to_string(),
            serial: node.serial,
            request,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on() -> Desired {
        Desired::On(PushRegisterParams {
            handle: "h".into(),
            relay_url: "https://push.example.test".into(),
            approval: true,
            input: true,
            failure: true,
            success: true,
            payload_version: smelt_model::remote_config::PUSH_PAYLOAD_VERSION,
            message: true,
            locale: None,
        })
    }

    fn register() -> Request {
        let Desired::On(params) = on() else {
            unreachable!()
        };
        Request::Register(params)
    }

    #[test]
    fn nothing_is_sent_before_dart_sets_the_preference() {
        let mut state = PushState::default();
        assert_eq!(state.on_connection("a", 1, true), None);
        let jobs = state.set(on());
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].runtime_id, "a");
        assert_eq!(jobs[0].request, register());
    }

    #[test]
    fn connecting_syncs_once_and_reconnecting_syncs_again() {
        let mut state = PushState::default();
        state.set(on());
        let job = state.on_connection("a", 1, true).unwrap();
        assert_eq!(state.on_connection("a", 1, true), None, "同步中不重复");
        assert_eq!(state.finish(&job, SyncResult::Done), None);
        assert_eq!(state.on_connection("a", 1, true), None, "仍连着，不再同步");
        assert_eq!(state.supported("a"), Some(true));

        assert_eq!(state.on_connection("a", 1, false), None);
        assert!(state.on_connection("a", 1, true).is_some(), "重连后再同步");
    }

    #[test]
    fn a_change_during_a_sync_runs_after_it() {
        let mut state = PushState::default();
        state.set(on());
        let first = state.on_connection("a", 1, true).unwrap();
        assert!(state.set(Desired::Off).is_empty(), "等进行中的那次做完");
        let next = state.finish(&first, SyncResult::Done).unwrap();
        assert_eq!(next.request, Request::Unregister);
        assert_eq!(state.finish(&next, SyncResult::Done), None);
    }

    /// 在途的请求属于断掉的旧连接：不管它怎么收场，重连后都要按最新设置再发一次。
    #[test]
    fn reconnecting_during_a_sync_syncs_again_after_it() {
        for result in [
            SyncResult::Failed,
            SyncResult::Done,
            SyncResult::Unsupported,
        ] {
            let mut state = PushState::default();
            state.set(on());
            let old = state.on_connection("a", 1, true).unwrap();
            state.on_connection("a", 1, false);
            assert_eq!(state.on_connection("a", 1, true), None, "等在途的那次收场");
            let next = state.finish(&old, result).expect("重连后要再同步");
            assert_eq!(next.request, register());
            assert_eq!(state.finish(&next, SyncResult::Done), None);
        }
    }

    #[test]
    fn old_runtimes_are_marked_unsupported_and_asked_again_later() {
        let mut state = PushState::default();
        state.set(on());
        let job = state.on_connection("a", 1, true).unwrap();
        assert_eq!(state.finish(&job, SyncResult::Unsupported), None);
        assert_eq!(state.supported("a"), Some(false));
        let job = state.set(Desired::Off).pop().expect("改了设置再问一次");
        assert_eq!(state.finish(&job, SyncResult::Unsupported), None);
        state.on_connection("a", 1, false);
        let job = state
            .on_connection("a", 1, true)
            .expect("重连（可能升级过）再问");
        assert_eq!(state.finish(&job, SyncResult::Done), None);
        assert_eq!(state.supported("a"), Some(true));
    }

    #[test]
    fn failures_wait_for_the_next_connection_and_replaced_nodes_drop_results() {
        let mut state = PushState::default();
        state.set(on());
        let job = state.on_connection("a", 1, true).unwrap();
        assert_eq!(state.finish(&job, SyncResult::Failed), None, "不立刻重试");
        assert_eq!(state.supported("a"), None);

        let job = state.set(Desired::Off).pop().unwrap();
        assert!(state.on_connection("a", 2, false).is_none(), "节点换了");
        assert_eq!(state.finish(&job, SyncResult::Done), None);
        assert_eq!(state.supported("a"), None);
    }
}
