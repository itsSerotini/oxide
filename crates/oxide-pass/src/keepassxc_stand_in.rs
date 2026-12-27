//! KeePassXC itself is not there for the tests: this one stands in, made from its source.
#![allow(clippy::missing_panics_doc)]

use std::sync::{Arc, Mutex};

use serde_json::Value;

use super::*;

/// What the program has, and what its user says.
pub struct Program {
    pub(super) secret: SecretKey,
    pub(super) locked: bool,
    pub(super) refuses: bool,
    /// Connections: the name, and the key.
    pub(super) links: Vec<(String, String)>,
    /// Address, user name, password and number.
    pub entries: Vec<(String, String, String, String)>,
    /// Answers come in pieces, with others between.
    pub(super) odd: bool,
    /// Answers with this nonce instead.
    pub(super) replay: Option<String>,
    pub(super) boxes: usize,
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

pub struct Line {
    program: Arc<Mutex<Program>>,
    client: Option<PublicKey>,
    known: bool,
    out: Vec<u8>,
}

pub fn dial_to(program: &Arc<Mutex<Program>>) -> Dial {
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
