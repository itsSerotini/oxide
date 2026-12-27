//! KeePassXC itself isn't there for the tests: this one stands in, made from its source.

use std::sync::{Arc, Mutex};

use serde_json::Value;

use super::*;
use crate::store::tests::{Fake, Folder};

/// What the program has, and what its user says.
pub(crate) struct Program {
    secret: SecretKey,
    locked: bool,
    refuses: bool,
    /// Connections: the name, and the key.
    links: Vec<(String, String)>,
    /// Address, user name, password and number.
    pub entries: Vec<(String, String, String, String)>,
    /// Answers come in pieces, with others between.
    odd: bool,
    /// Answers with this nonce instead.
    replay: Option<String>,
    boxes: usize,
}

impl Program {
    pub fn new() -> Arc<Mutex<Self>> {
        let entry = |u: &str, n: &str, p: &str, i: &str| (u.to_string(), n.to_string(), p.to_string(), i.to_string());
        Arc::new(Mutex::new(Self {
            secret: SecretKey::from_bytes(random()),
            locked: false,
            refuses: false,
            links: Vec::new(),
            entries: vec![entry("https://a.test", "ann", "one", "u1"), entry("https://b.test", "bob", "two", "u2")],
            odd: false,
            replay: None,
            boxes: 0,
        }))
    }
}

pub(crate) struct Line {
    program: Arc<Mutex<Program>>,
    client: Option<PublicKey>,
    known: bool,
    out: Vec<u8>,
}

pub(crate) fn dial_to(program: &Arc<Mutex<Program>>) -> Dial {
    let program = program.clone();
    Box::new(move || Some(Box::new(Line { program: program.clone(), client: None, known: false, out: Vec::new() }) as Box<dyn Wire>))
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

impl Line {
    fn error(&mut self, action: &str, code: u32) {
        self.say(json!({ "action": action, "errorCode": code.to_string(), "error": "x" }));
    }

    fn say(&mut self, v: Value) {
        if self.program.lock().unwrap().odd {
            self.out.extend_from_slice(br#"{"action":"database-locked"}"#);
        }
        self.out.extend_from_slice(v.to_string().as_bytes());
    }
}

impl Wire for Line {
    fn send(&mut self, message: &[u8]) -> std::io::Result<()> {
        let m: Value = serde_json::from_slice(message).expect("one whole message");
        let action = text(&m, "action").to_string();
        assert_eq!(B64.decode(text(&m, "clientID")).unwrap().len(), 24);
        let nonce: [u8; 24] = B64.decode(text(&m, "nonce")).unwrap().try_into().unwrap();
        let back = B64.encode(next(&nonce));
        let program = self.program.clone();
        if action == "change-public-keys" {
            let key: [u8; 32] = B64.decode(text(&m, "publicKey")).unwrap().try_into().unwrap();
            self.client = Some(PublicKey::from_bytes(key));
            let mine = B64.encode(program.lock().unwrap().secret.public_key().as_bytes());
            self.say(json!({ "action": action, "publicKey": mine, "version": "2.7.9", "success": "true", "nonce": back }));
            return Ok(());
        }
        let cipher = SalsaBox::new(self.client.as_ref().unwrap(), &program.lock().unwrap().secret);
        let plain = cipher.decrypt(&nonce.into(), &*B64.decode(text(&m, "message")).unwrap()).expect("the box is for this one");
        let inner: Value = serde_json::from_slice(&plain).unwrap();
        assert_eq!(text(&inner, "action"), action);
        let mut p = program.lock().unwrap();
        p.boxes += 1;
        if p.locked {
            // (The user opens it, as they see its window.)
            p.locked = m["triggerUnlock"] != "true";
            drop(p);
            self.error(&action, 1);
            return Ok(());
        }
        if p.refuses {
            drop(p);
            self.error(&action, 6);
            return Ok(());
        }
        let mut answer = json!({ "success": "true", "nonce": back, "version": "2.7.9", "hash": "h" });
        match action.as_str() {
            "get-databasehash" => {}
            "associate" => {
                assert_eq!(text(&inner, "key"), B64.encode(self.client.as_ref().unwrap().as_bytes()));
                let name = format!("oxide {}", p.links.len());
                p.links.push((name.clone(), text(&inner, "idKey").into()));
                answer["id"] = name.into();
                self.known = true;
            }
            "test-associate" => {
                if !p.links.iter().any(|(id, key)| id == text(&inner, "id") && key == text(&inner, "key")) {
                    drop(p);
                    self.error(&action, 8);
                    return Ok(());
                }
                self.known = true;
            }
            _ if !self.known => panic!("{action} before the connection was tested"),
            "get-logins" => {
                assert_eq!(inner["keys"][0]["id"], inner["id"]);
                let all: Vec<Value> = p
                    .entries
                    .iter()
                    .filter(|e| e.0 == text(&inner, "url"))
                    .map(|e| json!({ "login": e.1, "password": e.2, "name": "Entry", "uuid": e.3, "group": "g", "stringFields": [] }))
                    .collect();
                if all.is_empty() {
                    drop(p);
                    self.error(&action, 15);
                    return Ok(());
                }
                (answer["count"], answer["entries"]) = (all.len().into(), all.into());
            }
            "set-login" => {
                let of = |k| text(&inner, k).to_string();
                match p.entries.iter_mut().find(|e| e.3 == text(&inner, "uuid")) {
                    Some(e) => (e.1, e.2) = (of("login"), of("password")),
                    None => {
                        let n = format!("u{}", p.entries.len() + 1);
                        p.entries.push((of("url"), of("login"), of("password"), n));
                    }
                }
                (answer["count"], answer["entries"], answer["error"]) = (Value::Null, Value::Null, "success".into());
                answer.as_object_mut().unwrap().retain(|_, v| !v.is_null());
            }
            "generate-password" => {
                assert!(!text(&inner, "requestID").is_empty());
                self.out.extend_from_slice(b"{}");
                answer["password"] = "made there".into();
            }
            a => panic!("{a}"),
        }
        let outside = p.replay.clone().unwrap_or(back);
        drop(p);
        let sealed = cipher.encrypt(&next(&nonce).into(), answer.to_string().as_bytes()).unwrap();
        self.say(json!({ "action": action, "message": B64.encode(sealed), "nonce": outside }));
        Ok(())
    }

    fn receive(&mut self, _: Instant) -> std::io::Result<Vec<u8>> {
        let n = if self.program.lock().unwrap().odd { self.out.len().min(7) } else { self.out.len() };
        Ok(self.out.drain(..n).collect())
    }
}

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

#[test]
fn whatever_somebody_else_answers_does_no_harm() {
    let dir = Folder::new("xc-noise");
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
