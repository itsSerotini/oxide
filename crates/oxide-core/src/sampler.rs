//! A developer-only sampling profiler for the page thread (Windows, x86-64).
//!
//! `samply` and WPR need ETW, which needs an elevated prompt on Windows. This samples
//! in process instead: with `OXIDE_SAMPLE=<file>` set, [`start_if_requested`] starts a
//! thread that suspends the calling thread about every millisecond, walks its stack
//! with the unwind tables (`RtlLookupFunctionEntry`/`RtlVirtualUnwind`), resumes it, and
//! every few seconds rewrites `<file>` with the hottest functions (self and inclusive),
//! symbolised through dbghelp from the PDB.
//!
//! Use it with `OXIDE_SINGLE_PROCESS=1` (the sandboxed renderer can't write files) and a
//! release build (`debug = "line-tables-only"` keeps the symbols). Inlined functions are
//! credited to the function they were inlined into.

/// Starts sampling the current thread if `OXIDE_SAMPLE` names an output file.
pub fn start_if_requested() {
    #[cfg(all(windows, target_arch = "x86_64"))]
    if let Some(path) = std::env::var_os("OXIDE_SAMPLE") {
        imp::start(std::path::PathBuf::from(path));
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
mod imp {
    use std::collections::{HashMap, HashSet};
    use std::fmt::Write as _;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext, RtlLookupFunctionEntry, RtlVirtualUnwind, SYMBOL_INFO, SymFromAddr, SymInitialize,
        SymSetOptions, UNW_FLAG_NHANDLER,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, ResumeThread, SuspendThread};

    const MAX_FRAMES: usize = 96;
    const SYMOPT_UNDNAME: u32 = 0x2;
    const SYMOPT_DEFERRED_LOADS: u32 = 0x4;

    struct Thread(HANDLE);
    // SAFETY: a thread handle is a process-wide kernel handle; any thread may use it.
    unsafe impl Send for Thread {}

    pub fn start(path: PathBuf) {
        let mut handle: HANDLE = std::ptr::null_mut();
        // SAFETY: duplicates the current thread's pseudo-handle into a real handle.
        let ok = unsafe {
            DuplicateHandle(GetCurrentProcess(), GetCurrentThread(), GetCurrentProcess(), &mut handle, 0, 0, DUPLICATE_SAME_ACCESS)
        };
        if ok == 0 {
            return;
        }
        let target = Thread(handle);
        let _ = std::thread::Builder::new().name("oxide-sampler".into()).spawn(move || run(target, path));
    }

    /// Walks the suspended thread's stack into `out`; returns how many frames it found.
    /// Must not allocate: the target may hold the heap lock.
    unsafe fn walk(thread: HANDLE, out: &mut [u64; MAX_FRAMES]) -> usize {
        // GetThreadContext needs a 16-byte aligned CONTEXT; windows-sys doesn't align it.
        #[repr(C, align(16))]
        struct Aligned(CONTEXT);
        let mut aligned: Aligned = unsafe { std::mem::zeroed() };
        let ctx = &mut aligned.0;
        ctx.ContextFlags = CONTEXT_FULL_AMD64;
        if unsafe { GetThreadContext(thread, ctx) } == 0 {
            return 0;
        }
        let mut n = 0;
        while n < MAX_FRAMES && ctx.Rip != 0 {
            out[n] = ctx.Rip;
            n += 1;
            let mut base = 0u64;
            let entry = unsafe { RtlLookupFunctionEntry(ctx.Rip, &mut base, std::ptr::null_mut()) };
            if entry.is_null() {
                // A leaf function: the return address is on top of the stack.
                if ctx.Rsp == 0 {
                    break;
                }
                ctx.Rip = unsafe { *(ctx.Rsp as *const u64) };
                ctx.Rsp += 8;
                continue;
            }
            let mut data = std::ptr::null_mut();
            let mut frame = 0u64;
            unsafe {
                RtlVirtualUnwind(UNW_FLAG_NHANDLER, base, ctx.Rip, entry, ctx, &mut data, &mut frame, std::ptr::null_mut());
            }
        }
        n
    }

    fn run(target: Thread, path: PathBuf) {
        let mut stacks: Vec<Vec<u64>> = Vec::with_capacity(1 << 16);
        let mut frames = [0u64; MAX_FRAMES];
        let start = Instant::now();
        let mut last_report = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(1));
            // SAFETY: suspend, read the context and stack of a live thread of this process,
            // then resume it. Nothing allocates while it's suspended.
            let n = unsafe {
                if SuspendThread(target.0) == u32::MAX {
                    break; // the thread is gone
                }
                let n = walk(target.0, &mut frames);
                ResumeThread(target.0);
                n
            };
            // Idle samples (blocked in a wait) are kept: the report says how many.
            if n > 0 {
                stacks.push(frames[..n].to_vec());
            }
            if last_report.elapsed() > Duration::from_secs(5) {
                last_report = Instant::now();
                let _ = std::fs::write(&path, report(&stacks, start.elapsed()));
            }
        }
        let _ = std::fs::write(&path, report(&stacks, start.elapsed()));
    }

    fn symbolize(addr: u64, cache: &mut HashMap<u64, String>) -> String {
        if let Some(s) = cache.get(&addr) {
            return s.clone();
        }
        #[repr(C)]
        struct Buf {
            info: SYMBOL_INFO,
            name: [u8; 1024],
        }
        let mut buf: Buf = unsafe { std::mem::zeroed() };
        buf.info.SizeOfStruct = std::mem::size_of::<SYMBOL_INFO>() as u32;
        buf.info.MaxNameLen = 1024;
        let mut disp = 0u64;
        // SAFETY: `buf` is a SYMBOL_INFO followed by MaxNameLen bytes, as dbghelp requires.
        let name = if unsafe { SymFromAddr(GetCurrentProcess(), addr, &mut disp, &mut buf.info) } != 0 {
            let len = (buf.info.NameLen as usize).min(1024);
            let ptr = buf.info.Name.as_ptr().cast::<u8>();
            // SAFETY: dbghelp wrote NameLen bytes starting at Name.
            String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(ptr, len) }).into_owned()
        } else {
            format!("0x{addr:x}")
        };
        cache.insert(addr, name.clone());
        name
    }

    fn report(stacks: &[Vec<u64>], elapsed: Duration) -> String {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            // dbghelp doesn't find the executable's PDB on its own: search its folder.
            let dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| format!("{}\0", d.display()))).unwrap_or_default();
            let search = if dir.is_empty() { std::ptr::null() } else { dir.as_ptr() };
            // SAFETY: initialises dbghelp once for this process with a NUL-terminated path.
            unsafe {
                SymSetOptions(SYMOPT_UNDNAME | SYMOPT_DEFERRED_LOADS);
                SymInitialize(GetCurrentProcess(), search, 1);
            }
        });
        let mut cache = HashMap::new();
        let mut selfs: HashMap<String, usize> = HashMap::new();
        let mut incl: HashMap<String, usize> = HashMap::new();
        let mut idle = 0;
        for s in stacks {
            let names: Vec<String> = s.iter().map(|&a| symbolize(a, &mut cache)).collect();
            let leaf = names.first().cloned().unwrap_or_default();
            if leaf.contains("ZwWaitFor") || leaf.contains("NtWaitFor") || leaf.contains("ZwRemoveIoCompletion") {
                idle += 1;
                continue;
            }
            *selfs.entry(leaf).or_default() += 1;
            let mut seen = HashSet::new();
            for n in names {
                if seen.insert(n.clone()) {
                    *incl.entry(n).or_default() += 1;
                }
            }
        }
        let busy = stacks.len() - idle;
        let mut out = String::new();
        let _ = writeln!(out, "elapsed {:.1} s, {} samples, {} busy, {} idle", elapsed.as_secs_f64(), stacks.len(), busy, idle);
        for (title, map, limit) in [("SELF", &selfs, 80), ("INCLUSIVE", &incl, 150)] {
            let _ = writeln!(out, "\n== {title} ==");
            let mut v: Vec<_> = map.iter().collect();
            v.sort_by(|a, b| b.1.cmp(a.1));
            for (name, count) in v.into_iter().take(limit) {
                let pct = *count as f64 * 100.0 / busy.max(1) as f64;
                let _ = writeln!(out, "{pct:6.2}% {count:7}  {name}");
            }
        }
        out
    }
}
