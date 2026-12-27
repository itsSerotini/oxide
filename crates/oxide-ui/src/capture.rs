//! Pictures of the real window for checks that mustn't use the screen (someone may be
//! working or playing on it). With `OXIDE_CAPTURE=<file.png>` set, the window opens
//! outside the desktop without taking the focus, and whenever a file named
//! `<file.png>.want` appears, the next frame is saved to `<file.png>`.

use std::path::{Path, PathBuf};

use oxide_gfx::Gfx;
use winit::dpi::PhysicalPosition;
use winit::window::WindowAttributes;

pub struct Capture {
    file: PathBuf,
    want: PathBuf,
}

impl Capture {
    pub fn from_env() -> Option<Self> {
        let file = PathBuf::from(std::env::var_os("OXIDE_CAPTURE")?);
        let mut want = file.clone().into_os_string();
        want.push(".want");
        Some(Self { file, want: want.into() })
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

    pub fn before_frame(&self, gfx: &mut Gfx) {
        if self.is_wanted() {
            gfx.capture_next_frame();
        }
    }

    /// After a frame: saves its picture, if one was taken.
    pub fn after_frame(&self, gfx: &mut Gfx) {
        let Some((w, h, rgba)) = gfx.take_capture() else { return };
        if let Err(err) = save(&self.file, w, h, rgba) {
            tracing::warn!(%err, "capture failed");
        }
        let _ = std::fs::remove_file(&self.want);
    }
}

fn save(file: &Path, w: u32, h: u32, rgba: Vec<u8>) -> anyhow::Result<()> {
    let picture = image::RgbaImage::from_raw(w, h, rgba).ok_or_else(|| anyhow::anyhow!("a {w}x{h} frame with too few bytes"))?;
    Ok(picture.save_with_format(file, image::ImageFormat::Png)?)
}
