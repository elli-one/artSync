//! Decides which jobs run at the same time: two of them on one hard disk would only compete
//! for its heads.

use std::collections::BTreeSet;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use artsync_config::QueueSettings;

#[derive(Default)]
pub struct Queue {
    slots: Mutex<Slots>,
    changed: Condvar,
}

#[derive(Default)]
struct Slots {
    next: u64,
    /// In the order in which they came.
    all: Vec<Slot>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Waiting,
    Running,
    /// Needs nothing at the moment, e.g. because the user is asked.
    Aside,
}

struct Slot {
    id: u64,
    /// See [`crate::storage::shared_devices`].
    devices: BTreeSet<String>,
    limits: QueueSettings,
    status: Status,
}

impl Slots {
    /// Could the slot at this position run if nobody else was waiting?
    fn fits(&self, n: usize) -> bool {
        let slot = &self.all[n];
        let running = || self.all.iter().filter(|s| s.status == Status::Running);
        let on_device = |d: &String| running().filter(|s| s.devices.contains(d)).count();
        running().count() < slot.limits.max_parallel.max(1)
            && slot
                .devices
                .iter()
                .all(|d| on_device(d) < slot.limits.per_device.max(1))
    }

    /// Whose turn is it? Nobody is overtaken by somebody who needs the same device.
    fn next(&self) -> Option<usize> {
        let mut wanted = BTreeSet::new();
        for (n, s) in self.all.iter().enumerate() {
            if s.status != Status::Waiting {
                continue;
            }
            if s.devices.iter().all(|d| !wanted.contains(d)) && self.fits(n) {
                return Some(n);
            }
            wanted.extend(&s.devices);
        }
        None
    }
}

/// A place in the queue. It is given up when this is dropped.
pub struct Place {
    queue: Arc<Queue>,
    id: u64,
}

impl Queue {
    fn slots(&self) -> MutexGuard<'_, Slots> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes a place at the end. [`Place::wait`] returns when it is its turn.
    pub fn enter(self: &Arc<Self>, devices: BTreeSet<String>, limits: &QueueSettings) -> Place {
        let mut s = self.slots();
        let id = s.next;
        s.next += 1;
        s.all.push(Slot {
            id,
            devices,
            limits: limits.clone(),
            status: Status::Waiting,
        });
        Place {
            queue: Arc::clone(self),
            id,
        }
    }
}

impl Place {
    /// Returns `false` if it was cancelled before its turn.
    pub fn wait(&self, is_cancelled: impl Fn() -> bool) -> bool {
        let mut s = self.queue.slots();
        loop {
            let Some(n) = s.all.iter().position(|s| s.id == self.id) else {
                return false;
            };
            if is_cancelled() {
                return false;
            }
            match s.all[n].status {
                Status::Running => return true,
                Status::Aside => {
                    // It has to queue again.
                    let mut slot = s.all.remove(n);
                    slot.status = Status::Waiting;
                    s.all.push(slot);
                    continue;
                }
                Status::Waiting if s.next() == Some(n) => {
                    s.all[n].status = Status::Running;
                    drop(s);
                    // Others may have waited for this one.
                    self.queue.changed.notify_all();
                    return true;
                }
                Status::Waiting => {}
            }
            // Whoever cancels does not know this condition.
            let wait = Duration::from_millis(200);
            let r = self.queue.changed.wait_timeout(s, wait);
            s = r.unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Lets others pass until the next [`Self::wait`].
    pub fn step_aside(&self) {
        let mut s = self.queue.slots();
        if let Some(slot) = s.all.iter_mut().find(|s| s.id == self.id) {
            slot.status = Status::Aside;
        }
        drop(s);
        self.queue.changed.notify_all();
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.queue.slots().all.retain(|s| s.id != self.id);
        self.queue.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enter(q: &Arc<Queue>, devices: &[&str], max_parallel: usize) -> Place {
        let limits = QueueSettings {
            max_parallel,
            per_device: 1,
        };
        q.enter(devices.iter().map(|d| (*d).to_owned()).collect(), &limits)
    }

    fn may_run(p: &Place) -> bool {
        let s = p.queue.slots();
        s.next().is_some_and(|n| s.all[n].id == p.id)
    }

    #[test]
    fn one_per_device_in_order() {
        let q = Arc::new(Queue::default());
        let a = enter(&q, &["x"], 4);
        let b = enter(&q, &["x", "y"], 4);
        let c = enter(&q, &["y"], 4);
        let d = enter(&q, &["z"], 4);
        assert!(!may_run(&b));
        assert!(a.wait(|| false));
        // c could run, but b, which came first, would have to wait longer.
        assert!(!may_run(&b) && !may_run(&c) && may_run(&d));
        drop(d);
        assert!(!b.wait(|| true));
        drop(a);
        assert!(b.wait(|| false));
        assert!(!may_run(&c));
        b.step_aside();
        assert!(c.wait(|| false));
        assert!(!may_run(&b));
        drop(c);
        assert!(b.wait(|| false));
        // Not a second time.
        assert!(b.wait(|| false));
    }

    #[test]
    fn limit_for_all() {
        let q = Arc::new(Queue::default());
        let places: Vec<_> = ["a", "b", "c"].iter().map(|d| enter(&q, &[d], 2)).collect();
        assert!(places[0].wait(|| false) && places[1].wait(|| false));
        assert!(!may_run(&places[2]));
        let unknown = enter(&q, &[], 0);
        assert!(!may_run(&unknown));
        std::thread::scope(|s| {
            let t = s.spawn(|| places[2].wait(|| false));
            places[0].step_aside();
            assert!(t.join().unwrap());
        });
    }
}
