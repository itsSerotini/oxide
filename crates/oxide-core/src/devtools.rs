//! What DevTools shows that the page snapshot doesn't carry: each tab's console output
//! and network requests.
//!
//! A [`TabLog`] lives on the browser side, one per tab, and starts fresh with every
//! navigation. The broker fills the console from the renderer's `FromPage::Log` and
//! eval results; a [`NetObserver`] on the tab's network client fills the request list.
//! The renderer never learns DevTools exists, apart from answering
//! [`crate::ipc::HostMsg::Eval`].

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

pub use oxide_js::LogLevel;
use oxide_net::{NetObserver, NetRecord};
use parking_lot::Mutex;

/// Entries kept per list; the oldest go first.
pub const LOG_CAPACITY: usize = 1000;
/// Requests the ad blocker stopped that are kept.
pub const STOPPED_CAPACITY: usize = 300;
/// Longest console message kept (characters).
pub const MESSAGE_LIMIT: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleSource {
    /// `console.*` or an uncaught error from the page.
    Page,
    /// Something typed into the DevTools console.
    Input,
    /// The value of an evaluated input.
    Result,
    /// A note from the browser about the page (blocked requests).
    Browser,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleEntry {
    pub level: LogLevel,
    pub source: ConsoleSource,
    pub text: String,
}

#[derive(Debug)]
pub struct TabLog {
    pub console: VecDeque<ConsoleEntry>,
    pub network: VecDeque<NetRecord>,
    /// Requests the ad blocker stopped.
    pub blocked: usize,
    /// The last of them: the address, what it was for, and which list stopped it.
    pub stopped: VecDeque<(String, oxide_net::Destination, oxide_net::filter::BlockedBy)>,
    /// When the navigation started (the network waterfall's origin).
    pub started: Instant,
    /// Bumped on every change, so the UI can tell when to redraw.
    pub version: u64,
}

pub type SharedLog = Arc<Mutex<TabLog>>;

impl Default for TabLog {
    fn default() -> Self {
        Self {
            console: VecDeque::new(),
            network: VecDeque::new(),
            blocked: 0,
            stopped: VecDeque::new(),
            started: Instant::now(),
            version: 0,
        }
    }
}

impl TabLog {
    pub fn shared() -> SharedLog {
        Arc::new(Mutex::new(TabLog::default()))
    }

    pub fn console(&mut self, level: LogLevel, source: ConsoleSource, text: &str) {
        let text: String = text.chars().take(MESSAGE_LIMIT).collect();
        if self.console.len() == LOG_CAPACITY {
            self.console.pop_front();
        }
        self.console.push_back(ConsoleEntry { level, source, text });
        self.version += 1;
    }

    pub fn request(&mut self, record: NetRecord) {
        if self.network.len() == LOG_CAPACITY {
            self.network.pop_front();
        }
        if let Some(by) = &record.blocked {
            self.blocked += 1;
            if self.stopped.len() == STOPPED_CAPACITY {
                self.stopped.pop_front();
            }
            let url = record.url.chars().take(MESSAGE_LIMIT).collect();
            self.stopped.push_back((url, record.destination, by.clone()));
        }
        self.network.push_back(record);
        self.version += 1;
    }

    pub fn clear_console(&mut self) {
        self.console.clear();
        self.version += 1;
    }
}

/// A network observer that records into `log`.
pub fn observer(log: &SharedLog) -> NetObserver {
    let log = Arc::downgrade(log);
    Arc::new(move |record| {
        if let Some(log) = log.upgrade() {
            log.lock().request(record);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_are_bounded_and_versioned() {
        let mut log = TabLog::default();
        for i in 0..LOG_CAPACITY + 5 {
            log.console(LogLevel::Log, ConsoleSource::Page, &format!("m{i}"));
        }
        assert_eq!(log.console.len(), LOG_CAPACITY);
        assert_eq!(log.console.front().unwrap().text, "m5", "oldest dropped first");
        assert_eq!(log.version, (LOG_CAPACITY + 5) as u64);
        log.console(LogLevel::Error, ConsoleSource::Page, &"x".repeat(MESSAGE_LIMIT * 2));
        assert_eq!(log.console.back().unwrap().text.len(), MESSAGE_LIMIT);
        log.clear_console();
        assert!(log.console.is_empty());
    }
}
