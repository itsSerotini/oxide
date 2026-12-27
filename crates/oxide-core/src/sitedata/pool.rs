//! The few threads on which databases are read and written.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

type Job = Box<dyn FnOnce() + Send>;

const THREADS: usize = 4;
/// Threads one top-level site may have at a time, so that there is always one for others.
const OF_A_SITE: usize = THREADS / 2;

#[derive(Default)]
struct State {
    queue: VecDeque<(Arc<str>, Job)>,
    /// The sites that jobs are being done for.
    running: HashMap<Arc<str>, usize>,
    over: bool,
}

#[derive(Default)]
struct Queue {
    state: Mutex<State>,
    changed: Condvar,
}

impl Queue {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn next(&self) -> Option<(Arc<str>, Job)> {
        let mut s = self.state();
        loop {
            let at = s.queue.iter().position(|(site, _)| s.running.get(site).is_none_or(|n| *n < OF_A_SITE));
            if let Some((site, job)) = at.and_then(|at| s.queue.remove(at)) {
                *s.running.entry(site.clone()).or_default() += 1;
                return Some((site, job));
            }
            // (Those that wait for their site's others may put more in it.)
            if s.over && s.queue.is_empty() && s.running.is_empty() {
                return None;
            }
            s = self.changed.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn work(&self) {
        while let Some((site, job)) = self.next() {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
                tracing::error!("a site's database: a job panicked");
            }
            let mut s = self.state();
            if let Some(n) = s.running.get_mut(&site) {
                *n -= 1;
                if *n == 0 {
                    s.running.remove(&site);
                }
            }
            drop(s);
            self.changed.notify_all();
        }
    }
}

pub(super) struct Pool {
    queue: Arc<Queue>,
    threads: Vec<JoinHandle<()>>,
}

/// Puts jobs in the queue. (A job that isn't done yet puts itself at its end, so that
/// others get their turn.)
#[derive(Clone)]
pub(super) struct Jobs(Arc<Queue>);

impl Jobs {
    /// `site`: the top-level site it is for.
    pub fn run(&self, site: Arc<str>, job: impl FnOnce() + Send + 'static) {
        self.0.state().queue.push_back((site, Box::new(job)));
        self.0.changed.notify_one();
    }
}

impl Pool {
    pub fn new() -> (Self, Jobs) {
        let queue = Arc::new(Queue::default());
        let threads = (0..THREADS)
            .filter_map(|n| {
                let queue = queue.clone();
                std::thread::Builder::new().name(format!("oxide-site-data-{n}")).spawn(move || queue.work()).ok()
            })
            .collect();
        (Self { queue: queue.clone(), threads }, Jobs(queue))
    }

    /// Ends once what is in the queue is done.
    pub fn end(&mut self) {
        self.queue.state().over = true;
        self.queue.changed.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::time::Duration;

    use super::*;

    /// A site whose jobs take forever leaves threads for others.
    #[test]
    fn a_site_never_has_all_threads() {
        let (mut pool, jobs) = Pool::new();
        let (go, wait) = channel::<()>();
        let wait = Arc::new(Mutex::new(wait));
        for _ in 0..THREADS * 2 {
            let wait = wait.clone();
            jobs.run("slow".into(), move || {
                let _ = wait.lock().unwrap().recv();
            });
        }
        let (tx, rx) = channel();
        jobs.run("other".into(), move || tx.send(()).unwrap());
        rx.recv_timeout(Duration::from_secs(20)).expect("the other site has its turn");
        drop(go);
        pool.end();
    }
}
