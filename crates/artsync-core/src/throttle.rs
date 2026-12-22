//! Writing to slow targets (`behaviour.slow_target`, see
//! `doc/spec/05-ausfuehrung-und-sicherheit.md`, "Langsame Ziele").
//!
//! None of the thresholds has been measured on real hardware yet. They are chosen so that
//! a mistake costs time, never data.

use std::collections::VecDeque;
use std::time::Duration;

/// Blocks that are averaged.
const WINDOW: usize = 8;
/// The rate has collapsed if it is this many times lower than the best one …
const DROP: f64 = 4.0;
/// … and below this many bytes per second. Every hard disk writes large files faster.
const SLOW: f64 = 30.0 * 1024.0 * 1024.0;
/// If this many waits in a row did not help, waiting only makes the run longer.
const MAX_USELESS: u32 = 5;
/// `auto` changes to `smr` only after this many bytes …
const AUTO_BYTES: u64 = 2 << 30;
/// … and this many collapsed windows in a row.
const AUTO_WINDOWS: u32 = 2;

/// Bytes per second.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Collapse {
    pub now: f64,
    pub best: f64,
}

/// Watches how fast the device really writes and notices when its buffer is full.
#[derive(Debug, Default)]
pub(crate) struct Detector {
    window: VecDeque<(u64, Duration)>,
    best: f64,
    /// Collapsed windows since the last good one.
    collapsed: u32,
    written: u64,
}

impl Detector {
    /// Adds a block that took `time` to get to the device. Returns the rates if the device
    /// has collapsed; then the measurement starts again.
    pub fn block(&mut self, bytes: u64, time: Duration) -> Option<Collapse> {
        self.written += bytes;
        self.window.push_back((bytes, time));
        if self.window.len() > WINDOW {
            self.window.pop_front();
        }
        if self.window.len() < WINDOW {
            return None;
        }
        let total: u64 = self.window.iter().map(|w| w.0).sum();
        let secs: f64 = self.window.iter().map(|w| w.1.as_secs_f64()).sum();
        let now = total as f64 / secs.max(1e-6);
        let slow = |rate: f64| rate * DROP < self.best && rate < SLOW;
        // A single slow block is a hiccup, e.g. because something else uses the disk.
        let slow_blocks = self
            .window
            .iter()
            .filter(|(b, t)| slow(*b as f64 / t.as_secs_f64().max(1e-6)))
            .count();
        if slow(now) && slow_blocks >= 2 {
            self.window.clear();
            self.collapsed += 1;
            return Some(Collapse {
                now,
                best: self.best,
            });
        }
        self.collapsed = 0;
        self.best = self.best.max(now);
        None
    }

    /// Is it worth waiting after a collapse?
    pub fn should_wait(&self) -> bool {
        self.collapsed <= MAX_USELESS
    }

    /// The first time that waiting is given up.
    pub fn gave_up(&self) -> bool {
        self.collapsed == MAX_USELESS + 1
    }

    /// Does an unknown disk behave like one with SMR?
    pub fn looks_like_smr(&self) -> bool {
        self.written >= AUTO_BYTES && self.collapsed >= AUTO_WINDOWS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: u64 = 16 << 20;

    /// Writes blocks at a rate in MiB/s and returns how many collapses there were.
    fn write(d: &mut Detector, blocks: u32, rate: f64) -> u32 {
        let time = Duration::from_secs_f64(16.0 / rate);
        (0..blocks)
            .filter(|_| d.block(BLOCK, time).is_some())
            .count() as u32
    }

    #[test]
    fn a_full_buffer_is_noticed() {
        let mut d = Detector::default();
        assert_eq!(write(&mut d, 200, 110.0), 0);
        // Inner tracks, a busy disk, single slow blocks.
        assert_eq!(write(&mut d, 50, 50.0), 0);
        assert_eq!(write(&mut d, 1, 5.0), 0);
        assert_eq!(write(&mut d, 20, 110.0), 0);
        assert_eq!(write(&mut d, 2, 5.0), 1);
        assert!(d.should_wait());
        assert_eq!(write(&mut d, 20, 110.0), 0);
        assert_eq!(d.collapsed, 0);
    }

    #[test]
    fn a_disk_that_is_always_slow_is_left_alone() {
        let mut d = Detector::default();
        assert_eq!(write(&mut d, 1000, 8.0), 0);
        // And a fast one that merely became slower.
        let mut d = Detector::default();
        assert_eq!(write(&mut d, 100, 500.0), 0);
        assert_eq!(write(&mut d, 100, 60.0), 0);
    }

    #[test]
    fn waiting_is_given_up_if_it_does_not_help() {
        let mut d = Detector::default();
        write(&mut d, 20, 110.0);
        let mut waits = 0;
        let mut gave_up = 0;
        for _ in 0..200 {
            if write(&mut d, 1, 5.0) == 1 {
                waits += u32::from(d.should_wait());
                gave_up += u32::from(d.gave_up());
            }
        }
        assert_eq!((waits, gave_up), (MAX_USELESS, 1));
        write(&mut d, 20, 110.0);
        assert_eq!(write(&mut d, 8, 5.0), 1);
        assert!(d.should_wait());
    }

    #[test]
    fn unknown_disks_need_more_evidence() {
        let mut d = Detector::default();
        write(&mut d, 20, 110.0);
        write(&mut d, 16, 5.0);
        assert!(!d.looks_like_smr(), "too little was written");
        write(&mut d, 200, 110.0);
        write(&mut d, 8, 5.0);
        assert!(!d.looks_like_smr(), "may be a coincidence");
        write(&mut d, 8, 5.0);
        assert!(d.looks_like_smr());
    }
}
