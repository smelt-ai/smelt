//! 改了就自动通知的锁。
//!
//! 等相位或配置落定的人要在「值变了」上醒来。以前靠约定：改完 `reduced` 都要经
//! 快照推送顺手响一次 Condvar。漏掉一处，等待就白白耗到超时。这里把通知做进锁守卫：
//! 经可变借用碰过值的守卫，放锁之后自动 `notify_all`，改值的地方不必记得通知。

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, LockResult, Mutex, MutexGuard};
use std::time::Duration;

/// 一把锁加一个「值变了」的 Condvar。只读的守卫不通知也不推进版本号，可变借用过的
/// 守卫首次写时推进版本号、放锁后通知。
pub(crate) struct Watched<T> {
    value: Mutex<WatchedInner<T>>,
    changed: Condvar,
    floor: Option<&'static AtomicU64>,
}

struct WatchedInner<T> {
    value: T,
    revision: u64,
}

fn advance_floor(floor: &AtomicU64, at_least: u64) -> u64 {
    let prev = floor
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |prev| {
            Some(at_least.max(prev.saturating_add(1)))
        })
        .expect("try_update callback always returns Some");
    at_least.max(prev.saturating_add(1))
}

impl<T> Watched<T> {
    #[cfg(test)]
    pub(crate) fn new(value: T) -> Self {
        Self::with_revision(value, 0)
    }

    #[cfg(test)]
    pub(crate) fn with_revision(value: T, revision: u64) -> Self {
        Self {
            value: Mutex::new(WatchedInner { value, revision }),
            changed: Condvar::new(),
            floor: None,
        }
    }

    /// 带进程级共享水位下限：创建和每次写入都严格递增，避免同进程短时大量变更后
    /// 重建实例时版本号回落撞号。
    pub(crate) fn with_revision_floor(value: T, revision: u64, floor: &'static AtomicU64) -> Self {
        let revision = advance_floor(floor, revision);
        Self {
            value: Mutex::new(WatchedInner { value, revision }),
            changed: Condvar::new(),
            floor: Some(floor),
        }
    }

    /// 和 `SessionLock::lock` 一样：不把 poison 交给调用方，遇到就取出值并清掉标志。
    pub(crate) fn lock(&self) -> WatchedGuard<'_, T> {
        WatchedGuard::new(self, self.unpoisoned(self.value.lock()))
    }

    /// `condition` 为真就一直等，每次值被改过都醒来重查，最多等 `timeout`。
    /// 返回那时的守卫和是否超时。超时只是上限，不靠它轮询。
    pub(crate) fn wait_timeout_while(
        &self,
        timeout: Duration,
        mut condition: impl FnMut(&T) -> bool,
    ) -> (WatchedGuard<'_, T>, bool) {
        let guard = self.unpoisoned(self.value.lock());
        let (guard, result) = self.unpoisoned(self.changed.wait_timeout_while(
            guard,
            timeout,
            |inner| condition(&inner.value),
        ));
        (WatchedGuard::new(self, guard), result.timed_out())
    }

    /// 单测用来确认场景真的让锁中毒了，或者某条线程没有持锁 panic。
    #[cfg(test)]
    pub(crate) fn is_poisoned(&self) -> bool {
        self.value.is_poisoned()
    }

    fn unpoisoned<G>(&self, result: LockResult<G>) -> G {
        result.unwrap_or_else(|poisoned| {
            self.value.clear_poison();
            poisoned.into_inner()
        })
    }
}

/// `Watched` 的锁守卫。经 `DerefMut` 借过就记成改过并递增版本号，析构时先放锁再通知等待者。
pub(crate) struct WatchedGuard<'a, T> {
    owner: &'a Watched<T>,
    /// 只在析构时取走，好让放锁先于通知。其余时候一定是 `Some`。
    guard: Option<MutexGuard<'a, WatchedInner<T>>>,
    dirty: bool,
}

impl<'a, T> WatchedGuard<'a, T> {
    fn new(owner: &'a Watched<T>, guard: MutexGuard<'a, WatchedInner<T>>) -> Self {
        Self {
            owner,
            guard: Some(guard),
            dirty: false,
        }
    }

    pub(crate) fn revision(&self) -> u64 {
        self.guard.as_deref().expect("守卫只在析构时放锁").revision
    }
}

impl<T> Deref for WatchedGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.guard.as_deref().expect("守卫只在析构时放锁").value
    }
}

impl<T> DerefMut for WatchedGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        let inner = self.guard.as_deref_mut().expect("守卫只在析构时放锁");
        if !self.dirty {
            self.dirty = true;
            inner.revision = match self.owner.floor {
                Some(floor) => advance_floor(floor, inner.revision.saturating_add(1)),
                None => inner.revision.saturating_add(1),
            };
        }
        &mut inner.value
    }
}

impl<T> Drop for WatchedGuard<'_, T> {
    fn drop(&mut self) {
        // 先放锁再叫醒，醒来的人不用马上又堵在这把锁上。
        drop(self.guard.take());
        if self.dirty {
            self.owner.changed.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    /// 足够宽的上限：正常情况下改动一来就醒，到这个上限只说明通知丢了。
    const GENEROUS: Duration = Duration::from_secs(30);

    #[test]
    fn mutation_through_guard_wakes_waiter_without_explicit_notify() {
        let watched = Arc::new(Watched::new(0_u32));
        let mut writer = None;
        // 写线程在等待者第一次查条件时才起。条件是持锁查的，写线程要等等待者进了
        // `wait` 放锁才拿得到锁，所以叫醒它的只能是写完放锁时的那次通知。
        let (value, timed_out) = watched.wait_timeout_while(GENEROUS, |value| {
            if writer.is_none() {
                let watched = watched.clone();
                writer = Some(thread::spawn(move || {
                    *watched.lock() = 1;
                }));
            }
            *value == 0
        });
        assert!(!timed_out, "改值后守卫放锁应当叫醒等待者");
        assert_eq!(*value, 1);
        drop(value);
        writer.take().unwrap().join().unwrap();
    }

    #[test]
    fn read_only_guard_does_not_count_as_change() {
        let watched = Watched::new(0_u32);
        assert!(!watched.lock().dirty);
        let read = watched.lock();
        assert_eq!(*read, 0);
        assert!(!read.dirty, "只经 Deref 读不算改过");
        assert_eq!(read.revision(), 0, "只读不推进版本号");
        drop(read);
        let mut written = watched.lock();
        *written += 1;
        *written += 1;
        assert!(written.dirty, "经 DerefMut 写要记成改过");
        assert_eq!(written.revision(), 1, "同一把锁守卫内多次写入只推进一次");
        drop(written);

        let mut next_write = watched.lock();
        *next_write += 1;
        assert_eq!(next_write.revision(), 2, "下一次持锁写入再推进一次");
    }

    #[test]
    fn with_revision_sets_starting_revision() {
        let watched = Watched::with_revision(10_u32, 42);
        let read = watched.lock();
        assert_eq!(*read, 10);
        assert_eq!(read.revision(), 42);
        drop(read);

        let mut written = watched.lock();
        *written = 11;
        assert_eq!(written.revision(), 43);
    }

    #[test]
    fn with_revision_floor_stays_strictly_monotonic_across_instances() {
        static FLOOR: AtomicU64 = AtomicU64::new(0);

        let first = Watched::with_revision_floor(0_u32, 100, &FLOOR);
        for i in 1..=25 {
            *first.lock() = i;
        }
        let first_rev = first.lock().revision();
        assert_eq!(first_rev, 125);

        // 第二个实例用同样偏小的起点构造，也必须严格地踩在第一个实例之后。
        let second = Watched::with_revision_floor(0_u32, 100, &FLOOR);
        let second_init = second.lock().revision();
        assert!(second_init > first_rev);
        *second.lock() = 1;
        assert!(second.lock().revision() > second_init);
    }
}
