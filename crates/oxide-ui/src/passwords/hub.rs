//! Between the window and the thread that has the passwords ([`oxide_pass::keeper`]): what is
//! asked of it, and what is done with the answers.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::script::{Hidden, HostMsg};
use oxide_pass::keeper::{Keep, Keeper, Options, Proof, ProofError};
use oxide_pass::make::Rules;
use oxide_pass::source::{Offer, Ready, SourceError};
use oxide_pass::store::{Fields, Id, Login, State, StoreError};
use oxide_pass::{Origin, Secret, csv};

use super::fields::{Part, length};
use super::{PasswordAction, Stage, Want, is_there};
use crate::settings::Settings;
use crate::shell::Shell;

/// What the page with all passwords wants done.
#[derive(Debug, Clone, PartialEq)]
pub enum Do {
    Load,
    Unlock(Secret),
    Lock,
    /// These take a proof of who the user is: the main password, if there is one, or Windows asks.
    Show(Id, Option<Secret>),
    Copy(Id, Option<Secret>),
    /// Another main password, or none.
    SetMain(Option<Secret>, Option<Secret>),
    Export(Option<Secret>),
    Add(Fields),
    Edit(Id, Fields),
    Delete(Id),
    /// The user chooses a file; it is read; what it has is kept.
    PickImport,
    Read(PathBuf),
    /// And whether something of the file stays behind.
    Import(Vec<Fields>, bool),
    /// The user has proved who they are, and chosen where to.
    ExportTo(PathBuf),
    SetAside,
    /// Ends the link with KeePassXC.
    Unlink,
    /// Deletes those since then, or all.
    Clear(Option<i64>),
    /// From now on nobody has to prove who they are: whoever wants that has to, once more.
    NoProof(Option<Secret>),
}

impl Do {
    /// The same again, now with the main password.
    pub fn proven(self, p: Secret) -> Self {
        match self {
            Do::Show(id, _) => Do::Show(id, Some(p)),
            Do::Copy(id, _) => Do::Copy(id, Some(p)),
            Do::SetMain(new, _) => Do::SetMain(new, Some(p)),
            Do::Export(_) => Do::Export(Some(p)),
            Do::NoProof(_) => Do::NoProof(Some(p)),
            other => other,
        }
    }
}

/// What there is, for that page.
#[derive(Debug, Clone, Default)]
pub struct Lists {
    pub locked: bool,
    /// There is a main password.
    pub main: bool,
    pub logins: Vec<Login>,
    /// So many can't be read.
    pub bad: usize,
    pub nevers: Vec<(Id, Origin)>,
    /// There is a link with KeePassXC.
    pub linked: bool,
    /// The file can't be used, and why.
    pub broken: Option<String>,
}

/// What a file has.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Preview {
    pub all: Vec<Fields>,
    /// Without a password.
    pub empty: usize,
    /// Without an address of the web, or too long.
    pub left_out: usize,
    /// Entries whose one-time codes stay behind.
    pub codes: usize,
    /// Entries whose note is cut.
    pub cut: usize,
    pub more: bool,
}

impl Preview {
    /// Something of the file doesn't come in.
    pub fn is_partial(&self) -> bool {
        self.empty + self.left_out + self.codes + self.cut > 0 || self.more
    }
}

#[derive(Debug)]
pub enum News {
    Nothing,
    Shown(Id, Fields),
    Copied(Secret),
    /// The main password is needed for this.
    Prove(Do),
    /// It didn't work, or it did: what to say.
    Said(String),
    Preview(Preview),
    /// The user may choose where the file goes.
    MayExport,
    /// The user has proved who they are, and needn't any more.
    NoProof,
    /// They haven't, and why.
    StillProof(String),
    /// Whether what the user wanted deleted is gone: a locked store has to be opened for that.
    Cleared(bool),
}

/// What the thread says.
pub enum Heard {
    Found { list: u64, stage: Stage, note: Option<String> },
    Got { list: u64, got: Result<(String, Secret), String> },
    Looked { save: u64, look: Look },
    Kept { save: u64, kept: Kept },
    Page(News, Option<Lists>),
}

pub enum Look {
    Nothing,
    /// (With the user name it is for, if the page had none.)
    Ask(Offer, Option<String>),
    Locked,
    Not(String),
}

pub enum Kept {
    Done,
    Locked(Option<String>),
    Not(String),
}

/// What is left for the window to do.
#[derive(Debug)]
pub enum After {
    /// Puts it on the clipboard, for a while.
    Copy(Secret),
    PickImport,
    PickExport,
    /// Shows the page with all of them.
    Manage,
}

type Start = Box<dyn Fn(&std::path::Path, Options) -> Keep>;

pub struct Hub {
    /// The profile. (`None`: there is none, and no passwords.)
    dir: Option<PathBuf>,
    start: Start,
    wake: Arc<dyn Fn() + Send + Sync>,
    keeper: Option<Keeper<Heard>>,
    /// What the user had set as the list was last asked for.
    options: Option<Options>,
}

fn options(s: &Settings) -> Options {
    let minutes = s.get("passwords.lock").parse::<u64>().ok();
    Options {
        kind: super::kind(s),
        wide: s.get("passwords.match") == "site",
        lock_after: minutes.map(|m| Duration::from_secs(m * 60)),
        verify: s.bool("passwords.verify"),
    }
}

fn rules(s: &Settings) -> Rules {
    let length = s.number("passwords.length") as usize;
    Rules { length: length.clamp(Rules::SHORTEST, Rules::LONGEST), symbols: s.bool("passwords.symbols") }
}

const NO_SOURCE: &str = "No password manager is chosen.";

/// What there is for a page, with the manager as it is now.
fn found(k: &mut Keep, page: &Origin) -> Stage {
    let mut ask = || -> Result<Stage, SourceError> {
        let mut s = k.source().ok_or(SourceError::Other(NO_SOURCE))?;
        Ok(match s.ready()? {
            Ready::Yes => Stage::There(Ready::Yes, s.find(page)?),
            not => Stage::There(not, Vec::new()),
        })
    };
    ask().unwrap_or_else(|e| match e {
        SourceError::Closed => Stage::There(Ready::Closed, Vec::new()),
        SourceError::Unlinked => Stage::There(Ready::Unlinked, Vec::new()),
        e => Stage::Not(e.to_string()),
    })
}

fn look(k: &mut Keep, page: &Origin, username: &str, password: &Secret, made: bool) -> Look {
    if k.store.is_never(page).unwrap_or(false) {
        return Look::Nothing;
    }
    let Some(mut s) = k.source() else { return Look::Nothing };
    let offered = match s.ready() {
        Ok(Ready::Yes) => oxide_pass::source::offer(&mut *s, page, username, password),
        Ok(Ready::NeedsPassword) => return Look::Locked,
        Ok(Ready::Closed | Ready::Unlinked) => return Look::Ask(Offer::New, None),
        Err(e) => Err(e),
    };
    match offered {
        Ok(Offer::Nothing) => Look::Nothing,
        Ok(Offer::Change(id)) if username.is_empty() => {
            let whose = s.get(page, &id).ok().map(|e| e.0);
            Look::Ask(Offer::Change(id), whose)
        }
        Ok(o) => Look::Ask(o, None),
        Err(SourceError::Absent | SourceError::Silent) if !made => Look::Nothing,
        Err(e) => Look::Not(e.to_string()),
    }
}

fn keep(k: &mut Keep, page: &Origin, username: &str, password: &Secret, main: Option<&Secret>) -> Kept {
    let Some(mut s) = k.source() else { return Kept::Not(NO_SOURCE.into()) };
    if let Some(m) = main
        && let Err(e) = s.open(Some(m))
    {
        return Kept::Locked(Some(e.to_string()));
    }
    let mut run = || -> Result<Kept, SourceError> {
        match s.ready()? {
            Ready::Yes => {}
            Ready::NeedsPassword => return Ok(Kept::Locked(None)),
            Ready::Closed | Ready::Unlinked => s.open(None)?,
        }
        // (As things are now: they may have changed since the question was asked.)
        match oxide_pass::source::offer(&mut *s, page, username, password)? {
            Offer::Nothing => {}
            Offer::New => s.save(page, username, password)?,
            Offer::Change(id) => s.change(page, &id, username, password)?,
        }
        Ok(Kept::Done)
    };
    run().unwrap_or_else(|e| Kept::Not(e.to_string()))
}

fn lists(k: &mut Keep, dir: &std::path::Path) -> Lists {
    let linked = dir.join(oxide_pass::keepassxc::Links::FILE).exists();
    let mut l = Lists { linked, ..Lists::default() };
    let mut fill = || -> Result<(), StoreError> {
        l.main = k.store.has_password()?;
        l.locked = k.store.state()? == State::Locked;
        if !l.locked {
            (l.logins, l.bad) = k.store.list()?;
            l.nevers = k.store.nevers()?;
        }
        Ok(())
    };
    if let Err(e) = fill() {
        l.broken = Some(e.to_string());
    }
    l
}

/// The entries of a file that are for pages.
fn of_file(read: csv::Read) -> Preview {
    let mut p =
        Preview { empty: read.empty, left_out: read.skipped, codes: read.codes, cut: read.cut, more: read.more, ..Preview::default() };
    for r in read.rows {
        // (Each of its addresses is one that is filled in.)
        let mut origins: Vec<Origin> = r.urls.iter().filter_map(|u| Origin::parse(u)).collect();
        origins.sort();
        origins.dedup();
        if origins.is_empty() {
            p.left_out += 1;
            continue;
        }
        let max = oxide_pass::store::MAX_TEXT;
        if r.username.len() > max || r.password.show().len() > max || r.name.len() > max {
            p.left_out += 1;
            continue;
        }
        for origin in origins {
            // (Many managers call an entry like its host.)
            let name = if r.name == origin.host() { String::new() } else { r.name.clone() };
            p.all.push(Fields { origin, username: r.username.clone(), password: r.password.clone(), note: r.note.clone(), name });
        }
    }
    p
}

fn read_file(path: &std::path::Path) -> Result<Preview, String> {
    use std::io::Read as _;
    let cant = |e| format!("The file couldn't be read: {e}");
    let f = std::fs::File::open(path).map_err(cant)?;
    let size = f.metadata().map_err(cant)?.len().min(csv::MAX_BYTES as u64) as usize;
    // (In one piece from the start: no copies are left behind as it grows.)
    let mut bytes = zeroize::Zeroizing::new(Vec::with_capacity(size + 64));
    f.take(csv::MAX_BYTES as u64 + 1).read_to_end(&mut bytes).map_err(cant)?;
    Ok(of_file(csv::read(&bytes).map_err(|e| e.to_string())?))
}

fn many(n: usize) -> String {
    if n == 1 { "1 password".into() } else { format!("{n} passwords") }
}

/// Does what the page wants. Returns what to say, and whether the lists are other ones now.
fn page_work(k: &mut Keep, dir: &std::path::Path, what: Do, window: isize) -> (News, bool) {
    let proof = |p: &Option<Secret>| p.clone().map_or(Proof::System(window), Proof::Main);
    let mut run = |what: &Do| -> Result<(News, bool), ProofError> {
        Ok(match what {
            Do::Load => (News::Nothing, true),
            Do::Unlock(p) => {
                k.store.unlock(p)?;
                (News::Nothing, true)
            }
            Do::Lock => {
                k.lock();
                (News::Nothing, true)
            }
            Do::Show(id, p) => {
                k.prove(proof(p))?;
                (News::Shown(*id, k.store.get(id)?), true)
            }
            Do::Copy(id, p) => {
                k.prove(proof(p))?;
                (News::Copied(k.store.get(id)?.password), false)
            }
            Do::SetMain(new, p) => {
                match k.prove(proof(p)) {
                    // (Where Windows can't ask, this is how the user gets in at all.)
                    Err(ProofError::CantAsk) if new.is_some() => {}
                    other => other?,
                }
                k.store.set_main_password(new.as_ref())?;
                let said = if new.is_some() { "From now on your main password opens this." } else { "The main password is gone." };
                (News::Said(said.into()), true)
            }
            Do::Export(p) => {
                k.prove(proof(p))?;
                k.may_export = true;
                (News::MayExport, false)
            }
            Do::NoProof(p) => match k.prove(proof(p)) {
                Ok(()) => (News::NoProof, false),
                Err(ProofError::NeedsPassword) => return Err(ProofError::NeedsPassword),
                Err(e) => (News::StillProof(e.to_string()), false),
            },
            Do::Add(f) => {
                k.store.add(f.clone())?;
                (News::Nothing, true)
            }
            Do::Edit(id, f) => {
                k.store.edit(id, f.clone())?;
                (News::Nothing, true)
            }
            Do::Delete(id) => {
                k.store.delete(id)?;
                (News::Nothing, true)
            }
            Do::Read(path) => (read_file(path).map_or_else(News::Said, News::Preview), false),
            Do::Import(all, partial) => {
                let (new, known) = k.store.import(all.clone())?;
                let known = if known > 0 { format!(" {} were here already.", many(known)) } else { String::new() };
                let then = match partial {
                    true => "What was left out is only in the file. Bring that somewhere safe, then delete the file: anyone can read it.",
                    false => "Delete the file now: anyone can read it.",
                };
                (News::Said(format!("{} came in.{known} {then}", many(new))), true)
            }
            // (Only right after they proved who they are, and once.)
            Do::ExportTo(_) if !std::mem::take(&mut k.may_export) => return Err(ProofError::No),
            Do::ExportTo(path) => {
                let rows: Vec<csv::Row> = k.store.export()?.into_iter().map(row_of).collect();
                let n = rows.len();
                let said = match crate::app::write_new(path, &csv::write(&rows), true) {
                    Ok(()) => format!("{} are in {} now. Anyone who gets that file can read them.", many(n), path.display()),
                    Err(e) => e,
                };
                (News::Said(said), false)
            }
            Do::SetAside => {
                let to = k.store.set_aside()?;
                (News::Said(format!("The old file is still there: {}", to.display())), true)
            }
            Do::Unlink => {
                k.unlink(dir);
                (
                    News::Said(
                        "Oxide is no longer connected with KeePassXC. Remove it there too, under the settings of the database.".into(),
                    ),
                    true,
                )
            }
            Do::Clear(since) => {
                match since {
                    Some(t) => k.store.clear_since(*t)?,
                    None => k.store.wipe()?,
                }
                (News::Cleared(true), true)
            }
            Do::PickImport => (News::Nothing, false),
        })
    };
    match run(&what) {
        Ok(done) => done,
        Err(ProofError::NeedsPassword) => (News::Prove(what), false),
        // The user isn't on the page then: it is said there, if they look.
        Err(ProofError::Store(StoreError::Locked)) if matches!(what, Do::Clear(_)) => (News::Cleared(false), false),
        // (It has locked itself while the page was open.)
        Err(ProofError::Store(StoreError::Locked)) => (News::Said(StoreError::Locked.to_string()), true),
        Err(e) => (News::Said(e.to_string()), false),
    }
}

fn row_of(f: Fields) -> csv::Row {
    let name = if f.name.is_empty() { f.origin.host().to_string() } else { f.name };
    csv::Row { name, urls: vec![format!("{}/", f.origin)], username: f.username, password: f.password, note: f.note }
}

pub type Tell<'a> = &'a dyn Fn((TabId, u64), HostMsg);

impl Hub {
    pub fn new(dir: Option<PathBuf>, start: Start, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { dir, start, wake, keeper: None, options: None }
    }

    /// Gives the thread something to do. (It starts with the first.)
    fn ask(&mut self, s: &Settings, f: impl FnOnce(&mut Keep) -> Heard + Send + 'static) -> bool {
        let Some(dir) = &self.dir else { return false };
        let o = options(s);
        if self.keeper.is_none() {
            self.keeper = Keeper::start((self.start)(dir, o), dir, self.wake.clone()).ok();
        }
        let Some(k) = &mut self.keeper else { return false };
        k.ask(move |k| {
            k.options = o;
            f(k)
        });
        true
    }

    /// Whether an answer is still to come.
    pub fn is_busy(&self) -> bool {
        self.keeper.as_ref().is_some_and(Keeper::is_busy)
    }

    /// Asks what the pages in front make worth asking.
    pub fn work(&mut self, shell: &mut Shell) {
        let o = options(&shell.settings);
        let before = self.options.replace(o);
        if before.is_some_and(|b| (b.kind, b.wide) != (o.kind, o.wide)) {
            shell.passwords.changed_source();
        } else if before.is_some_and(|b| b != o) && self.keeper.is_some() {
            // (It locks itself by the clock: it has to know.)
            self.ask(&shell.settings, |_| Heard::Page(News::Nothing, None));
        }
        for w in shell.passwords.take_wants() {
            let asked = match &w {
                Want::Find(list, page) => {
                    let (list, page) = (*list, page.clone());
                    self.ask(&shell.settings, move |k| Heard::Found { list, stage: found(k, &page), note: None })
                }
                Want::Look(save) => {
                    let Some(s) = shell.passwords.save(*save) else { continue };
                    let (save, page, username, password, made) = (*save, s.origin.clone(), s.username.clone(), s.password.clone(), s.made);
                    self.ask(&shell.settings, move |k| Heard::Looked { save, look: look(k, &page, &username, &password, made) })
                }
            };
            if !asked {
                match w {
                    Want::Find(..) => shell.passwords.list = None,
                    Want::Look(n) => drop(shell.passwords.drop_save(n)),
                }
            }
        }
    }

    /// Does what the user wants. `window`: whose window Windows asks over.
    pub fn act(&mut self, shell: &mut Shell, a: PasswordAction, window: isize, send: Tell<'_>) -> Option<After> {
        match a {
            PasswordAction::Pick(id) => {
                let l = shell.passwords.list.as_mut()?;
                (l.note, l.stage) = (None, Stage::Asking);
                let (list, page) = (l.number, l.origin.clone());
                self.ask(&shell.settings, move |k| {
                    let got = k.source().ok_or(SourceError::Other(NO_SOURCE)).and_then(|mut s| s.get(&page, &id));
                    Heard::Got { list, got: got.map_err(|e| e.to_string()) }
                });
            }
            PasswordAction::Make => {
                let l = shell.passwords.list.as_ref()?;
                let password = l.made.clone()?;
                let (at, whole) = (l.at, is_there(shell, l));
                let (_, page) = shell.page_of(at.tab).filter(|_| whole)?;
                let login = shell.passwords.fields_at(&page, at)?;
                let to: Vec<_> = login.new.iter().map(|n| (*n, Hidden(password.show().into()))).collect();
                shell.passwords.was_made(at.tab, &password);
                shell.passwords.close_list();
                shell.passwords.filled = Some((at.tab, Instant::now()));
                send((at.tab, at.nav), HostMsg::Fill(to));
            }
            PasswordAction::Unlock(main) => {
                let l = shell.passwords.list.as_mut()?;
                (l.note, l.stage) = (None, Stage::Asking);
                let (list, page) = (l.number, l.origin.clone());
                self.ask(&shell.settings, move |k| {
                    let note = k.source().and_then(|mut s| s.open(Some(&main)).err()).map(|e| e.to_string());
                    Heard::Found { list, stage: found(k, &page), note }
                });
            }
            PasswordAction::Open => {
                let l = shell.passwords.list.as_mut()?;
                (l.note, l.stage) = (None, Stage::Asking);
                let (list, page) = (l.number, l.origin.clone());
                self.ask(&shell.settings, move |k| {
                    let note = k.source().and_then(|mut s| s.open(None).err()).map(|e| e.to_string());
                    Heard::Found { list, stage: found(k, &page), note }
                });
            }
            PasswordAction::Managers => {
                let l = shell.passwords.list.as_mut()?;
                (l.managers, l.hover) = (!l.managers, None);
            }
            PasswordAction::Use(kind) => {
                shell.settings.set("passwords.manager", kind.key());
                // (The same one again: back to where they were.)
                if let Some(l) = &mut shell.passwords.list {
                    (l.managers, l.hover) = (false, None);
                }
                shell.passwords.saves.iter_mut().for_each(|s| s.managers = false);
                self.work(shell);
            }
            PasswordAction::CloseList => shell.passwords.close_list(),
            PasswordAction::Manage => {
                shell.passwords.close_list();
                return Some(After::Manage);
            }
            PasswordAction::Save(save, main) => {
                let s = shell.passwords.save(save).filter(|s| !s.busy)?;
                (s.busy, s.note) = (true, None);
                let (page, username, password) = (s.origin.clone(), s.username.clone(), s.password.clone());
                self.ask(&shell.settings, move |k| Heard::Kept { save, kept: keep(k, &page, &username, &password, main.as_ref()) });
            }
            PasswordAction::Never(save) => {
                let page = shell.passwords.save(save)?.origin.clone();
                self.ask(&shell.settings, move |k| {
                    let kept = match k.store.never(&page) {
                        Ok(()) => Kept::Done,
                        Err(e) => Kept::Not(e.to_string()),
                    };
                    Heard::Kept { save, kept }
                });
            }
            PasswordAction::NotNow(save) => drop(shell.passwords.drop_save(save)),
            PasswordAction::Page(Do::PickImport) => return Some(After::PickImport),
            PasswordAction::Page(what) => {
                let Some(dir) = self.dir.clone() else {
                    shell.passwords_page.hear(News::Nothing, Some(Lists::default()));
                    return None;
                };
                shell.passwords_page.busy = true;
                self.ask(&shell.settings, move |k| {
                    let (news, changed) = page_work(k, &dir, what, window);
                    Heard::Page(news, changed.then(|| lists(k, &dir)))
                });
            }
        }
        None
    }

    /// Takes what the thread has said. Returns whether it said something, and what to do.
    pub fn hear(&mut self, shell: &mut Shell, send: Tell<'_>) -> (bool, Vec<After>) {
        let (mut any, mut after) = (false, Vec::new());
        while let Some(h) = self.keeper.as_mut().and_then(Keeper::heard) {
            any = true;
            match h {
                Heard::Found { list, stage, note } => {
                    let page = shell.passwords.list.as_ref().and_then(|l| shell.page_of(l.at.tab));
                    let Some(l) = shell.passwords.list.as_mut().filter(|l| l.number == list) else { continue };
                    if let (Stage::There(Ready::Yes, _), Part::New, Some((_, page))) = (&stage, l.part, page) {
                        let (min, max) = length(&page.document, l.at.node);
                        l.made = Some(oxide_pass::make::password(rules(&shell.settings).within(min, max)));
                    }
                    (l.stage, l.note, l.hover) = (stage, note, None);
                }
                Heard::Got { list, got } => {
                    let Some(l) = shell.passwords.list.as_mut().filter(|l| l.number == list) else { continue };
                    match got {
                        Ok((username, password)) => fill(shell, &username, &password, send),
                        Err(e) => l.stage = Stage::Not(e),
                    }
                }
                Heard::Looked { save, look } => {
                    let Some(s) = shell.passwords.save(save) else { continue };
                    match look {
                        Look::Nothing => drop(shell.passwords.drop_save(save)),
                        Look::Ask(o, whose) => {
                            s.offer = Some(o);
                            s.username = whose.unwrap_or_else(|| std::mem::take(&mut s.username));
                        }
                        Look::Locked => s.locked = true,
                        Look::Not(e) => s.note = Some(e),
                    }
                }
                Heard::Kept { save, kept } => {
                    let Some(s) = shell.passwords.save(save) else { continue };
                    s.busy = false;
                    match kept {
                        Kept::Done => {
                            shell.passwords.drop_save(save);
                            // (The page with all of them may be open.)
                            shell.passwords_page.stale();
                        }
                        Kept::Locked(note) => (s.locked, s.note) = (true, note),
                        Kept::Not(e) => s.note = Some(e),
                    }
                }
                Heard::Page(news, lists) => {
                    match &news {
                        News::Copied(p) => after.push(After::Copy(p.clone())),
                        News::MayExport => after.push(After::PickExport),
                        // They think it is gone: the page asks for the main password at once.
                        News::Cleared(false) | News::StillProof(_) | News::Prove(Do::NoProof(_)) => after.push(After::Manage),
                        News::NoProof => drop(shell.settings.set("passwords.verify", "0")),
                        _ => {}
                    }
                    shell.passwords_page.hear(news, lists);
                }
            }
        }
        (any, after)
    }
}

/// Puts what the user has chosen in the fields the list is at, if they are still those.
fn fill(shell: &mut Shell, username: &str, password: &Secret, send: Tell<'_>) {
    let Some(l) = shell.passwords.list.take() else { return };
    // Looked at again now: the page may have gone, or its fields.
    let page = shell.page_of(l.at.tab).filter(|_| is_there(shell, &l)).map(|(_, p)| p);
    let login = page.as_ref().and_then(|p| shell.passwords.fields_at(p, l.at));
    shell.passwords.closed = Some(l.at);
    let Some(login) = login else { return };
    let mut to = Vec::new();
    if let Some(u) = login.user.filter(|_| !username.is_empty()) {
        to.push((u, Hidden(username.into())));
    }
    let into = match login.current.first() {
        Some(n) => vec![*n],
        None => login.new.clone(),
    };
    // (A page that shows it in clear by now doesn't get it.)
    let hides = |n: &oxide_html::NodeId| {
        page.as_ref().is_some_and(|p| oxide_html::form::input_type(&p.document, *n).as_deref() == Some("password"))
    };
    to.extend(into.into_iter().filter(hides).map(|n| (n, Hidden(password.show().into()))));
    shell.passwords.filled = Some((l.at.tab, Instant::now()));
    send((l.at.tab, l.at.nav), HostMsg::Fill(to));
}
