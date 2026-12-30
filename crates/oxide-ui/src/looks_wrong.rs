//! "Looks Wrong Here": the picture of a page, its text and what is needed to see the same again
//! are kept in the downloads folder, for whoever repairs it. Nothing is sent anywhere.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use oxide_core::page::Page;

pub struct LooksWrong {
    pub address: String,
    pub title: String,
    /// Of the page on the screen, in CSS px without zoom.
    pub size: (f32, f32),
    pub scale: f32,
    pub zoom: f32,
    pub scroll: f32,
    /// The window's pixels, and which of them show the page.
    pub picture: (u32, u32, Vec<u8>, Option<[u32; 4]>),
    pub page: Arc<Page>,
}

impl LooksWrong {
    /// Writes it in a new folder in `dir`, which it returns.
    pub fn save(self, dir: &Path) -> anyhow::Result<PathBuf> {
        let site = oxide_net::Url::parse(&self.address).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
        let site: String = site.chars().filter(|c| c.is_ascii_alphanumeric() || "-.".contains(*c)).take(60).collect();
        let all = dir.join("Oxide looks wrong");
        std::fs::create_dir_all(&all)?;
        let mut made = None;
        for n in 1..10_000 {
            let at = all.join(format!("{} {n}", if site.is_empty() { "page" } else { &site }));
            match std::fs::create_dir(&at) {
                Ok(()) => {
                    made = Some(at);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        }
        let at = made.ok_or_else(|| anyhow::anyhow!("there are too many already"))?;
        let (w, h, rgba, part) = self.picture;
        crate::capture::save(&at.join("picture.png"), w, h, rgba, part)?;
        // (As text: opened, a page from the web would run its scripts.)
        std::fs::write(at.join("page.txt"), self.page.document.serialize(oxide_html::Document::ROOT, false))?;
        let about = format!(
            "Address: {}\r\nTitle: {}\r\nOxide: {}\r\nSize: {} x {}\r\nPixels for each px: {}\r\nZoom: {}\r\nScrolled down: {}\r\n",
            self.address,
            self.title,
            env!("CARGO_PKG_VERSION"),
            self.size.0,
            self.size.1,
            self.scale,
            self.zoom,
            self.scroll,
        );
        std::fs::write(at.join("about.txt"), about)?;
        Ok(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_kept_in_a_folder_of_its_own() {
        let dir = std::env::temp_dir().join(format!("oxide-looks-wrong-{}", std::process::id()));
        let page = Arc::new(
            oxide_core::page::load_blocking(oxide_net::Url::parse("data:text/html,<p>odd</p>").unwrap(), Default::default()).unwrap(),
        );
        let one = || LooksWrong {
            address: "https://example.com/a".into(),
            title: "A".into(),
            size: (2.0, 1.0),
            scale: 1.0,
            zoom: 1.0,
            scroll: 7.0,
            picture: (3, 1, vec![255; 12], Some([1, 0, 2, 1])),
            page: page.clone(),
        };
        let (a, b) = (one().save(&dir).unwrap(), one().save(&dir).unwrap());
        assert_ne!(a, b);
        assert_eq!(image::open(a.join("picture.png")).unwrap().to_rgba8().dimensions(), (2, 1));
        assert!(std::fs::read_to_string(b.join("page.txt")).unwrap().contains("<p>odd</p>"));
        assert!(std::fs::read_to_string(b.join("about.txt")).unwrap().contains("Scrolled down: 7"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
