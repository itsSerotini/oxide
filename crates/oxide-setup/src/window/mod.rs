//! The setup program's window, in Oxide's look.
//!
//! - **The controls are Windows' own** (buttons, tick boxes, an edit field, a progress bar):
//!   the Tab key, the arrows, Enter and Escape work as everywhere, and screen readers know
//!   what each is. Only their drawing is Oxide's ([`paint`], [`look`]).
//! - A [`Screen`] says what is to be seen, from top to bottom; [`flow`] says which screen
//!   follows which. The work itself is done on another thread.
//!
//! With `OXIDE_CAPTURE=<file.png>` the window opens outside the desktop, without taking the
//! focus, and saves a picture of itself whenever there is a file `<file.png>.want`.

pub mod flow;
pub mod look;
mod paint;
mod picture;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use anyhow::{Context, Result};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DeleteObject,
    EndPaint, GetMonitorInfoW, HBRUSH, HDC, HFONT, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, SetBkColor, SetTextColor,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    BST_CHECKED, CDDS_PREPAINT, CDIS_DISABLED, CDIS_FOCUS, CDIS_HOT, CDIS_SELECTED, CDRF_DODEFAULT, CDRF_SKIPDEFAULT, ICC_PROGRESS_CLASS,
    ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, NM_CUSTOMDRAW, NMCUSTOMDRAW, NMHDR, PBM_SETPOS, PBM_SETRANGE32,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use look::{GAP, Look, PAD};
use paint::{Area, Painter};

/// The width of what is in the window, before it is scaled.
const WIDTH: f32 = 520.0;
/// The work on the other thread has come so far (of 1000), or is done.
const AT: u32 = WM_APP + 1;
const DONE: u32 = WM_APP + 2;
const PICTURES: usize = 1;

pub type Id = u16;

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    /// Oxide's icon.
    Icon,
    Heading(String),
    Text(String),
    /// Smaller, about the thing above it.
    Note(String),
    /// What to know before a choice.
    Warning(String),
    Check {
        id: Id,
        label: String,
        on: bool,
    },
    /// Those that follow each other are one choice.
    Radio {
        id: Id,
        label: String,
        on: bool,
    },
    /// A field for a folder, and the button that looks for one.
    Folder {
        id: Id,
        browse: Id,
        label: String,
        text: String,
    },
    Progress {
        id: Id,
        label: String,
    },
    /// At the foot of the window. The first of them is what Enter does, and stands out.
    Buttons(Vec<(Id, String)>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Screen {
    pub title: String,
    pub items: Vec<Item>,
}

/// What is done on another thread. It tells how far it has come, 0 to 1.
pub type Work = Box<dyn FnOnce(&dyn Fn(f32)) -> Result<()> + Send>;

/// What a press leads to.
pub enum Next {
    Stay,
    Show(Screen),
    /// The work is done on another thread, while this is shown.
    Work(Screen, Work),
    Close,
}

/// What can be asked of the window that is there.
pub trait View {
    fn is_on(&self, id: Id) -> bool;
    fn text(&self, id: Id) -> String;
    /// Lets the user look for a folder.
    fn choose_folder(&self) -> Option<PathBuf>;
}

pub trait Flow {
    fn first(&mut self) -> Screen;
    fn press(&mut self, id: Id, view: &dyn View) -> Next;
    fn done(&mut self, result: Result<()>) -> Next;
    /// The user closes the window, or presses Escape. (While work is done they can't.)
    fn close(&mut self) {}
}

/// How a control is drawn.
#[derive(Clone)]
struct Drawn {
    hwnd: HWND,
    id: Id,
    item: Paint,
}

#[derive(Clone)]
enum Paint {
    Label(String, look::Type, bool),
    Icon,
    Button(String, bool),
    Tick(String, bool),
    Progress,
    Edit,
}

struct State {
    hwnd: HWND,
    painter: Painter,
    look: Cell<Look>,
    scale: Cell<f32>,
    controls: RefCell<Vec<Drawn>>,
    /// Around the edit fields.
    frames: RefCell<Vec<(HWND, Area)>>,
    screen: RefCell<Screen>,
    flow: RefCell<Box<dyn Flow>>,
    first: Cell<Id>,
    /// Where the keyboard was as the user went to another window.
    left_at: Cell<Id>,
    working: Cell<bool>,
    at: Cell<f32>,
    brush: Cell<HBRUSH>,
    font: Cell<HFONT>,
    capture: Option<PathBuf>,
}

fn wide(s: &str) -> HSTRING {
    HSTRING::from(s)
}

fn bgr(rgb: u32) -> COLORREF {
    COLORREF(rgb.swap_bytes() >> 8)
}

/// Opens the window, and returns when it is closed.
pub fn run(flow: impl Flow + 'static) -> Result<()> {
    // SAFETY: plain calls of the thread that has the window. `State` lives until the last
    // message has been handled.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let classes =
            INITCOMMONCONTROLSEX { dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_STANDARD_CLASSES | ICC_PROGRESS_CLASS };
        let _ = InitCommonControlsEx(&classes);
        let module = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: module.into(),
            lpszClassName: w!("OxideSetup"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: LoadIconW(Some(module.into()), PCWSTR(1 as _)).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&class);
        let capture = std::env::var_os("OXIDE_CAPTURE").map(PathBuf::from);
        let off = capture.is_some();
        let ex = if off { WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW } else { WINDOW_EX_STYLE(0) };
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let (x, y) = if off { (-8000, 0) } else { (CW_USEDEFAULT, CW_USEDEFAULT) };
        let hwnd = CreateWindowExW(ex, w!("OxideSetup"), w!("Oxide"), style, x, y, 520, 400, None, None, Some(module.into()), None)?;
        let mut flow: Box<dyn Flow> = Box::new(flow);
        let screen = flow.first();
        let state = Rc::new(State {
            hwnd,
            painter: Painter::new()?,
            look: Cell::new(look::now()),
            scale: Cell::new(1.0),
            controls: RefCell::default(),
            frames: RefCell::default(),
            screen: RefCell::new(screen),
            flow: RefCell::new(flow),
            first: Cell::new(0),
            left_at: Cell::new(0),
            working: Cell::new(false),
            at: Cell::new(0.0),
            brush: Cell::default(),
            font: Cell::default(),
            capture,
        });
        STATE.set(Some(state.clone()));
        state.restyle();
        state.build(true);
        if !off {
            // In the middle of the screen it is on.
            let (mut r, area) = (RECT::default(), state.work_area());
            GetWindowRect(hwnd, &mut r)?;
            let x = area.left + (area.right - area.left - (r.right - r.left)) / 2;
            let y = area.top + (area.bottom - area.top - (r.bottom - r.top)) / 2;
            SetWindowPos(hwnd, None, x, y.max(area.top), 0, 0, SWP_NOSIZE | SWP_NOZORDER)?;
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(hwnd);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SetTimer(Some(hwnd), PICTURES, 50, None);
        }
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            // (Tab, the arrows, Enter and Escape.)
            if !IsDialogMessageW(hwnd, &m).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
        STATE.set(None);
    }
    Ok(())
}

thread_local! {
    static STATE: RefCell<Option<Rc<State>>> = const { RefCell::new(None) };
}

fn state() -> Option<Rc<State>> {
    STATE.with_borrow(Clone::clone)
}

impl State {
    fn px(&self, v: f32) -> f32 {
        (v * self.scale.get()).round()
    }

    fn work_area(&self) -> RECT {
        let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: the structure has the size it says.
        unsafe {
            let _ = GetMonitorInfoW(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST), &mut m);
        }
        m.rcWork
    }

    /// Takes over Windows' colours and scale.
    fn restyle(&self) {
        let look = look::now();
        self.look.set(look);
        // SAFETY: plain calls with values of the size they say.
        unsafe {
            let set = |what: DWMWINDOWATTRIBUTE, v: u32| drop(DwmSetWindowAttribute(self.hwnd, what, (&raw const v).cast(), 4));
            set(DWMWA_USE_IMMERSIVE_DARK_MODE, u32::from(look.dark));
            set(DWMWA_CAPTION_COLOR, bgr(look.canvas).0);
            set(DWMWA_TEXT_COLOR, bgr(look.text_2).0);
            set(DWMWA_BORDER_COLOR, bgr(look.line).0);
            let area = self.work_area();
            let dpi = GetDpiForWindow(self.hwnd).max(96) as f32 / 96.0;
            // No larger than what fits on the screen.
            let most = ((area.bottom - area.top) as f32 / 720.0).max(dpi.min(1.0)).max(0.75);
            self.scale.set((dpi * look::text_scale()).min(most.max(dpi)));
            let _ = DeleteObject(self.brush.replace(CreateSolidBrush(bgr(look.canvas))).into());
            let (size, _, weight) = look::BODY;
            let font = CreateFontW(
                -(self.px(size) as i32),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                DEFAULT_PITCH.0.into(),
                self.painter.family(),
            );
            let _ = DeleteObject(self.font.replace(font).into());
        }
    }

    /// Makes the controls of the screen, and the window as large as they need.
    fn build(&self, new: bool) {
        let screen = self.screen.borrow().clone();
        let s = self.scale.get();
        // SAFETY: plain calls; the windows made here belong to this one, and are destroyed
        // here or with it.
        unsafe {
            let focused = Some(GetFocus()).filter(|f| !new && !f.is_invalid()).map(|f| GetDlgCtrlID(f) as Id);
            let old = self.controls.take();
            self.frames.take();
            for c in old {
                let _ = DestroyWindow(c.hwnd);
            }
            let (w, left) = (self.px(WIDTH), self.px(PAD));
            let room = w - 2.0 * left;
            let mut y = self.px(PAD - 8.0);
            let mut next_label = 1000;
            self.first.set(0);
            let (mut before_radio, mut after_tick) = (false, false);
            let label = |text: &str, t: look::Type, strong: bool, y: f32, next: &mut Id| -> f32 {
                let h = self.painter.measure(text, t, s, room).1.ceil();
                *next += 1;
                self.add(w!("STATIC"), text, WINDOW_STYLE(0), *next, Area(left, y, room, h), Paint::Label(text.into(), t, strong));
                h
            };
            for item in &screen.items {
                let radio = matches!(item, Item::Radio { .. });
                let tick = radio || matches!(item, Item::Check { .. });
                if after_tick && !tick {
                    y += self.px(GAP - 2.0);
                }
                after_tick = tick;
                match item {
                    Item::Icon => {
                        let size = self.px(48.0);
                        next_label += 1;
                        self.add(w!("STATIC"), "", WINDOW_STYLE(0), next_label, Area(left, y, size, size), Paint::Icon);
                        y += size + self.px(GAP);
                    }
                    Item::Heading(t) => y += label(t, look::DISPLAY, true, y, &mut next_label) + self.px(GAP),
                    Item::Text(t) => y += label(t, look::BODY, true, y, &mut next_label) + self.px(GAP),
                    Item::Note(t) => y += label(t, look::META, false, y, &mut next_label) + self.px(GAP),
                    Item::Warning(t) => y += label(t, look::META, true, y, &mut next_label) + self.px(GAP),
                    Item::Check { id, label, on } | Item::Radio { id, label, on } => {
                        let h = self.px(26.0);
                        let to_text = self.px(look::TICK) + self.px(12.0);
                        let wide = (self.painter.measure(label, look::BODY, s, room).0 + to_text + self.px(6.0)).min(room);
                        // (The first of a row of round ones begins a group, and so does what follows.)
                        let group = if radio && before_radio { 0 } else { WS_GROUP.0 };
                        let kind = if radio { BS_AUTORADIOBUTTON } else { BS_AUTOCHECKBOX };
                        let style = WINDOW_STYLE(kind as u32 | group | WS_TABSTOP.0);
                        let c = self.add(w!("BUTTON"), label, style, *id, Area(left, y, wide, h), Paint::Tick(label.clone(), radio));
                        SendMessageW(c, BM_SETCHECK, Some(WPARAM(usize::from(*on))), None);
                        y += h + self.px(2.0);
                    }
                    Item::Folder { id, browse, label: name, text } => {
                        y += label(name, look::META, false, y, &mut next_label) + self.px(4.0);
                        let h = self.px(look::BUTTON);
                        let bw = self.px(96.0);
                        let ew = room - bw - self.px(8.0);
                        let (px, py) = (self.px(10.0), ((h - self.px(18.0)) * 0.5).floor());
                        let style = WINDOW_STYLE(ES_AUTOHSCROLL as u32 | WS_TABSTOP.0 | WS_GROUP.0);
                        let inner = Area(left + px, y + py, ew - 2.0 * px, h - 2.0 * py);
                        let c = self.add(w!("EDIT"), text, style, *id, inner, Paint::Edit);
                        SendMessageW(c, WM_SETFONT, Some(WPARAM(self.font.get().0 as usize)), None);
                        self.frames.borrow_mut().push((c, Area(left, y, ew, h)));
                        self.button(*browse, "Browse…", false, Area(left + ew + self.px(8.0), y, bw, h));
                        y += h + self.px(GAP + 4.0);
                    }
                    Item::Progress { id, label } => {
                        let h = self.px(4.0);
                        let c = self.add(w!("msctls_progress32"), label, WINDOW_STYLE(0), *id, Area(left, y, room, h), Paint::Progress);
                        SendMessageW(c, PBM_SETRANGE32, Some(WPARAM(0)), Some(LPARAM(1000)));
                        y += h + self.px(GAP);
                    }
                    Item::Buttons(all) => {
                        y += self.px(GAP);
                        let h = self.px(look::BUTTON);
                        let mut right = w - left;
                        self.first.set(all.first().map_or(0, |b| b.0));
                        for (i, (id, label)) in all.iter().enumerate() {
                            let bw = (self.painter.measure(label, look::TITLE, s, room).0 + self.px(32.0)).max(self.px(88.0)).ceil();
                            right -= bw;
                            self.button(*id, label, i == 0, Area(right, y, bw, h));
                            right -= self.px(8.0);
                        }
                        y += h;
                    }
                }
                before_radio = radio;
            }
            y += self.px(PAD - 8.0);
            let mut r = RECT { left: 0, top: 0, right: w as i32, bottom: y as i32 };
            let style = WINDOW_STYLE(GetWindowLongW(self.hwnd, GWL_STYLE) as u32);
            let ex = WINDOW_EX_STYLE(GetWindowLongW(self.hwnd, GWL_EXSTYLE) as u32);
            let _ = AdjustWindowRectExForDpi(&mut r, style, false, ex, GetDpiForWindow(self.hwnd).max(96));
            let _ = SetWindowPos(self.hwnd, None, 0, 0, r.right - r.left, r.bottom - r.top, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            self.onto_screen();
            // A screen reader says the title as the window's name, and then where the user is.
            let _ = SetWindowTextW(self.hwnd, &wide(&screen.title));
            let to = focused.filter(|f| self.control(*f).is_some()).unwrap_or(self.first.get());
            if let Some(c) = self.control(to) {
                let _ = SetFocus(Some(c));
            }
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// Moves the window up if its foot is off the screen.
    fn onto_screen(&self) {
        if self.capture.is_some() {
            return;
        }
        let (mut r, area) = (RECT::default(), self.work_area());
        // SAFETY: plain calls.
        unsafe {
            if GetWindowRect(self.hwnd, &mut r).is_ok() && r.bottom > area.bottom {
                let y = (r.top - (r.bottom - area.bottom)).max(area.top);
                let _ = SetWindowPos(self.hwnd, None, r.left, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }

    fn button(&self, id: Id, label: &str, first: bool, a: Area) {
        let kind = if first { BS_DEFPUSHBUTTON } else { BS_PUSHBUTTON };
        let style = WINDOW_STYLE(kind as u32 | WS_TABSTOP.0 | WS_GROUP.0);
        self.add(w!("BUTTON"), label, style, id, a, Paint::Button(label.into(), first));
    }

    fn add(&self, class: PCWSTR, text: &str, style: WINDOW_STYLE, id: Id, a: Area, item: Paint) -> HWND {
        // SAFETY: plain calls; the control belongs to this window.
        unsafe {
            let own = matches!(item, Paint::Label(..) | Paint::Icon | Paint::Progress);
            // (A `&` in a name isn't a shortcut's mark.)
            let text = if matches!(item, Paint::Edit) { text.into() } else { text.replace('&', "&&") };
            let c = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                &wide(&text),
                style | WS_CHILD | WS_VISIBLE,
                a.0 as i32,
                a.1 as i32,
                a.2 as i32,
                a.3 as i32,
                Some(self.hwnd),
                Some(HMENU(usize::from(id) as _)),
                None,
                None,
            )
            .unwrap_or_default();
            self.controls.borrow_mut().push(Drawn { hwnd: c, id, item });
            if own {
                let _ = SetWindowSubclass(c, Some(drawn_proc), 1, 0);
            }
            c
        }
    }

    fn control(&self, id: Id) -> Option<HWND> {
        self.controls.borrow().iter().find(|c| c.id == id).map(|c| c.hwnd)
    }

    fn drawn(&self, hwnd: HWND) -> Option<Drawn> {
        self.controls.borrow().iter().find(|c| c.hwnd == hwnd).cloned()
    }

    fn go(&self, next: Next) {
        match next {
            Next::Stay => {}
            Next::Show(s) => {
                // (The same one, a little longer: the keyboard stays where it is.)
                let new = self.screen.borrow().title != s.title;
                *self.screen.borrow_mut() = s;
                self.build(new);
            }
            Next::Work(s, work) => {
                *self.screen.borrow_mut() = s;
                self.working.set(true);
                self.at.set(0.0);
                self.build(true);
                let to = self.hwnd.0 as usize;
                std::thread::spawn(move || {
                    let post = |m: u32, w: usize, l: isize| {
                        // SAFETY: the window stays until it has heard that the work is done.
                        unsafe { PostMessageW(Some(HWND(to as _)), m, WPARAM(w), LPARAM(l)) }
                    };
                    let last = Cell::new(0);
                    let step = |f: f32| {
                        let n = (f.clamp(0.0, 1.0) * 1000.0) as usize;
                        if last.replace(n) != n {
                            let _ = post(AT, n, 0);
                        }
                    };
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&step)));
                    let result = result.unwrap_or_else(|_| Err(anyhow::anyhow!("something in the setup program is broken")));
                    let result = Box::into_raw(Box::new(result));
                    let _ = post(DONE, 0, result as isize);
                });
            }
            // SAFETY: a plain call.
            Next::Close => unsafe { drop(DestroyWindow(self.hwnd)) },
        }
    }

    fn press(&self, id: Id) {
        if self.working.get() {
            return;
        }
        let next = self.flow.borrow_mut().press(id, self);
        self.go(next);
    }

    fn paint_control(&self, d: &Drawn, dc: HDC, r: &RECT, state: Option<(bool, bool, bool)>) -> windows::core::Result<()> {
        let (l, s) = (self.look.get(), self.scale.get());
        let a = Area(0.0, 0.0, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
        let (hot, down, focus) = state.unwrap_or_default();
        self.painter.paint(dc, r, l.canvas, |c| match &d.item {
            Paint::Label(t, ty, strong) => c.text(t, *ty, s, a, if *strong { l.text } else { l.text_2 }, false),
            Paint::Button(t, first) => {
                let inner = a.inset(self.px(3.0));
                let radius = look::RADIUS * s;
                let mix = |a: u32, b: u32, t: f32| {
                    let c = |i: u32| ((a >> i & 0xFF) as f32 * (1.0 - t) + (b >> i & 0xFF) as f32 * t) as u32;
                    c(16) << 16 | c(8) << 8 | c(0)
                };
                let toward = if l.dark { 0xFFFFFF } else { 0 };
                let (fill, text) = match (first, down, hot) {
                    (true, true, _) => (mix(l.accent, toward, 0.12), l.on_accent),
                    (true, _, true) => (mix(l.accent, toward, 0.06), l.on_accent),
                    (true, ..) => (l.accent, l.on_accent),
                    (false, true, _) | (false, _, true) => (l.hover, l.text),
                    _ => (l.surface, l.text),
                };
                c.fill(inner, fill, radius)?;
                if !first {
                    c.line(inner, l.line, radius, s.max(1.0))?;
                }
                if focus {
                    c.line(a, l.accent, radius + self.px(2.0), self.px(1.5))?;
                }
                let h = look::TITLE.1 * s;
                c.text(t, look::TITLE, s, Area(0.0, ((a.3 - h) * 0.5).round(), a.2, h), text, true)
            }
            Paint::Tick(t, round) => {
                // SAFETY: a plain call.
                let on = unsafe { SendMessageW(d.hwnd, BM_GETCHECK, None, None) }.0 == BST_CHECKED.0 as isize;
                let size = self.px(look::TICK);
                let b = Area(self.px(3.0), ((a.3 - size) * 0.5).round(), size, size);
                let radius = if *round { size * 0.5 } else { look::RADIUS_SMALL * s };
                if on {
                    c.fill(b, l.accent, radius)?;
                    if *round {
                        c.fill(b.inset(size * 0.31), l.on_accent, size)?;
                    } else {
                        let p = |x: f32, y: f32| (b.0 + size * x, b.1 + size * y);
                        c.stroke(p(0.25, 0.52), p(0.43, 0.70), l.on_accent, 1.6 * s)?;
                        c.stroke(p(0.43, 0.70), p(0.76, 0.32), l.on_accent, 1.6 * s)?;
                    }
                } else {
                    c.fill(b, if hot { l.hover } else { l.surface }, radius)?;
                    c.line(b, if hot { l.text_2 } else { l.line }, radius, s.max(1.0))?;
                }
                if focus {
                    c.line(b.inset(-self.px(3.0)), l.accent, radius + self.px(2.0), self.px(1.5))?;
                }
                let h = look::BODY.1 * s;
                let x = b.0 + size + self.px(8.0);
                c.text(t, look::BODY, s, Area(x, ((a.3 - h) * 0.5).round(), a.2 - x, h), l.text, false)
            }
            Paint::Progress => {
                c.fill(a, l.line, a.3 * 0.5)?;
                let at = (a.2 * self.at.get()).max(a.3);
                c.fill(Area(0.0, 0.0, at, a.3), l.accent, a.3 * 0.5)
            }
            Paint::Icon | Paint::Edit => Ok(()),
        })?;
        if matches!(d.item, Paint::Icon) {
            // SAFETY: the icon is this program's, and shared.
            unsafe {
                let module = GetModuleHandleW(None)?;
                let size = r.right - r.left;
                let i = LoadImageW(Some(module.into()), PCWSTR(1 as _), IMAGE_ICON, size, size, LR_DEFAULTCOLOR | LR_SHARED)?;
                DrawIconEx(dc, r.left, r.top, HICON(i.0), size, size, 0, None, DI_NORMAL)?;
            }
        }
        Ok(())
    }

    fn picture(&self) {
        let Some(file) = &self.capture else { return };
        let mut want = file.clone().into_os_string();
        want.push(".want");
        if std::path::Path::new(&want).exists() {
            let _ = picture::save(self.hwnd, file);
            let _ = std::fs::remove_file(&want);
        }
    }
}

impl View for State {
    fn is_on(&self, id: Id) -> bool {
        // SAFETY: a plain call.
        self.control(id).is_some_and(|c| unsafe { SendMessageW(c, BM_GETCHECK, None, None) }.0 == BST_CHECKED.0 as isize)
    }

    fn text(&self, id: Id) -> String {
        let Some(c) = self.control(id) else { return String::new() };
        // SAFETY: `buf` has the size it is given.
        unsafe {
            let mut buf = vec![0u16; GetWindowTextLengthW(c) as usize + 1];
            let n = GetWindowTextW(c, &mut buf) as usize;
            String::from_utf16_lossy(&buf[..n])
        }
    }

    fn choose_folder(&self) -> Option<PathBuf> {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
        use windows::Win32::UI::Shell::{FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
        if self.capture.is_some() {
            return None;
        }
        // SAFETY: plain COM calls; the string is freed once, after it was copied.
        unsafe {
            let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            d.SetOptions(d.GetOptions().ok()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
            d.Show(Some(self.hwnd)).ok()?;
            let p = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0.cast()));
            s.map(PathBuf::from)
        }
    }
}

/// Texts, the icon and the progress bar: they are Windows' controls in all but their looks.
unsafe extern "system" fn drawn_proc(hwnd: HWND, m: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
    match m {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT | WM_PRINTCLIENT => {
            if let Some((s, d)) = state().and_then(|s| s.drawn(hwnd).map(|d| (s, d))) {
                let (mut ps, mut r) = (PAINTSTRUCT::default(), RECT::default());
                // SAFETY: what is begun is ended.
                unsafe {
                    let _ = GetClientRect(hwnd, &mut r);
                    if m == WM_PRINTCLIENT {
                        let _ = s.paint_control(&d, HDC(w.0 as _), &r, None);
                    } else {
                        let dc = BeginPaint(hwnd, &mut ps);
                        let _ = s.paint_control(&d, dc, &r, None);
                        let _ = EndPaint(hwnd, &ps);
                    }
                }
                return LRESULT(0);
            }
        }
        _ => {}
    }
    // SAFETY: as Windows called this.
    unsafe { DefSubclassProc(hwnd, m, w, l) }
}

unsafe extern "system" fn window_proc(hwnd: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let Some(s) = state().filter(|s| s.hwnd == hwnd) else {
        // SAFETY: as Windows called this.
        return unsafe { DefWindowProcW(hwnd, m, w, l) };
    };
    // SAFETY: the messages carry what Windows says they do; `DONE` comes from `State::go`
    // alone, as programs of the same user could send anything else anyway.
    unsafe {
        match m {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let mut r = RECT::default();
                let _ = GetClientRect(hwnd, &mut r);
                let look = s.look.get();
                let focus = GetFocus();
                let _ = s.painter.paint(dc, &r, look.canvas, |c| {
                    for (edit, a) in s.frames.borrow().iter() {
                        let radius = look::RADIUS * s.scale.get();
                        c.fill(*a, look.surface, radius)?;
                        let (rgb, wide) = if *edit == focus { (look.accent, s.px(1.5)) } else { (look.line, s.scale.get().max(1.0)) };
                        c.line(*a, rgb, radius, wide)?;
                    }
                    Ok(())
                });
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                let (dc, look) = (HDC(w.0 as _), s.look.get());
                SetTextColor(dc, bgr(look.text));
                SetBkColor(dc, bgr(look.canvas));
                return LRESULT(s.brush.get().0 as isize);
            }
            WM_NOTIFY => {
                let head = &*(l.0 as *const NMHDR);
                if head.code == NM_CUSTOMDRAW
                    && let Some(d) = s.drawn(head.hwndFrom).filter(|d| matches!(d.item, Paint::Button(..) | Paint::Tick(..)))
                {
                    let n = &*(l.0 as *const NMCUSTOMDRAW);
                    if n.dwDrawStage != CDDS_PREPAINT {
                        return LRESULT(CDRF_DODEFAULT as isize);
                    }
                    let is = |f| n.uItemState.contains(f);
                    // (Seen once the keyboard is used, as in all of Windows.)
                    let hidden = SendMessageW(d.hwnd, WM_QUERYUISTATE, None, None).0 as u32 & UISF_HIDEFOCUS != 0;
                    let look = (is(CDIS_HOT) && !is(CDIS_DISABLED), is(CDIS_SELECTED), is(CDIS_FOCUS) && !hidden);
                    let _ = s.paint_control(&d, n.hdc, &n.rc, Some(look));
                    return LRESULT(CDRF_SKIPDEFAULT as isize);
                }
            }
            WM_COMMAND => {
                let (id, what) = ((w.0 & 0xFFFF) as Id, (w.0 >> 16 & 0xFFFF) as u32);
                if what == EN_SETFOCUS || what == EN_KILLFOCUS {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                } else if id == IDCANCEL.0 as Id && s.control(id).is_none() {
                    // Escape.
                    SendMessageW(hwnd, WM_CLOSE, None, None);
                } else if what == BN_CLICKED && s.control(id).is_some() {
                    s.press(id);
                }
                return LRESULT(0);
            }
            DM_GETDEFID => return LRESULT((DC_HASDEFID << 16 | u32::from(s.first.get())) as isize),
            // Windows gives the keyboard to the window itself as the user comes (back) to it.
            WM_ACTIVATE if w.0 & 0xFFFF == WA_INACTIVE as usize => s.left_at.set(GetDlgCtrlID(GetFocus()) as Id),
            WM_SETFOCUS => {
                if let Some(c) = s.control(s.left_at.get()).or_else(|| s.control(s.first.get())) {
                    let _ = SetFocus(Some(c));
                }
                return LRESULT(0);
            }
            WM_DPICHANGED => {
                let r = &*(l.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                s.restyle();
                s.rebuild();
                return LRESULT(0);
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE => {
                if look::now() != s.look.get() {
                    s.restyle();
                    s.rebuild();
                }
            }
            WM_TIMER if w.0 == PICTURES => s.picture(),
            AT => {
                s.at.set(w.0 as f32 / 1000.0);
                let bars: Vec<HWND> = s.controls.borrow().iter().filter(|c| matches!(c.item, Paint::Progress)).map(|c| c.hwnd).collect();
                for c in bars {
                    SendMessageW(c, PBM_SETPOS, Some(w), None);
                    let _ = InvalidateRect(Some(c), None, false);
                }
                return LRESULT(0);
            }
            DONE => {
                if s.working.replace(false) {
                    let result = *Box::from_raw(l.0 as *mut Result<()>);
                    let next = s.flow.borrow_mut().done(result);
                    s.go(next);
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                if s.working.get() {
                    // Half of it done is no state to leave it in.
                    return LRESULT(0);
                }
                s.flow.borrow_mut().close();
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, m, w, l)
    }
}

impl State {
    /// Makes the same controls again, with what the user has put into them.
    fn rebuild(&self) {
        let mut screen = self.screen.borrow().clone();
        for i in &mut screen.items {
            match i {
                Item::Check { id, on, .. } | Item::Radio { id, on, .. } => *on = self.is_on(*id),
                Item::Folder { id, text, .. } => *text = self.text(*id),
                _ => {}
            }
        }
        *self.screen.borrow_mut() = screen;
        self.build(false);
    }
}

/// Says one thing, without anything else around it.
pub fn tell(title: &str, text: &str) -> Result<()> {
    struct Tell(String, String);
    impl Flow for Tell {
        fn first(&mut self) -> Screen {
            let items =
                vec![Item::Icon, Item::Heading(self.0.clone()), Item::Text(self.1.clone()), Item::Buttons(vec![(1, "Close".into())])];
            Screen { title: self.0.clone(), items }
        }
        fn press(&mut self, _: Id, _: &dyn View) -> Next {
            Next::Close
        }
        fn done(&mut self, _: Result<()>) -> Next {
            Next::Stay
        }
    }
    run(Tell(title.into(), text.into())).context("the window can't be shown")
}
