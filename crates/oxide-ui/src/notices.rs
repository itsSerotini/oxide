//! Notifications of pages, shown by Windows. That takes nothing to be registered or
//! installed: an icon beside the clock says it, and goes as soon as the notification does.
//!
//! There is one at a time: the next takes the place of the one before. Its title is always
//! the site, so that no page can speak for another or for the computer.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::script::{Notice, NoticeEvent};

/// The page a notification is of, and its number there.
pub type Whose = ((TabId, u64), u32);

/// Shows them.
pub trait Screen {
    /// `number` comes back with what happens to it.
    fn show(&mut self, number: u32, title: &str, text: &str, silent: bool) -> bool;
    fn hide(&mut self);
    /// What has happened since the last call.
    fn heard(&mut self) -> Vec<(u32, NoticeEvent)>;
}

pub struct Notices {
    screen: Box<dyn Screen>,
    /// The one that is there.
    now: Option<(u32, Whose)>,
    next: u32,
    recent: VecDeque<Instant>,
}

/// More than this in that time is a page that can't stop.
const MOST: usize = 5;
const WITHIN: Duration = Duration::from_secs(10);

impl Notices {
    pub fn new(screen: Box<dyn Screen>) -> Self {
        Self { screen, now: None, next: 1, recent: VecDeque::new() }
    }

    /// Shows one. Returns what pages are to be told.
    pub fn show(&mut self, whose: Whose, site: &str, notice: &Notice, now: Instant) -> Vec<(Whose, NoticeEvent)> {
        self.recent.retain(|t| now.saturating_duration_since(*t) < WITHIN);
        if self.recent.len() >= MOST {
            return vec![(whose, NoticeEvent::Error)];
        }
        self.recent.push_back(now);
        let mut told = Vec::new();
        if let Some((_, before)) = self.now.take() {
            told.push((before, NoticeEvent::Close));
        }
        let number = self.next;
        // (Windows has 16 bits for it.)
        self.next = self.next % 0xffff + 1;
        let text = [&*notice.title, &*notice.body].map(plain).into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n");
        // (Without any text Windows would show nothing.)
        let text = if text.is_empty() { "(no text)".into() } else { text };
        if self.screen.show(number, site, &text, notice.silent) {
            self.now = Some((number, whose));
            told.push((whose, NoticeEvent::Show));
        } else {
            told.push((whose, NoticeEvent::Error));
        }
        told
    }

    /// The page takes it back.
    pub fn close(&mut self, whose: Whose) -> Vec<(Whose, NoticeEvent)> {
        if self.now.is_none_or(|(_, w)| w != whose) {
            return Vec::new();
        }
        self.now = None;
        self.screen.hide();
        vec![(whose, NoticeEvent::Close)]
    }

    /// Takes away that of a page which is gone.
    pub fn retain(&mut self, there: impl Fn(TabId, u64) -> bool) {
        if self.now.is_some_and(|(_, ((tab, nav), _))| !there(tab, nav)) {
            self.now = None;
            self.screen.hide();
        }
    }

    /// What the user or the time did.
    pub fn heard(&mut self) -> Vec<(Whose, NoticeEvent)> {
        let mut told = Vec::new();
        for (number, event) in self.screen.heard() {
            let Some((_, whose)) = self.now.filter(|n| n.0 == number) else { continue };
            told.push((whose, event));
            // (A click ends it too.)
            if matches!(event, NoticeEvent::Click | NoticeEvent::Close) {
                self.now = None;
                self.screen.hide();
                if event == NoticeEvent::Click {
                    told.push((whose, NoticeEvent::Close));
                }
            }
        }
        told
    }
}

/// On one line, without signs that change how the rest is read.
fn plain(s: &str) -> String {
    let odd = |c: char| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}');
    s.chars().map(|c| if odd(c) { ' ' } else { c }).collect::<String>().trim().to_string()
}

/// For a window nobody sees, and systems without a way to show any: they count as shown.
#[derive(Default)]
pub struct Unseen;

impl Screen for Unseen {
    fn show(&mut self, _: u32, _: &str, text: &str, _: bool) -> bool {
        tracing::info!(chars = text.chars().count(), "a notification, not shown");
        true
    }
    fn hide(&mut self) {}
    fn heard(&mut self) -> Vec<(u32, NoticeEvent)> {
        Vec::new()
    }
}

/// How this window shows them. `wake`: something has happened to one.
pub fn screen(seen: bool, wake: Arc<dyn Fn()>) -> Box<dyn Screen> {
    #[cfg(windows)]
    if seen {
        return Box::new(tray::Tray::new(wake));
    }
    let _ = (seen, wake);
    Box::new(Unseen)
}

#[cfg(windows)]
mod tray {
    use std::cell::RefCell;
    use std::sync::Arc;

    use oxide_core::script::NoticeEvent;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_NONE, NIIF_NOSOUND, NIIF_RESPECT_QUIET_TIME, NIM_ADD, NIM_DELETE, NIM_SETVERSION,
        NIN_BALLOONHIDE, NIN_BALLOONTIMEOUT, NIN_BALLOONUSERCLICK, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_MESSAGE, IDI_APPLICATION, LoadIconW, RegisterClassW, WM_APP, WNDCLASSW,
    };

    const HEARD: u32 = WM_APP + 7;

    /// What came in, and who wants to know. (All of it is on the thread of the window.)
    #[derive(Default)]
    struct Heard {
        events: Vec<(u32, NoticeEvent)>,
        wake: Option<Arc<dyn Fn()>>,
    }

    thread_local! {
        static HERE: RefCell<Heard> = RefCell::default();
    }

    pub struct Tray {
        window: HWND,
        shown: Option<u32>,
    }

    unsafe extern "system" fn heard(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if message != HEARD {
            // SAFETY: as it came.
            return unsafe { DefWindowProcW(window, message, w, l) };
        }
        let (event, number) = (l as u32 & 0xffff, (l as u32) >> 16);
        let event = match event {
            NIN_BALLOONUSERCLICK => NoticeEvent::Click,
            NIN_BALLOONTIMEOUT | NIN_BALLOONHIDE => NoticeEvent::Close,
            _ => return 0,
        };
        let wake = HERE.with_borrow_mut(|h| {
            h.events.push((number, event));
            h.wake.clone()
        });
        if let Some(wake) = wake {
            wake();
        }
        0
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// Copies as much as fits, whole characters and the end with it.
    fn put(into: &mut [u16], s: &str) {
        let mut at = 0;
        for c in s.chars() {
            let mut b = [0; 2];
            let units = c.encode_utf16(&mut b);
            if at + units.len() >= into.len() {
                break;
            }
            into[at..at + units.len()].copy_from_slice(units);
            at += units.len();
        }
        into[at] = 0;
    }

    impl Tray {
        pub fn new(wake: Arc<dyn Fn()>) -> Self {
            HERE.with_borrow_mut(|h| h.wake = Some(wake));
            Self { window: std::ptr::null_mut(), shown: None }
        }

        /// A window that is no window: it hears what happens to the icon.
        fn window(&mut self) -> HWND {
            if self.window.is_null() {
                let class = wide("OxideNotices");
                // SAFETY: the texts end with zeros and live as long as the calls; registering
                // the class a second time fails and changes nothing.
                self.window = unsafe {
                    let module = GetModuleHandleW(std::ptr::null());
                    let c = WNDCLASSW { lpfnWndProc: Some(heard), hInstance: module, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
                    RegisterClassW(&c);
                    CreateWindowExW(
                        0,
                        class.as_ptr(),
                        std::ptr::null(),
                        0,
                        0,
                        0,
                        0,
                        0,
                        HWND_MESSAGE,
                        std::ptr::null_mut(),
                        module,
                        std::ptr::null(),
                    )
                };
            }
            self.window
        }

        fn data(&self, number: u32) -> NOTIFYICONDATAW {
            // SAFETY: plain data, for which zeros are fine.
            let mut d: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
            d.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            d.hWnd = self.window;
            d.uID = number;
            d
        }
    }

    impl super::Screen for Tray {
        fn show(&mut self, number: u32, title: &str, text: &str, silent: bool) -> bool {
            self.hide();
            if self.window().is_null() {
                return false;
            }
            let mut d = self.data(number);
            d.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_INFO;
            d.uCallbackMessage = HEARD;
            d.dwInfoFlags = NIIF_NONE | NIIF_RESPECT_QUIET_TIME | if silent { NIIF_NOSOUND } else { 0 };
            put(&mut d.szTip, "Oxide");
            put(&mut d.szInfoTitle, title);
            put(&mut d.szInfo, text);
            d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            // SAFETY: `d` is whole and says how large it is; the first icon of the program is
            // Oxide's.
            unsafe {
                let own = LoadIconW(GetModuleHandleW(std::ptr::null()), 1 as _);
                d.hIcon = if own.is_null() { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) } else { own };
                if Shell_NotifyIconW(NIM_ADD, &d) == 0 {
                    return false;
                }
                Shell_NotifyIconW(NIM_SETVERSION, &d);
            }
            self.shown = Some(number);
            true
        }

        fn hide(&mut self) {
            if let Some(number) = self.shown.take() {
                let d = self.data(number);
                // SAFETY: as above.
                unsafe { Shell_NotifyIconW(NIM_DELETE, &d) };
            }
        }

        fn heard(&mut self) -> Vec<(u32, NoticeEvent)> {
            HERE.with_borrow_mut(|h| std::mem::take(&mut h.events))
        }
    }

    impl Drop for Tray {
        fn drop(&mut self) {
            super::Screen::hide(self);
            if !self.window.is_null() {
                // SAFETY: it is this one's, and this is its thread.
                unsafe { DestroyWindow(self.window) };
            }
        }
    }

    #[test]
    fn texts_are_cut_between_characters() {
        let mut b = [9; 4];
        put(&mut b, "ab😀");
        assert_eq!(b, [97, 98, 0, 9]);
        put(&mut b, "");
        assert_eq!(b[0], 0);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    #[derive(Default)]
    struct Seen {
        shown: Vec<(u32, String, String)>,
        hidden: usize,
        events: Vec<(u32, NoticeEvent)>,
    }

    struct Fake(Rc<RefCell<Seen>>);

    impl Screen for Fake {
        fn show(&mut self, number: u32, title: &str, text: &str, _: bool) -> bool {
            self.0.borrow_mut().shown.push((number, title.into(), text.into()));
            true
        }
        fn hide(&mut self) {
            self.0.borrow_mut().hidden += 1;
        }
        fn heard(&mut self) -> Vec<(u32, NoticeEvent)> {
            std::mem::take(&mut self.0.borrow_mut().events)
        }
    }

    #[test]
    fn one_at_a_time_and_always_with_its_site() {
        let seen = Rc::new(RefCell::new(Seen::default()));
        let mut n = Notices::new(Box::new(Fake(seen.clone())));
        let (a, b) = (((TabId(1), 1), 7), ((TabId(2), 4), 7));
        let t = Instant::now();
        let notice = Notice { title: "Your bank\u{202e}\n".into(), body: "Sign in".into(), ..Default::default() };
        assert_eq!(n.show(a, "a.test", &notice, t), [(a, NoticeEvent::Show)]);
        assert_eq!(seen.borrow().shown[0], (1, "a.test".into(), "Your bank\nSign in".into()));
        assert_eq!(n.show(b, "b.test", &notice, t), [(a, NoticeEvent::Close), (b, NoticeEvent::Show)]);
        // What comes late for the first is for nobody.
        seen.borrow_mut().events = vec![(1, NoticeEvent::Click), (2, NoticeEvent::Click)];
        assert_eq!(n.heard(), [(b, NoticeEvent::Click), (b, NoticeEvent::Close)]);
        assert!(n.close(b).is_empty());
        n.show(a, "a.test", &notice, t);
        assert!(n.close(b).is_empty() && n.close(a) == [(a, NoticeEvent::Close)]);
        n.show(a, "a.test", &notice, t);
        let hidden = seen.borrow().hidden;
        n.retain(|tab, _| tab == TabId(2));
        assert_eq!(seen.borrow().hidden, hidden + 1);
        n.show(a, "a.test", &notice, t);
        assert_eq!(n.show(a, "a.test", &notice, t), [(a, NoticeEvent::Error)], "that is enough");
        assert_eq!(n.show(a, "a.test", &notice, t + WITHIN).last(), Some(&(a, NoticeEvent::Show)));
    }
}
