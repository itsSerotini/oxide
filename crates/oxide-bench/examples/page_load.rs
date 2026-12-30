//! Measures one real page load, scripts in a sandboxed renderer process (Windows):
//!
//! ```text
//! cargo build --release -p oxide
//! cargo run --release -p oxide-bench --example page_load -- \
//!     "https://www.youtube.com/results?search_query=rust" "ytd-video-renderer #video-title" 20
//! ```
//!
//! Follows `oxide --dump`'s loop (lay each snapshot out, send the geometry back) and
//! measures from outside: when 1 and then all of the wanted elements have text, and how
//! much CPU the page thread has used, read from Windows' thread times every 50 ms. Sites
//! and networks vary: take the median of several loads, alternating what's compared.
//! With a profile folder, what it caches is there the next time: run it twice for a second visit.

#[cfg(windows)]
mod imp {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use oxide_core::loader::{LoadEvent, Loader};
    use oxide_core::script::{HostMsg, RendererMode};
    use oxide_css::media::MediaContext;
    use oxide_html::{Document, NodeId};
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, LocalFree};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::*;

    fn cpu_s(times: impl Fn(*mut FILETIME, *mut FILETIME, *mut FILETIME, *mut FILETIME) -> i32) -> f64 {
        let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut c, mut e, mut k, mut u) = (z, z, z, z);
        if times(&mut c, &mut e, &mut k, &mut u) == 0 {
            return 0.0;
        }
        let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e7;
        t(k) + t(u)
    }

    /// The tab's renderer: its process and its page thread.
    struct Renderer {
        process: HANDLE,
        thread: HANDLE,
    }
    impl Renderer {
        fn find() -> Option<Self> {
            // SAFETY: Win32 snapshots with correctly sized structs; handles checked and kept
            // for this program's life.
            unsafe {
                let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS | TH32CS_SNAPTHREAD, 0);
                let mut p: PROCESSENTRY32W = std::mem::zeroed();
                p.dwSize = size_of::<PROCESSENTRY32W>() as u32;
                let (mut pid, mut ok) = (0, Process32FirstW(snap, &mut p));
                while ok != 0 {
                    let name = String::from_utf16_lossy(&p.szExeFile);
                    if p.th32ParentProcessID == std::process::id() && name.starts_with("oxide.exe") {
                        pid = p.th32ProcessID;
                        break;
                    }
                    ok = Process32NextW(snap, &mut p);
                }
                let mut out = None;
                let mut t: THREADENTRY32 = std::mem::zeroed();
                t.dwSize = size_of::<THREADENTRY32>() as u32;
                let mut ok = if pid == 0 { 0 } else { Thread32First(snap, &mut t) };
                while ok != 0 && out.is_none() {
                    if t.th32OwnerProcessID == pid {
                        let h = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, t.th32ThreadID);
                        let mut name = std::ptr::null_mut();
                        if !h.is_null() && GetThreadDescription(h, &mut name) >= 0 {
                            let len = (0..).take_while(|&i| *name.add(i) != 0).count();
                            let s = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
                            LocalFree(name.cast());
                            if s == "oxide-renderer-page" {
                                out = Some(Renderer { process: OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid), thread: h });
                            }
                        }
                    }
                    ok = Thread32Next(snap, &mut t);
                }
                CloseHandle(snap);
                out
            }
        }
        fn thread_cpu(&self) -> f64 {
            // SAFETY: a live handle and four out-pointers.
            cpu_s(|c, e, k, u| unsafe { GetThreadTimes(self.thread, c, e, k, u) })
        }
        fn process_cpu(&self) -> f64 {
            // SAFETY: as above.
            cpu_s(|c, e, k, u| unsafe { GetProcessTimes(self.process, c, e, k, u) })
        }
        fn peak_mb(&self) -> (f64, f64) {
            // SAFETY: a plain struct filled by the call.
            unsafe {
                let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
                c.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
                K32GetProcessMemoryInfo(self.process, &mut c, c.cb);
                (c.PeakWorkingSetSize as f64 / 1048576.0, c.PeakPagefileUsage as f64 / 1048576.0)
            }
        }
    }

    impl Renderer {
        fn exit_code(&self) -> u32 {
            let mut code = 0;
            // SAFETY: a process handle this program owns, and a valid out pointer.
            unsafe { GetExitCodeProcess(self.process, &mut code) };
            code
        }
    }

    fn matching(doc: &Document, selector: &str) -> usize {
        let Some(list) = oxide_css::selector::parse_list(&oxide_css::parser::parse_values(selector)) else { return 0 };
        let connected = |n: NodeId| doc.element(n).is_some() && list.iter().any(|s| s.matches(doc, n));
        doc.descendants(Document::ROOT).filter(|&n| connected(n) && !doc.text_content(n).trim().is_empty()).count()
    }

    pub fn load(url: &str, selector: &str, count: usize, profile: Option<&std::path::Path>) {
        let media = MediaContext { width: 1280.0, height: 800.0, ..Default::default() };
        let mut loader = Loader::with_profile(oxide_net::HttpsMode::HttpsOnly, Arc::new(|| {}), profile).expect("loader");
        let exe = std::env::current_exe().unwrap().parent().unwrap().with_file_name("oxide.exe");
        loader.set_renderer(RendererMode::Process { exe });
        let tab = oxide_core::TabId(1);
        let mut text = oxide_gfx::TextSystem::new();
        let start = Instant::now();
        let at = |t: Instant| (t - start).as_secs_f64();
        loader.start(tab, 1, url::Url::parse(url).unwrap(), media);
        let (mut renderer, mut done_at, mut first, mut all, mut shown) = (None::<Renderer>, None, None, None, 0);
        let (mut updates, mut hung) = (0, 0);
        // Page-thread CPU: (time, seconds used).
        let mut cpu: Vec<(f64, f64)> = Vec::new();
        let mut next_sample = Instant::now();
        while start.elapsed() < Duration::from_secs(20) {
            let mut newest = None;
            for e in loader.drain() {
                match e {
                    LoadEvent::Done { result, .. } => {
                        newest = Some(result.expect("page"));
                        done_at = Some(Instant::now());
                    }
                    LoadEvent::Updated { page, .. } => {
                        newest = Some(page);
                        updates += 1;
                    }
                    LoadEvent::Crashed { reason, .. } => {
                        println!(
                            "crashed {reason} at {:.1} s, exit code {:#x}",
                            at(Instant::now()),
                            renderer.as_ref().map_or(0, |r| r.exit_code())
                        )
                    }
                    LoadEvent::Unresponsive { unresponsive: true, .. } => hung += 1,
                    _ => {}
                }
            }
            if let Some(p) = newest {
                shown = matching(&p.document, selector);
                if shown > 0 {
                    first.get_or_insert_with(|| at(Instant::now()));
                }
                if shown >= count {
                    all.get_or_insert_with(|| at(Instant::now()));
                }
                let mut m = oxide_ui::webview::PageMeasurer::new(&mut text);
                let (list, _) = oxide_layout::layout_document(&p.document, &p.styles, media.width, media.height, &mut m, &|_| None);
                loader.send(
                    tab,
                    HostMsg::Layout {
                        revision: list.revision,
                        pictures: list.pictures,
                        geometry: list.geometry.clone(),
                        width: list.width,
                        height: list.height,
                    },
                );
            }
            if Instant::now() >= next_sample {
                next_sample = Instant::now() + Duration::from_millis(50);
                if renderer.is_none() && done_at.is_some() {
                    renderer = Renderer::find();
                }
                if let Some(r) = &renderer {
                    cpu.push((at(Instant::now()), r.thread_cpu()));
                }
                // Quiet: under 5% of a core over the last 4 s, once the content is there.
                let now = at(Instant::now());
                if all.is_some()
                    && let (Some(last), Some(old)) = (cpu.last(), cpu.iter().rev().find(|(t, _)| *t < now - 4.0))
                    && last.1 - old.1 < 0.2
                {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let show = |k: &str, v: Option<f64>| println!("{k} {}", v.map_or("never".into(), |v| format!("{v:.2}")));
        show("document_s", done_at.map(at));
        show("first_result_s", first);
        show("all_results_s", all);
        println!("results {shown}\nsnapshots {updates}\nunresponsive_bars {hung}");
        let total = cpu.last().map_or(0.0, |c| c.1);
        // When 95% of the page thread's work was done.
        show("work_done_s", cpu.iter().find(|c| c.1 >= total * 0.95).map(|c| c.0));
        println!("page_thread_cpu_s {total:.2}");
        if let Some(r) = &renderer {
            let (ws, commit) = r.peak_mb();
            println!("renderer_cpu_s {:.2}\nrenderer_peak_ws_mb {ws:.0}\nrenderer_peak_commit_mb {commit:.0}", r.process_cpu());
        }
        if let Some(log) = loader.devtools_log(tab) {
            let log = log.lock();
            let sum = |cached: bool| log.network.iter().filter(|r| r.from_cache == cached).fold((0, 0), |(n, b), r| (n + 1, b + r.bytes));
            let ((n, bytes), (kept, kept_bytes)) = (sum(false), sum(true));
            println!("requests {n} ({} KB), from the cache {kept} ({} KB)", bytes >> 10, kept_bytes >> 10);
            let errors: Vec<_> = log.console.iter().filter(|e| e.level == oxide_core::devtools::LogLevel::Error).collect();
            println!("console_errors {}", errors.len());
            for e in errors.iter().take(5) {
                eprintln!("console error: {}", e.text.replace('\n', " | ").chars().take(300).collect::<String>());
            }
        }
        // Its scripts are compiled for the next visit first, as they would be in a window.
        let (start, left) = (Instant::now(), oxide_core::code::waiting());
        while profile.is_some() && oxide_core::code::waiting() > 0 && start.elapsed().as_secs() < 180 {
            std::thread::sleep(Duration::from_millis(100));
        }
        if left > 0 {
            println!("compiled_later_s {:.1} ({} KB)", start.elapsed().as_secs_f64(), left >> 10);
        }
    }
}

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [url, selector, count, profile @ ..] = &args[..] else {
        eprintln!("usage: page_load <url> <selector> <count> [<profile folder>]");
        std::process::exit(2);
    };
    #[cfg(windows)]
    imp::load(url, selector, count.parse().expect("a number"), profile.first().map(std::path::Path::new));
    #[cfg(not(windows))]
    eprintln!("Windows only: can't measure {url} {selector} {count} {profile:?}");
}
