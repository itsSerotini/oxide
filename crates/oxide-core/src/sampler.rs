//! A developer-only sampling profiler for the page thread (Windows, x86-64).
//!
//! `samply` and WPR need ETW, which needs an elevated prompt on Windows. This samples
//! in process instead: with `OXIDE_SAMPLE=<file>` set, [`start_if_requested`] starts a
//! thread that suspends the calling thread about every millisecond, walks its stack,
//! resumes it, and every few seconds rewrites `<file>` with the hottest functions (self
//! and inclusive), symbolised through dbghelp from the PDB.
//!
//! The walk is our own. Windows' unwinder takes a lock to look up functions in generated
//! code, which the suspended thread may hold (V8 registers and removes such code all the
//! time), and it reads wherever a wrong frame points. Here nothing is locked while the
//! thread is suspended, and only the thread's own stack and the loaded modules' unwind
//! tables are read. Machine code V8 made from scripts is in no module: its frames are
//! followed through the frame pointer, which V8 always keeps, and reported together as
//! `[compiled JavaScript]`.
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
        CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext, SYMBOL_INFO, SymFromAddr, SymInitialize, SymSetOptions,
    };
    use windows_sys::Win32::System::ProcessStatus::{K32EnumProcessModules, K32GetModuleInformation, MODULEINFO};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, GetCurrentThreadStackLimits, ResumeThread, SuspendThread,
    };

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
        let (mut lo, mut hi) = (0usize, 0usize);
        // SAFETY: writes the bounds of the current thread's stack.
        unsafe { GetCurrentThreadStackLimits(&mut lo, &mut hi) };
        let (target, stack) = (Thread(handle), Stack { lo: lo as u64, hi: hi as u64 });
        let _ = std::thread::Builder::new().name("oxide-sampler".into()).spawn(move || run(target, stack, path));
    }

    /// The sampled thread's stack.
    struct Stack {
        lo: u64,
        hi: u64,
    }

    impl Stack {
        /// The 8 bytes at `addr`, if they're in the part of the stack in use.
        ///
        /// # Safety
        /// The thread is suspended and `sp` is its stack pointer (pages below may not be
        /// committed), or a higher address.
        unsafe fn read(&self, sp: u64, addr: u64) -> Option<u64> {
            let ok = sp >= self.lo && addr >= sp && addr.is_multiple_of(8) && addr <= self.hi - 8;
            // SAFETY: committed stack memory of a suspended thread, aligned.
            ok.then(|| unsafe { std::ptr::read_volatile(addr as *const u64) })
        }
    }

    /// A loaded module and its unwind table (`.pdata`), sorted by address.
    struct Module {
        base: u64,
        size: u64,
        functions: u64,
        count: usize,
    }

    impl Module {
        /// Reads a `T` at an offset into the module.
        ///
        /// # Safety
        /// The module is still loaded.
        unsafe fn at<T: Copy>(&self, rva: u64) -> Option<T> {
            // SAFETY: inside the module's image, whose headers and unwind data are
            // mapped readable.
            (rva + size_of::<T>() as u64 <= self.size).then(|| unsafe { std::ptr::read_unaligned((self.base + rva) as *const T) })
        }

        /// The function around `rva`: (start, unwind info).
        unsafe fn function(&self, rva: u32) -> Option<(u32, u32)> {
            let (mut lo, mut hi) = (0, self.count);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let [begin, end, info] = unsafe { self.at::<[u32; 3]>(self.functions + mid as u64 * 12) }?;
                if rva < begin {
                    hi = mid;
                } else if rva >= end {
                    lo = mid + 1;
                } else {
                    return Some((begin, info));
                }
            }
            None
        }
    }

    /// The process's modules, sorted by address. Takes the loader lock: never call it
    /// with the thread suspended.
    fn modules() -> Vec<Module> {
        let mut handles = vec![std::ptr::null_mut(); 1024];
        let mut needed = 0u32;
        // SAFETY: fills at most the given number of bytes.
        let ok = unsafe {
            K32EnumProcessModules(GetCurrentProcess(), handles.as_mut_ptr(), (handles.len() * size_of::<usize>()) as u32, &mut needed)
        };
        if ok == 0 {
            return Vec::new();
        }
        handles.truncate(needed as usize / size_of::<usize>());
        let mut out: Vec<Module> = handles
            .into_iter()
            .filter_map(|h| {
                let mut info: MODULEINFO = unsafe { std::mem::zeroed() };
                // SAFETY: writes one MODULEINFO.
                let ok = unsafe { K32GetModuleInformation(GetCurrentProcess(), h, &mut info, size_of::<MODULEINFO>() as u32) };
                let mut m = Module { base: info.lpBaseOfDll as u64, size: info.SizeOfImage.into(), functions: 0, count: 0 };
                if ok == 0 {
                    return None;
                }
                // PE header → optional header → data directory 3 (exception table).
                // SAFETY: `h` was loaded just now, and Oxide unloads no libraries.
                unsafe {
                    let pe: u32 = m.at(0x3c)?;
                    let [functions, bytes]: [u32; 2] = m.at(u64::from(pe) + 24 + 112 + 3 * 8)?;
                    m.functions = functions.into();
                    m.count = bytes as usize / 12;
                }
                Some(m)
            })
            .collect();
        out.sort_by_key(|m| m.base);
        out
    }

    /// Walks the suspended thread's stack into `out`; returns how many frames it found.
    /// Must not allocate or lock: the target may hold the heap's lock, or any other.
    ///
    /// # Safety
    /// `thread` is suspended, and `stack` is its stack.
    unsafe fn walk(thread: HANDLE, stack: &Stack, modules: &[Module], out: &mut [u64; MAX_FRAMES]) -> usize {
        // GetThreadContext needs a 16-byte aligned CONTEXT; windows-sys doesn't align it.
        #[repr(C, align(16))]
        struct Aligned(CONTEXT);
        let mut aligned: Aligned = unsafe { std::mem::zeroed() };
        let c = &mut aligned.0;
        c.ContextFlags = CONTEXT_FULL_AMD64;
        if unsafe { GetThreadContext(thread, c) } == 0 {
            return 0;
        }
        let mut rip = c.Rip;
        // In the unwind codes' numbering; [4] is the stack pointer.
        let mut regs = [c.Rax, c.Rcx, c.Rdx, c.Rbx, c.Rsp, c.Rbp, c.Rsi, c.Rdi, c.R8, c.R9, c.R10, c.R11, c.R12, c.R13, c.R14, c.R15];
        let mut n = 0;
        while n < MAX_FRAMES && rip != 0 {
            out[n] = rip;
            n += 1;
            let i = modules.partition_point(|m| m.base <= rip);
            let module = i.checked_sub(1).map(|i| &modules[i]).filter(|m| rip - m.base < m.size);
            let before = regs[SP];
            let next = match module {
                Some(m) => unsafe { unwind(m, (rip - m.base) as u32, stack, &mut regs) },
                None => unsafe { frame_pointer(stack, &mut regs) },
            };
            match next {
                // Each frame is above the one it called.
                Some(r) if regs[SP] > before => rip = r,
                _ => break,
            }
        }
        n
    }

    const SP: usize = 4;
    const BP: usize = 5;

    /// Leaves a frame of generated code: `[rbp]` is the caller's `rbp`, then the return
    /// address.
    unsafe fn frame_pointer(stack: &Stack, regs: &mut [u64; 16]) -> Option<u64> {
        let (sp, bp) = (regs[SP], regs[BP]);
        let (caller, ret) = unsafe { (stack.read(sp, bp)?, stack.read(sp, bp + 8)?) };
        regs[BP] = caller;
        regs[SP] = bp + 16;
        Some(ret)
    }

    /// Leaves a module's function by undoing its prologue (the x64 unwind codes, as
    /// documented by Microsoft); returns the return address. A sample inside an epilogue
    /// may lose its callers.
    unsafe fn unwind(m: &Module, rva: u32, stack: &Stack, regs: &mut [u64; 16]) -> Option<u64> {
        let start = regs[SP];
        let mut function = unsafe { m.function(rva) };
        let mut chained = false;
        while let Some((begin, info)) = function {
            let info = u64::from(info);
            let [head, _prologue, count, frame] = unsafe { m.at::<[u8; 4]>(info) }?;
            let offset = if chained { u32::MAX } else { rva - begin };
            let code = |i: usize| unsafe { m.at::<u16>(info + 4 + i as u64 * 2) };
            let slots = |op: u16, arg: usize| match op {
                1 if arg == 0 => Some(2),
                1 => Some(3),
                4 | 6 | 8 => Some(2),
                5 | 9 => Some(3),
                0 | 2 | 3 | 10 => Some(1),
                _ => None,
            };
            let split = |c: u16| (u32::from(c & 0xff), (c >> 8) & 0xf, usize::from(c >> 12));
            // With a frame register in place the stack pointer may be anywhere below
            // (`alloca`): the fixed part of the frame is found from the register.
            let mut i = 0;
            while i < usize::from(count) {
                let (at, op, arg) = split(code(i)?);
                if op == 3 && offset >= at {
                    regs[SP] = regs[usize::from(frame & 0xf)].checked_sub(u64::from(frame >> 4) * 16)?;
                }
                i += slots(op, arg)?;
            }
            let mut i = 0;
            while i < usize::from(count) {
                let (at, op, arg) = split(code(i)?);
                // Instructions of the prologue that haven't run yet have nothing to undo.
                if offset >= at {
                    let wide = || Some(u64::from(code(i + 1)?) | (u64::from(code(i + 2)?) << 16));
                    match op {
                        0 => {
                            regs[arg] = unsafe { stack.read(start, regs[SP]) }?;
                            regs[SP] += 8;
                        }
                        1 if arg == 0 => regs[SP] = regs[SP].checked_add(u64::from(code(i + 1)?) * 8)?,
                        1 => regs[SP] = regs[SP].checked_add(wide()?)?,
                        2 => regs[SP] = regs[SP].checked_add(arg as u64 * 8 + 8)?,
                        4 => regs[arg] = unsafe { stack.read(start, regs[SP].checked_add(u64::from(code(i + 1)?) * 8)?) }?,
                        5 => regs[arg] = unsafe { stack.read(start, regs[SP].checked_add(wide()?)?) }?,
                        10 => {
                            // An interrupt's frame: the interrupted place and its stack.
                            let at = regs[SP].checked_add(arg as u64 * 8)?;
                            let ret = unsafe { stack.read(start, at) }?;
                            regs[SP] = unsafe { stack.read(start, at.checked_add(24)?) }?;
                            return Some(ret);
                        }
                        _ => {} // vector registers; the frame register is dealt with above
                    }
                }
                i += slots(op, arg)?;
            }
            // The rest of a split function's prologue.
            const CHAINED: u8 = 4;
            function = if (head >> 3) & CHAINED != 0 {
                let [begin, _end, info] = unsafe { m.at::<[u32; 3]>(info + 4 + u64::from(count).next_multiple_of(2) * 2) }?;
                chained = true;
                Some((begin, info))
            } else {
                None
            };
        }
        // Functions without an entry are leaves: only the return address is on the stack.
        let ret = unsafe { stack.read(start, regs[SP]) }?;
        regs[SP] += 8;
        Some(ret)
    }

    fn run(target: Thread, stack: Stack, path: PathBuf) {
        let mut stacks: Vec<Vec<u64>> = Vec::with_capacity(1 << 16);
        let mut frames = [0u64; MAX_FRAMES];
        let start = Instant::now();
        let mut last_report = Instant::now();
        let (mut loaded, mut last_modules) = (modules(), Instant::now());
        loop {
            std::thread::sleep(Duration::from_millis(1));
            // SAFETY: suspend, read the context and stack of a live thread of this process,
            // then resume it. Nothing allocates while it's suspended.
            let n = unsafe {
                if SuspendThread(target.0) == u32::MAX {
                    break; // the thread is gone
                }
                let n = walk(target.0, &stack, &loaded, &mut frames);
                ResumeThread(target.0);
                n
            };
            // Idle samples (blocked in a wait) are kept: the report says how many.
            if n > 0 {
                stacks.push(frames[..n].to_vec());
            }
            if last_modules.elapsed() > Duration::from_millis(500) {
                (loaded, last_modules) = (modules(), Instant::now());
            }
            if last_report.elapsed() > Duration::from_secs(5) {
                last_report = Instant::now();
                let _ = std::fs::write(&path, report(&stacks, &loaded, start.elapsed()));
            }
        }
        let _ = std::fs::write(&path, report(&stacks, &loaded, start.elapsed()));
    }

    fn symbolize(addr: u64, loaded: &[Module], cache: &mut HashMap<u64, String>) -> String {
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
        } else if !loaded.iter().any(|m| (m.base..m.base + m.size).contains(&addr)) {
            "[compiled JavaScript]".to_string()
        } else {
            format!("0x{addr:x}")
        };
        cache.insert(addr, name.clone());
        name
    }

    fn report(stacks: &[Vec<u64>], loaded: &[Module], elapsed: Duration) -> String {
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
            let names: Vec<String> = s.iter().map(|&a| symbolize(a, loaded, &mut cache)).collect();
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
