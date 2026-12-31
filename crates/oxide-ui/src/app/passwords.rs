//! Passwords, as far as the window has a part in them: the keyboard, the clipboard, and
//! choosing files. The rest is in [`crate::passwords`].

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_pass::keeper::Keep;
use oxide_pass::verify::{Verified, with_system};
use oxide_pass::{Secret, keepassxc};
use winit::event_loop::EventLoopProxy;
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::raw_window_handle::HasWindowHandle;

use super::{Command, Wake, WindowState, clipboard_text};
use crate::passwords::hub::{After, Do, Hub};
use crate::passwords::{At, PasswordAction, draw, look};
use crate::shell::Action;

/// How long a password stays on the clipboard.
const COPIED: Duration = Duration::from_secs(60);

/// A password on the clipboard, which it leaves again: after a while, and with the window.
#[derive(Default)]
pub(super) struct Copied(Option<(Secret, Instant)>);

impl Copied {
    pub(super) fn put(&mut self, s: Secret) {
        super::set_clipboard_secret(s.show());
        self.0 = Some((s, Instant::now()));
    }

    /// When it is to go.
    pub(super) fn due(&self) -> Option<Instant> {
        self.0.as_ref().map(|c| c.1 + COPIED)
    }

    pub(super) fn tidy(&mut self) {
        if self.due().is_some_and(|t| Instant::now() >= t) {
            self.clear();
        }
    }

    pub(super) fn clear(&mut self) {
        if let Some((s, _)) = self.0.take()
            // (What the user has copied since then stays.)
            && clipboard_text().is_some_and(|t| t == s.show())
        {
            super::clear_clipboard();
        }
    }
}

impl Drop for Copied {
    fn drop(&mut self) {
        self.clear();
    }
}

/// `dir`: the profile. `unseen`: nobody sees this window, so nobody is asked anything, and no
/// other program either.
pub(super) fn hub(dir: Option<PathBuf>, unseen: bool, proxy: EventLoopProxy<Wake>) -> Hub {
    let wake = Arc::new(move || {
        let _ = proxy.send_event(Wake);
    });
    let start = move |dir: &std::path::Path, options| match unseen {
        false => Keep::new(dir, options, Box::new(keepassxc::dial), Box::new(with_system)),
        true => {
            let said = match std::env::var("OXIDE_VERIFY").as_deref() {
                Ok("yes") => Verified::Yes,
                Ok("no") => Verified::No,
                _ => Verified::CantAsk,
            };
            Keep::new(dir, options, Box::new(|| None), Box::new(move |_| said))
        }
    };
    Hub::new(dir.filter(|d| !d.as_os_str().is_empty()), Box::new(start), wake)
}

impl WindowState {
    fn handle(&self) -> isize {
        #[cfg(windows)]
        if let Ok(h) = self.window.window_handle()
            && let winit::raw_window_handle::RawWindowHandle::Win32(h) = h.as_raw()
        {
            return h.hwnd.get();
        }
        0
    }

    /// The page whose fields the user is in, if nothing of the window's own is over it.
    fn password_target(&self) -> Option<TabId> {
        let s = &self.shell;
        let other = s.select.is_some() || s.picker.is_some() || s.page_menu.is_some() || self.page_covered();
        self.key_target().filter(|_| !other)
    }

    /// Looks at the pages in front. Returns whether there is something new to draw.
    pub(super) fn look_for_passwords(&mut self) -> bool {
        let target = self.password_target();
        let loader = &self.loader;
        let sent = |tab: TabId, nav: u64| loader.host(tab).filter(|h| h.nav() == nav).map(oxide_core::script::ScriptHandle::sent);
        let changed = look(&mut self.shell, &self.clicks, target, &sent);
        self.passwords.work(&mut self.shell);
        changed
    }

    /// A page goes elsewhere, with a form or without.
    pub(super) fn password_page_leaves(&mut self, tab: TabId, nav: u64, form: bool) {
        self.look_for_passwords();
        let sent = self.loader.host(tab).filter(|h| h.nav() == nav).map(oxide_core::script::ScriptHandle::sent);
        self.shell.passwords.leaves(tab, nav, form, sent);
    }

    pub(super) fn password_news(&mut self) -> bool {
        let loader = &self.loader;
        let send = |(tab, nav): (TabId, u64), msg| {
            if let Some(h) = loader.host(tab).filter(|h| h.nav() == nav) {
                h.send(msg);
            }
        };
        let (any, after) = self.passwords.hear(&mut self.shell, &send);
        after.into_iter().for_each(|a| self.password_after(a));
        any
    }

    pub(super) fn password_action(&mut self, a: PasswordAction) {
        let window = self.handle();
        let loader = &self.loader;
        let send = |(tab, nav): (TabId, u64), msg| {
            if let Some(h) = loader.host(tab).filter(|h| h.nav() == nav) {
                h.send(msg);
            }
        };
        let after = self.passwords.act(&mut self.shell, a, window, &send);
        after.into_iter().for_each(|a| self.password_after(a));
    }

    fn password_after(&mut self, a: After) {
        match a {
            After::Copy(s) => self.copied.put(s),
            After::Manage => drop(self.shell.apply(Action::Run(Command::Passwords), Instant::now())),
            After::PickImport => self.password_file(true),
            After::PickExport => self.password_file(false),
        }
    }

    /// Has the user choose a file with passwords, to be read or written.
    fn password_file(&mut self, import: bool) {
        let what = move |p: PathBuf| super::prefs::Done::Passwords(if import { Do::Read(p) } else { Do::ExportTo(p) });
        if let Some(p) = std::env::var_os("OXIDE_CHOOSE").filter(|_| self.capture.is_some()) {
            return self.prefs.background(move || what(p.into()));
        }
        #[cfg(windows)]
        self.ask_path(
            move |d| {
                if import {
                    d.add_filter("Passwords", &["csv"])
                } else {
                    d.set_file_name("Passwords.csv").add_filter("Passwords", &["csv"])
                }
            },
            move |d| if import { d.pick_file() } else { d.save_file() },
            what,
            super::prefs::Done::Nothing,
        );
    }

    /// The list at the field the user is in, because they want it.
    pub(super) fn open_passwords(&mut self) -> bool {
        let Some(tab) = self.password_target() else { return false };
        let Some((nav, page)) = self.shell.page_of(tab) else { return false };
        let Some(node) = page.form.focus else { return false };
        let mut st = std::mem::take(&mut self.shell.passwords);
        let opened = st.open(&self.shell, At { tab, nav, node }, &page, true);
        self.shell.passwords = st;
        self.passwords.work(&mut self.shell);
        opened
    }

    /// Gives a key to the list at a field. Returns whether it was for that.
    pub(super) fn password_key(&mut self, logical_key: &Key, mods: ModifiersState) -> bool {
        let Key::Named(key) = logical_key else { return false };
        if !mods.is_empty() {
            return false;
        }
        let open = self.shell.passwords.list.as_ref().is_some_and(draw::is_worth_it);
        if !open {
            // The arrow opens it, where there is nothing in the field yet.
            let empty = || {
                let (_, page) = self.shell.page_of(self.password_target()?)?;
                Some(page.form.value(&page.document, page.form.focus?).is_empty())
            };
            return *key == NamedKey::ArrowDown
                && self.ui_state.focus.is_none()
                && crate::passwords::kind(&self.shell.settings) != oxide_pass::source::Kind::None
                && empty() == Some(true)
                && self.open_passwords();
        }
        match key {
            NamedKey::Escape => self.password_action(PasswordAction::CloseList),
            // (The field for the main password has the rest.)
            _ if self.ui_state.editing.is_some() => return false,
            NamedKey::ArrowDown => self.shell.passwords.step(&self.shell.settings, 1),
            NamedKey::ArrowUp => self.shell.passwords.step(&self.shell.settings, -1),
            NamedKey::Enter => match self.shell.passwords.choose(&self.shell.settings) {
                // (It has just come up: that key was meant for what was there before. Nor does
                // the page get it, which may have made it come up.)
                Some(_) if !self.shell.passwords.is_settled(Instant::now()) => {}
                Some(a) => self.password_action(a),
                None => return false,
            },
            _ => return false,
        }
        true
    }

    /// A press that isn't on the list: `page`, or something of the window.
    pub(super) fn password_press(&mut self, page: Option<TabId>) -> bool {
        let Some(l) = &self.shell.passwords.list else { return false };
        if draw::is_worth_it(l) && self.input.mouse.is_some_and(|m| l.place.contains(m)) {
            return true;
        }
        if page != Some(l.at.tab) {
            self.shell.passwords.close_list();
        }
        false
    }
}
