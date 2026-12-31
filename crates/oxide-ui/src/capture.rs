//! Pictures of the real window for checks that mustn't use the screen (someone may be
//! working or playing on it). With `OXIDE_CAPTURE=<file.png>` set, the window opens
//! outside the desktop without taking the focus, and whenever a file named
//! `<file.png>.want` appears, the next frame is saved to `<file.png>`.
//!
//! The file may hold orders, one in a line, for comparisons with other browsers
//! (`crates/oxide-sites`): `set <setting> <value>`, `size <w> <h>` (of the page, not the
//! window), `open <address>`, `scroll <y>` (of the page), `page` (only the page goes into the
//! picture) and `quit`. What the page looks like then is told in `<file.png>.said`.

use std::path::{Path, PathBuf};

use oxide_gfx::Gfx;
use winit::dpi::PhysicalPosition;
use winit::window::WindowAttributes;

pub struct Capture {
    file: PathBuf,
    want: PathBuf,
    /// The orders of this picture have been read.
    read: bool,
    /// The part of the window that goes into the picture (its pixels).
    part: Option<[u32; 4]>,
}

#[derive(Debug, PartialEq)]
pub enum Order {
    Set(String, String),
    Size(f32, f32),
    Open(String),
    Scroll(f32),
    Page,
    Quit,
}

/// What a wish for a picture says. Lines that make no sense are left out.
fn orders(text: &str) -> Vec<Order> {
    let number = |s: Option<&str>| s.and_then(|s| s.parse::<f32>().ok()).filter(|n| n.is_finite());
    let order = |line: &str| {
        let (word, rest) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
        let mut parts = rest.split(' ');
        Some(match word {
            "set" => Order::Set(parts.next()?.into(), parts.collect::<Vec<_>>().join(" ")),
            "size" => Order::Size(number(parts.next())?, number(parts.next())?),
            "open" => Order::Open(rest.into()),
            "scroll" => Order::Scroll(number(parts.next())?),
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
        Some(Self { file, want: want.into(), read: false, part: None })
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

    /// The orders that came with the wish for a picture, once.
    pub fn orders(&mut self) -> Vec<Order> {
        if self.read || !self.is_wanted() {
            return Vec::new();
        }
        // (Whoever writes it may still hold it: then with the next frame.)
        let Ok(text) = std::fs::read_to_string(&self.want) else { return Vec::new() };
        self.read = true;
        self.part = None;
        orders(&text)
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
        if self.read {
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
}
