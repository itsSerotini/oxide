//! What the setup program asks and says, screen by screen.

use anyhow::Result;

use super::{Flow, Id, Item, Next, Screen, View};
use crate::install::{Choices, InUse, Place};
use crate::release::Version;

const GO: Id = 10;
const OPTIONS: Id = 11;
const CLOSE: Id = 12;
const FOLDER: Id = 13;
const BROWSE: Id = 14;
const MENU: Id = 15;
const DESKTOP: Id = 16;
const DEFAULT: Id = 17;
const PROFILE: Id = 18;
const BAR: Id = 19;
/// One for each of [`UPDATES`].
const HOW: Id = 30;

/// How new versions come: the values of the browser's setting `updates.how`.
pub const UPDATES: [(&str, &str); 4] =
    [("auto", "Come by themselves"), ("ask", "Ask me first"), ("tell", "Only tell me"), ("never", "Never look for them")];
pub const UPDATES_WARNING: &str =
    "New versions close security holes. Without them, pages that attack browsers have an easier time with yours, and more so every month.";

/// Whether this is a value of `updates.how`.
pub fn is_way(how: &str) -> bool {
    UPDATES.iter().any(|u| u.0 == how)
}

/// Installs, on a thread of its own.
pub type Install = std::sync::Arc<dyn Fn(&Place, Option<&Choices>, &dyn Fn(f32)) -> Result<()> + Send + Sync>;

/// Opens the browser of a place, and what lets the user choose it for links if they want to.
pub type Open = Box<dyn Fn(&Place, bool)>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum At {
    Asking,
    Working,
    Done,
    Failed,
}

/// Installing, updating or mending.
pub struct Installing {
    pub place: Place,
    pub version: Version,
    pub had: Option<Version>,
    pub install: Install,
    pub open: Open,
    choices: Choices,
    folder: String,
    /// The options are to be seen, or have been.
    options: bool,
    default: bool,
    wrong: Option<String>,
    at: At,
    pub result: std::rc::Rc<std::cell::Cell<i32>>,
}

fn screen(title: impl Into<String>, items: Vec<Item>) -> Screen {
    Screen { title: title.into(), items }
}

fn head(items: Vec<Item>, more: &str) -> Vec<Item> {
    [vec![Item::Icon, Item::Heading(more.into())], items].concat()
}

impl Installing {
    pub fn new(
        place: Place,
        version: Version,
        had: Option<Version>,
        choices: Choices,
        install: Install,
        open: Open,
        result: std::rc::Rc<std::cell::Cell<i32>>,
    ) -> Self {
        let folder = place.dir.display().to_string();
        Self { place, version, had, install, open, choices, folder, options: false, default: false, wrong: None, at: At::Asking, result }
    }

    fn asking(&self) -> Screen {
        let v = self.version;
        let (title, text, go) = match self.had {
            None => (
                format!("Install Oxide {v}"),
                "It is installed for you alone, and needs no administrator. You can remove it in Windows' settings at any time."
                    .to_string(),
                "Install",
            ),
            Some(h) if h == v => (
                format!("Oxide {v} is installed"),
                "If something is wrong with it, install it again: your tabs, passwords and settings stay as they are.".into(),
                "Repair",
            ),
            Some(h) => (
                format!("Update Oxide to {v}"),
                format!(
                    "You have {h}. Your tabs, passwords and settings stay. If the new version doesn't start here, the old one comes back."
                ),
                "Update",
            ),
        };
        let mut items = vec![Item::Text(text)];
        if self.options {
            if self.had.is_none() {
                items.push(Item::Folder { id: FOLDER, browse: BROWSE, label: "Folder".into(), text: self.folder.clone() });
            }
            if let Some(w) = &self.wrong {
                items.push(Item::Warning(w.clone()));
            }
            let check = |id, label: &str, on| Item::Check { id, label: label.into(), on };
            items.push(check(MENU, "Show Oxide in the Start menu", self.choices.menu));
            items.push(check(DESKTOP, "Put a shortcut on the desktop", self.choices.desktop));
            if self.had.is_none() {
                items.push(check(DEFAULT, "Open links of other programs in Oxide", self.default));
                items.push(Item::Note("New versions of Oxide".into()));
                for (i, (how, label)) in UPDATES.iter().enumerate() {
                    items.push(Item::Radio { id: HOW + i as Id, label: label.to_string(), on: self.updates() == *how });
                }
                if self.updates() != "auto" {
                    items.push(Item::Warning(UPDATES_WARNING.into()));
                }
            }
        }
        let mut buttons = vec![(GO, go.to_string())];
        if !self.options {
            buttons.push((OPTIONS, "Options".into()));
        }
        items.push(Item::Buttons(buttons));
        screen(title.clone(), head(items, &title))
    }

    fn updates(&self) -> &str {
        self.choices.updates.as_deref().unwrap_or("auto")
    }

    /// Takes over what the user has put in.
    fn read(&mut self, view: &dyn View) {
        if !self.options {
            return;
        }
        (self.choices.menu, self.choices.desktop) = (view.is_on(MENU), view.is_on(DESKTOP));
        if self.had.is_none() {
            self.folder = view.text(FOLDER);
            self.default = view.is_on(DEFAULT);
            // (What is only shown wasn't chosen.)
            let how = (0..UPDATES.len()).find(|i| view.is_on(HOW + *i as Id)).map(|i| UPDATES[i].0);
            if let Some(how) = how.filter(|h| *h != self.updates()) {
                self.choices.updates = Some(how.into());
            }
        }
    }

    fn work(&mut self) -> Next {
        // (Without a look at the options an update leaves the shortcuts as they are.)
        let choices = (self.had.is_none() || self.options).then(|| self.choices.clone());
        let place = if self.folder.trim() == self.place.dir.display().to_string() {
            self.place.clone()
        } else {
            match self.place.in_folder(&self.folder) {
                Ok(p) => p,
                Err(e) => {
                    self.wrong = Some(format!("{e:#}."));
                    return Next::Show(self.asking());
                }
            }
        };
        (self.wrong, self.at) = (None, At::Working);
        self.place = place.clone();
        self.folder = place.dir.display().to_string();
        let install = self.install.clone();
        let title = format!("Installing Oxide {}", self.version);
        let items = vec![Item::Progress { id: BAR, label: title.clone() }, Item::Note(format!("Into {}", self.folder))];
        Next::Work(screen(title.clone(), head(items, &title)), Box::new(move |step| install(&place, choices.as_ref(), step)))
    }
}

impl Flow for Installing {
    fn first(&mut self) -> Screen {
        self.result.set(3);
        self.asking()
    }

    fn press(&mut self, id: Id, view: &dyn View) -> Next {
        match (self.at, id) {
            (At::Asking, GO) => {
                self.read(view);
                self.work()
            }
            (At::Asking, OPTIONS) => {
                self.options = true;
                Next::Show(self.asking())
            }
            (At::Asking, BROWSE) => match view.choose_folder() {
                Some(p) => {
                    self.read(view);
                    self.folder = self.place.in_folder(&p.display().to_string()).map_or(p, |p| p.dir).display().to_string();
                    self.wrong = None;
                    Next::Show(self.asking())
                }
                None => Next::Stay,
            },
            (At::Asking, HOW..) => {
                let before = self.updates() == "auto";
                self.read(view);
                // The warning comes and goes.
                if before != (self.updates() == "auto") { Next::Show(self.asking()) } else { Next::Stay }
            }
            (At::Done, GO) => {
                (self.open)(&self.place, self.default);
                Next::Close
            }
            (At::Failed, GO) => self.work(),
            (At::Done | At::Failed, CLOSE) => Next::Close,
            _ => Next::Stay,
        }
    }

    fn done(&mut self, result: Result<()>) -> Next {
        Next::Show(match result {
            Ok(()) => {
                self.result.set(0);
                self.at = At::Done;
                let title = format!("Oxide {} is installed", self.version);
                let more = if self.default {
                    "Open it, and choose it for links in the settings of Windows that open with it."
                } else {
                    "To open the links of other programs in it, choose that in Oxide's settings."
                };
                let buttons = vec![(GO, "Open Oxide".into()), (CLOSE, "Close".into())];
                screen(title.clone(), head(vec![Item::Text(more.into()), Item::Buttons(buttons)], &title))
            }
            Err(e) => {
                self.at = At::Failed;
                self.result.set(if e.is::<InUse>() { 2 } else { 1 });
                failed(&e, "Nothing was changed.")
            }
        })
    }
}

/// What went wrong, and that it can be tried again.
fn failed(e: &anyhow::Error, and: &str) -> Screen {
    let buttons = Item::Buttons(vec![(GO, "Try again".into()), (CLOSE, "Close".into())]);
    if e.is::<InUse>() {
        let title = "Oxide is open";
        let text = "Close all its windows, also the private ones, then try again. Your tabs come back.";
        return screen(title, head(vec![Item::Text(text.into()), buttons], title));
    }
    let title = "That didn't work";
    screen(title, head(vec![Item::Text(format!("{e:#}.")), Item::Note(and.into()), buttons], title))
}

pub struct Removing {
    pub place: Place,
    /// Removes Oxide, and the profile if asked to. Whether nothing is left in their folders.
    pub remove: std::sync::Arc<dyn Fn(bool) -> Result<bool> + Send + Sync>,
    pub result: std::rc::Rc<std::cell::Cell<i32>>,
    profile: bool,
    clean: std::sync::Arc<std::sync::atomic::AtomicBool>,
    at: At,
}

impl Removing {
    pub fn new(
        place: Place,
        remove: std::sync::Arc<dyn Fn(bool) -> Result<bool> + Send + Sync>,
        result: std::rc::Rc<std::cell::Cell<i32>>,
    ) -> Self {
        Self { place, remove, result, profile: false, clean: Default::default(), at: At::Asking }
    }

    fn asking(&self) -> Screen {
        let title = "Remove Oxide";
        let mut items = vec![Item::Text("Oxide goes from this computer. Files you downloaded stay.".into())];
        if self.place.profile.exists() {
            items.push(Item::Check { id: PROFILE, label: "Delete my Oxide profile, too".into(), on: self.profile });
            items.push(if self.profile {
                Item::Warning(
                    "It has your passwords, bookmarks, history, open tabs, cookies and settings. This can't be undone: export your passwords first if you need them."
                        .into(),
                )
            } else {
                Item::Note("Your passwords, bookmarks, history and settings stay, for when you install Oxide again.".into())
            });
        }
        items.push(Item::Buttons(vec![(GO, "Remove".into()), (CLOSE, "Cancel".into())]));
        screen(title, head(items, title))
    }

    fn work(&mut self) -> Next {
        self.at = At::Working;
        let (remove, profile, clean) = (self.remove.clone(), self.profile, self.clean.clone());
        let title = "Removing Oxide";
        let items = vec![Item::Progress { id: BAR, label: title.into() }];
        Next::Work(
            screen(title, head(items, title)),
            Box::new(move |_| {
                clean.store(remove(profile)?, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }),
        )
    }
}

impl Flow for Removing {
    fn first(&mut self) -> Screen {
        self.result.set(3);
        self.asking()
    }

    fn press(&mut self, id: Id, view: &dyn View) -> Next {
        match (self.at, id) {
            (At::Asking, PROFILE) => {
                self.profile = view.is_on(PROFILE);
                Next::Show(self.asking())
            }
            (At::Asking | At::Failed, GO) => self.work(),
            (_, CLOSE) => Next::Close,
            _ => Next::Stay,
        }
    }

    fn done(&mut self, result: Result<()>) -> Next {
        Next::Show(match result {
            Ok(()) => {
                self.result.set(0);
                self.at = At::Done;
                let title = "Oxide was removed";
                let mut items = Vec::new();
                if !self.clean.load(std::sync::atomic::Ordering::SeqCst) {
                    items.push(Item::Text("Its folders have other files in them, which were left there.".into()));
                }
                items.push(Item::Buttons(vec![(CLOSE, "Close".into())]));
                screen(title, head(items, title))
            }
            Err(e) => {
                self.at = At::Failed;
                self.result.set(if e.is::<InUse>() { 2 } else { 1 });
                failed(&e, "Some of it may be gone already.")
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::Arc;

    use super::*;

    /// What a user has put in.
    #[derive(Default)]
    struct Put(Vec<Id>, String, Option<PathBuf>);

    impl View for Put {
        fn is_on(&self, id: Id) -> bool {
            self.0.contains(&id)
        }
        fn text(&self, _: Id) -> String {
            self.1.clone()
        }
        fn choose_folder(&self) -> Option<PathBuf> {
            self.2.clone()
        }
    }

    fn installing(had: Option<Version>) -> (Installing, Rc<Cell<i32>>) {
        let root = std::env::temp_dir().join("oxide-flow-test");
        let result = Rc::new(Cell::new(9));
        let place = Place::within(&root).unwrap();
        let i = Installing::new(
            place,
            Version(1, 2, 0),
            had,
            Choices::default(),
            Arc::new(|_, _, _| Ok(())),
            Box::new(|_, _| {}),
            result.clone(),
        );
        (i, result)
    }

    fn has(s: &Screen, id: Id) -> bool {
        s.items.iter().any(|i| match i {
            Item::Check { id: x, .. } | Item::Radio { id: x, .. } | Item::Folder { id: x, .. } => *x == id,
            Item::Buttons(b) => b.iter().any(|b| b.0 == id),
            _ => false,
        })
    }

    #[test]
    fn one_button_installs() {
        let (mut f, result) = installing(None);
        let first = f.first();
        assert!(has(&first, GO) && has(&first, OPTIONS) && !has(&first, FOLDER));
        assert_eq!(result.get(), 3, "closed now, the user didn't want it");
        assert!(matches!(f.press(GO, &Put::default()), Next::Work(..)));
        let Next::Show(done) = f.done(Ok(())) else { panic!() };
        assert!(done.title.contains("is installed") && result.get() == 0);
        assert!(matches!(f.press(CLOSE, &Put::default()), Next::Close));
    }

    #[test]
    fn what_is_chosen_is_done() {
        let (mut f, _) = installing(None);
        f.first();
        let Next::Show(s) = f.press(OPTIONS, &Put::default()) else { panic!() };
        assert!([FOLDER, MENU, DESKTOP, DEFAULT, HOW, HOW + 3].iter().all(|i| has(&s, *i)));
        let never = Put(vec![DESKTOP, HOW + 3], f.folder.clone(), None);
        let Next::Show(s) = f.press(HOW + 3, &never) else { panic!() };
        assert!(s.items.iter().any(|i| matches!(i, Item::Warning(w) if w == UPDATES_WARNING)));
        // A folder that can't be: said, and nothing starts.
        for bad in ["here", r"\\server\share", r"C:\100%\Oxide", ""] {
            let Next::Show(s) = f.press(GO, &Put(vec![HOW + 3], bad.into(), None)) else { panic!("{bad}") };
            assert!(has(&s, FOLDER) && s.items.iter().any(|i| matches!(i, Item::Warning(_))));
        }
        let to = std::env::temp_dir().join("oxide-flow-none");
        assert!(matches!(f.press(GO, &Put(vec![DESKTOP, HOW + 3], to.display().to_string(), None)), Next::Work(..)));
        assert_eq!(f.place.dir, to);
        assert_eq!(f.choices, Choices { menu: false, desktop: true, updates: Some("never".into()) });
        // A folder with other things in it gets one of Oxide's own.
        assert_eq!(f.place.in_folder(r"C:\Windows\").unwrap().dir, Path::new(r"C:\Windows\Oxide"));
    }

    #[test]
    fn while_oxide_is_open_it_can_be_tried_again() {
        let (mut f, result) = installing(Some(Version(1, 1, 0)));
        assert!(f.first().title.contains("Update"));
        assert!(matches!(f.press(GO, &Put::default()), Next::Work(..)));
        let Next::Show(s) = f.done(Err(InUse.into())) else { panic!() };
        assert!(s.title == "Oxide is open" && has(&s, GO) && result.get() == 2);
        assert!(matches!(f.press(GO, &Put::default()), Next::Work(..)));
        let Next::Show(s) = f.done(Err(anyhow::anyhow!("the disk is full"))) else { panic!() };
        assert!(s.items.contains(&Item::Text("the disk is full.".into())) && result.get() == 1);
    }

    #[test]
    fn the_profile_goes_only_when_the_user_says_so() {
        let root = std::env::temp_dir().join(format!("oxide-flow-remove-{}", std::process::id()));
        let place = Place::within(&root).unwrap();
        std::fs::create_dir_all(&place.profile).unwrap();
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let heard = asked.clone();
        let remove = Arc::new(move |p| {
            heard.lock().unwrap().push(p);
            Ok(false)
        });
        for on in [false, true] {
            let mut f = Removing::new(place.clone(), remove.clone(), Rc::default());
            assert!(has(&f.first(), PROFILE));
            let Next::Show(s) = f.press(PROFILE, &Put(if on { vec![PROFILE] } else { vec![] }, String::new(), None)) else { panic!() };
            assert_eq!(s.items.iter().any(|i| matches!(i, Item::Warning(_))), on);
            let Next::Work(_, work) = f.press(GO, &Put::default()) else { panic!() };
            work(&|_| {}).unwrap();
            let Next::Show(s) = f.done(Ok(())) else { panic!() };
            assert!(s.items.iter().any(|i| matches!(i, Item::Text(t) if t.contains("other files"))));
        }
        assert_eq!(*asked.lock().unwrap(), [false, true]);
        std::fs::remove_dir_all(root).unwrap();
    }
}
