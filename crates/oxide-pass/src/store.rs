//! Oxide's own passwords: `Passwords.db`, a file of its own beside the profile's others.
//!
//! - **Every entry is locked by itself** (`lock.rs`), and bound to its number, its version,
//!   the device that wrote it and whether it is deleted: none can be put in another's place.
//!   Sites and user names are locked as well. What can be read without the key is how many
//!   entries there are, about how long each is, and how often it was changed.
//! - **One random key locks all of them.** *Protectors* keep that key in locked form: the
//!   user's Windows account from the start, or a main password. A new kind of protector is a
//!   new row, and changes nothing else. With a main password there is no other one, and the
//!   store gets a new key as it is set: what the account could open before is worth nothing.
//! - **Nothing is ever written over that can't be read.** A file that is damaged, or whose
//!   key doesn't open, stays as it is; the user can put it aside ([`Store::set_aside`]).
//! - Several windows use the file at the same time, each with a key of its own in memory. One
//!   that finds another key in use asks for it anew.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::account::Account;
use crate::lock::{self, Cost};
use crate::origin::Origin;
use crate::secret::{Key, Secret, random};
use crate::sync::Record;

/// The number of an entry: random, so that two devices never give the same.
pub type Id = [u8; 16];

pub const FILE: &str = "Passwords.db";
/// The most entries there may be, those that are deleted among them.
const MOST: i64 = 100_000;
/// What is locked has a length that is a multiple of this.
const PAD: usize = 128;
/// The longest user name or password, in bytes, and the longest note.
pub const MAX_TEXT: usize = 10_000;
pub const MAX_NOTE: usize = 100_000;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("The passwords are locked.")]
    Locked,
    #[error("That isn't the main password.")]
    WrongPassword,
    /// The file is no store, or not a whole one.
    #[error("The file with your passwords is damaged. It was left as it is.")]
    Damaged,
    /// It was locked by another account, or on another computer.
    #[error("Your passwords can't be opened with this Windows account. The file was left as it is.")]
    Account,
    #[error("The file with your passwords is from a newer Oxide.")]
    Newer,
    /// Nothing here locks a key without one.
    #[error("Choose a main password first.")]
    NeedsPassword,
    #[error("The entry isn't there any more.")]
    Gone,
    #[error("That is too long.")]
    TooLong,
    #[error("There is no room for more passwords.")]
    Full,
    // (What SQLite says has no values in it.)
    #[error("The file with your passwords can't be used: {0}")]
    File(#[from] rusqlite::Error),
}

type Result<T> = std::result::Result<T, StoreError>;

/// What an entry has, apart from its number.
#[derive(Clone, PartialEq, Eq)]
pub struct Fields {
    pub origin: Origin,
    pub username: String,
    pub password: Secret,
    pub note: Secret,
    /// What the user calls it, if anything.
    pub name: String,
}

/// What the list shows: never the password.
#[derive(Clone, PartialEq, Eq)]
pub struct Login {
    pub id: Id,
    pub origin: Origin,
    pub username: String,
    pub name: String,
    /// When it was changed last, in seconds since 1970.
    pub changed: i64,
}

// (Which accounts somebody has is nobody else's business either.)
impl std::fmt::Debug for Fields {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Fields(…)")
    }
}
impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Login({:02x?}…)", &self.id[..2])
    }
}

/// What is locked, as JSON: a newer Oxide may add to it, which stays when this one writes it.
#[derive(Serialize, Deserialize)]
struct Inside {
    origin: Origin,
    /// Nothing is to be kept for this origin: there is no password then.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    never: bool,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: Secret,
    #[serde(default)]
    note: Secret,
    #[serde(default)]
    name: String,
    #[serde(default)]
    made: i64,
    #[serde(default)]
    changed: i64,
    #[serde(flatten)]
    more: serde_json::Map<String, serde_json::Value>,
}

impl Inside {
    fn login(self, id: Id) -> Login {
        Login { id, origin: self.origin, username: self.username, name: self.name, changed: self.changed }
    }
}

/// How the store is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// There is no file yet: the first password makes it.
    New,
    Open,
    /// It takes the main password.
    Locked,
}

pub struct Store {
    path: PathBuf,
    db: Option<Connection>,
    account: Box<dyn Account>,
    cost: Cost,
    /// The key, and which one it is.
    key: Option<(Key, Id)>,
}

struct Meta {
    /// This store, and any that was joined with it.
    vault: Id,
    key_id: Id,
    check: Vec<u8>,
    device: Id,
}

/// What an entry is, for its lock.
fn what(vault: &Id, id: &Id, version: u64, device: &Id, deleted: bool) -> Vec<u8> {
    [&b"oxide entry 1"[..], vault, id, &version.to_le_bytes(), device, &[u8::from(deleted)]].concat()
}

/// The same for the store's key in the hands of a protector.
fn what_key(vault: &Id, key_id: &Id, kind: &str) -> Vec<u8> {
    [&b"oxide key 1"[..], vault, key_id, kind.as_bytes()].concat()
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn id(b: Vec<u8>) -> Result<Id> {
    b.try_into().map_err(|_| StoreError::Damaged)
}

/// The rows of a table that must have them.
fn meta(db: &Connection) -> Result<Meta> {
    let get = |k: &str| -> Result<Vec<u8>> {
        db.query_row("SELECT value FROM meta WHERE key = ?1", [k], |r| r.get(0)).optional()?.ok_or(StoreError::Damaged)
    };
    match get("format")?.as_slice() {
        [1] => {}
        [2..=255] => return Err(StoreError::Newer),
        _ => return Err(StoreError::Damaged),
    }
    Ok(Meta { vault: id(get("vault")?)?, key_id: id(get("key-id")?)?, check: get("check")?, device: id(get("device")?)? })
}

fn put_meta(db: &Connection, key: &str, value: &[u8]) -> Result<()> {
    db.execute("INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)", params![key, value])?;
    Ok(())
}

const CHECK: &[u8] = b"this is the key";

fn is_key(key: &Key, m: &Meta) -> bool {
    lock::open(key, &what_key(&m.vault, &m.key_id, "check"), &m.check).is_some_and(|p| **p == *CHECK)
}

fn has_tables(db: &Connection) -> Result<bool> {
    Ok(db.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get::<_, i64>(0))? > 0)
}

impl Store {
    /// The store at `path`, which needn't be there. Nothing is written.
    pub fn new(path: &Path, account: Box<dyn Account>) -> Self {
        Self { path: path.into(), db: None, account, cost: Cost::USUAL, key: None }
    }

    /// A try at a password takes less, for tests.
    #[cfg(test)]
    pub fn cheap(mut self) -> Self {
        self.cost = Cost { memory: 64, passes: 1, lanes: 1 };
        self
    }

    /// The file. `None`: there is none, or nothing is in it yet.
    fn db(&mut self) -> Result<Option<&mut Connection>> {
        if self.db.is_none() {
            if !self.path.exists() {
                self.key = None;
                return Ok(None);
            }
            self.db = Some(connect(&self.path)?);
        }
        let db = self.db.as_mut().expect("just made");
        Ok(if has_tables(db)? { Some(db) } else { None })
    }

    /// Takes the key from memory.
    pub fn lock(&mut self) {
        self.key = None;
    }

    /// The key, if it is known or the account opens it.
    fn key(&mut self) -> Result<Key> {
        let Some(db) = self.db()? else { return Err(StoreError::Gone) };
        // (All of one moment.)
        let (m, locked, passworded) = {
            let tx = db.transaction()?;
            (meta(&tx)?, kind(&tx, "account")?, kind(&tx, "password")?.is_some())
        };
        // (Another window may have changed it.)
        if let Some((key, of)) = &self.key {
            if *of == m.key_id {
                return Ok(key.clone());
            }
            self.key = None;
        }
        let Some(locked) = locked else { return Err(if passworded { StoreError::Locked } else { StoreError::Damaged }) };
        let key = self.account.open(&locked, &what_key(&m.vault, &m.key_id, "account")).ok_or(StoreError::Account)?;
        if !is_key(&key, &m) {
            return Err(StoreError::Damaged);
        }
        self.key = Some((key.clone(), m.key_id));
        Ok(key)
    }

    pub fn state(&mut self) -> Result<State> {
        if self.db()?.is_none() {
            return Ok(State::New);
        }
        match self.key() {
            Ok(_) => Ok(State::Open),
            Err(StoreError::Locked) => Ok(State::Locked),
            Err(e) => Err(e),
        }
    }

    pub fn has_password(&mut self) -> Result<bool> {
        match self.db()? {
            Some(db) => Ok(kind(db, "password")?.is_some()),
            None => Ok(false),
        }
    }

    /// Opens it with the main password, or says that it isn't that one.
    pub fn unlock(&mut self, password: &Secret) -> Result<()> {
        let Some(db) = self.db()? else { return Err(StoreError::Gone) };
        let (m, p) = {
            let tx = db.transaction()?;
            (meta(&tx)?, kind(&tx, "password")?.ok_or(StoreError::Damaged)?)
        };
        let (salt, rest) = p.split_first_chunk::<16>().ok_or(StoreError::Damaged)?;
        let (cost, sealed) = rest.split_first_chunk::<12>().ok_or(StoreError::Damaged)?;
        let with = lock::from_password(password, salt, Cost::from_bytes(cost).ok_or(StoreError::Damaged)?).ok_or(StoreError::Damaged)?;
        // (Salt and cost are part of what makes the key: changed ones give another.)
        let key = lock::open(&with, &what_key(&m.vault, &m.key_id, "password"), sealed)
            .and_then(|k| Key::from_slice(&k))
            .ok_or(StoreError::WrongPassword)?;
        if !is_key(&key, &m) {
            return Err(StoreError::Damaged);
        }
        self.key = Some((key, m.key_id));
        Ok(())
    }

    /// Makes the file, if there is nothing in it yet. `password`: what is to protect it.
    fn begin(&mut self, password: Option<&Secret>) -> Result<()> {
        if self.db()?.is_some() {
            return Ok(());
        }
        if self.db.is_none() {
            if let Some(dir) = self.path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            self.db = Some(connect(&self.path)?);
        }
        let (vault, key) = (random(), Key::random());
        let tx = self.db.as_mut().expect("just made").transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Another window was faster.
        if has_tables(&tx)? {
            return Ok(());
        }
        tx.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value BLOB NOT NULL) WITHOUT ROWID;
             CREATE TABLE protectors (kind TEXT PRIMARY KEY, data BLOB NOT NULL) WITHOUT ROWID;
             CREATE TABLE entries (id BLOB PRIMARY KEY, version INTEGER NOT NULL, device BLOB NOT NULL,
                 deleted INTEGER NOT NULL, data BLOB NOT NULL) WITHOUT ROWID;",
        )?;
        put_meta(&tx, "format", &[1])?;
        put_meta(&tx, "vault", &vault)?;
        put_meta(&tx, "device", &random::<16>())?;
        let key_id = protect(&tx, &vault, &key, password, &*self.account, self.cost)?;
        tx.commit()?;
        self.key = Some((key, key_id));
        Ok(())
    }

    /// Does something with the entries, all of it or nothing.
    fn change<T>(&mut self, f: impl FnOnce(&Transaction<'_>, &Key, &Meta) -> Result<T>) -> Result<T> {
        let key = self.key()?;
        let of = self.key.as_ref().map(|k| k.1);
        let tx = self.db.as_mut().ok_or(StoreError::Gone)?.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let m = meta(&tx)?;
        // Between the two lines above another window may have given it a new key.
        if Some(m.key_id) != of {
            return Err(StoreError::Locked);
        }
        let done = f(&tx, &key, &m)?;
        tx.commit()?;
        Ok(done)
    }

    /// Reads something with the key that is right at that moment: another window may give the
    /// store a new one at any time.
    fn reading<T>(&mut self, f: impl Fn(&Connection, &Key, &Meta) -> Result<T>) -> Result<T> {
        for _ in 0..3 {
            let key = self.key()?;
            let of = self.key.as_ref().map(|k| k.1);
            let tx = self.db.as_mut().ok_or(StoreError::Gone)?.transaction()?;
            let m = meta(&tx)?;
            if Some(m.key_id) == of {
                return f(&tx, &key, &m);
            }
        }
        Err(StoreError::Locked)
    }

    /// Everything that opens, and how many entries don't.
    fn all(&mut self) -> Result<(Vec<(Id, Inside)>, usize)> {
        if self.db()?.is_none() {
            return Ok((Vec::new(), 0));
        }
        self.reading(read_all)
    }

    /// What there is for a page. `wide`: see [`Origin::is_for`]. The newest first.
    pub fn find(&mut self, page: &Origin, wide: bool) -> Result<Vec<Login>> {
        let mut found: Vec<Login> =
            self.all()?.0.into_iter().filter(|(_, e)| !e.never && e.origin.is_for(page, wide)).map(|(id, e)| e.login(id)).collect();
        // (Those of the very origin before others of the site.)
        found.sort_by(|a, b| (&b.origin == page, b.changed, &a.username).cmp(&(&a.origin == page, a.changed, &b.username)));
        Ok(found)
    }

    /// All of them by site and name, and how many can't be read.
    pub fn list(&mut self) -> Result<(Vec<Login>, usize)> {
        let (all, bad) = self.all()?;
        let mut all: Vec<Login> = all.into_iter().filter(|(_, e)| !e.never).map(|(id, e)| e.login(id)).collect();
        all.sort_by(|a, b| {
            (a.origin.site(), a.origin.host(), &a.username, a.id).cmp(&(b.origin.site(), b.origin.host(), &b.username, b.id))
        });
        Ok((all, bad))
    }

    /// One entry with everything in it.
    pub fn get(&mut self, of: &Id) -> Result<Fields> {
        let (_, e) = self.reading(|db, key, m| read(db, key, m, of))?.ok_or(StoreError::Gone)?;
        Ok(Fields { origin: e.origin, username: e.username, password: e.password, note: e.note, name: e.name })
    }

    /// Everything, for a file.
    pub fn export(&mut self) -> Result<Vec<Fields>> {
        let all = self.all()?.0.into_iter().filter(|(_, e)| !e.never);
        Ok(all.map(|(_, e)| Fields { origin: e.origin, username: e.username, password: e.password, note: e.note, name: e.name }).collect())
    }

    /// Keeps a password. If there is one for the same user of that origin, it is changed.
    pub fn save(&mut self, origin: &Origin, username: &str, password: &Secret) -> Result<Id> {
        let of = Fields {
            origin: origin.clone(),
            username: username.into(),
            password: password.clone(),
            note: Secret::default(),
            name: String::new(),
        };
        check(&of)?;
        self.begin(None)?;
        self.change(|tx, key, m| {
            let (all, _) = read_all(tx, key, m)?;
            let mut there = None;
            for (id, e) in all {
                if e.origin != of.origin {
                    continue;
                }
                if e.never {
                    // The user has changed their mind.
                    drop_one(tx, key, m, &id)?;
                } else if e.username == of.username {
                    there = Some(id);
                }
            }
            match there {
                Some(id) => {
                    let (version, mut e) = read(tx, key, m, &id)?.ok_or(StoreError::Gone)?;
                    if e.password != of.password {
                        (e.password, e.changed) = (of.password, now());
                        write(tx, key, m, &id, version + 1, &e)?;
                    }
                    Ok(id)
                }
                None => add(tx, key, m, of),
            }
        })
    }

    /// Adds one as the user has written it, also beside another for the same name.
    pub fn add(&mut self, of: Fields) -> Result<Id> {
        check(&of)?;
        self.begin(None)?;
        self.change(|tx, key, m| add(tx, key, m, of))
    }

    pub fn edit(&mut self, id: &Id, to: Fields) -> Result<()> {
        check(&to)?;
        self.change(|tx, key, m| {
            let (version, mut e) = read(tx, key, m, id)?.ok_or(StoreError::Gone)?;
            (e.origin, e.username, e.password, e.note, e.name) = (to.origin, to.username, to.password, to.note, to.name);
            e.changed = now();
            write(tx, key, m, id, version + 1, &e)
        })
    }

    /// Changes only the password, if the entry is still for an origin that is `right`.
    pub fn set_password_of(&mut self, id: &Id, password: &Secret, right: impl Fn(&Origin) -> bool) -> Result<()> {
        if password.show().len() > MAX_TEXT {
            return Err(StoreError::TooLong);
        }
        self.change(|tx, key, m| {
            let found = read(tx, key, m, id)?.filter(|(_, e)| !e.never && right(&e.origin));
            let (version, mut e) = found.ok_or(StoreError::Gone)?;
            (e.password, e.changed) = (password.clone(), now());
            write(tx, key, m, id, version + 1, &e)
        })
    }

    /// Deletes one. A mark stays, so that other devices do the same.
    pub fn delete(&mut self, id: &Id) -> Result<()> {
        self.change(|tx, key, m| drop_one(tx, key, m, id))
    }

    /// Takes in what a file had: how many are new, and how many were there already. An entry
    /// for the same user of an origin with another password is a new one: which of the two is
    /// right only the user knows.
    pub fn import(&mut self, all: Vec<Fields>) -> Result<(usize, usize)> {
        if all.iter().any(|f| check(f).is_err()) {
            return Err(StoreError::TooLong);
        }
        self.begin(None)?;
        self.change(|tx, key, m| {
            let mut there: std::collections::HashSet<[u8; 32]> =
                read_all(tx, key, m)?.0.iter().filter(|(_, e)| !e.never).map(|(_, e)| same(&e.origin, &e.username, &e.password)).collect();
            let (mut new, mut known) = (0, 0);
            for f in all {
                if there.insert(same(&f.origin, &f.username, &f.password)) {
                    add(tx, key, m, f)?;
                    new += 1;
                } else {
                    known += 1;
                }
            }
            Ok((new, known))
        })
    }

    /// Whether the user wants nothing kept for an origin.
    pub fn is_never(&mut self, page: &Origin) -> Result<bool> {
        Ok(self.all()?.0.iter().any(|(_, e)| e.never && e.origin == *page))
    }

    pub fn nevers(&mut self) -> Result<Vec<(Id, Origin)>> {
        let mut all: Vec<_> = self.all()?.0.into_iter().filter(|(_, e)| e.never).map(|(id, e)| (id, e.origin)).collect();
        all.sort_by(|a, b| a.1.cmp(&b.1));
        Ok(all)
    }

    /// Nothing is to be kept for this origin from now on.
    pub fn never(&mut self, origin: &Origin) -> Result<()> {
        self.begin(None)?;
        self.change(|tx, key, m| {
            if read_all(tx, key, m)?.0.iter().any(|(_, e)| e.never && e.origin == *origin) {
                return Ok(());
            }
            put_new(tx, key, m, &blank(origin.clone(), true)).map(drop)
        })
    }

    /// Deletes what was made or changed since `since`.
    pub fn clear_since(&mut self, since: i64) -> Result<()> {
        if self.db()?.is_none() {
            return Ok(());
        }
        self.change(|tx, key, m| {
            for (id, e) in read_all(tx, key, m)?.0 {
                if e.changed.max(e.made) >= since {
                    drop_one(tx, key, m, &id)?;
                }
            }
            Ok(())
        })
    }

    /// Deletes everything, also what is locked or can't be read: the keys go too, and the main
    /// password with them.
    pub fn wipe(&mut self) -> Result<()> {
        self.key = None;
        if !self.path.exists() {
            return Ok(());
        }
        self.db = None;
        // (Its contents first: another window may hold on to the file.)
        let empty = |db: &mut Connection| -> Result<()> {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute_batch("DROP TABLE IF EXISTS entries; DROP TABLE IF EXISTS protectors; DROP TABLE IF EXISTS meta;")?;
            Ok(tx.commit()?)
        };
        if let Ok(mut db) = connect(&self.path)
            && empty(&mut db).is_ok()
        {
            let _ = db.execute_batch("VACUUM;");
            return Ok(());
        }
        std::fs::remove_file(&self.path).map_err(|_| StoreError::File(rusqlite::Error::InvalidPath("it couldn't be deleted".into())))
    }

    /// Puts a file that can't be used aside, under another name. The next password makes a new
    /// one. Returns where the old one is.
    pub fn set_aside(&mut self) -> Result<PathBuf> {
        (self.db, self.key) = (None, None);
        let to =
            (1..1000).map(|n| self.path.with_file_name(format!("Passwords (old {n}).db"))).find(|p| !p.exists()).ok_or(StoreError::Full)?;
        std::fs::rename(&self.path, &to).map_err(|_| StoreError::File(rusqlite::Error::InvalidPath("it couldn't be renamed".into())))?;
        // (What was left half done is of that file, not of the next one.)
        let journal = |p: &Path| p.with_extension("db-journal");
        let _ = std::fs::rename(journal(&self.path), journal(&to));
        Ok(to)
    }

    /// Protects the store with a main password alone, or (`None`) with the account again. All
    /// of it is locked anew with a new key, so the old one opens nothing any more.
    pub fn set_main_password(&mut self, password: Option<&Secret>) -> Result<()> {
        if password.is_some_and(|p| p.is_empty() || p.show().len() > MAX_TEXT) {
            return Err(StoreError::TooLong);
        }
        if self.db()?.is_none() {
            self.begin(password)?;
            // (Without a key another window has just made it, with a protector of its own.)
            return if self.key.is_some() { Ok(()) } else { Err(StoreError::Locked) };
        }
        let old = self.key()?;
        let of = self.key.as_ref().map(|k| k.1);
        let new = Key::random();
        let tx = self.db.as_mut().ok_or(StoreError::Gone)?.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let m = meta(&tx)?;
        if Some(m.key_id) != of {
            return Err(StoreError::Locked);
        }
        for r in records(&tx)? {
            let w = what(&m.vault, &r.id, r.version, &r.device, r.deleted);
            // What can't be read would be lost for good.
            let plain = lock::open(&old, &w, &r.data).ok_or(StoreError::Damaged)?;
            tx.execute("UPDATE entries SET data = ?2 WHERE id = ?1", params![r.id, lock::seal(&new, &w, &plain)])?;
        }
        let key_id = protect(&tx, &m.vault, &new, password, &*self.account, self.cost)?;
        tx.commit()?;
        self.key = Some((new, key_id));
        // What the old rows left in the file goes too. (It isn't needed for anything.)
        if let Some(db) = &self.db {
            let _ = db.execute_batch("VACUUM;");
        }
        Ok(())
    }

    // ---- syncing ------------------------------------------------------------------------

    /// All entries as they are locked, with those that were deleted.
    pub fn records(&mut self) -> Result<Vec<Record>> {
        match self.db()? {
            Some(db) => records(db),
            None => Ok(Vec::new()),
        }
    }

    /// Joins what another device has into this store ([`crate::sync::join`]). What this
    /// store's key doesn't open isn't of it, whoever sent it. Returns how many changed.
    pub fn take(&mut self, theirs: &[Record]) -> Result<usize> {
        self.change(|tx, key, m| {
            let mut mine: std::collections::HashMap<Id, Record> = records(tx)?.into_iter().map(|r| (r.id, r)).collect();
            let mut changed = 0;
            for t in theirs {
                let w = what(&m.vault, &t.id, t.version, &t.device, t.deleted);
                if i64::try_from(t.version).is_err() || lock::open(key, &w, &t.data).is_none() {
                    continue;
                }
                if mine.get(&t.id).is_none_or(|m| crate::sync::join(m, t) != m) {
                    put_record(tx, t)?;
                    // (The same one may come again, in an older version.)
                    mine.insert(t.id, t.clone());
                    changed += 1;
                }
            }
            Ok(changed)
        })
    }

    /// A second store of the same user on another device, still empty: with this one's key,
    /// which only the user's account will be able to hand over.
    #[cfg(test)]
    pub fn twin(&mut self, path: &Path, account: Box<dyn Account>) -> Result<Store> {
        let key = self.key()?;
        let vault = meta(self.db.as_ref().unwrap())?.vault;
        let mut two = Store::new(path, account).cheap();
        two.begin(None)?;
        let db = two.db.as_ref().unwrap();
        put_meta(db, "vault", &vault)?;
        let key_id = protect(db, &vault, &key, None, &*two.account, two.cost)?;
        two.key = Some((key, key_id));
        Ok(two)
    }
}

fn connect(path: &Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    // What is deleted is written over; and no second file has what this one had.
    db.execute_batch("PRAGMA secure_delete = ON; PRAGMA journal_mode = TRUNCATE; PRAGMA synchronous = FULL; PRAGMA temp_store = MEMORY;")
        .map_err(|e| match e.sqlite_error_code() {
        Some(rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt) => StoreError::Damaged,
        _ => StoreError::File(e),
    })?;
    Ok(db)
}

/// What the protector of this kind keeps.
fn kind(db: &Connection, kind: &str) -> Result<Option<Vec<u8>>> {
    Ok(db.query_row("SELECT data FROM protectors WHERE kind = ?1", [kind], |r| r.get(0)).optional()?)
}

/// Gives the store this key, and one protector. Returns the key's number.
fn protect(db: &Connection, vault: &Id, key: &Key, password: Option<&Secret>, account: &dyn Account, cost: Cost) -> Result<Id> {
    let key_id: Id = random();
    let (kind, data) = match password {
        Some(p) => {
            let salt: [u8; 16] = random();
            let with = lock::from_password(p, &salt, cost).ok_or(StoreError::TooLong)?;
            let sealed = lock::seal(&with, &what_key(vault, &key_id, "password"), key.bytes());
            ("password", [&salt[..], &cost.bytes(), &sealed].concat())
        }
        None => ("account", account.lock(key, &what_key(vault, &key_id, "account")).ok_or(StoreError::NeedsPassword)?),
    };
    db.execute("DELETE FROM protectors", [])?;
    db.execute("INSERT INTO protectors (kind, data) VALUES (?1, ?2)", params![kind, data])?;
    put_meta(db, "key-id", &key_id)?;
    put_meta(db, "check", &lock::seal(key, &what_key(vault, &key_id, "check"), CHECK))?;
    Ok(key_id)
}

fn record(r: &rusqlite::Row<'_>) -> rusqlite::Result<Record> {
    let id = |i| r.get::<_, [u8; 16]>(i);
    Ok(Record { id: id(0)?, version: r.get::<_, i64>(1)?.max(0) as u64, device: id(2)?, deleted: r.get(3)?, data: r.get(4)? })
}

const COLUMNS: &str = "SELECT id, version, device, deleted, data FROM entries";

fn records(db: &Connection) -> Result<Vec<Record>> {
    Ok(db.prepare(COLUMNS)?.query_map([], record)?.collect::<rusqlite::Result<_>>()?)
}

fn unlocked(key: &Key, m: &Meta, r: &Record) -> Option<Inside> {
    let plain = lock::open(key, &what(&m.vault, &r.id, r.version, &r.device, r.deleted), &r.data)?;
    serde_json::from_slice(&plain).ok()
}

fn read_all(db: &Connection, key: &Key, m: &Meta) -> Result<(Vec<(Id, Inside)>, usize)> {
    let (mut all, mut bad) = (Vec::new(), 0);
    for r in records(db)?.iter().filter(|r| !r.deleted) {
        match unlocked(key, m, r) {
            Some(e) => all.push((r.id, e)),
            None => bad += 1,
        }
    }
    if bad > 0 {
        tracing::warn!(bad, "entries of the password store can't be read");
    }
    Ok((all, bad))
}

/// One entry and its version, if it is there and opens.
fn read(db: &Connection, key: &Key, m: &Meta, id: &Id) -> Result<Option<(u64, Inside)>> {
    let r = db.query_row(&format!("{COLUMNS} WHERE id = ?1 AND deleted = 0"), [id], record).optional()?;
    let Some(r) = r else { return Ok(None) };
    Ok(Some((r.version, unlocked(key, m, &r).ok_or(StoreError::Damaged)?)))
}

fn put_record(db: &Connection, r: &Record) -> Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO entries (id, version, device, deleted, data) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![r.id, r.version as i64, r.device, r.deleted, r.data],
    )?;
    Ok(())
}

/// The bytes of an entry, made longer so that its length says little.
fn padded(e: &Inside) -> Zeroizing<Vec<u8>> {
    // (Room for the longest it can get as JSON: no copies are left behind while it grows.)
    let long = 6 * (e.username.len() + e.password.show().len() + e.note.show().len() + e.name.len()) + 16_384;
    let mut out = Zeroizing::new(Vec::with_capacity(long + PAD));
    serde_json::to_writer(&mut *out, e).expect("texts can be written");
    let to = out.len().next_multiple_of(PAD);
    out.resize(to, b' ');
    out
}

fn write(db: &Connection, key: &Key, m: &Meta, id: &Id, version: u64, e: &Inside) -> Result<()> {
    let data = lock::seal(key, &what(&m.vault, id, version, &m.device, false), &padded(e));
    put_record(db, &Record { id: *id, version, device: m.device, deleted: false, data })
}

fn put_new(db: &Connection, key: &Key, m: &Meta, e: &Inside) -> Result<Id> {
    if db.query_row("SELECT count(*) FROM entries", [], |r| r.get::<_, i64>(0))? >= MOST {
        return Err(StoreError::Full);
    }
    let id: Id = random();
    write(db, key, m, &id, 1, e)?;
    Ok(id)
}

fn add(db: &Connection, key: &Key, m: &Meta, of: Fields) -> Result<Id> {
    let mut e = blank(of.origin, false);
    (e.username, e.password, e.note, e.name) = (of.username, of.password, of.note, of.name);
    put_new(db, key, m, &e)
}

fn blank(origin: Origin, never: bool) -> Inside {
    let t = now();
    Inside {
        origin,
        never,
        username: String::new(),
        password: Secret::default(),
        note: Secret::default(),
        name: String::new(),
        made: t,
        changed: t,
        more: Default::default(),
    }
}

/// Leaves only the mark that it is gone: also for one that can't be read any more.
fn drop_one(db: &Connection, key: &Key, m: &Meta, id: &Id) -> Result<()> {
    let version: Option<i64> = db.query_row("SELECT version FROM entries WHERE id = ?1 AND deleted = 0", [id], |r| r.get(0)).optional()?;
    // (The number may be one that somebody has put there.)
    let version = version.ok_or(StoreError::Gone)?.clamp(0, i64::MAX - 1) as u64 + 1;
    let data = lock::seal(key, &what(&m.vault, id, version, &m.device, true), b"");
    put_record(db, &Record { id: *id, version, device: m.device, deleted: true, data })
}

/// The same entry gives the same.
fn same(origin: &Origin, username: &str, password: &Secret) -> [u8; 32] {
    use aws_lc_rs::digest;
    let mut d = digest::Context::new(&digest::SHA256);
    for part in [origin.to_string().as_str(), username, password.show()] {
        d.update(&(part.len() as u64).to_le_bytes());
        d.update(part.as_bytes());
    }
    d.finish().as_ref().try_into().expect("SHA-256 has 32 bytes")
}

fn check(f: &Fields) -> Result<()> {
    let long = [&f.username, &f.name].iter().any(|s| s.len() > MAX_TEXT) || f.password.show().len() > MAX_TEXT;
    if long || f.note.show().len() > MAX_NOTE { Err(StoreError::TooLong) } else { Ok(()) }
}

#[cfg(test)]
#[path = "store_tests.rs"]
pub(crate) mod tests;
