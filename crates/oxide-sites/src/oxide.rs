//! Oxide in a window outside the desktop, steered by the orders in `oxide-ui/src/capture.rs`.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};

pub struct Oxide {
    child: Child,
    /// What is only there while it runs: its profile and its pictures.
    folder: PathBuf,
}

impl Oxide {
    pub fn start(program: &Path, folder: PathBuf, log: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(&folder)?;
        let child = Command::new(program)
            .env("OXIDE_CAPTURE", folder.join("picture.png"))
            .env("OXIDE_PROFILE", folder.join("profile"))
            .env("OXIDE_LOG", std::env::var("OXIDE_LOG").unwrap_or_else(|_| "warn,js=debug".into()))
            .stdout(std::fs::File::create(log)?)
            .stderr(match std::env::var_os("OXIDE_SLOW") {
                Some(_) => Stdio::from(std::fs::File::create(log.with_extension("slow"))?),
                None => Stdio::null(),
            })
            .spawn()
            .context("Oxide didn't start")?;
        let mut oxide = Self { child, folder };
        oxide.picture("", Duration::from_secs(60))?;
        // Edge shows everything, so Oxide does as well.
        oxide.picture("set blocker.on 0\nsize 1280 800", Duration::from_secs(30))?;
        std::thread::sleep(Duration::from_millis(500));
        oxide.picture("size 1280 800", Duration::from_secs(30))?;
        Ok(oxide)
    }

    /// Gives orders and gets the picture of the next frame.
    pub fn picture(&mut self, orders: &str, wait: Duration) -> anyhow::Result<image::RgbaImage> {
        let (file, want) = (self.folder.join("picture.png"), self.folder.join("picture.png.want"));
        let draft = self.folder.join("want");
        std::fs::write(&draft, orders)?;
        std::fs::rename(&draft, &want)?;
        let since = Instant::now();
        while want.exists() {
            if let Some(end) = self.child.try_wait()? {
                bail!("Oxide ended ({end})");
            }
            if since.elapsed() > wait {
                bail!("Oxide took no picture");
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        Ok(image::open(&file)?.to_rgba8())
    }

    /// The page alone. (A window that is busy may not have its new size yet.)
    pub fn page(&mut self) -> anyhow::Result<image::RgbaImage> {
        let long = Duration::from_secs(30);
        let mut taken = self.picture("page", long)?;
        for _ in 0..5 {
            if taken.width() * 800 == taken.height() * 1280 {
                break;
            }
            self.picture("size 1280 800", long)?;
            std::thread::sleep(Duration::from_millis(500));
            taken = self.picture("page", long)?;
        }
        Ok(taken)
    }

    /// What Oxide told of the page with the last picture that had orders.
    pub fn said(&self) -> String {
        std::fs::read_to_string(self.folder.join("picture.png.said")).unwrap_or_default()
    }
}

impl Drop for Oxide {
    fn drop(&mut self) {
        let _ = std::fs::write(self.folder.join("picture.png.want"), "quit");
        let since = Instant::now();
        while since.elapsed() < Duration::from_secs(8) && matches!(self.child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.folder).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}
