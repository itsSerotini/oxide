//! The few threads on which databases are read and written.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

type Job = Box<dyn FnOnce() + Send>;

const THREADS: usize = 4;

pub(super) struct Pool {
    tx: Option<Sender<Job>>,
    threads: Vec<JoinHandle<()>>,
}

/// Puts jobs in the queue. (A job that isn't done yet puts itself at its end, so that
/// others get their turn.)
#[derive(Clone)]
pub(super) struct Jobs(Sender<Job>);

impl Jobs {
    pub fn run(&self, job: impl FnOnce() + Send + 'static) {
        let _ = self.0.send(Box::new(job));
    }
}

fn work(rx: &Mutex<Receiver<Job>>) {
    loop {
        let job = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
        let Ok(job) = job else { return };
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
            tracing::error!("a site's database: a job panicked");
        }
    }
}

impl Pool {
    pub fn new() -> (Self, Jobs) {
        let (tx, rx) = channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        let threads = (0..THREADS)
            .filter_map(|n| {
                let rx = rx.clone();
                std::thread::Builder::new().name(format!("oxide-site-data-{n}")).spawn(move || work(&rx)).ok()
            })
            .collect();
        (Self { tx: Some(tx.clone()), threads }, Jobs(tx))
    }

    /// Ends once what is in the queue is done. (Every [`Jobs`] must be gone, or on its way.)
    pub fn end(&mut self) {
        self.tx = None;
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}
