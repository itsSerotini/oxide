//! Pictures of the real window for checks that mustn't use the screen (someone may be
//! working or playing on it). With `OXIDE_CAPTURE=<file.png>` set, the window opens
//! outside the desktop without taking the focus, and whenever a file named
//! `<file.png>.want` appears, its orders are carried out and the next frame is saved to
//! `<file.png>`.
//!
//! The file may hold orders, one in a line, for comparisons with other browsers
//! (`crates/oxide-sites`) and input checks: `set <setting> <value>`, `size <w> <h>` (of the
//! page, not the window), `open <address>`, `scroll <y>` (of the page), `page` (only the
//! page goes into the picture), `move [window] <x> <y>`, `click [window] <x> <y>`,
//! `down [window] <x> <y>`, `up [window] <x> <y>`, `drag [window] <x1> <y1> <x2> <y2>`
//! (logical pixels of the page by default, or of the window), `type <text>` (rest of line),
//! `key <shortcut>` (in settings' shortcut spelling, e.g. `Ctrl+Shift+T`, `Enter`, `Tab`),
//! `wait <ms>` (at most 30000), and `quit`. What the page looks like then is told in
//! `<file.png>.said`.

use std::path::{Path, PathBuf};

use oxide_gfx::Gfx;
use winit::dpi::PhysicalPosition;
use winit::window::WindowAttributes;

use crate::settings::keys::Chord;

/// Longest `wait` order allowed, in milliseconds.
pub const MAX_WAIT_MS: u64 = 30_000;

pub struct Capture {
    file: PathBuf,
    want: PathBuf,
    /// The orders of this picture have been read.
    read: bool,
    /// All orders of this picture are done, so the next frame is saved.
    ready: bool,
    /// The part of the window that goes into the picture (its pixels).
    part: Option<[u32; 4]>,
}

/// Whose logical pixels a pointer order's coordinates are in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coords {
    Page,
    Window,
}

#[derive(Debug, PartialEq)]
pub enum Order {
    Set(String, String),
    Size(f32, f32),
    Open(String),
    Scroll(f32),
    Move(Coords, f32, f32),
    Click(Coords, f32, f32),
    Down(Coords, f32, f32),
    Up(Coords, f32, f32),
    Drag(Coords, f32, f32, f32, f32),
    Type(String),
    Key(Chord),
    Wait(u64),
    Page,
    Quit,
}

/// What a wish for a picture says. Lines that make no sense are left out.
fn orders(text: &str) -> Vec<Order> {
    let number = |s: Option<&str>| s.and_then(|s| s.parse::<f32>().ok()).filter(|n| n.is_finite());
    let coords = |parts: &mut std::str::SplitWhitespace<'_>| -> Option<(Coords, f32, f32)> {
        let first = parts.next()?;
        let (space, x) = if first == "window" { (Coords::Window, number(parts.next())?) } else { (Coords::Page, number(Some(first))?) };
        Some((space, x, number(parts.next())?))
    };
    let order = |line: &str| {
        let raw = line.trim_start();
        if let Some(rest) = raw.strip_prefix("type ") {
            return (!rest.is_empty()).then(|| Order::Type(rest.into()));
        }
        let trimmed = raw.trim_end();
        let (word, rest) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
        let mut parts = rest.split(' ');
        Some(match word {
            "set" => Order::Set(parts.next()?.into(), parts.collect::<Vec<_>>().join(" ")),
            "size" => Order::Size(number(parts.next())?, number(parts.next())?),
            "open" => Order::Open(rest.into()),
            "scroll" => Order::Scroll(number(parts.next())?),
            "move" => {
                let mut ws = rest.split_whitespace();
                let (c, x, y) = coords(&mut ws)?;
                ws.next().is_none().then_some(Order::Move(c, x, y))?
            }
            "click" => {
                let mut ws = rest.split_whitespace();
                let (c, x, y) = coords(&mut ws)?;
                ws.next().is_none().then_some(Order::Click(c, x, y))?
            }
            "down" => {
                let mut ws = rest.split_whitespace();
                let (c, x, y) = coords(&mut ws)?;
                ws.next().is_none().then_some(Order::Down(c, x, y))?
            }
            "up" => {
                let mut ws = rest.split_whitespace();
                let (c, x, y) = coords(&mut ws)?;
                ws.next().is_none().then_some(Order::Up(c, x, y))?
            }
            "drag" => {
                let mut ws = rest.split_whitespace();
                let (c, x1, y1) = coords(&mut ws)?;
                let (x2, y2) = (number(ws.next())?, number(ws.next())?);
                ws.next().is_none().then_some(Order::Drag(c, x1, y1, x2, y2))?
            }
            "key" => Order::Key(Chord::parse_key(rest.trim())?),
            "wait" => {
                let mut ws = rest.split_whitespace();
                let ms = ws.next()?.parse::<u64>().ok()?;
                ws.next().is_none().then_some(Order::Wait(ms.min(MAX_WAIT_MS)))?
            }
            "page" => Order::Page,
            "quit" => Order::Quit,
            _ => return None,
        })
    };
    text.lines().filter_map(order).collect()
}

impl Capture {
    pub fn from_env() -> Option<Self> {
        let file = PathBuf::from(std::env::var_os("OXIDE_CAPTURE")?);
        let mut want = file.clone().into_os_string();
        want.push(".want");
        Some(Self { file, want: want.into(), read: false, ready: false, part: None })
    }

    /// Where the pictures of another window go that this one opens.
    pub fn of_window(n: &str) -> Option<PathBuf> {
        let file = PathBuf::from(std::env::var_os("OXIDE_CAPTURE")?);
        let mut name = file.file_stem()?.to_owned();
        name.push(format!("-{n}.png"));
        Some(file.with_file_name(name))
    }

    pub fn place(attrs: WindowAttributes) -> WindowAttributes {
        attrs.with_active(false).with_position(PhysicalPosition::new(-8000, 0))
    }

    /// Has a picture been asked for?
    pub fn is_wanted(&self) -> bool {
        self.want.exists()
    }

    /// Whether a wish is currently being carried out.
    pub fn is_reading(&self) -> bool {
        self.read
    }

    /// Whether all orders are done and the next frame will be saved.
    pub fn is_ready(&self) -> bool {
        self.ready
    }

    /// Marks all orders of this wish done, so the next frame is captured.
    pub fn ready(&mut self) {
        self.ready = true;
    }

    /// The orders that came with the wish for a picture, once.
    pub fn orders(&mut self) -> Option<Vec<Order>> {
        if self.read || !self.is_wanted() {
            return None;
        }
        // (Whoever writes it may still hold it: then with the next frame.)
        let Ok(text) = std::fs::read_to_string(&self.want) else { return None };
        self.read = true;
        self.ready = false;
        self.part = None;
        Some(orders(&text))
    }

    /// Only this part of the window goes into the picture.
    pub fn only(&mut self, part: [u32; 4]) {
        self.part = Some(part);
    }

    pub fn say(&self, text: &str) {
        let mut said = self.file.clone().into_os_string();
        said.push(".said");
        let _ = std::fs::write(said, text);
    }

    /// (A wish that came after the orders were looked for waits for the next frame:
    /// its orders would be lost with it.)
    pub fn before_frame(&self, gfx: &mut Gfx) {
        if self.ready {
            gfx.capture_next_frame();
        }
    }

    /// After a frame: saves its picture, if one was taken.
    pub fn after_frame(&mut self, gfx: &mut Gfx) {
        let Some((w, h, rgba)) = gfx.take_capture() else { return };
        if let Err(err) = save(&self.file, w, h, rgba, self.part) {
            tracing::warn!(%err, "capture failed");
        }
        let _ = std::fs::remove_file(&self.want);
        self.read = false;
        self.ready = false;
    }
}

pub(crate) fn save(file: &Path, w: u32, h: u32, rgba: Vec<u8>, part: Option<[u32; 4]>) -> anyhow::Result<()> {
    let mut picture = image::RgbaImage::from_raw(w, h, rgba).ok_or_else(|| anyhow::anyhow!("a {w}x{h} frame with too few bytes"))?;
    if let Some([x, y, w, h]) = part {
        picture = image::imageops::crop(&mut picture, x, y, w, h).to_image();
    }
    Ok(picture.save_with_format(file, image::ImageFormat::Png)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wish_can_have_orders() {
        assert!(orders("").is_empty());
        let all = orders("set blocker.on 0\nsize 1280 800\nopen https://example.com/a b\r\nscroll 1200\npage\nquit\n");
        let wanted = [
            Order::Set("blocker.on".into(), "0".into()),
            Order::Size(1280.0, 800.0),
            Order::Open("https://example.com/a b".into()),
            Order::Scroll(1200.0),
            Order::Page,
            Order::Quit,
        ];
        assert_eq!(all, wanted);
        assert!(orders("size 1280\nscroll NaN\nfly").is_empty());
    }

    #[test]
    fn input_and_wait_orders_are_read() {
        let all = orders(
            "move 10 20\n\
             move window 1 2\r\n\
             click 30 40\n\
             click window 10 10\n\
             down 5 6\n\
             down window 7 8\n\
             up 9 10\n\
             up window 11 12\n\
             drag 1 2 3 4\n\
             drag window 5 6 7 8\n\
             type hello world \n\
             key Ctrl+Shift+T\n\
             key Enter\n\
             key Tab\n\
             key Escape\n\
             wait 250\n\
             wait 50000\n",
        );
        let wanted = [
            Order::Move(Coords::Page, 10.0, 20.0),
            Order::Move(Coords::Window, 1.0, 2.0),
            Order::Click(Coords::Page, 30.0, 40.0),
            Order::Click(Coords::Window, 10.0, 10.0),
            Order::Down(Coords::Page, 5.0, 6.0),
            Order::Down(Coords::Window, 7.0, 8.0),
            Order::Up(Coords::Page, 9.0, 10.0),
            Order::Up(Coords::Window, 11.0, 12.0),
            Order::Drag(Coords::Page, 1.0, 2.0, 3.0, 4.0),
            Order::Drag(Coords::Window, 5.0, 6.0, 7.0, 8.0),
            Order::Type("hello world ".into()),
            Order::Key(Chord::parse_key("Ctrl+Shift+T").unwrap()),
            Order::Key(Chord::parse_key("Enter").unwrap()),
            Order::Key(Chord::parse_key("Tab").unwrap()),
            Order::Key(Chord::parse_key("Escape").unwrap()),
            Order::Wait(250),
            Order::Wait(MAX_WAIT_MS),
        ];
        assert_eq!(all, wanted);
        let bad = "move 10\n\
            move window 10\n\
            move 1 2 3\n\
            click NaN 1\n\
            click bogus 1 2\n\
            down window inf 1\n\
            up\n\
            drag 1 2 3\n\
            drag window 1 2 3\n\
            drag 1 2 3 4 5\n\
            type\n\
            type \n\
            key\n\
            key Ctrl+t\n\
            key Nope\n\
            key Ctrl+Shift+T extra\n\
            wait\n\
            wait -5\n\
            wait abc\n\
            wait 10 20\n";
        assert!(orders(bad).is_empty());
    }
}
