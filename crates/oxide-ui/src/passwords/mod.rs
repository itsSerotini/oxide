//! Passwords in pages: the list at a field, and the question whether to keep one.
//!
//! - **What a page hears** is only the user name and password the user has chosen for it, as
//!   they choose it. Whether there are any, and how many, it can't tell: the list is drawn by
//!   the window, over the page.
//! - **For whom** is what the browser knows of the page the field is in, a frame's own origin
//!   and not that of the page around it. The list says which one that is. It is compared again
//!   as the field is filled.
//! - **The user's click** is on the list and nothing else: it takes none in the moment after it
//!   appears or moves ([`Shown`]), and nothing of a page is over it.
//! - **What is kept** is what the user typed where a page sent something and the fields then
//!   went away. The window asks first; so a page can lead to the question, not to an entry.
//!
//! What is slow is done elsewhere (`app/passwords.rs`); [`Want`]s say what.

pub mod draw;
pub mod fields;
pub mod hub;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::page::Page;
use oxide_gfx::Rect;
use oxide_html::{Document, NodeId};
use oxide_pass::source::{Choice, Kind, Offer, Ready};
use oxide_pass::{Origin, Secret};

use crate::clicks::Clicks;
use crate::questions::Shown;
use crate::settings::Settings;
use crate::shell::Shell;
use fields::{Login, Part};

/// The page a field is in, and the field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct At {
    pub tab: TabId,
    pub nav: u64,
    pub node: NodeId,
}

/// What the user does with the list or the question (`app/passwords.rs`).
#[derive(Debug, Clone, PartialEq)]
pub enum PasswordAction {
    /// Fills the field with this entry.
    Pick(String),
    /// Fills it with a new password.
    Make,
    /// The main password.
    Unlock(Secret),
    /// Has the manager open itself, or connects the two.
    Open,
    /// Shows the managers there are, or no more.
    Managers,
    /// Another manager, from now on.
    Use(Kind),
    CloseList,
    /// The page with all of them.
    Manage,
    /// The answers to the question with this number. (`Some`: the main password goes first.)
    Save(u64, Option<Secret>),
    Never(u64),
    NotNow(u64),
    /// Something on the page with all of them.
    Page(hub::Do),
}

/// What is to be done by the thread that has the passwords.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Want {
    Find(u64, Origin),
    /// Whether to ask about this one.
    Look(u64),
}

/// What the list shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    Asking,
    There(Ready, Vec<Choice>),
    /// It can't be asked, and why.
    Not(String),
}

#[derive(Debug, Clone)]
pub struct List {
    pub number: u64,
    pub at: At,
    pub origin: Origin,
    pub part: Part,
    pub stage: Stage,
    /// The user has asked for it: it shows even if there is nothing in it.
    pub asked: bool,
    /// The managers there are to choose from are shown.
    pub managers: bool,
    /// The row the keyboard or the pointer is at.
    pub hover: Option<usize>,
    /// A new password, if this field is for one.
    pub made: Option<Secret>,
    pub unlock: Secret,
    /// What went wrong as the user chose something.
    pub note: Option<String>,
    shown: Shown,
    /// Where it is, and with how many rows.
    pub place: Rect,
    rows: Vec<draw::Row>,
}

/// How the user came to a field.
#[derive(Debug, Clone, Copy)]
struct Came {
    page: (TabId, u64),
    /// They clicked on it. (`None`: with the Tab key, to whichever is next.)
    on: Option<NodeId>,
    at: Instant,
}

/// What somebody typed in the fields of a page.
#[derive(Debug, Clone)]
struct Typed {
    nav: u64,
    /// The tab it is in.
    root: TabId,
    origin: Origin,
    login: Login,
    username: String,
    password: Secret,
    /// How often the page had sent something as this was typed.
    before: u64,
    sent: bool,
    /// The password was made here: it is asked about in any case.
    made: bool,
    at: Instant,
}

/// The question whether to keep a password.
#[derive(Debug, Clone)]
pub struct Save {
    pub number: u64,
    root: TabId,
    pub origin: Origin,
    pub username: String,
    pub password: Secret,
    /// (`None`: it isn't known yet whether there is something to ask.)
    pub offer: Option<Offer>,
    /// The main password goes first.
    pub locked: bool,
    pub unlock: Secret,
    pub managers: bool,
    pub note: Option<String>,
    shown: Shown,
    /// Where it is: from the left and the top, and how high.
    place: (f32, f32, f32),
    since: Instant,
    /// The page that was there as it could be seen first.
    seen: Option<(u64, Instant)>,
    /// It is being kept.
    pub busy: bool,
    /// The password was made here.
    made: bool,
}

/// The fields of a page, as long as its document stays the same.
#[derive(Debug, Clone)]
struct Known {
    nav: u64,
    doc: Arc<Document>,
    logins: Arc<Vec<Login>>,
    /// Those that were for a password at some time.
    passwords: HashSet<NodeId>,
}

impl Save {
    /// Whether the user is asked.
    pub fn is_open(&self) -> bool {
        self.offer.is_some() || self.locked || self.note.is_some() || self.managers
    }
}

#[derive(Debug, Default)]
pub struct Passwords {
    pub list: Option<List>,
    typed: HashMap<TabId, Typed>,
    /// What was asked about on the page that is still there. A page may only hide its fields:
    /// what is in them then isn't typed once more.
    done: HashMap<TabId, Typed>,
    saves: Vec<Save>,
    /// The name somebody gave in the first of two steps, by tab.
    names: HashMap<TabId, (String, String, Instant)>,
    known: HashMap<TabId, Known>,
    /// The field the list was closed at, or needn't open at again.
    closed: Option<At>,
    /// Passwords that were made for a page.
    made: Vec<(TabId, Secret)>,
    /// The page that was given a user name and password last, and when: what is in it now is as
    /// good as typed.
    filled: Option<(TabId, Instant)>,
    came: Option<Came>,
    /// The fields the user has typed in, the last ones: what a page puts in a field itself is
    /// no password of theirs.
    typed_in: VecDeque<At>,
    wants: Vec<Want>,
    next: u64,
}

/// How long a name counts for the step after it, and a page may take to come after another.
const SOON: Duration = Duration::from_secs(600);
/// How long the way to a field counts: the page may put the keyboard there a little later.
const WENT: Duration = Duration::from_secs(1);
/// A question is gone with the next page once it was there so long.
const READ: Duration = Duration::from_secs(10);

/// Whose the page is, if it is one that may have passwords.
pub fn origin_of(page: &Page, s: &Settings) -> Option<Origin> {
    allowed(page.principal.named_by()?, s)
}

fn allowed(url: &oxide_net::Url, s: &Settings) -> Option<Origin> {
    let o = Origin::of(url)?;
    (o.is_secure() || s.bool("passwords.plain")).then_some(o)
}

pub fn kind(s: &Settings) -> Kind {
    Kind::from_key(s.get("passwords.manager"))
}

impl Passwords {
    /// The user goes to a field of a page: this one, or the next (with the keyboard).
    pub fn came(&mut self, tab: TabId, nav: u64, on: Option<NodeId>) {
        self.came = Some(Came { page: (tab, nav), on, at: Instant::now() });
    }

    /// The user types in a field.
    pub fn typed_in(&mut self, tab: TabId, nav: u64, node: NodeId) {
        let at = At { tab, nav, node };
        if !self.typed_in.contains(&at) {
            self.typed_in.push_back(at);
            if self.typed_in.len() > 50 {
                self.typed_in.pop_front();
            }
        }
    }

    /// Whether the list has been there long enough for the user to mean it.
    pub fn is_settled(&self, now: Instant) -> bool {
        self.list.as_ref().is_some_and(|l| l.shown.is_ready(now))
    }

    pub fn take_wants(&mut self) -> Vec<Want> {
        std::mem::take(&mut self.wants)
    }

    fn number(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn logins(&mut self, tab: TabId, nav: u64, doc: &Arc<Document>) -> Arc<Vec<Login>> {
        let k = self.known.entry(tab).and_modify(|k| {
            if k.nav != nav {
                k.passwords.clear();
            }
        });
        let k = match k {
            std::collections::hash_map::Entry::Occupied(e) if e.get().nav == nav && Arc::ptr_eq(&e.get().doc, doc) => {
                return e.get().logins.clone();
            }
            e => e.or_insert_with(|| Known { nav, doc: doc.clone(), logins: Arc::default(), passwords: HashSet::new() }),
        };
        // (Those that are gone from the page don't add up.)
        k.passwords.retain(|n| doc.is_shadow_connected(*n));
        let logins = Arc::new(fields::logins(doc, &k.passwords));
        k.passwords.extend(logins.iter().flat_map(Login::passwords));
        (k.nav, k.doc, k.logins) = (nav, doc.clone(), logins.clone());
        logins
    }

    /// The question of a tab, if there is one.
    pub fn save_of(&self, root: TabId) -> Option<&Save> {
        self.saves.iter().find(|s| s.root == root && s.is_open())
    }

    pub fn save(&mut self, number: u64) -> Option<&mut Save> {
        self.saves.iter_mut().find(|s| s.number == number)
    }

    pub fn drop_save(&mut self, number: u64) -> Option<Save> {
        let i = self.saves.iter().position(|s| s.number == number)?;
        Some(self.saves.remove(i))
    }

    /// Forgets the tabs and frames that are gone.
    pub fn retain(&mut self, there: impl Fn(TabId) -> bool) {
        self.saves.retain(|s| there(s.root));
        self.names.retain(|t, _| there(*t));
        self.known.retain(|t, _| there(*t));
        self.done.retain(|t, _| there(*t));
        self.made.retain(|(t, _)| there(*t));
        // (A frame may go as the user is signed in: `look` sees to that.)
        self.typed.retain(|_, t| there(t.root));
    }

    /// Everything of before goes: another manager answers from now on.
    pub fn changed_source(&mut self) {
        for s in &mut self.saves {
            (s.offer, s.locked, s.managers, s.note, s.busy) = (None, false, false, None, false);
            self.wants.push(Want::Look(s.number));
        }
        if let Some(l) = &mut self.list {
            (l.stage, l.managers, l.note, l.made, l.hover) = (Stage::Asking, false, None, None, None);
            self.wants.push(Want::Find(l.number, l.origin.clone()));
        }
    }

    /// The user closed the list: it doesn't come back at this field by itself.
    pub fn close_list(&mut self) {
        if let Some(l) = self.list.take() {
            self.closed = Some(l.at);
        }
    }

    /// The password was made for the page `tab`, and goes into it now.
    pub fn was_made(&mut self, tab: TabId, password: &Secret) {
        self.made.push((tab, password.clone()));
        if self.made.len() > 20 {
            self.made.remove(0);
        }
    }

    /// A page goes elsewhere (`sent`: as [`oxide_core::script::ScriptHandle::sent`] says; or
    /// with a form).
    pub fn leaves(&mut self, tab: TabId, nav: u64, form: bool, sent: Option<u64>) {
        if let Some(t) = self.typed.get_mut(&tab).filter(|t| t.nav == nav) {
            t.sent |= form || sent.is_some_and(|n| n > t.before);
        }
    }
}

/// Whether one of these fields can be seen on the page as it was laid out last (`None`: that
/// isn't known yet).
fn is_seen(shell: &Shell, tab: TabId, page: &Arc<Page>, login: &Login) -> Option<bool> {
    if !login.passwords().any(|n| page.document.is_shadow_connected(n)) {
        return Some(false);
    }
    let layout = shell.layouts.get(&tab).filter(|l| l.is_of(page))?;
    let none = |_: NodeId| (0.0, 0.0);
    let s = oxide_layout::Scrolled { page: (0.0, 0.0), viewport: (0.0, 0.0), of: &none };
    Some(login.passwords().any(|n| layout.list.geometry.box_of(n, &s).is_some_and(|r| r.w > 1.0 && r.h > 1.0)))
}

/// Looks at what pages are like now: whether a list is to open, what was typed, and whether
/// somebody has just signed in. `sent`: see [`oxide_core::script::ScriptHandle::sent`].
/// `target`: the page that has the keyboard. Returns whether something is to be drawn anew.
pub fn look(shell: &mut Shell, clicks: &Clicks, target: Option<TabId>, sent: &dyn Fn(TabId, u64) -> Option<u64>) -> bool {
    let mut st = std::mem::take(&mut shell.passwords);
    let mut changed = false;
    if kind(&shell.settings) == Kind::None {
        shell.passwords = Passwords { next: st.next, ..Passwords::default() };
        return st.list.is_some() || !st.saves.is_empty();
    }
    if let Some(tab) = target {
        changed |= st.at_field(shell, clicks, tab);
        st.note_typed(shell, clicks, tab, sent);
    }
    changed |= st.see_ends(shell, sent);
    // A list is for a field that has the keyboard, on the page in front.
    if let Some(l) = &st.list
        && (target != Some(l.at.tab) || !is_there(shell, l))
    {
        (st.list, changed) = (None, true);
    }
    shell.passwords = st;
    changed
}

/// Whether the list is still for the field it was opened at.
pub fn is_there(shell: &Shell, l: &List) -> bool {
    let Some((nav, page)) = shell.page_of(l.at.tab) else { return false };
    nav == l.at.nav
        && page.form.focus == Some(l.at.node)
        && shell.on_screen(l.at.tab, nav)
        && origin_of(&page, &shell.settings).as_ref() == Some(&l.origin)
}

impl Passwords {
    fn at_field(&mut self, shell: &Shell, clicks: &Clicks, tab: TabId) -> bool {
        let Some((nav, page)) = shell.page_of(tab) else { return false };
        let Some(node) = page.form.focus else {
            self.closed = None;
            return self.list.take().is_some();
        };
        let at = At { tab, nav, node };
        let empty = page.form.value(&page.document, node).is_empty();
        if let Some(l) = &self.list
            && l.at == at
        {
            // Whoever types knows what they want.
            if !empty && !l.asked {
                self.closed = Some(at);
                return self.list.take().is_some();
            }
            return false;
        }
        if self.closed == Some(at) {
            return false;
        }
        self.closed = None;
        // Only where the user went themself: a page that moves the keyboard here could tell by
        // what the list covers whether there is something in it. (In a private window only as
        // they ask for it.)
        let came = self.came.is_some_and(|c| c.page == (tab, nav) && c.on.is_none_or(|n| n == node) && c.at.elapsed() < WENT);
        let by_itself = shell.settings.bool("passwords.fill") && !shell.private && empty && came && clicks.in_page(shell, tab);
        if !by_itself {
            return false;
        }
        // (Good for one.)
        self.came = None;
        self.open(shell, at, &page, false)
    }

    /// Opens the list at a field, if there is something to be filled in there.
    pub fn open(&mut self, shell: &Shell, at: At, page: &Page, asked: bool) -> bool {
        let Some(origin) = origin_of(page, &shell.settings).filter(|_| shell.on_screen(at.tab, at.nav)) else { return false };
        let logins = self.logins(at.tab, at.nav, &page.document);
        let Some(part) = logins.iter().find_map(|l| l.part(at.node)) else { return false };
        let number = self.number();
        self.wants.push(Want::Find(number, origin.clone()));
        self.list = Some(List {
            number,
            at,
            origin,
            part,
            stage: Stage::Asking,
            asked,
            managers: false,
            hover: None,
            made: None,
            unlock: Secret::default(),
            note: None,
            shown: Shown::default(),
            place: Rect::default(),
            rows: Vec::new(),
        });
        true
    }

    /// The fields that belong to the one the list is at, as the page is now.
    pub fn fields_at(&mut self, page: &Page, at: At) -> Option<Login> {
        self.logins(at.tab, at.nav, &page.document).iter().find(|l| l.part(at.node).is_some()).cloned()
    }

    fn note_typed(&mut self, shell: &Shell, clicks: &Clicks, tab: TabId, sent: &dyn Fn(TabId, u64) -> Option<u64>) {
        // Of a private window nothing is kept.
        let filled = self.filled.is_some_and(|(t, at)| t == tab && at.elapsed() < READ);
        if shell.private || !shell.settings.bool("passwords.offer") || !(clicks.in_page(shell, tab) || filled) {
            return;
        }
        let Some((nav, page)) = shell.page_of(tab) else { return };
        let Some(origin) = origin_of(&page, &shell.settings) else { return };
        let root = shell.frames.root_of(tab);
        let logins = self.logins(tab, nav, &page.document);
        // (The one with the keyboard, or else the first where something is.)
        let has_focus = |l: &&Login| page.form.focus.is_some_and(|f| l.part(f).is_some());
        let of = logins.iter().filter(has_focus).chain(logins.iter()).find_map(|l| Some((l, l.typed(&page)?)));
        let Some((login, (mut username, password))) = of else {
            if let Some(name) = fields::name_alone(&page) {
                self.names.insert(root, (origin.site(), name, Instant::now()));
            }
            return;
        };
        if password.show().len() > oxide_pass::store::MAX_TEXT || username.len() > oxide_pass::store::MAX_TEXT {
            return;
        }
        let theirs = login.passwords().any(|node| self.typed_in.contains(&At { tab, nav, node }));
        if !(theirs || filled || self.made.iter().any(|(t, p)| *t == tab && *p == password)) {
            return;
        }
        if username.is_empty()
            && let Some((site, name, at)) = self.names.get(&root)
            && *site == origin.site()
            && at.elapsed() < SOON
        {
            username.clone_from(name);
        }
        if let Some(t) = self.typed.get_mut(&tab).filter(|t| t.nav == nav && t.password == password && t.username == username) {
            t.at = Instant::now();
            return;
        }
        if let Some(d) = self.done.get(&tab) {
            let same = d.nav == nav && d.password == password && d.username == username;
            if same && is_seen(shell, tab, &page, login) != Some(true) {
                return;
            }
            self.done.remove(&tab);
        }
        let made = self.made.iter().any(|(t, p)| *t == tab && *p == password);
        let before = sent(tab, nav).unwrap_or(0);
        let t = Typed { nav, root, origin, login: login.clone(), username, password, before, sent: false, made, at: Instant::now() };
        self.typed.insert(tab, t);
    }

    /// Whether somebody got in with what they typed.
    fn see_ends(&mut self, shell: &Shell, sent: &dyn Fn(TabId, u64) -> Option<u64>) -> bool {
        let mut ends = Vec::new();
        self.done.retain(|tab, d| shell.page_of(*tab).is_some_and(|(nav, _)| nav == d.nav));
        self.typed.retain(|tab, t| {
            if t.at.elapsed() > SOON {
                return false;
            }
            if let Some((nav, page)) = shell.page_of(*tab) {
                if nav == t.nav {
                    t.sent |= sent(*tab, nav).is_some_and(|n| n > t.before);
                    if !(t.sent || t.made) || is_seen(shell, *tab, &page, &t.login) != Some(false) {
                        return true;
                    }
                    self.done.insert(*tab, t.clone());
                } else if !(t.sent || t.made) {
                    return false;
                } else {
                    // The same fields again: that wasn't it.
                    let again = Origin::of(page.principal.url()).as_ref() == Some(&t.origin);
                    let logins = fields::logins(&page.document, &HashSet::new());
                    for l in logins.iter().filter(|l| again && !l.current.is_empty()) {
                        match is_seen(shell, *tab, &page, l) {
                            None if shell.on_screen(*tab, nav) => return true,
                            None | Some(true) => return false,
                            Some(false) => {}
                        }
                    }
                }
            } else if shell.frames.get(*tab).is_some() || *tab == t.root {
                // It is loading, or has failed.
                return true;
            } else if !(t.sent || t.made) {
                return false;
            }
            ends.push(t.clone());
            false
        });
        for t in ends {
            self.end(t);
        }
        // A question goes with the page the user goes to after they had time to read it.
        let n = self.saves.len();
        self.saves.retain_mut(|s| {
            let nav = shell.browser.tab_any(s.root).map(|t| t.nav);
            match (s.seen, nav) {
                (_, None) => false,
                (Some((seen, at)), Some(nav)) => nav == seen || at.elapsed() < READ,
                (None, _) => s.since.elapsed() < SOON,
            }
        });
        self.saves.len() != n
    }

    fn end(&mut self, t: Typed) {
        let number = self.number();
        self.saves.retain(|s| s.root != t.root);
        self.saves.push(Save {
            number,
            root: t.root,
            origin: t.origin,
            username: t.username,
            password: t.password,
            offer: None,
            locked: false,
            unlock: Secret::default(),
            managers: false,
            note: None,
            shown: Shown::default(),
            place: Default::default(),
            since: Instant::now(),
            seen: None,
            busy: false,
            made: t.made,
        });
        self.wants.push(Want::Look(number));
    }

    /// Moves in the list (`by`: 1 down, -1 up), if it is there.
    pub fn step(&mut self, s: &Settings, by: i32) {
        let Some(l) = &mut self.list else { return };
        let rows = draw::rows(l, kind(s));
        let n = rows.len() as i32;
        let mut i = l.hover.map_or(if by > 0 { -1 } else { n }, |h| h as i32);
        loop {
            i += by;
            if !(0..n).contains(&i) {
                return;
            }
            if rows[i as usize].does().is_some() {
                l.hover = Some(i as usize);
                return;
            }
        }
    }

    /// What Enter does.
    pub fn choose(&self, s: &Settings) -> Option<PasswordAction> {
        let l = self.list.as_ref()?;
        draw::rows(l, kind(s)).get(l.hover?)?.does()
    }
}
