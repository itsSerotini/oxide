//! The setup program itself, all the way: installing, updating as a browser before 0.3.0 asks
//! for it and as one since does, going back, and removing. In a folder of its own, under other
//! names in the registry, and without a window.
//!
//! This program is the browser as well: a copy of it lies in the packages as `oxide.exe`, and
//! does what the files beside it say.

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let me = std::env::current_exe().unwrap();
    if me.file_name().unwrap() == "oxide.exe" {
        std::process::exit(way::browser(&args, me.parent().unwrap()));
    }
    // (`cargo test` may ask for a list, or for tests of another name.)
    if args.iter().any(|a| a == "--list") || args.iter().any(|a| !a.starts_with('-') && !"the_whole_way".contains(a.as_str())) {
        return;
    }
    way::all();
    println!("test the_whole_way ... ok");
}

#[cfg(windows)]
mod way {
    use std::fs;
    use std::io::Cursor;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, Instant};

    use aws_lc_rs::digest;
    use oxide_setup::release::{Edition, Installed, Piece, Version};
    use oxide_setup::trial::Trial;
    use oxide_setup::{package, stage, trial};

    const SETUP: &str = env!("CARGO_BIN_EXE_oxide-setup");
    const ONE: Version = Version(1, 0, 0);
    const TWO: Version = Version(1, 1, 0);

    /// What the browser of a version does: `V8.txt` beside it says it.
    pub fn browser(args: &[String], dir: &Path) -> i32 {
        let does = fs::read_to_string(dir.join("V8.txt")).unwrap();
        if args == ["--self-test"] {
            return i32::from(does.contains("no self-test"));
        }
        let done = std::env::var("OXIDE_SETUP_DONE").is_ok();
        fs::write(dir.join("../opened.new"), format!("{args:?} {done}")).unwrap();
        fs::rename(dir.join("../opened.new"), dir.join("../opened")).unwrap();
        0
    }

    fn files(v: Version, does: &str) -> Vec<(&'static str, Vec<u8>)> {
        // (Each version's program is another one.)
        let mut me = fs::read(std::env::current_exe().unwrap()).unwrap();
        me.extend_from_slice(v.to_string().as_bytes());
        vec![("setup.exe", fs::read(SETUP).unwrap()), ("V8.txt", does.into()), ("oxide.exe", me)]
    }

    fn wait(what: &str, mut is: impl FnMut() -> bool) {
        let began = Instant::now();
        while !is() {
            assert!(began.elapsed() < Duration::from_secs(60), "{what} never came");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    struct Way {
        root: PathBuf,
        dir: PathBuf,
    }

    impl Way {
        fn package(&self, v: Version, does: &str) -> PathBuf {
            let mut out = Vec::new();
            package::write(&fs::read(SETUP).unwrap(), v, &files(v, does), &mut out).unwrap();
            let p = self.root.join(format!("{v}.exe"));
            fs::write(&p, out).unwrap();
            p
        }

        fn run(&self, program: &Path, args: &[&str]) -> i32 {
            let s = Command::new(program).args(args).arg("--root").arg(&self.root).status().unwrap();
            s.code().unwrap()
        }

        fn is(&self, v: Version) {
            let there = fs::read(self.dir.join("oxide.exe")).unwrap();
            assert!(there.ends_with(v.to_string().as_bytes()), "it isn't {v}");
            assert_eq!(oxide_setup::install::Place::within(&self.root).unwrap().installed(), Some(v));
        }

        fn opened(&self) -> String {
            let f = self.root.join("opened");
            wait("the browser", || f.exists());
            let s = fs::read_to_string(&f).unwrap();
            fs::remove_file(f).unwrap();
            s
        }
    }

    impl Drop for Way {
        fn drop(&mut self) {
            if self.dir.join("setup.exe").exists() {
                self.run(&self.dir.join("setup.exe"), &["--remove", "--quiet", "--delete-profile"]);
            }
            for _ in 0..100 {
                if fs::remove_dir_all(&self.root).is_ok() || !self.root.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    pub fn all() {
        let root = std::env::temp_dir().join(format!("oxide-way-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let w = Way { dir: root.join("Oxide"), root };
        let setup = w.dir.join("setup.exe");

        // A program that can't start isn't installed over one that can.
        let one = w.package(ONE, "works");
        assert_eq!(w.run(&one, &["--quiet", "--no-menu", "--updates", "ask"]), 0);
        w.is(ONE);
        assert_eq!(fs::read_to_string(w.dir.join("choices.txt")).unwrap(), "updates ask\n");
        assert!(!w.root.join("Menu").exists() && Trial::read(&w.dir).is_none());
        assert_eq!(w.run(&w.package(TWO, "no self-test"), &["--quiet"]), 1);
        w.is(ONE);
        assert_eq!(trial::refused(&w.dir), Some(TWO));
        assert_eq!(w.run(&one, &["--quiet"]), 0, "mended");

        // As browsers before 0.3.0 update: the package is started, and gets itself as it was
        // checked, open. It waits for them, and opens the new one.
        let two = w.package(TWO, "works");
        let mut old = Command::new("cmd").args(["/c", "ping -n 2 127.0.0.1 >nul"]).spawn().unwrap();
        update_as_before(&w, &two, old.id());
        assert_eq!(w.opened(), "[] false");
        assert!(old.try_wait().unwrap().is_some(), "it has waited");
        w.is(TWO);
        assert_eq!(Trial::read(&w.dir).unwrap().from, ONE);

        // An older one isn't installed over it.
        assert_eq!(w.run(&one, &["--quiet"]), 1);
        w.is(TWO);

        // Back, with what was to be opened.
        assert_eq!(w.run(&setup, &["--back"]), 0);
        w.is(ONE);
        assert!(w.dir.join("oxide.exe").exists() && Trial::read(&w.dir).is_none());

        // Made ready beside it, but signed by nobody this program knows: it stays as it is,
        // and the user gets their browser and what they wanted to open.
        make_ready(&w, TWO);
        let next = w.dir.join("Next").join("setup.exe");
        let s = Command::new(next).args(["--switch", "--root"]).arg(&w.root).args(["--then", "a b", "--remove"]).status().unwrap();
        assert_eq!(s.code(), Some(1));
        assert_eq!(w.opened(), r#"["a b", "--remove"] true"#);
        w.is(ONE);
        // (Only the program that ran there couldn't go.)
        let left: Vec<_> = fs::read_dir(w.dir.join("Next")).unwrap().map(|f| f.unwrap().file_name()).collect();
        assert_eq!(left, ["setup.exe"]);

        // Two windows that closed together each started a setup program. The second waits, and
        // opens what it was told to.
        let place = oxide_setup::install::Place::within(&w.root).unwrap();
        for what in ["--switch", "--back"] {
            let first = oxide_setup::install::alone(&place, Duration::ZERO).unwrap();
            let mut second = Command::new(&setup).args([what, "--root"]).arg(&w.root).args(["--then", what]).spawn().unwrap();
            std::thread::sleep(Duration::from_millis(400));
            assert!(second.try_wait().unwrap().is_none(), "it waits");
            drop(first);
            assert_eq!(w.opened(), format!("[{what:?}] true"));
            second.wait().unwrap();
        }
        w.is(ONE);

        // A new version that ends badly is taken back by the one that watches it.
        assert_eq!(w.run(&two, &["--quiet"]), 0);
        w.is(TWO);
        let mut fails = Command::new("cmd").args(["/c", "ping -n 2 127.0.0.1 >nul & exit 3"]).spawn().unwrap();
        assert_eq!(w.run(&setup, &["--watch", "--wait", &fails.id().to_string()]), 0);
        fails.wait().unwrap();
        assert_eq!(w.opened(), "[] true");
        w.is(ONE);
        // One that ends well isn't.
        assert_eq!(w.run(&two, &["--quiet"]), 0);
        let mut fine = Command::new("cmd").args(["/c", "ping -n 2 127.0.0.1 >nul"]).spawn().unwrap();
        assert_eq!(w.run(&setup, &["--watch", "--wait", &fine.id().to_string()]), 0);
        fine.wait().unwrap();
        w.is(TWO);

        // Nothing is left of it, but for what isn't Oxide's.
        fs::create_dir_all(w.root.join("Profile")).unwrap();
        fs::write(w.root.join("Profile").join("cookies.db"), "x").unwrap();
        let lock = trial::running(&w.dir, Duration::ZERO).unwrap();
        assert_eq!(w.run(&setup, &["--remove", "--quiet"]), 2, "a window is open");
        drop(lock);
        w.is(TWO);
        assert_eq!(w.run(&setup, &["--remove", "--quiet"]), 0);
        wait("the end of the setup program", || !w.dir.exists());
        assert!(w.root.join("Profile").join("cookies.db").exists());
    }

    fn update_as_before(w: &Way, from: &Path, pid: u32) {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};
        // Where those browsers have it, and start it: it can't be deleted while it runs.
        let updates = w.dir.join("Updates");
        fs::create_dir_all(&updates).unwrap();
        let package = &updates.join("oxide-9.9.9.exe");
        fs::copy(from, package).unwrap();
        let f = fs::File::open(package).unwrap();
        // SAFETY: the handle is open here.
        unsafe { SetHandleInformation(HANDLE(f.as_raw_handle()), HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT) }.unwrap();
        let mut c = Command::new(package);
        c.args(["--update", "--wait", &pid.to_string(), "--root"]).arg(&w.root);
        let s = c.arg("--package").arg((f.as_raw_handle() as usize).to_string()).status().unwrap();
        assert_eq!(s.code(), Some(0));
    }

    fn make_ready(w: &Way, v: Version) {
        let files = files(v, "works");
        let sha = |b: &[u8]| digest::digest(&digest::SHA256, b).as_ref().try_into().unwrap();
        let named = files.iter().map(|(n, b)| Installed { name: n.to_string(), size: b.len() as u64, sha256: sha(b) }).collect();
        let package = Piece { size: 1, sha256: [0; 32], url: "x".into() };
        let e = Edition { version: v, channel: Default::default(), package, files: named, patches: vec![] };
        let mut p = Vec::new();
        package::write(&fs::read(SETUP).unwrap(), v, &files, &mut p).unwrap();
        stage::from_package(&w.dir, e.text().as_bytes(), &e, Cursor::new(p)).unwrap();
    }
}
