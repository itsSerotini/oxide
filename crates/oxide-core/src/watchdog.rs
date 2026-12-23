//! Hang detection for renderers.
//!
//! The broker pings its renderer ([`crate::ipc::HostMsg::Ping`]) and the page loop
//! answers between tasks ([`crate::ipc::FromPage::Pong`]). A script stuck in a loop
//! never gets back to the loop, so its ping goes unanswered:
//! - after [`WatchdogConfig::unresponsive_after`] the tab is reported unresponsive (the UI
//!   offers *Wait* and *Stop*);
//! - after [`WatchdogConfig::kill_after`] the renderer is stopped and the tab shows the
//!   crash page.
//!
//! *Wait* restarts both clocks. Only one ping is in flight at a time, so a slow but live
//! page is never flooded. This module is pure state; the broker drives it with the clock.

use std::time::{Duration, Instant};

/// Watchdog timings. The defaults suit the app; tests shorten them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchdogConfig {
    /// How often a live renderer is pinged.
    pub interval: Duration,
    /// No answer for this long: report the tab unresponsive.
    pub unresponsive_after: Duration,
    /// No answer for this long: stop the renderer.
    pub kill_after: Duration,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self { interval: Duration::from_secs(2), unresponsive_after: Duration::from_secs(10), kill_after: Duration::from_secs(30) }
    }
}

/// What the broker should do after [`Watchdog::tick`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchAction {
    None,
    /// Send `HostMsg::Ping(seq)`.
    Ping(u64),
    /// Tell the UI the page stopped responding.
    Unresponsive,
    /// Stop the renderer.
    Kill,
}

#[derive(Debug)]
pub struct Watchdog {
    config: WatchdogConfig,
    seq: u64,
    /// The ping in flight and when its clock started (reset by [`Watchdog::wait`]).
    pending: Option<(u64, Instant)>,
    last_ping: Option<Instant>,
    reported: bool,
    /// Since when a process has been starting that hasn't said it is ready.
    starting: Option<Instant>,
}

/// How long a process may take to be ready. Loaded machines need seconds; one that takes
/// this long never will be.
const START_LIMIT: Duration = Duration::from_secs(60);

impl Watchdog {
    pub fn new(config: WatchdogConfig) -> Self {
        Self { config, seq: 0, pending: None, last_ping: None, reported: false, starting: None }
    }

    /// For a renderer that is a process started `now`: it can't answer before it says that
    /// it is [`ready`](Self::ready).
    pub fn of_process(config: WatchdogConfig, now: Instant) -> Self {
        Self { starting: Some(now), ..Self::new(config) }
    }

    pub fn ready(&mut self) {
        self.starting = None;
    }

    /// How long the broker may sleep before the next [`Watchdog::tick`] is useful.
    pub fn poll_interval(&self) -> Duration {
        (self.config.interval / 2).clamp(Duration::from_millis(10), Duration::from_millis(500))
    }

    /// Advances the clock.
    pub fn tick(&mut self, now: Instant) -> WatchAction {
        if let Some(since) = self.starting {
            return if now.saturating_duration_since(since) >= START_LIMIT { WatchAction::Kill } else { WatchAction::None };
        }
        match self.pending {
            None => {
                if self.last_ping.is_some_and(|t| now.saturating_duration_since(t) < self.config.interval) {
                    return WatchAction::None;
                }
                self.seq += 1;
                self.pending = Some((self.seq, now));
                self.last_ping = Some(now);
                WatchAction::Ping(self.seq)
            }
            Some((_, since)) => {
                let silent = now.saturating_duration_since(since);
                if silent >= self.config.kill_after {
                    WatchAction::Kill
                } else if silent >= self.config.unresponsive_after && !self.reported {
                    self.reported = true;
                    WatchAction::Unresponsive
                } else {
                    WatchAction::None
                }
            }
        }
    }

    /// A pong arrived. Returns whether the page had been reported unresponsive (so the
    /// UI can clear that). Answers to other pings, stale or invented, are ignored.
    pub fn pong(&mut self, seq: u64) -> bool {
        if self.pending.is_none_or(|(s, _)| s != seq) {
            return false;
        }
        self.pending = None;
        std::mem::take(&mut self.reported)
    }

    /// The user chose to wait: both clocks restart now. Returns whether the page had
    /// been reported unresponsive.
    pub fn wait(&mut self, now: Instant) -> bool {
        if let Some((seq, _)) = self.pending {
            self.pending = Some((seq, now));
        }
        std::mem::take(&mut self.reported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> WatchdogConfig {
        WatchdogConfig {
            interval: Duration::from_secs(2),
            unresponsive_after: Duration::from_secs(10),
            kill_after: Duration::from_secs(30),
        }
    }

    fn secs(t0: Instant, s: u64) -> Instant {
        t0 + Duration::from_secs(s)
    }

    #[test]
    fn a_live_page_is_pinged_every_interval() {
        let t0 = Instant::now();
        let mut w = Watchdog::new(cfg());
        assert_eq!(w.tick(t0), WatchAction::Ping(1));
        assert_eq!(w.tick(secs(t0, 1)), WatchAction::None, "one ping in flight");
        assert!(!w.pong(1));
        assert_eq!(w.tick(secs(t0, 1)), WatchAction::None, "not before the interval");
        assert_eq!(w.tick(secs(t0, 2)), WatchAction::Ping(2));
        assert!(!w.pong(2));
        // Hours of normal operation never escalate.
        let mut now = secs(t0, 2);
        for _ in 0..1000 {
            now += Duration::from_secs(2);
            let WatchAction::Ping(seq) = w.tick(now) else { panic!("expected a ping") };
            assert!(!w.pong(seq));
        }
    }

    #[test]
    fn a_process_that_never_gets_ready_is_killed() {
        let t0 = Instant::now();
        let mut w = Watchdog::of_process(cfg(), t0);
        assert_eq!(w.tick(secs(t0, 59)), WatchAction::None, "it may be slow");
        assert_eq!(w.tick(secs(t0, 60)), WatchAction::Kill);
        let mut w = Watchdog::of_process(cfg(), t0);
        w.ready();
        assert_eq!(w.tick(secs(t0, 60)), WatchAction::Ping(1), "from then on it answers");
    }

    #[test]
    fn a_hung_page_is_reported_once_then_killed() {
        let t0 = Instant::now();
        let mut w = Watchdog::new(cfg());
        assert_eq!(w.tick(t0), WatchAction::Ping(1));
        assert_eq!(w.tick(secs(t0, 9)), WatchAction::None);
        assert_eq!(w.tick(secs(t0, 10)), WatchAction::Unresponsive);
        assert_eq!(w.tick(secs(t0, 11)), WatchAction::None, "reported once");
        assert_eq!(w.tick(secs(t0, 29)), WatchAction::None);
        assert_eq!(w.tick(secs(t0, 30)), WatchAction::Kill);
    }

    #[test]
    fn a_late_answer_clears_the_report() {
        let t0 = Instant::now();
        let mut w = Watchdog::new(cfg());
        w.tick(t0);
        assert_eq!(w.tick(secs(t0, 12)), WatchAction::Unresponsive);
        assert!(w.pong(1), "the UI must hide the unresponsive bar");
        assert_eq!(w.tick(secs(t0, 14)), WatchAction::Ping(2));
    }

    #[test]
    fn waiting_restarts_both_clocks() {
        let t0 = Instant::now();
        let mut w = Watchdog::new(cfg());
        w.tick(t0);
        assert_eq!(w.tick(secs(t0, 10)), WatchAction::Unresponsive);
        assert!(w.wait(secs(t0, 20)));
        assert_eq!(w.tick(secs(t0, 30)), WatchAction::Unresponsive, "asked again 10 s after waiting");
        assert_eq!(w.tick(secs(t0, 49)), WatchAction::None, "no kill 29 s after waiting");
        assert_eq!(w.tick(secs(t0, 50)), WatchAction::Kill);
    }

    #[test]
    fn stale_or_invented_pongs_are_ignored() {
        let t0 = Instant::now();
        let mut w = Watchdog::new(cfg());
        w.tick(t0);
        assert!(!w.pong(7));
        assert!(!w.pong(0));
        assert_eq!(w.tick(secs(t0, 10)), WatchAction::Unresponsive, "still waiting for ping 1");
        assert!(w.pong(1));
        assert!(!w.pong(1), "a repeated answer does nothing");
    }
}
