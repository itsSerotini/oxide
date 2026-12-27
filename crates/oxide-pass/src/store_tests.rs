use super::*;

/// An account that isn't the system's: which one it is.
pub(crate) struct Fake(pub u8);

impl Account for Fake {
    fn lock(&self, key: &Key, with: &[u8]) -> Option<Vec<u8>> {
        Some(lock::seal(&Key::from_slice(&[self.0; 32]).unwrap(), with, key.bytes()))
    }
    fn open(&self, locked: &[u8], with: &[u8]) -> Option<Key> {
        Key::from_slice(&lock::open(&Key::from_slice(&[self.0; 32]).unwrap(), with, locked)?)
    }
}

/// A system without one.
struct Nobody;

impl Account for Nobody {
    fn lock(&self, _: &Key, _: &[u8]) -> Option<Vec<u8>> {
        None
    }
    fn open(&self, _: &[u8], _: &[u8]) -> Option<Key> {
        None
    }
}

/// A folder that goes at the end.
pub(crate) struct Folder(pub PathBuf);

impl Folder {
    pub(crate) fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("oxide-pass-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn file(&self) -> PathBuf {
        self.0.join(FILE)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn open(path: &Path) -> Store {
    Store::new(path, Box::new(Fake(1))).cheap()
}

fn o(s: &str) -> Origin {
    Origin::parse(s).unwrap()
}

fn names(all: &[Login]) -> Vec<&str> {
    all.iter().map(|l| l.username.as_str()).collect()
}

fn fields(origin: &str, user: &str, password: &str) -> Fields {
    Fields { origin: o(origin), username: user.into(), password: Secret::new(password), note: Secret::new("a note"), name: "A name".into() }
}

/// Everything in the folder, as bytes.
fn on_disk(dir: &Path) -> Vec<u8> {
    std::fs::read_dir(dir).unwrap().flat_map(|f| std::fs::read(f.unwrap().path()).unwrap()).collect()
}

fn has(bytes: &[u8], word: &str) -> bool {
    bytes.windows(word.len()).any(|w| w == word.as_bytes())
}

#[test]
fn passwords_are_kept_and_found_for_their_origin() {
    let dir = Folder::new("kept");
    let mut s = open(&dir.file());
    assert_eq!(s.state().unwrap(), State::New);
    assert!(s.find(&o("a.test"), false).unwrap().is_empty() && !dir.file().exists(), "looking makes no file");
    let id = s.save(&o("https://a.test"), "ann", &Secret::new("qzebra")).unwrap();
    s.save(&o("https://a.test"), "bob", &Secret::new("b")).unwrap();
    s.save(&o("https://b.test"), "cat", &Secret::new("c")).unwrap();
    // The same user again is the same entry.
    assert_eq!(s.save(&o("https://a.test"), "ann", &Secret::new("qzebra2")).unwrap(), id);
    // Over a restart.
    let mut s = open(&dir.file());
    let mut found = s.find(&o("https://a.test"), false).unwrap();
    found.sort_by(|a, b| a.username.cmp(&b.username));
    assert_eq!(names(&found), ["ann", "bob"]);
    assert_eq!(s.get(&id).unwrap().password.show(), "qzebra2");
    assert_eq!(s.list().unwrap().0.len(), 3);
    s.delete(&id).unwrap();
    assert!(matches!(s.get(&id), Err(StoreError::Gone)) && matches!(s.delete(&id), Err(StoreError::Gone)));
    assert_eq!(names(&s.find(&o("https://a.test"), false).unwrap()), ["bob"]);
}

#[test]
fn nothing_of_them_can_be_read_in_the_file() {
    let dir = Folder::new("plain");
    let mut s = open(&dir.file());
    let id = s.add(fields("https://qzebrashop.test", "qannalise", "qhunterpass")).unwrap();
    s.never(&o("https://qneverbank.test")).unwrap();
    s.edit(&id, fields("https://qzebrashop.test", "qannalise", "qsecondpass")).unwrap();
    s.save(&o("https://x.test"), "u", &Secret::new("qthirdpass")).unwrap();
    s.set_main_password(Some(&Secret::new("qmainword"))).unwrap();
    drop(s);
    let all = on_disk(&dir.0);
    for word in ["qzebra", "qannalise", "qhunter", "qsecond", "qneverbank", "qthird", "qmainword", "a note", "A name"] {
        assert!(!has(&all, word), "{word}");
    }
    assert!(has(&all, "protectors"), "(it was the right file)");
}

#[test]
fn another_account_opens_nothing_and_writes_nothing() {
    let dir = Folder::new("account");
    open(&dir.file()).save(&o("a.test"), "ann", &Secret::new("p")).unwrap();
    let before = std::fs::read(dir.file()).unwrap();
    let mut s = Store::new(&dir.file(), Box::new(Fake(2)));
    assert!(matches!(s.state(), Err(StoreError::Account)));
    assert!(matches!(s.save(&o("b.test"), "b", &Secret::new("p")), Err(StoreError::Account)));
    assert!(matches!(s.never(&o("b.test")), Err(StoreError::Account)));
    assert!(matches!(s.import(vec![fields("b.test", "b", "p")]), Err(StoreError::Account)));
    assert!(matches!(s.set_main_password(Some(&Secret::new("m"))), Err(StoreError::Account)));
    assert!(s.find(&o("a.test"), false).is_err());
    drop(s);
    assert_eq!(std::fs::read(dir.file()).unwrap(), before);
    // Put aside it is still there, and a new one begins.
    let mut s = Store::new(&dir.file(), Box::new(Fake(2)));
    let old = s.set_aside().unwrap();
    assert_eq!(std::fs::read(&old).unwrap(), before);
    s.save(&o("b.test"), "b", &Secret::new("p")).unwrap();
    assert_eq!(names(&open(&old).list().unwrap().0), ["ann"]);
}

#[test]
fn a_damaged_file_is_left_alone() {
    let dir = Folder::new("damaged");
    let garbage = b"these were passwords once, and somebody may still be able to save them".repeat(100);
    std::fs::write(dir.file(), &garbage).unwrap();
    let mut s = open(&dir.file());
    assert!(matches!(s.state(), Err(StoreError::Damaged)));
    assert!(s.save(&o("a.test"), "a", &Secret::new("p")).is_err());
    drop(s);
    assert_eq!(std::fs::read(dir.file()).unwrap(), garbage);
    // A database that has lost part of what it needs.
    for sql in [
        "DELETE FROM protectors",
        "DELETE FROM meta WHERE key = 'check'",
        "DROP TABLE meta",
        "UPDATE meta SET value = x'00' WHERE key = 'vault'",
    ] {
        let _ = std::fs::remove_file(dir.file());
        open(&dir.file()).save(&o("a.test"), "a", &Secret::new("p")).unwrap();
        Connection::open(dir.file()).unwrap().execute_batch(sql).unwrap();
        let before = std::fs::read(dir.file()).unwrap();
        let mut s = open(&dir.file());
        assert!(s.save(&o("b.test"), "b", &Secret::new("p")).is_err(), "{sql}");
        assert!(s.state().is_err(), "{sql}");
        drop(s);
        assert_eq!(std::fs::read(dir.file()).unwrap(), before, "{sql}");
    }
    let _ = std::fs::remove_file(dir.file());
    open(&dir.file()).save(&o("a.test"), "a", &Secret::new("p")).unwrap();
    Connection::open(dir.file()).unwrap().execute("UPDATE meta SET value = x'02' WHERE key = 'format'", []).unwrap();
    assert!(matches!(open(&dir.file()).state(), Err(StoreError::Newer)));
}

#[test]
fn entries_cant_be_swapped_or_turned_back() {
    let dir = Folder::new("swapped");
    let mut s = open(&dir.file());
    let a = s.save(&o("https://bank.test"), "ann", &Secret::new("bank")).unwrap();
    let b = s.save(&o("https://evil.test"), "eve", &Secret::new("evil")).unwrap();
    let db = connect(&dir.file()).unwrap();
    let data = |id: &Id| db.query_row("SELECT data FROM entries WHERE id = ?1", [id], |r| r.get::<_, Vec<u8>>(0)).unwrap();
    let (of_a, of_b) = (data(&a), data(&b));
    db.execute("UPDATE entries SET data = ?2 WHERE id = ?1", params![a, of_b]).unwrap();
    db.execute("UPDATE entries SET data = ?2 WHERE id = ?1", params![b, of_a]).unwrap();
    assert!(s.find(&o("https://bank.test"), false).unwrap().is_empty() && s.find(&o("https://evil.test"), false).unwrap().is_empty());
    assert_eq!(s.list().unwrap().1, 2, "the user hears of them");
    assert!(matches!(s.get(&a), Err(StoreError::Damaged)));
    // They stay for whoever can mend them: nor does a new key make them unreadable for good.
    assert!(matches!(s.set_main_password(Some(&Secret::new("m"))), Err(StoreError::Damaged)));
    db.execute("UPDATE entries SET data = ?2 WHERE id = ?1", params![a, of_a]).unwrap();
    assert_eq!(s.get(&a).unwrap().password.show(), "bank");
    db.execute("UPDATE entries SET version = 7 WHERE id = ?1", [a]).unwrap();
    assert!(s.get(&a).is_err());
    s.delete(&b).unwrap();
}

#[test]
fn with_a_main_password_nothing_else_opens_it() {
    let dir = Folder::new("main");
    let mut s = open(&dir.file());
    let id = s.save(&o("a.test"), "ann", &Secret::new("p")).unwrap();
    // Somebody keeps the file as it is now, and the key the account opened.
    let old = dir.0.join("old.db");
    std::fs::copy(dir.file(), &old).unwrap();
    let old_key = s.key().unwrap();
    let old_blob = kind(s.db.as_ref().unwrap(), "account").unwrap().unwrap();
    s.set_main_password(Some(&Secret::new("correct horse"))).unwrap();
    assert_eq!(s.get(&id).unwrap().password.show(), "p", "it stays open here");
    let mut s = open(&dir.file());
    assert_eq!(s.state().unwrap(), State::Locked);
    assert!(matches!(s.find(&o("a.test"), false), Err(StoreError::Locked)));
    assert!(matches!(s.save(&o("a.test"), "x", &Secret::new("p")), Err(StoreError::Locked)));
    assert!(matches!(s.unlock(&Secret::new("wrong")), Err(StoreError::WrongPassword)));
    assert_eq!(s.state().unwrap(), State::Locked);
    s.unlock(&Secret::new("correct horse")).unwrap();
    assert_eq!(s.get(&id).unwrap().password.show(), "p");
    s.lock();
    assert_eq!(s.state().unwrap(), State::Locked);
    // The old key and what the account had are worth nothing.
    let db = Connection::open(dir.file()).unwrap();
    assert_eq!(kind(&db, "account").unwrap(), None);
    assert!(!on_disk(&dir.0).is_empty());
    let bytes = std::fs::read(dir.file()).unwrap();
    assert!(!bytes.windows(old_blob.len()).any(|w| w == old_blob), "nor is it left in the file");
    let m = meta(&db).unwrap();
    assert!(!is_key(&old_key, &m) && read_all(&db, &old_key, &m).unwrap().0.is_empty());
    // And back to the account.
    s.unlock(&Secret::new("correct horse")).unwrap();
    s.set_main_password(None).unwrap();
    let mut s = open(&dir.file());
    assert_eq!((s.state().unwrap(), s.has_password().unwrap()), (State::Open, false));
    assert_eq!(s.get(&id).unwrap().password.show(), "p");
}

#[test]
fn a_window_hears_of_a_new_key() {
    let dir = Folder::new("windows");
    let (mut a, mut b) = (open(&dir.file()), open(&dir.file()));
    a.save(&o("a.test"), "ann", &Secret::new("p")).unwrap();
    b.save(&o("a.test"), "bob", &Secret::new("p")).unwrap();
    assert_eq!(a.list().unwrap().0.len(), 2);
    a.set_main_password(Some(&Secret::new("m"))).unwrap();
    assert!(matches!(b.save(&o("a.test"), "cat", &Secret::new("p")), Err(StoreError::Locked)));
    b.unlock(&Secret::new("m")).unwrap();
    b.save(&o("a.test"), "cat", &Secret::new("p")).unwrap();
    assert_eq!(a.list().unwrap().0.len(), 3);
    a.wipe().unwrap();
    assert_eq!(b.state().unwrap(), State::New);
    b.save(&o("a.test"), "dan", &Secret::new("p")).unwrap();
    assert_eq!(names(&a.list().unwrap().0), ["dan"]);
}

#[test]
fn a_system_without_accounts_needs_a_password() {
    let dir = Folder::new("nobody");
    let mut s = Store::new(&dir.file(), Box::new(Nobody)).cheap();
    assert!(matches!(s.save(&o("a.test"), "a", &Secret::new("p")), Err(StoreError::NeedsPassword)));
    assert_eq!(s.state().unwrap(), State::New);
    s.set_main_password(Some(&Secret::new("m"))).unwrap();
    s.save(&o("a.test"), "a", &Secret::new("p")).unwrap();
    assert!(matches!(s.set_main_password(None), Err(StoreError::NeedsPassword)));
    assert_eq!(s.list().unwrap().0.len(), 1);
}

#[test]
fn what_comes_in_is_there_once() {
    let dir = Folder::new("import");
    let mut s = open(&dir.file());
    s.save(&o("a.test"), "ann", &Secret::new("p")).unwrap();
    let all =
        || vec![fields("a.test", "ann", "p"), fields("a.test", "ann", "other"), fields("b.test", "bob", "p"), fields("b.test", "bob", "p")];
    assert_eq!(s.import(all()).unwrap(), (2, 2));
    assert_eq!(s.import(all()).unwrap(), (0, 4));
    assert_eq!(s.export().unwrap().len(), 3);
    let long = Fields { username: "x".repeat(MAX_TEXT + 1), ..fields("c.test", "", "p") };
    assert!(matches!(s.import(vec![fields("c.test", "c", "p"), long]), Err(StoreError::TooLong)));
    assert_eq!(s.export().unwrap().len(), 3, "all or nothing");
}

#[test]
fn never_is_kept_until_the_user_saves_one() {
    let dir = Folder::new("never");
    let mut s = open(&dir.file());
    let page = o("https://a.test");
    s.never(&page).unwrap();
    s.never(&page).unwrap();
    assert!(s.is_never(&page).unwrap() && !s.is_never(&o("https://b.test")).unwrap());
    assert_eq!(s.nevers().unwrap().len(), 1);
    assert!(s.find(&page, false).unwrap().is_empty() && s.list().unwrap().0.is_empty() && s.export().unwrap().is_empty());
    s.save(&page, "ann", &Secret::new("p")).unwrap();
    assert!(!s.is_never(&page).unwrap());
}

#[test]
fn clearing_takes_what_is_new_or_all() {
    let dir = Folder::new("clear");
    let mut s = open(&dir.file());
    s.clear_since(0).unwrap();
    s.save(&o("a.test"), "ann", &Secret::new("p")).unwrap();
    s.clear_since(now() + 100).unwrap();
    assert_eq!(s.list().unwrap().0.len(), 1);
    s.clear_since(now() - 100).unwrap();
    assert!(s.list().unwrap().0.is_empty());
    s.save(&o("a.test"), "ann", &Secret::new("p")).unwrap();
    s.set_main_password(Some(&Secret::new("m"))).unwrap();
    s.lock();
    assert!(s.clear_since(0).is_err());
    s.wipe().unwrap();
    assert_eq!(s.state().unwrap(), State::New);
    drop(s);
    // One that is no store goes as well.
    std::fs::write(dir.file(), b"garbage that is no database at all, and long enough to be one".repeat(20)).unwrap();
    let mut s = open(&dir.file());
    s.wipe().unwrap();
    assert!(!dir.file().exists());
}

#[test]
fn what_a_newer_oxide_adds_stays() {
    let e: Inside = serde_json::from_str(r#"{"origin":"https://a.test","username":"u","password":"p","totp":"otpauth://x"}"#).unwrap();
    let again: serde_json::Value = serde_json::from_slice(&padded(&e)).unwrap();
    assert_eq!(again["totp"], "otpauth://x");
    assert_eq!(padded(&e).len() % PAD, 0);
}

#[test]
fn nothing_secret_shows_in_errors_and_logs() {
    let f = fields("https://qbank.test", "qann", "qpass");
    let l = Login { id: [1; 16], origin: f.origin.clone(), username: f.username.clone(), name: f.name.clone(), changed: 0 };
    let said = format!("{f:?} {l:?}");
    assert!(!said.contains('q'), "{said}");
}
