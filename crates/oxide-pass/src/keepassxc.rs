//! KeePassXC, by the protocol its browser integration speaks: messages over a pipe of this
//! computer, each in a box that only the two ends open (X25519, XSalsa20-Poly1305).
//!
//! The user connects the two once and gives the connection a name in KeePassXC. What proves
//! it later is a key, which is kept locked with the user's account ([`Links`]). KeePassXC
//! decides what is for which address and asks the user there; what it answers is still
//! somebody else's, and is read with care.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use crypto_box::aead::Aead;
use crypto_box::{PublicKey, SalsaBox, SecretKey};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zeroize::Zeroizing;

use crate::account::Account;
use crate::make::Rules;
use crate::origin::Origin;
use crate::secret::{Key, Secret, random};
use crate::source::{Can, Choice, PasswordSource, Ready, SourceError};

/// The longest message either side sends.
const MAX_MESSAGE: usize = 1 << 20;
/// How long an answer takes that nobody is asked for.
const SOON: Duration = Duration::from_secs(3);
/// How long the user has to say yes in KeePassXC.
const ASKED: Duration = Duration::from_secs(90);
/// How long passwords that were found are kept for the choice.
const KEPT: Duration = Duration::from_secs(120);
/// It may say so many things that answer nothing before it answers.
const ASIDES: usize = 100;
const NONCE: usize = 24;
const NO_LOGINS: &str = "KeePassXC has nothing for this page.";

/// The way to KeePassXC.
pub trait Wire: Send {
    fn send(&mut self, message: &[u8]) -> std::io::Result<()>;
    /// What has come, at most until `until`. Empty: nothing did.
    fn receive(&mut self, until: Instant) -> std::io::Result<Vec<u8>>;
}

/// Opens the way anew. `None`: there is nobody.
pub type Dial = Box<dyn FnMut() -> Option<Box<dyn Wire>> + Send>;

/// The connection as KeePassXC knows it.
#[derive(Serialize, Deserialize)]
struct Link {
    /// The name the user gave it there.
    id: String,
    /// Proves that it is this one.
    key: Secret,
}

/// The file with that connection, locked with the user's account.
pub struct Links {
    path: PathBuf,
    account: Box<dyn Account>,
}

const WHAT: &[u8] = b"oxide keepassxc 1";

impl Links {
    pub const FILE: &'static str = "KeePassXC.link";

    pub fn new(dir: &Path, account: Box<dyn Account>) -> Self {
        Self { path: dir.join(Self::FILE), account }
    }

    fn read(&self) -> Option<Link> {
        use std::io::Read;
        let mut b = Vec::new();
        std::fs::File::open(&self.path).ok()?.take(64 << 10).read_to_end(&mut b).ok()?;
        let (n, rest) = b.split_first_chunk::<2>()?;
        let (locked, sealed) = rest.split_at_checked(usize::from(u16::from_le_bytes(*n)))?;
        let key = self.account.open(locked, WHAT)?;
        serde_json::from_slice(&crate::lock::open(&key, WHAT, sealed)?).ok()
    }

    fn write(&self, link: &Link) -> Option<()> {
        let key = Key::random();
        let locked = self.account.lock(&key, WHAT)?;
        let mut plain = Zeroizing::new(Vec::with_capacity(4096));
        serde_json::to_writer(&mut *plain, link).ok()?;
        let n = u16::try_from(locked.len()).ok()?.to_le_bytes();
        let all = [&n[..], &locked, &crate::lock::seal(&key, WHAT, &plain)].concat();
        let part = self.path.with_added_extension("part");
        std::fs::write(&part, all).ok()?;
        std::fs::rename(&part, &self.path).ok()
    }

    /// Forgets the connection.
    pub fn remove(&self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// What is outside the box.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Outer {
    action: Option<String>,
    message: Option<String>,
    nonce: Option<String>,
    public_key: Option<String>,
    /// (A text.)
    error_code: Option<serde_json::Value>,
}

/// What is inside: whatever the answers have.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Inner {
    nonce: Option<String>,
    id: Option<String>,
    entries: Vec<Entry>,
    password: Secret,
    error: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Entry {
    login: String,
    password: Secret,
    name: String,
    uuid: String,
}

struct Session {
    wire: Box<dyn Wire>,
    client: String,
    public: PublicKey,
    cipher: SalsaBox,
    /// What came after the last answer.
    rest: Zeroizing<Vec<u8>>,
}

/// The nonce of the answer: one more, the lowest byte first.
fn next(nonce: &[u8; NONCE]) -> [u8; NONCE] {
    let mut n = *nonce;
    for b in &mut n {
        let (sum, over) = b.overflowing_add(1);
        *b = sum;
        if !over {
            break;
        }
    }
    n
}

/// What an error's number means.
fn error(code: &serde_json::Value) -> SourceError {
    let n = code.as_i64().or_else(|| code.as_str()?.parse().ok()).unwrap_or(0);
    match n {
        1 => SourceError::Closed,
        // (No key, the box doesn't open, no saved connection.)
        3 | 4 | 7 | 8 | 10 | 11 => SourceError::Unlinked,
        6 => SourceError::Refused,
        15 => SourceError::Other(NO_LOGINS),
        _ => SourceError::Other("KeePassXC couldn't do that."),
    }
}

impl Session {
    fn start(mut wire: Box<dyn Wire>) -> Result<Self, SourceError> {
        let secret = SecretKey::from_bytes(random());
        let public = secret.public_key();
        let client = B64.encode(random::<24>());
        let nonce: [u8; NONCE] = random();
        let hello = json!({
            "action": "change-public-keys", "publicKey": B64.encode(public.as_bytes()), "nonce": B64.encode(nonce), "clientID": client,
        });
        wire.send(hello.to_string().as_bytes()).map_err(|_| SourceError::Absent)?;
        let mut me = Self { wire, client, cipher: SalsaBox::new(&public, &secret), public, rest: Default::default() };
        let answer = me.answer("change-public-keys", SOON)?;
        let theirs = answer.public_key.and_then(|k| B64.decode(k).ok()).and_then(|k| <[u8; 32]>::try_from(k).ok());
        let good = answer.nonce.as_deref() == Some(&B64.encode(next(&nonce)));
        let theirs = theirs.filter(|_| good).ok_or(SourceError::Other("KeePassXC's answer can't be understood."))?;
        me.cipher = SalsaBox::new(&PublicKey::from_bytes(theirs), &secret);
        Ok(me)
    }

    /// The next message that answers `action`.
    fn answer(&mut self, action: &str, wait: Duration) -> Result<Outer, SourceError> {
        let until = Instant::now() + wait;
        let mut asides = 0;
        loop {
            while let Some(m) = self.message()? {
                // (One of KeePassXC's own to everybody, and the empty one before a new password.)
                let is_answer = m.error_code.is_some() || m.message.is_some() || m.public_key.is_some();
                if is_answer && m.action.as_deref().is_none_or(|a| a == action) {
                    return Ok(m);
                }
                asides += 1;
                if asides > ASIDES {
                    return Err(SourceError::Other("KeePassXC's answer can't be understood."));
                }
            }
            let more = Zeroizing::new(self.wire.receive(until).map_err(|_| SourceError::Absent)?);
            if more.is_empty() {
                return Err(SourceError::Silent);
            }
            if self.rest.len() + more.len() > MAX_MESSAGE {
                return Err(SourceError::Other("KeePassXC's answer is too long."));
            }
            // (What is in it is still in its box.)
            self.rest.extend_from_slice(&more);
        }
    }

    /// Takes one whole message out of what has come.
    fn message(&mut self) -> Result<Option<Outer>, SourceError> {
        let mut all = serde_json::Deserializer::from_slice(&self.rest).into_iter::<Outer>();
        match all.next() {
            None => Ok(None),
            Some(Ok(m)) => {
                let used = all.byte_offset();
                self.rest.drain(..used);
                Ok(Some(m))
            }
            Some(Err(e)) if e.is_eof() => Ok(None),
            Some(Err(_)) => Err(SourceError::Other("KeePassXC's answer can't be understood.")),
        }
    }

    /// Asks in a box and opens the answer's.
    fn ask(&mut self, action: &str, plain: &[u8], wait: Duration, unlock: bool) -> Result<Inner, SourceError> {
        let nonce: [u8; NONCE] = random();
        let sealed = self.cipher.encrypt(&nonce.into(), plain).map_err(|_| SourceError::Other("That is too long."))?;
        let mut outer = json!({ "action": action, "message": B64.encode(sealed), "nonce": B64.encode(nonce), "clientID": self.client });
        if unlock {
            outer["triggerUnlock"] = "true".into();
        }
        self.wire.send(outer.to_string().as_bytes()).map_err(|_| SourceError::Absent)?;
        let answer = self.answer(action, wait)?;
        if let Some(code) = &answer.error_code {
            return Err(error(code));
        }
        let bad = || SourceError::Other("KeePassXC's answer can't be understood.");
        let want = next(&nonce);
        let sealed = answer.message.and_then(|m| B64.decode(m).ok()).ok_or_else(bad)?;
        // (An answer to something else, or one that was given before, has another nonce.)
        if answer.nonce.as_deref() != Some(&B64.encode(want)) {
            return Err(bad());
        }
        let open = Zeroizing::new(self.cipher.decrypt(&want.into(), sealed.as_slice()).map_err(|_| bad())?);
        let inner: Inner = serde_json::from_slice(&open).map_err(|_| bad())?;
        if inner.nonce.as_ref().is_some_and(|n| *n != B64.encode(want)) {
            return Err(bad());
        }
        Ok(inner)
    }
}

/// Writes JSON that has a password in it, without leaving copies.
fn json_of(v: &impl Serialize) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::with_capacity(256 << 10));
    let _ = serde_json::to_writer(&mut *out, v);
    out
}

pub struct KeePassXc {
    links: Links,
    dial: Dial,
    session: Option<Session>,
    /// The connection was tested since the pipe was opened.
    tested: bool,
    /// What was found last: for which page, when, and the entries.
    found: Option<(Origin, Instant, Vec<Entry>)>,
}

impl KeePassXc {
    pub fn new(links: Links, dial: Dial) -> Self {
        Self { links, dial, session: None, tested: false, found: None }
    }

    /// Forgets what it knows for the moment.
    pub fn close(&mut self) {
        (self.session, self.tested, self.found) = (None, false, None);
    }

    fn ask(&mut self, action: &str, inner: &impl Serialize, wait: Duration, unlock: bool) -> Result<Inner, SourceError> {
        if self.session.is_none() {
            self.tested = false;
            self.session = Some(Session::start((self.dial)().ok_or(SourceError::Absent)?)?);
        }
        let s = self.session.as_mut().expect("just made");
        let r = s.ask(action, &json_of(inner), wait, unlock);
        // After anything that isn't a plain no, the next one begins anew.
        if matches!(r, Err(SourceError::Absent | SourceError::Silent | SourceError::Other(_) | SourceError::Unlinked)) {
            (self.session, self.tested) = (None, false);
        }
        r
    }

    /// Makes sure of the connection. Returns it.
    fn linked(&mut self) -> Result<Link, SourceError> {
        let link = self.links.read().ok_or(SourceError::Unlinked)?;
        if self.session.is_some() && self.tested {
            return Ok(link);
        }
        // (KeePassXC may have been started again since: then the pipe is a new one.)
        let test = json!({ "action": "test-associate", "id": link.id, "key": link.key.show() });
        match self.ask("test-associate", &test, SOON, false) {
            Err(SourceError::Absent | SourceError::Silent) => drop(self.ask("test-associate", &test, SOON, false)?),
            r => drop(r?),
        }
        self.tested = true;
        Ok(link)
    }

    /// Has the user connect the two: KeePassXC asks for a name.
    fn associate(&mut self) -> Result<(), SourceError> {
        self.close();
        // (The first message makes the session, and with it the key that is sent here.)
        let key = B64.encode(random::<32>());
        let session = Session::start((self.dial)().ok_or(SourceError::Absent)?)?;
        let public = B64.encode(session.public.as_bytes());
        self.session = Some(session);
        let r = self.ask("associate", &json!({ "action": "associate", "key": public, "idKey": key }), ASKED, false)?;
        let id = r.id.filter(|i| !i.is_empty() && i.len() < 1000).ok_or(SourceError::Refused)?;
        self.links
            .write(&Link { id, key: Secret::new(key) })
            .ok_or(SourceError::Other("The connection couldn't be kept on this computer."))?;
        self.linked().map(drop)
    }

    fn set(&mut self, page: &Origin, uuid: &str, username: &str, password: &Secret) -> Result<(), SourceError> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Set<'a> {
            action: &'a str,
            url: String,
            submit_url: String,
            id: &'a str,
            login: &'a str,
            password: &'a Secret,
            group: &'a str,
            group_uuid: &'a str,
            uuid: &'a str,
        }
        let link = self.linked()?;
        let url = page.to_string();
        let set = Set {
            action: "set-login",
            url: url.clone(),
            submit_url: url,
            id: &link.id,
            login: username,
            password,
            group: "",
            group_uuid: "",
            uuid,
        };
        self.found = None;
        match self.ask("set-login", &set, ASKED, false)?.error.as_deref() {
            None | Some("" | "success") => Ok(()),
            Some(_) => Err(SourceError::Refused),
        }
    }
}

impl PasswordSource for KeePassXc {
    fn can(&self) -> Can {
        Can { save: true, change: true, make: true, list: false }
    }

    fn ready(&mut self) -> Result<Ready, SourceError> {
        match self.linked() {
            Ok(_) => Ok(Ready::Yes),
            Err(SourceError::Closed) => Ok(Ready::Closed),
            Err(SourceError::Unlinked) => Ok(Ready::Unlinked),
            Err(e) => Err(e),
        }
    }

    fn open(&mut self, _: Option<&Secret>) -> Result<(), SourceError> {
        // Has KeePassXC show its window, if the database is locked. (The answer comes at once.)
        match self.ask("get-databasehash", &json!({ "action": "get-databasehash" }), SOON, true) {
            // What it says next is that the database is open.
            Err(SourceError::Closed) => {
                let until = Instant::now() + ASKED;
                while Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(500));
                    match self.ask("get-databasehash", &json!({ "action": "get-databasehash" }), SOON, false) {
                        Err(SourceError::Closed) => {}
                        r => {
                            r?;
                            break;
                        }
                    }
                }
            }
            r => drop(r?),
        }
        match self.linked() {
            Err(SourceError::Unlinked) => self.associate(),
            r => r.map(drop),
        }
    }

    fn find(&mut self, page: &Origin) -> Result<Vec<Choice>, SourceError> {
        let link = self.linked()?;
        let url = page.to_string();
        let keys = [json!({ "id": link.id, "key": link.key.show() })];
        let ask = json!({ "action": "get-logins", "url": url, "submitUrl": url, "id": link.id, "keys": keys });
        let mut entries = match self.ask("get-logins", &ask, ASKED, false) {
            Ok(r) => r.entries,
            Err(SourceError::Other(NO_LOGINS)) => Vec::new(),
            Err(e) => return Err(e),
        };
        entries.retain(|e| !e.uuid.is_empty());
        entries.truncate(1000);
        let choice = |e: &Entry| Choice { id: e.uuid.clone(), username: e.login.clone(), about: e.name.clone(), other: false };
        let choices = entries.iter().map(choice).collect();
        self.found = Some((page.clone(), Instant::now(), entries));
        Ok(choices)
    }

    fn get(&mut self, page: &Origin, id: &str) -> Result<(String, Secret), SourceError> {
        if !self.found.as_ref().is_some_and(|(p, at, _)| p == page && at.elapsed() < KEPT) {
            self.find(page)?;
        }
        let found = self.found.as_ref().and_then(|(_, _, all)| all.iter().find(|e| e.uuid == id));
        found.map(|e| (e.login.clone(), e.password.clone())).ok_or(SourceError::Store(crate::store::StoreError::Gone))
    }

    fn save(&mut self, page: &Origin, username: &str, password: &Secret) -> Result<(), SourceError> {
        self.set(page, "", username, password)
    }

    fn change(&mut self, page: &Origin, id: &str, username: &str, password: &Secret) -> Result<(), SourceError> {
        // (Only one that it gave for this page.)
        self.get(page, id)?;
        self.set(page, id, username, password)
    }

    /// (The rules are the user's own in KeePassXC, which shows its window for it.)
    fn make(&mut self, _: Rules) -> Result<Secret, SourceError> {
        self.linked()?;
        let id = B64.encode(random::<8>());
        let r = self.ask("generate-password", &json!({ "action": "generate-password", "requestID": id }), ASKED, false)?;
        if r.password.is_empty() { Err(SourceError::Refused) } else { Ok(r.password) }
    }
}

/// The pipe of the KeePassXC this user runs.
#[cfg(windows)]
pub fn dial() -> Option<Box<dyn Wire>> {
    use std::os::windows::fs::OpenOptionsExt;
    let user = std::env::var("USERNAME").ok()?;
    let name = format!(r"\\.\pipe\/org.keepassxc.KeePassXC.BrowserServer_{user}");
    // (It learns who asks, but can't act as them.)
    const SECURITY_IDENTIFICATION: u32 = 1 << 16;
    let file = std::fs::OpenOptions::new().read(true).write(true).security_qos_flags(SECURITY_IDENTIFICATION).open(name).ok()?;
    if !crate::verify::is_served_by_us(&file) {
        tracing::warn!("the pipe of KeePassXC belongs to somebody else");
        return None;
    }
    Some(Box::new(Pipe(file)))
}

/// (On other systems it is a socket, which nothing here opens yet.)
#[cfg(not(windows))]
pub fn dial() -> Option<Box<dyn Wire>> {
    None
}

#[cfg(windows)]
struct Pipe(std::fs::File);

#[cfg(windows)]
impl Wire for Pipe {
    fn send(&mut self, message: &[u8]) -> std::io::Result<()> {
        // (At once: KeePassXC takes what it reads for one message.)
        std::io::Write::write_all(&mut self.0, message)
    }

    fn receive(&mut self, until: Instant) -> std::io::Result<Vec<u8>> {
        use std::os::windows::io::AsRawHandle;
        use std::ptr::null_mut;
        use windows_sys::Win32::System::Pipes::PeekNamedPipe;
        loop {
            let mut there = 0u32;
            // SAFETY: the handle is this file's, and only the number of bytes is asked for.
            if unsafe { PeekNamedPipe(self.0.as_raw_handle(), null_mut(), 0, null_mut(), &mut there, null_mut()) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if there > 0 {
                let mut b = vec![0; (there as usize).min(MAX_MESSAGE)];
                let n = std::io::Read::read(&mut self.0, &mut b)?;
                b.truncate(n);
                return Ok(b);
            }
            if Instant::now() >= until {
                return Ok(Vec::new());
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }
}

#[cfg(any(test, feature = "stand-in"))]
#[path = "keepassxc_stand_in.rs"]
pub mod stand_in;
#[cfg(test)]
#[path = "keepassxc_tests.rs"]
pub(crate) mod tests;
