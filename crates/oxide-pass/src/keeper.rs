//! The thread that has the passwords. Whoever wants something of them gives it a piece of
//! work, and hears what came of it: a main password takes a moment to try, and another
//! manager may wait for its user. One piece at a time.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use crate::account::OfSystem;
use crate::keepassxc::{Dial, KeePassXc, Links};
use crate::secret::Secret;
use crate::source::{Kind, Own, PasswordSource, SourceError};
use crate::store::{FILE, State, Store, StoreError};
use crate::verify::{Verified, Verifier};

/// What the user has set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub kind: Kind,
    /// See [`crate::Origin::is_for`].
    pub wide: bool,
    /// With a main password: it is asked for again after so long without use.
    pub lock_after: Option<Duration>,
    /// The user has to prove that it is them before a password is shown.
    pub verify: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { kind: Kind::Oxide, wide: false, lock_after: Some(Duration::from_secs(15 * 60)), verify: true }
    }
}

/// How the user proves who they are.
pub enum Proof {
    /// With Windows, over this window.
    System(isize),
    /// With the main password.
    Main(Secret),
}

/// Who proved it needn't do so again for this long.
const TRUSTED: Duration = Duration::from_secs(60);

/// What the thread has.
pub struct Keep {
    pub store: Store,
    xc: KeePassXc,
    pub options: Options,
    verifier: Verifier,
    proved: Option<Instant>,
    /// They have just proved it for a file with everything.
    pub may_export: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ProofError {
    #[error("Your main password is needed for this.")]
    NeedsPassword,
    #[error("Without that your passwords stay hidden.")]
    No,
    #[error("Windows can't ask who you are. Set a main password to see your passwords here.")]
    CantAsk,
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl Keep {
    /// `dir`: the profile. Nothing is made there before the first password.
    pub fn new(dir: &Path, options: Options, dial: Dial, verifier: Verifier) -> Self {
        Self {
            store: Store::new(&dir.join(FILE), Box::new(OfSystem)),
            xc: KeePassXc::new(Links::new(dir, Box::new(OfSystem)), dial),
            options,
            verifier,
            proved: None,
            may_export: false,
        }
    }

    /// The manager the user has chosen (`None`: they want none).
    pub fn source(&mut self) -> Option<Box<dyn PasswordSource + '_>> {
        match self.options.kind {
            Kind::Oxide => Some(Box::new(Own { store: &mut self.store, wide: self.options.wide })),
            Kind::KeePassXc => Some(Box::new(&mut self.xc)),
            Kind::None => None,
        }
    }

    /// Goes on only if the user proves who they are, or has just done so.
    pub fn prove(&mut self, proof: Proof) -> Result<(), ProofError> {
        if self.proved.is_some_and(|t| t.elapsed() < TRUSTED) || !self.options.verify {
            // (A locked store opens for nobody.)
            return match (self.store.state()?, proof) {
                (State::Locked, Proof::Main(p)) => Ok(self.store.unlock(&p)?),
                (State::Locked, Proof::System(_)) => Err(ProofError::NeedsPassword),
                _ => Ok(()),
            };
        }
        match proof {
            Proof::Main(p) => self.store.unlock(&p)?,
            Proof::System(_) if self.store.has_password()? => return Err(ProofError::NeedsPassword),
            Proof::System(window) => match (self.verifier)(window) {
                Verified::Yes => {}
                Verified::No => return Err(ProofError::No),
                Verified::CantAsk => return Err(ProofError::CantAsk),
            },
        }
        self.proved = Some(Instant::now());
        Ok(())
    }

    /// Locks what a main password opens, and forgets who proved what.
    pub fn lock(&mut self) {
        self.store.lock();
        self.xc.close();
        (self.proved, self.may_export) = (None, false);
    }

    /// The link with KeePassXC goes.
    pub fn unlink(&mut self, dir: &Path) {
        self.xc.close();
        Links::new(dir, Box::new(OfSystem)).remove();
    }
}

/// (So that the same one can be lent again and again.)
impl PasswordSource for &mut KeePassXc {
    fn can(&self) -> crate::source::Can {
        (**self).can()
    }
    fn ready(&mut self) -> Result<crate::source::Ready, SourceError> {
        (**self).ready()
    }
    fn open(&mut self, password: Option<&Secret>) -> Result<(), SourceError> {
        (**self).open(password)
    }
    fn find(&mut self, page: &crate::Origin) -> Result<Vec<crate::source::Choice>, SourceError> {
        (**self).find(page)
    }
    fn get(&mut self, page: &crate::Origin, id: &str) -> Result<(String, Secret), SourceError> {
        (**self).get(page, id)
    }
    fn save(&mut self, page: &crate::Origin, username: &str, password: &Secret) -> Result<(), SourceError> {
        (**self).save(page, username, password)
    }
    fn change(&mut self, page: &crate::Origin, id: &str, username: &str, password: &Secret) -> Result<(), SourceError> {
        (**self).change(page, id, username, password)
    }
    fn make(&mut self, rules: crate::make::Rules) -> Result<Secret, SourceError> {
        (**self).make(rules)
    }
}

type Work<T> = Box<dyn FnOnce(&mut Keep) -> T + Send>;

/// The other end, for the window.
pub struct Keeper<T> {
    work: Sender<Work<T>>,
    done: Receiver<T>,
    waiting: usize,
    pub dir: PathBuf,
}

impl<T: Send + 'static> Keeper<T> {
    /// `wake`: something is done.
    pub fn start(keep: Keep, dir: &Path, wake: Arc<dyn Fn() + Send + Sync>) -> std::io::Result<Self> {
        let (work, todo) = channel::<Work<T>>();
        let (tell, done) = channel();
        std::thread::Builder::new().name("oxide-passwords".into()).spawn(move || run(keep, &todo, &tell, &*wake))?;
        Ok(Self { work, done, waiting: 0, dir: dir.into() })
    }

    pub fn ask(&mut self, f: impl FnOnce(&mut Keep) -> T + Send + 'static) {
        if self.work.send(Box::new(f)).is_ok() {
            self.waiting += 1;
        }
    }

    /// What came of it.
    pub fn heard(&mut self) -> Option<T> {
        let t = self.done.try_recv().ok()?;
        self.waiting -= 1;
        Some(t)
    }

    /// Whether something is still being done.
    pub fn is_busy(&self) -> bool {
        self.waiting > 0
    }
}

fn run<T>(mut keep: Keep, todo: &Receiver<Work<T>>, tell: &Sender<T>, wake: &(dyn Fn() + Send + Sync)) {
    let mut used = Instant::now();
    loop {
        let left = keep.options.lock_after.map(|a| a.saturating_sub(used.elapsed()));
        // (Once locked there is nothing more to wait for.)
        let wait = left.filter(|l| !l.is_zero()).unwrap_or(Duration::from_secs(24 * 3600));
        match todo.recv_timeout(wait) {
            Ok(work) => {
                if keep.options.lock_after.is_some_and(|a| used.elapsed() >= a) {
                    keep.lock();
                }
                if tell.send(work(&mut keep)).is_err() {
                    return;
                }
                used = Instant::now();
                wake();
            }
            Err(RecvTimeoutError::Timeout) => keep.lock(),
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Ready;
    use crate::store::tests::{Folder, open};

    fn keep(dir: &Folder, said: Verified) -> Keep {
        let mut k = Keep::new(&dir.0, Options::default(), Box::new(|| None), Box::new(move |_| said));
        k.store = open(&dir.0.join(FILE));
        k
    }

    #[test]
    fn the_user_proves_who_they_are() {
        let dir = Folder::new("proof");
        let mut k = keep(&dir, Verified::No);
        assert!(matches!(k.prove(Proof::System(0)), Err(ProofError::No)));
        k.verifier = Box::new(|_| Verified::CantAsk);
        assert!(matches!(k.prove(Proof::System(0)), Err(ProofError::CantAsk)));
        k.verifier = Box::new(|_| Verified::Yes);
        k.prove(Proof::System(0)).unwrap();
        // For a while.
        k.verifier = Box::new(|_| Verified::No);
        k.prove(Proof::System(0)).unwrap();
        k.proved = None;
        // With a main password it is that one, whatever Windows says.
        k.store.set_main_password(Some(&Secret::new("main"))).unwrap();
        k.verifier = Box::new(|_| Verified::Yes);
        assert!(matches!(k.prove(Proof::System(0)), Err(ProofError::NeedsPassword)));
        assert!(matches!(k.prove(Proof::Main(Secret::new("x"))), Err(ProofError::Store(StoreError::WrongPassword))));
        k.prove(Proof::Main(Secret::new("main"))).unwrap();
        k.lock();
        assert!(k.proved.is_none() && k.store.list().is_err());
    }

    #[test]
    fn work_is_done_elsewhere_and_the_store_locks_itself() {
        let dir = Folder::new("keeper");
        let mut k = keep(&dir, Verified::Yes);
        k.options.lock_after = Some(Duration::from_millis(200));
        k.store.set_main_password(Some(&Secret::new("main"))).unwrap();
        let (tx, woken) = channel();
        let tx = std::sync::Mutex::new(tx);
        let mut keeper = Keeper::start(
            k,
            &dir.0,
            Arc::new(move || {
                let _ = tx.lock().unwrap().send(());
            }),
        )
        .unwrap();
        let mut ready = || {
            keeper.ask(|k| k.source().unwrap().ready().unwrap());
            woken.recv_timeout(Duration::from_secs(5)).unwrap();
            keeper.heard().unwrap()
        };
        assert_eq!(ready(), Ready::Yes);
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(ready(), Ready::NeedsPassword);
        assert!(!keeper.is_busy() && keeper.heard().is_none());
    }

    #[test]
    fn there_may_be_no_manager() {
        let dir = Folder::new("nomanager");
        let mut k = keep(&dir, Verified::Yes);
        for (kind, there) in [(Kind::Oxide, true), (Kind::KeePassXc, true), (Kind::None, false)] {
            k.options.kind = kind;
            assert_eq!(k.source().is_some(), there);
            assert_eq!(Kind::from_key(kind.key()), kind);
        }
        assert_eq!(Kind::from_key("else"), Kind::Oxide);
    }
}
