//! With real pages of a local server, and Oxide's own store in a folder of the test.
#![cfg(windows)]

use std::sync::Arc;

use oxide_core::script::HostMsg;
use oxide_pass::keeper::Keep;
use oxide_pass::source::{Offer, Ready};
use oxide_pass::verify::Verified;

use super::hub::{Do, Hub};
use super::*;
use crate::clicks::tests::Bench;

const SIGN_IN: &str = "<title>ready</title><form id=f method=post action=/page>
    <input id=u name=user><input id=p name=pass type=password><button id=go>x</button></form>
    <a id=away href=/page2>x</a><iframe src='OTHER/inner'></iframe>";

const INNER: &str = "<title>in</title><form method=post action=/page><input id=u><input id=p type=password></form>";

const SIGN_UP: &str = "<title>ready</title><div id=all><input id=u type=email>
    <input id=a type=password autocomplete=new-password maxlength=12><input id=b type=password autocomplete=new-password>
    <a id=go onclick=\"fetch('/page', {method: 'POST', body: 'x'}).then(() => document.getElementById('all').remove())\">x</a></div>";

const HIDES: &str = "<title>ready</title><div id=all><input id=u type=email><input id=a type=password autocomplete=new-password>
    <a id=go onclick=\"fetch('/page', {method: 'POST', body: 'x'}).then(() => document.getElementById('all').style.display = 'none')\">x</a></div>
    <a id=more onclick=\"fetch('/page', {method: 'POST', body: 'y'})\">x</a>
    <a id=again onclick=\"document.getElementById('all').style.display = 'block'\">x</a>";

/// Without its name it isn't the same site.
fn hub(b: &Bench) -> Hub {
    let start = |dir: &std::path::Path, o| Keep::new(dir, o, Box::new(|| None), Box::new(|_| Verified::Yes));
    Hub::new(Some(b.dir.clone()), Box::new(start), Arc::new(|| {}))
}

fn bench(name: &str, outer: &'static str) -> Bench {
    let mut b = Bench::new(name, outer, INNER);
    b.hub = Some(hub(&b));
    b
}

fn value(b: &Bench, tab: TabId, id: &str) -> String {
    let (_, p) = b.shell.page_of(tab).unwrap();
    p.form.value(&p.document, b.by_id(tab, id))
}

/// The user clicks in a field.
fn press(b: &mut Bench, tab: TabId, id: &str) {
    let n = b.by_id(tab, id);
    b.clicks.button(&b.shell, tab, 0);
    let nav = b.shell.page_of(tab).unwrap().0;
    b.shell.passwords.came(tab, nav, Some(n));
    b.loader.send(tab, HostMsg::PointerDown(Some(n), 0));
    b.loader.send(tab, HostMsg::PointerUp(Some(n), 0));
}

/// The user types in a field.
fn types(b: &mut Bench, tab: TabId, id: &str, text: &str) {
    press(b, tab, id);
    let n = b.by_id(tab, id);
    b.until(|b| b.shell.page_of(tab).is_some_and(|(_, p)| p.form.focus == Some(n)));
    let nav = b.shell.page_of(tab).unwrap().0;
    b.shell.passwords.typed_in(tab, nav, n);
    b.loader.send(tab, HostMsg::Paste(text.into()));
    b.until(|b| value(b, tab, id) == text);
}

fn settle(b: &mut Bench) {
    for _ in 0..60 {
        b.turn();
    }
}

fn stage(b: &Bench) -> Option<Stage> {
    b.shell.passwords.list.as_ref().map(|l| l.stage.clone())
}

fn names(b: &Bench) -> Option<Vec<String>> {
    match stage(b)? {
        Stage::There(Ready::Yes, all) => Some(all.into_iter().map(|c| c.username).collect()),
        _ => None,
    }
}

fn first(b: &Bench) -> String {
    let Some(Stage::There(_, all)) = stage(b) else { panic!("no list") };
    all[0].id.clone()
}

fn asked(b: &Bench) -> Option<(u64, String, String)> {
    let s = b.shell.passwords.save_of(b.tab)?;
    Some((s.number, s.username.clone(), s.password.show().into()))
}

fn back(b: &mut Bench) {
    let tab = b.tab;
    let url = b.shell.browser.tab_any(tab).unwrap().url().to_string();
    let home = oxide_net::Url::parse(&url).unwrap().join("/").unwrap();
    b.shell.browser.navigate(tab, home.as_str());
    b.until(|b| {
        b.shell.page_of(tab).is_some_and(|(_, p)| p.title.as_deref() == Some("ready")) && b.shell.frames.all().any(|f| f.page().is_some())
    });
}

/// The way it goes: signing in, keeping the password, and signing in with it after a restart.
#[test]
fn a_password_is_kept_and_filled_in_again() {
    let mut b = bench("pw-in", SIGN_IN);
    let tab = b.tab;
    types(&mut b, tab, "u", "ann");
    types(&mut b, tab, "p", "sesame 1");
    assert!(asked(&b).is_none(), "nothing was sent yet");
    b.click(tab, "go");
    b.until(|b| asked(b).is_some());
    let (n, user, password) = asked(&b).unwrap();
    assert_eq!((user.as_str(), password.as_str()), ("ann", "sesame 1"));
    assert_eq!(b.shell.passwords.save_of(tab).unwrap().offer, Some(Offer::New));
    b.password(PasswordAction::Save(n, None));
    b.until(|b| asked(b).is_none());

    // The file has nothing of it that can be read.
    let file = std::fs::read(b.dir.join(oxide_pass::store::FILE)).unwrap();
    for text in ["sesame 1", "ann", "127.0.0.1"] {
        assert!(!file.windows(text.len()).any(|w| w == text.as_bytes()), "{text}");
    }

    // Another start.
    b.hub = Some(hub(&b));
    back(&mut b);
    press(&mut b, tab, "p");
    b.until(|b| names(b).is_some());
    assert_eq!(names(&b).unwrap(), ["ann"]);
    assert_eq!((value(&b, tab, "u"), value(&b, tab, "p")), (String::new(), String::new()), "not before the user chooses");
    let id = first(&b);
    b.password(PasswordAction::Pick(id));
    b.until(|b| value(b, tab, "p") == "sesame 1");
    assert_eq!(value(&b, tab, "u"), "ann");
    assert!(b.shell.passwords.list.is_none());
    let frame = b.frame();
    assert_eq!(value(&b, frame, "p"), "", "only where it was chosen");
    // It is known: nobody is asked.
    b.click(tab, "go");
    b.until(|b| b.shell.page_of(tab).is_some_and(|(_, p)| p.title.as_deref() == Some("page")));
    settle(&mut b);
    assert!(asked(&b).is_none() && b.shell.passwords.saves.is_empty());

    // Another one for the same name changes what is there.
    back(&mut b);
    types(&mut b, tab, "u", "ann");
    types(&mut b, tab, "p", "sesame 2");
    b.click(tab, "go");
    b.until(|b| asked(b).is_some());
    assert!(matches!(b.shell.passwords.save_of(tab).unwrap().offer, Some(Offer::Change(_))));
    // Never for this site: no more questions.
    let n = asked(&b).unwrap().0;
    b.password(PasswordAction::Never(n));
    b.until(|b| b.shell.passwords.saves.is_empty());
    back(&mut b);
    types(&mut b, tab, "p", "sesame 3");
    b.click(tab, "go");
    b.until(|b| b.shell.page_of(tab).is_some_and(|(_, p)| p.title.as_deref() == Some("page")));
    settle(&mut b);
    assert!(b.shell.passwords.saves.is_empty());
}

/// A page of another origin in a frame has its own, and gets nothing of the page around it.
#[test]
fn a_frame_is_asked_about_as_what_it_is() {
    let mut b = bench("pw-frame", SIGN_IN);
    let (tab, frame) = (b.tab, b.frame());
    types(&mut b, tab, "u", "ann");
    types(&mut b, tab, "p", "outer");
    b.click(tab, "go");
    b.until(|b| asked(b).is_some());
    let n = asked(&b).unwrap().0;
    b.password(PasswordAction::Save(n, None));
    b.until(|b| asked(b).is_none());
    back(&mut b);
    let _ = frame;
    let frame = b.frame();
    press(&mut b, frame, "p");
    b.until(|b| names(b).is_some());
    let l = b.shell.passwords.list.as_ref().unwrap();
    assert!(l.origin.host() == "localhost" && l.at.tab == frame && !draw::is_worth_it(l));
    assert_eq!(names(&b).unwrap(), Vec::<String>::new());

    // The page goes elsewhere between the list and the choice: nothing is filled in there.
    press(&mut b, tab, "p");
    b.until(|b| names(b).is_some_and(|n| n == ["ann"]));
    let id = first(&b);
    let list = b.shell.passwords.list.clone().unwrap();
    b.click(tab, "away");
    b.until(|b| b.shell.page_of(tab).is_some_and(|(_, p)| p.title.as_deref() == Some("page")));
    assert!(b.shell.passwords.list.is_none(), "the list goes with the page");
    b.shell.passwords.list = Some(list);
    b.password(PasswordAction::Pick(id));
    settle(&mut b);
    assert!(b.shell.passwords.list.is_none() && b.shell.passwords.filled.is_none());
}

/// A page may hide the fields and keep them, with what is in them.
#[test]
fn hidden_fields_are_asked_about_once() {
    for made in [true, false] {
        let mut b = bench(if made { "pw-hide-made" } else { "pw-hide" }, HIDES);
        b.text = Some(oxide_gfx::TextSystem::new());
        let tab = b.tab;
        types(&mut b, tab, "u", "ann");
        if made {
            press(&mut b, tab, "a");
            b.until(|b| b.shell.passwords.list.as_ref().is_some_and(|l| l.made.is_some()));
            b.password(PasswordAction::Make);
            b.until(|b| !value(b, tab, "a").is_empty());
        } else {
            types(&mut b, tab, "a", "sesame 1");
        }
        b.click(tab, "go");
        b.until(|b| b.shell.passwords.save_of(tab).is_some_and(|s| s.offer.is_some()));
        let n = asked(&b).unwrap().0;
        settle(&mut b);
        assert_eq!(asked(&b).unwrap().0, n, "it is the same question");
        // The user has closed it, and the page sends something else.
        b.shell.passwords.drop_save(n);
        b.click(tab, "more");
        settle(&mut b);
        assert!(asked(&b).is_none(), "nobody typed anything since");
        // The fields come back, and are sent again.
        b.click(tab, "again");
        settle(&mut b);
        b.click(tab, "go");
        b.until(|b| asked(b).is_some());
    }
}

/// Signing up on a page that sends what was typed with a script, and with a password made here.
#[test]
fn a_new_password_is_made_and_kept() {
    let mut b = bench("pw-up", SIGN_UP);
    let tab = b.tab;
    types(&mut b, tab, "u", "ann@a.test");
    press(&mut b, tab, "a");
    b.until(|b| b.shell.passwords.list.as_ref().is_some_and(|l| l.made.is_some()));
    let made = b.shell.passwords.list.as_ref().unwrap().made.clone().unwrap();
    assert_eq!(made.show().chars().count(), 12, "as many as the field takes");
    b.password(PasswordAction::Make);
    b.until(|b| value(b, tab, "b") == made.show());
    assert_eq!(value(&b, tab, "a"), made.show());
    b.click(tab, "go");
    b.until(|b| asked(b).is_some());
    let (_, user, password) = asked(&b).unwrap();
    assert_eq!((user.as_str(), password.as_str()), ("ann@a.test", made.show()));
    // Another manager answers instead, and has nothing of Oxide's own.
    b.password(PasswordAction::Use(Kind::None));
    b.turn();
    assert!(b.shell.passwords.saves.is_empty() && b.shell.settings.get("passwords.manager") == "none");
}

/// Nothing of a private window is kept, and nothing is shown there until the user asks.
#[test]
fn a_private_window_only_fills_when_asked() {
    let mut b = bench("pw-private", SIGN_IN);
    let tab = b.tab;
    let (_, page) = b.shell.page_of(tab).unwrap();
    let origin = Origin::of(&page.url).unwrap();
    let entry = oxide_pass::store::Fields {
        origin,
        username: "ann".into(),
        password: Secret::new("x"),
        note: Secret::default(),
        name: String::new(),
    };
    b.password(PasswordAction::Page(Do::Add(entry)));
    b.shell.private = true;
    press(&mut b, tab, "p");
    let n = b.by_id(tab, "p");
    b.until(|b| b.shell.page_of(tab).unwrap().1.form.focus == Some(n));
    settle(&mut b);
    assert!(b.shell.passwords.list.is_none());
    let (nav, page) = b.shell.page_of(tab).unwrap();
    let mut st = std::mem::take(&mut b.shell.passwords);
    assert!(st.open(&b.shell, At { tab, nav, node: n }, &page, true));
    b.shell.passwords = st;
    b.until(|b| names(b).is_some());
    let id = first(&b);
    b.password(PasswordAction::Pick(id));
    b.until(|b| value(b, tab, "p") == "x");

    b.click(tab, "go");
    b.until(|b| b.shell.page_of(tab).is_some_and(|(_, p)| p.title.as_deref() == Some("page")));
    settle(&mut b);
    assert!(b.shell.passwords.saves.is_empty() && b.shell.passwords.typed.is_empty());
}

#[test]
fn only_secure_pages_have_passwords() {
    let origin = |url: &str| {
        let mut s = Settings::default();
        let url = oxide_net::Url::parse(url).unwrap();
        let before = allowed(&url, &s).map(|o| o.to_string());
        s.set("passwords.plain", "1");
        (before, allowed(&url, &s).is_some())
    };
    assert_eq!(origin("https://a.test/x"), (Some("https://a.test".into()), true));
    assert_eq!(origin("http://a.test/x"), (None, true));
    assert_eq!(origin("http://localhost:8/x"), (Some("http://localhost:8".into()), true));
    assert_eq!(origin("about:blank"), (None, false));
}

const CHANGE: &str =
    "<title>ready</title><input id=u name=user autocomplete=username><input id=old type=password autocomplete=current-password>
    <input id=a type=password autocomplete=new-password><input id=b type=password autocomplete=new-password>
    <a id=go onclick=\"fetch('/page', {method: 'POST', body: 'x'}).then(() => { location = '/page' })\">x</a>";

const TELLS: &str = "<title>ready</title><input id=u name=user><input id=p type=password><input id=c type=checkbox>
    <input id=fixed type=password readonly><script>
    let heard = '';
    for (const what of ['input', 'change']) document.addEventListener(what, (e) => {
      heard += `${what} ${e.target.id} ${e.target.value} ${e.isTrusted};`;
      document.title = heard;
    });
    </script><a id=fail onclick=\"fetch('/page', {method: 'POST', body: 'x'})\">x</a>
    <a id=open onclick=\"document.getElementById('p').focus()\">x</a>";

/// Signs in with KeePassXC, chosen in the list, and goes back to Oxide's own.
#[test]
fn another_manager_takes_one_choice() {
    let mut b = bench("pw-xc", SIGN_IN);
    let tab = b.tab;
    let site = Origin::of(&b.shell.page_of(tab).unwrap().1.url).unwrap().to_string();
    let program = oxide_pass::keepassxc::stand_in::Program::new();
    program.lock().unwrap().entries.push((site.clone(), "xena".into(), "from there".into(), "u3".into()));
    let there = program.clone();
    let start =
        move |dir: &std::path::Path, o| Keep::new(dir, o, oxide_pass::keepassxc::stand_in::dial_to(&there), Box::new(|_| Verified::Yes));
    b.hub = Some(Hub::new(Some(b.dir.clone()), Box::new(start), Arc::new(|| {})));
    let own = oxide_pass::store::Fields {
        origin: Origin::parse(&site).unwrap(),
        username: "ann".into(),
        password: Secret::new("own"),
        note: Secret::default(),
        name: String::new(),
    };
    b.password(PasswordAction::Page(Do::Add(own)));
    press(&mut b, tab, "p");
    b.until(|b| names(b).is_some_and(|n| n == ["ann"]));

    b.password(PasswordAction::Use(Kind::KeePassXc));
    b.until(|b| matches!(stage(b), Some(Stage::There(Ready::Unlinked, _))));
    b.password(PasswordAction::Open);
    b.until(|b| names(b).is_some_and(|n| n == ["xena"]));
    let id = first(&b);
    b.password(PasswordAction::Pick(id));
    b.until(|b| value(b, tab, "p") == "from there");
    back(&mut b);
    types(&mut b, tab, "u", "new one");
    types(&mut b, tab, "p", "kept there");
    b.click(tab, "go");
    b.until(|b| asked(b).is_some());
    let n = asked(&b).unwrap().0;
    b.password(PasswordAction::Save(n, None));
    b.until(|b| asked(b).is_none());
    assert_eq!(program.lock().unwrap().entries.last().map(|e| (e.0.clone(), e.2.clone())), Some((site, "kept there".into())));

    // Oxide's own has what it had.
    back(&mut b);
    b.password(PasswordAction::Use(Kind::Oxide));
    press(&mut b, tab, "p");
    b.until(|b| names(b).is_some_and(|n| n == ["ann"]));
}

/// A new password in place of the old one, on the page for that.
#[test]
fn a_changed_password_is_offered_for_its_entry() {
    let mut b = bench("pw-change", CHANGE);
    let tab = b.tab;
    let origin = Origin::of(&b.shell.page_of(tab).unwrap().1.url).unwrap();
    let entry = oxide_pass::store::Fields {
        origin,
        username: "ann".into(),
        password: Secret::new("old one"),
        note: Secret::default(),
        name: String::new(),
    };
    b.password(PasswordAction::Page(Do::Add(entry)));
    for (field, text) in [("u", "ann"), ("old", "old one"), ("a", "new one"), ("b", "new one")] {
        types(&mut b, tab, field, text);
    }
    b.click(tab, "go");
    b.until(|b| asked(b).is_some());
    let (_, user, password) = asked(&b).unwrap();
    assert_eq!((user.as_str(), password.as_str()), ("ann", "new one"));
    assert!(matches!(b.shell.passwords.save_of(tab).unwrap().offer, Some(Offer::Change(_))));
}

/// A page's scripts hear of what is filled in as of typing. They open no list, and a sign-in
/// that failed is no reason to ask.
#[test]
fn scripts_hear_of_it_and_start_nothing() {
    let mut b = bench("pw-tells", TELLS);
    let tab = b.tab;
    // Whatever is asked for, only a text field that can be typed in takes it.
    let all = ["c", "fixed"].map(|i| (b.by_id(tab, i), oxide_core::script::Hidden("x".into())));
    b.loader.send(tab, HostMsg::Fill(all.to_vec()));
    b.loader.send(tab, HostMsg::Fill(vec![(oxide_html::NodeId(999_999), oxide_core::script::Hidden("x".into()))]));
    b.loader.send(tab, HostMsg::Fill(vec![(b.by_id(tab, "p"), oxide_core::script::Hidden("s3".into()))]));
    b.until(|b| b.shell.page_of(tab).unwrap().1.title.as_deref().is_some_and(|t| t.contains("change p")));
    assert_eq!(b.shell.page_of(tab).unwrap().1.title.as_deref(), Some("input p s3 true;change p s3 true;"));
    assert_eq!(value(&b, tab, "fixed"), "");

    b.by_script(tab, "open");
    let n = b.by_id(tab, "p");
    b.until(|b| b.shell.page_of(tab).unwrap().1.form.focus == Some(n));
    settle(&mut b);
    assert!(b.shell.passwords.list.is_none());

    types(&mut b, tab, "u", "ann");
    b.click(tab, "fail");
    settle(&mut b);
    assert!(b.shell.passwords.saves.is_empty());
}

const SHOWS: &str = "<title>ready</title><form id=f method=post action=/page><input id=u name=user><input id=p type=password></form>
    <a id=show onclick=\"document.getElementById('p').type = 'text'\">x</a>
    <a id=puts onclick=\"document.getElementById('u').value = 'ann'; document.getElementById('p').value = 'guess';
        document.getElementById('f').submit()\">x</a>";

/// What a page puts in its fields itself is asked about nowhere: whether there is a question
/// would tell it what is kept. And a field that shows what is in it gets no password.
#[test]
fn a_page_gets_and_learns_nothing_by_itself() {
    let mut b = bench("pw-shows", SHOWS);
    let tab = b.tab;
    let entry = oxide_pass::store::Fields {
        origin: Origin::of(&b.shell.page_of(tab).unwrap().1.url).unwrap(),
        username: "ann".into(),
        password: Secret::new("x"),
        note: Secret::default(),
        name: String::new(),
    };
    b.password(PasswordAction::Page(Do::Add(entry)));
    press(&mut b, tab, "p");
    b.until(|b| names(b).is_some());
    // (It has only just come up.)
    b.shell.passwords.step(&b.shell.settings, 1);
    assert!(b.shell.passwords.choose(&b.shell.settings).is_some() && !b.shell.passwords.is_settled(Instant::now()));
    let id = first(&b);
    b.by_script(tab, "show");
    let n = b.by_id(tab, "p");
    b.until(|b| {
        let doc = &b.shell.page_of(tab).unwrap().1.document;
        oxide_html::form::input_type(doc, n).as_deref() == Some("text")
    });
    b.password(PasswordAction::Pick(id));
    b.until(|b| value(b, tab, "u") == "ann");
    settle(&mut b);
    assert_eq!(value(&b, tab, "p"), "");

    let mut b = bench("pw-puts", SHOWS);
    let tab = b.tab;
    b.click(tab, "puts");
    b.until(|b| b.shell.page_of(tab).is_some_and(|(_, p)| p.title.as_deref() == Some("page")));
    settle(&mut b);
    assert!(b.shell.passwords.saves.is_empty() && b.shell.passwords.typed.is_empty());
}

/// Nobody turns the question who they are off without answering it.
#[test]
fn doing_without_proof_takes_proof() {
    for (said, after) in [(Verified::No, "1"), (Verified::CantAsk, "1"), (Verified::Yes, "0")] {
        let mut b = bench("pw-proof", SIGN_IN);
        let start = move |dir: &std::path::Path, o| Keep::new(dir, o, Box::new(|| None), Box::new(move |_| said));
        b.hub = Some(Hub::new(Some(b.dir.clone()), Box::new(start), Arc::new(|| {})));
        b.password(PasswordAction::Page(Do::NoProof(None)));
        settle(&mut b);
        assert_eq!(b.shell.settings.get("passwords.verify"), after);
    }
}

/// Nothing of a file is lost without a word: the user is told to delete it.
#[test]
fn what_a_file_loses_is_said() {
    let mut b = bench("pw-loses", SIGN_IN);
    let from = b.dir.join("in.csv");
    std::fs::create_dir_all(&b.dir).unwrap();
    let two = "https://a.test/x,https://id.a.test/y,https://a.test/z,androidapp://a";
    std::fs::write(&from, format!("login_uri,login_username,login_password,login_totp\n\"{two}\",ann,one,otpauth://totp/x\n")).unwrap();
    b.password(PasswordAction::Page(Do::Read(from)));
    b.until(|b| b.shell.passwords_page.preview().is_some());
    let seen = b.shell.passwords_page.preview().cloned().unwrap();
    let origins: Vec<String> = seen.all.iter().map(|f| f.origin.to_string()).collect();
    assert_eq!(origins, ["https://a.test", "https://id.a.test"]);
    assert!(seen.codes == 1 && seen.is_partial());
}

/// In from the file of another browser, and out as Google takes it.
#[test]
fn files_come_in_and_go_out() {
    let mut b = bench("pw-files", SIGN_IN);
    let (from, to) = (b.dir.join("in.csv"), b.dir.join("out.csv"));
    std::fs::create_dir_all(&b.dir).unwrap();
    std::fs::write(&from, "url,username,password\nhttps://a.test/x,ann,\"o\"\"n,e\"\nftp://b.test,bob,two\nhttps://c.test,cat,\n").unwrap();
    b.password(PasswordAction::Page(Do::Read(from)));
    b.until(|b| b.shell.passwords_page.preview().is_some());
    let seen = b.shell.passwords_page.preview().cloned().unwrap();
    assert_eq!((seen.all.len(), seen.empty, seen.left_out), (1, 1, 1));
    assert!(b.shell.passwords_page.lists().is_none_or(|l| l.logins.is_empty()), "only a look so far");
    assert!(seen.is_partial());
    b.password(PasswordAction::Page(Do::Import(seen.all, true)));
    b.until(|b| b.shell.passwords_page.lists().is_some_and(|l| l.logins.len() == 1));
    // Not without saying who one is, which is good for one file.
    b.password(PasswordAction::Page(Do::ExportTo(to.clone())));
    settle(&mut b);
    assert!(!to.exists());
    b.password(PasswordAction::Page(Do::Export(None)));
    b.password(PasswordAction::Page(Do::ExportTo(to.clone())));
    b.until(|_| to.exists());
    settle(&mut b);
    let out = std::fs::read_to_string(&to).unwrap();
    assert!(out.starts_with("name,url,username,password"), "{out}");
    assert_eq!(oxide_pass::csv::read(out.as_bytes()).unwrap().rows.len(), 1);
}
