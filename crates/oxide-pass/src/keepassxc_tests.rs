use std::sync::{Arc, Mutex};

use super::stand_in::{Program, dial_to};
use super::*;
use crate::store::tests::{Fake, Folder};

fn source(dir: &Folder, p: &Arc<Mutex<Program>>) -> KeePassXc {
    KeePassXc::new(Links::new(&dir.0, Box::new(Fake(1))), dial_to(p))
}

fn page(s: &str) -> Origin {
    Origin::parse(s).unwrap()
}

#[test]
fn it_is_connected_once_and_then_finds_saves_and_changes() {
    for odd in [false, true] {
        let dir = Folder::new(&format!("xc-{odd}"));
        let p = Program::new();
        p.lock().unwrap().odd = odd;
        let mut s = source(&dir, &p);
        assert_eq!(s.ready().unwrap(), Ready::Unlinked);
        assert!(matches!(s.find(&page("a.test")), Err(SourceError::Unlinked)));
        s.open(None).unwrap();
        assert_eq!(s.ready().unwrap(), Ready::Yes);
        // Over a restart of both.
        let mut s = source(&dir, &p);
        let found = s.find(&page("a.test")).unwrap();
        assert_eq!((found.len(), &*found[0].username), (1, "ann"));
        assert_eq!(s.get(&page("a.test"), "u1").unwrap().1.show(), "one");
        assert!(s.get(&page("a.test"), "u2").is_err(), "that is another site's");
        assert!(s.find(&page("c.test")).unwrap().is_empty());
        s.save(&page("c.test"), "cat", &Secret::new("three")).unwrap();
        let found = s.find(&page("c.test")).unwrap();
        s.change(&page("c.test"), &found[0].id, "cat", &Secret::new("four")).unwrap();
        assert_eq!(s.get(&page("c.test"), &found[0].id).unwrap().1.show(), "four");
        assert_eq!(p.lock().unwrap().entries.len(), 3);
        assert_eq!(s.make(Rules::default()).unwrap().show(), "made there");
        assert_eq!(p.lock().unwrap().links.len(), 1);
    }
}

#[test]
fn a_locked_database_is_opened_in_its_own_window() {
    let dir = Folder::new("xc-locked");
    let p = Program::new();
    let mut s = source(&dir, &p);
    s.open(None).unwrap();
    s.close();
    p.lock().unwrap().locked = true;
    assert_eq!(s.ready().unwrap(), Ready::Closed);
    assert!(matches!(s.find(&page("a.test")), Err(SourceError::Closed)));
    s.open(None).unwrap();
    assert_eq!(s.find(&page("a.test")).unwrap().len(), 1);
    p.lock().unwrap().refuses = true;
    assert!(matches!(s.save(&page("a.test"), "x", &Secret::new("p")), Err(SourceError::Refused)));
}

#[test]
fn an_answer_to_something_else_counts_for_nothing() {
    let dir = Folder::new("xc-replay");
    let p = Program::new();
    let mut s = source(&dir, &p);
    s.open(None).unwrap();
    p.lock().unwrap().replay = Some(B64.encode([7; 24]));
    assert!(s.make(Rules::default()).is_err());
    assert!(matches!(s.ready(), Err(SourceError::Other(_))));
}

#[test]
fn the_connection_is_kept_locked() {
    let dir = Folder::new("xc-link");
    let p = Program::new();
    source(&dir, &p).open(None).unwrap();
    let file = std::fs::read(dir.0.join(Links::FILE)).unwrap();
    let key = p.lock().unwrap().links[0].1.clone();
    for word in [key.as_bytes(), b"oxide 0"] {
        assert!(!file.windows(word.len()).any(|w| w == word));
    }
    // Another account can't use it, and a damaged one is none.
    let mut other = KeePassXc::new(Links::new(&dir.0, Box::new(Fake(2))), dial_to(&p));
    assert_eq!(other.ready().unwrap(), Ready::Unlinked);
    for n in 0..file.len() {
        std::fs::write(dir.0.join(Links::FILE), &file[..n]).unwrap();
        assert!(Links::new(&dir.0, Box::new(Fake(1))).read().is_none());
    }
}

/// Says anything at all.
struct Noise(Vec<u8>);

impl Wire for Noise {
    fn send(&mut self, _: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
    fn receive(&mut self, _: Instant) -> std::io::Result<Vec<u8>> {
        Ok(std::mem::take(&mut self.0))
    }
}

/// Never stops.
struct Endless;

impl Wire for Endless {
    fn send(&mut self, _: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
    fn receive(&mut self, _: Instant) -> std::io::Result<Vec<u8>> {
        Ok(b"{}".to_vec())
    }
}

/// Anybody can make a pipe with that name.
#[test]
#[cfg(windows)]
fn only_a_program_of_the_same_user_is_spoken_to() {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows_sys::Win32::System::Pipes::CreateNamedPipeW;
    let name = format!(r"\\.\pipe\oxide-test-{}", std::process::id());
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: the name ends with a zero, and the pipe is closed once, with its owner.
    let _pipe = unsafe {
        let h = CreateNamedPipeW(wide.as_ptr(), PIPE_ACCESS_DUPLEX, 0, 1, 512, 512, 0, std::ptr::null());
        assert!(h as isize != -1);
        OwnedHandle::from_raw_handle(h)
    };
    let ours = std::fs::OpenOptions::new().read(true).write(true).open(&name).unwrap();
    assert!(crate::verify::is_served_by_us(&ours));
    // One of the system's own services.
    if let Ok(theirs) = std::fs::OpenOptions::new().read(true).write(true).open(r"\\.\pipe\lsass") {
        assert!(!crate::verify::is_served_by_us(&theirs));
    }
    let file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
    assert!(!crate::verify::is_served_by_us(&file));
}

#[test]
fn whatever_somebody_else_answers_does_no_harm() {
    let dir = Folder::new("xc-noise");
    let mut s = KeePassXc::new(Links::new(&dir.0, Box::new(Fake(1))), Box::new(|| Some(Box::new(Endless) as Box<dyn Wire>)));
    assert!(s.open(None).is_err());
    let key = B64.encode([1; 32]);
    for said in [
        "".to_string(),
        "{}".repeat(1000),
        "[[[[".into(),
        "{\"action\":".into(),
        "null".into(),
        format!(r#"{{"action":"change-public-keys","publicKey":"{key}","nonce":"x"}}"#),
        r#"{"action":"change-public-keys","publicKey":"AAAA"}"#.into(),
        r#"{"errorCode":{"a":1}}"#.into(),
        format!("{{\"action\":\"{}", "x".repeat(MAX_MESSAGE + 1)),
    ] {
        let mut s = KeePassXc::new(
            Links::new(&dir.0, Box::new(Fake(1))),
            Box::new(move || Some(Box::new(Noise(said.clone().into_bytes())) as Box<dyn Wire>)),
        );
        assert!(s.open(None).is_err());
    }
    let mut s = KeePassXc::new(Links::new(&dir.0, Box::new(Fake(1))), Box::new(|| None));
    assert!(matches!(s.open(None), Err(SourceError::Absent)));
}

#[test]
fn nonces_count_from_the_lowest_byte() {
    let mut n = [0; 24];
    (n[0], n[1]) = (255, 255);
    let mut one = [0; 24];
    one[2] = 1;
    assert_eq!(next(&n), one);
    assert_eq!(next(&[255; 24]), [0; 24]);
}
