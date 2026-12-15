//! Runs page loads on a Tokio runtime and reports back to the UI thread through a channel
//! plus a wake callback (the UI's event-loop proxy). One in-flight load per tab: starting
//! a new navigation aborts the previous one.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use oxide_css::media::MediaContext;
use oxide_net::{HttpsMode, NetClient};
use tokio::runtime::Runtime;
use tokio::task::AbortHandle;
use url::Url;

use crate::TabId;
use crate::page::{Page, PageError, load_page};

#[derive(Debug)]
pub enum LoadEvent {
    Progress { tab: TabId, nav: u64, progress: f32 },
    Done { tab: TabId, nav: u64, result: Result<Arc<Page>, PageError> },
}

pub type Waker = Arc<dyn Fn() + Send + Sync>;

pub struct Loader {
    rt: Runtime,
    net: NetClient,
    tx: Sender<LoadEvent>,
    rx: Receiver<LoadEvent>,
    wake: Waker,
    tasks: HashMap<TabId, AbortHandle>,
}

impl Loader {
    pub fn new(mode: HttpsMode, wake: Waker) -> std::io::Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(8)
            .thread_name("oxide-net")
            .enable_all()
            .build()?;
        let net = {
            let _guard = rt.enter();
            NetClient::new(mode)
        };
        let (tx, rx) = channel();
        Ok(Self { rt, net, tx, rx, wake, tasks: HashMap::new() })
    }

    pub fn net(&self) -> &NetClient {
        &self.net
    }

    pub fn start(&mut self, tab: TabId, nav: u64, url: Url, media: MediaContext) {
        self.cancel(tab);
        let net = self.net.clone();
        let tx = self.tx.clone();
        let wake = self.wake.clone();
        let progress_tx = tx.clone();
        let progress_wake = wake.clone();
        let last = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let progress: Arc<dyn Fn(f32) + Send + Sync> = Arc::new(move |p: f32| {
            // Throttle to ~2% steps so a fast download doesn't flood the UI thread.
            let step = (p * 50.0) as u32;
            if last.swap(step, std::sync::atomic::Ordering::Relaxed) != step {
                let _ = progress_tx.send(LoadEvent::Progress { tab, nav, progress: p });
                progress_wake();
            }
        });
        tracing::debug!(%url, ?tab, nav, "load start");
        let handle = self.rt.spawn(async move {
            let result = load_page(&net, url, media, progress).await.map(Arc::new);
            let _ = tx.send(LoadEvent::Done { tab, nav, result });
            wake();
        });
        self.tasks.insert(tab, handle.abort_handle());
    }

    pub fn cancel(&mut self, tab: TabId) {
        if let Some(h) = self.tasks.remove(&tab) {
            h.abort();
        }
    }

    /// Events that arrived since the last call.
    pub fn drain(&mut self) -> Vec<LoadEvent> {
        let events: Vec<LoadEvent> = self.rx.try_iter().collect();
        for e in &events {
            if let LoadEvent::Done { tab, .. } = e {
                self.tasks.remove(tab);
            }
        }
        events
    }
}
