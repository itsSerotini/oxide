//! Process confinement for renderers.
//!
//! On Windows a renderer starts inside its confinement ([`start`]); it never runs without:
//! - An **AppContainer** of its own, with no capabilities: Windows refuses it every network
//!   connection (loopback too), the user's files and registry, and other processes, other
//!   renderers among them. It is a token, not an installed profile: nothing is left on the
//!   computer, and no administrator is needed.
//! - The browser's **job object** ([`Job`]): it kills renderers when the browser exits, caps
//!   their memory, and denies clipboard, desktop and global-atom access.
//! - Only the three pipes it talks over are inherited, only a few environment variables are
//!   passed on, and it can't start processes.
//!
//! Before it reads any page content the renderer drops its privileges and checks all this
//! ([`lower_current_process`]); it ends if something is missing.
//!
//! Elsewhere there is no confinement (the report says so).

use std::io::{Read, Write};

use crate::ipc::SandboxReport;

/// A confined child process: killed when dropped, and its pipes.
pub struct Child {
    process: Process,
    /// `None` once taken.
    pub stdin: Option<Box<dyn Write + Send>>,
    pub stdout: Option<Box<dyn Read + Send>>,
}

#[cfg(windows)]
use imp::Process;
#[cfg(not(windows))]
type Process = std::process::Child;

impl Child {
    pub fn id(&self) -> u32 {
        self.process.id()
    }

    pub fn kill(&mut self) {
        let _ = self.process.kill();
    }

    /// Waits for its end.
    pub fn wait(&mut self) {
        let _ = self.process.wait();
    }
}

/// Starts `exe` confined, with `args` (plain words). An error if any part of the
/// confinement can't be had: there is no weaker one to fall back to.
pub fn start(exe: &std::path::Path, args: &[&str], job: Option<&Job>) -> std::io::Result<Child> {
    #[cfg(windows)]
    {
        imp::start(exe, args, job.ok_or_else(|| std::io::Error::other("no job object"))?)
    }
    #[cfg(not(windows))]
    {
        use std::process::{Command, Stdio};
        let _ = job;
        let mut process = Command::new(exe).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let stdin = process.stdin.take().map(|p| Box::new(p) as _);
        let stdout = process.stdout.take().map(|p| Box::new(p) as _);
        Ok(Child { process, stdin, stdout })
    }
}

#[cfg(windows)]
mod imp {
    use std::io::{Error, Result};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::Path;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, RtlNtStatusToDosError,
        SetHandleInformation,
    };
    use windows_sys::Win32::Security::Isolation::DeriveAppContainerSidFromAppContainerName;
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, CreateWellKnownSid, FreeSid, GetTokenInformation, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_REMOVED,
        SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_PRIVILEGES, TOKEN_ALL_ACCESS, TOKEN_MANDATORY_LABEL,
        TOKEN_QUERY, TokenIntegrityLevel, TokenIsAppContainer, TokenPrivileges, WinLowLabelSid,
    };
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
        JOB_OBJECT_UILIMIT_DESKTOP, JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS, JOB_OBJECT_UILIMIT_GLOBALATOMS,
        JOB_OBJECT_UILIMIT_HANDLES, JOB_OBJECT_UILIMIT_READCLIPBOARD, JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS,
        JOB_OBJECT_UILIMIT_WRITECLIPBOARD, JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, DETACHED_PROCESS, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
        GetCurrentProcess, INFINITE, InitializeProcThreadAttributeList, OpenProcessToken, PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY,
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, PROCESS_INFORMATION,
        STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
    };

    use crate::ipc::SandboxReport;

    /// `SE_GROUP_INTEGRITY` (winnt.h): marks the SID as the integrity label.
    const SE_GROUP_INTEGRITY: u32 = 0x20;

    /// The number of `SeChangeNotifyPrivilege`, the same everywhere (wdm.h).
    const SE_CHANGE_NOTIFY_PRIVILEGE: u32 = 23;

    /// Per-renderer memory cap.
    const RENDERER_MEMORY: usize = 4 << 30;

    /// `PROCESS_CREATION_CHILD_PROCESS_RESTRICTED` (winbase.h).
    const NO_CHILD_PROCESSES: u32 = 1;

    /// Mitigations for the renderer's whole life (winnt.h,
    /// `PROCESS_CREATION_MITIGATION_POLICY_*_ALWAYS_ON`): end at heap corruption, random
    /// addresses, no extension points (input methods, hooks), no programs from the network
    /// or from low-integrity files. Not "no dynamic code": V8 compiles.
    const MITIGATIONS: u64 = (1 << 12) | (1 << 16) | (1 << 20) | (1 << 32) | (1 << 52) | (1 << 56);

    /// Variables a renderer gets: where Windows is, and Oxide's own. The rest says things
    /// about the user, and may hold secrets.
    fn passed_on(name: &str) -> bool {
        let name = name.to_ascii_uppercase();
        matches!(&*name, "SYSTEMROOT" | "SYSTEMDRIVE" | "WINDIR" | "PROGRAMDATA" | "RUST_BACKTRACE") || name.starts_with("OXIDE_")
    }

    /// Room in a pipe: what `std` gives a child's.
    const PIPE: u32 = 64 << 10;

    pub struct Process {
        handle: OwnedHandle,
        id: u32,
    }

    impl Process {
        pub fn id(&self) -> u32 {
            self.id
        }

        pub fn kill(&mut self) -> Result<()> {
            // SAFETY: the handle is ours and open.
            check(unsafe { TerminateProcess(self.handle.as_raw_handle(), 1) })
        }

        pub fn wait(&mut self) -> Result<()> {
            // SAFETY: as above.
            unsafe { WaitForSingleObject(self.handle.as_raw_handle(), INFINITE) };
            Ok(())
        }
    }

    fn check(ok: i32) -> Result<()> {
        if ok == 0 { Err(Error::last_os_error()) } else { Ok(()) }
    }

    fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain([0]).collect()
    }

    /// Both ends of a new pipe, to read and to write.
    fn pipe() -> Result<(OwnedHandle, OwnedHandle)> {
        let (mut r, mut w) = (null_mut(), null_mut());
        // SAFETY: on success both are new handles, owned from here on.
        unsafe {
            check(CreatePipe(&mut r, &mut w, null(), PIPE))?;
            Ok((OwnedHandle::from_raw_handle(r), OwnedHandle::from_raw_handle(w)))
        }
    }

    /// An AppContainer's identity. There is no such container until a process has it.
    struct Sid(*mut core::ffi::c_void);

    impl Sid {
        fn new() -> Result<Sid> {
            use std::hash::{BuildHasher, Hasher, RandomState};
            // One per renderer: they are strangers to each other too.
            let part = || RandomState::new().build_hasher().finish();
            let name = wide(format!("oxide.renderer.{:016x}{:016x}", part(), part()));
            let mut sid = null_mut();
            // SAFETY: a zero-terminated name, and room for the pointer.
            let hr = unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) };
            if hr < 0 { Err(Error::from_raw_os_error(hr)) } else { Ok(Sid(sid)) }
        }
    }

    impl Drop for Sid {
        fn drop(&mut self) {
            // SAFETY: allocated by the call in `new`.
            unsafe { FreeSid(self.0) };
        }
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtCreateLowBoxToken(
            token: *mut HANDLE,
            existing: HANDLE,
            access: u32,
            attributes: *const core::ffi::c_void,
            package: *mut core::ffi::c_void,
            capability_count: u32,
            capabilities: *const SID_AND_ATTRIBUTES,
            handle_count: u32,
            handles: *const HANDLE,
        ) -> i32;
    }

    /// This process's token, made that of the AppContainer. `CreateProcess` can do it too, but
    /// only for a container that was installed: a folder and registry keys for every page,
    /// 10 ms, and all of it left behind when the browser is ended. (Chromium uses this call.)
    fn confined_token(sid: &Sid) -> Result<OwnedHandle> {
        let (mut own, mut token) = (null_mut(), null_mut());
        // SAFETY: valid buffers, and both handles are ours once made.
        unsafe {
            check(OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own))?;
            let own = OwnedHandle::from_raw_handle(own);
            let status = NtCreateLowBoxToken(&mut token, own.as_raw_handle(), TOKEN_ALL_ACCESS, null(), sid.0, 0, null(), 0, null());
            if status < 0 {
                return Err(Error::from_raw_os_error(RtlNtStatusToDosError(status) as i32));
            }
            Ok(OwnedHandle::from_raw_handle(token))
        }
    }

    struct Attributes(Vec<usize>);

    impl Attributes {
        fn new(count: u32) -> Result<Attributes> {
            let mut size = 0;
            // SAFETY: the first call only asks for the size, which the buffer then has.
            unsafe {
                InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size);
                let mut list = vec![0usize; size.div_ceil(size_of::<usize>()).max(1)];
                check(InitializeProcThreadAttributeList(list.as_mut_ptr().cast(), count, 0, &mut size))?;
                Ok(Attributes(list))
            }
        }

        /// SAFETY: `value` stays until the process was created.
        unsafe fn set<T: ?Sized>(&mut self, attribute: u32, value: &T) -> Result<()> {
            let p: *const T = value;
            // SAFETY: the list was initialised, and `value` is as large as said.
            check(unsafe {
                UpdateProcThreadAttribute(
                    self.0.as_mut_ptr().cast(),
                    0,
                    attribute as usize,
                    p.cast(),
                    size_of_val(value),
                    null_mut(),
                    null(),
                )
            })
        }
    }

    impl Drop for Attributes {
        fn drop(&mut self) {
            // SAFETY: initialised in `new`.
            unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) };
        }
    }

    pub fn start(exe: &Path, args: &[&str], job: &Job) -> Result<super::Child> {
        assert!(args.iter().all(|a| !a.is_empty() && !a.contains([' ', '\t', '"'])), "plain arguments");
        let (child_in, stdin) = pipe()?;
        let (stdout, child_out) = pipe()?;
        let mut inherit = vec![child_in.as_raw_handle(), child_out.as_raw_handle()];
        // The browser's own error output, if it has any.
        let mut child_err: Option<OwnedHandle> = None;
        // SAFETY: the handle, if there is one, belongs to this process; the copy is ours.
        unsafe {
            let (own, me, mut copy) = (GetStdHandle(STD_ERROR_HANDLE), GetCurrentProcess(), null_mut());
            if !own.is_null() && own != INVALID_HANDLE_VALUE && DuplicateHandle(me, own, me, &mut copy, 0, 0, DUPLICATE_SAME_ACCESS) != 0 {
                inherit.push(copy);
                child_err = Some(OwnedHandle::from_raw_handle(copy));
            }
            for &h in &inherit {
                check(SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT))?;
            }
        }

        let sid = Sid::new()?;
        let token = confined_token(&sid)?;
        let jobs = [job.0];
        let mut attributes = Attributes::new(4)?;
        // SAFETY: all of them live until the end of this function.
        unsafe {
            attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &inherit[..])?;
            attributes.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;
            attributes.set(PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY, &NO_CHILD_PROCESSES)?;
            attributes.set(PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, &MITIGATIONS)?;
        }

        let mut environment = Vec::new();
        let mut vars: Vec<_> = std::env::vars_os().filter(|(k, _)| k.to_str().is_some_and(passed_on)).collect();
        vars.sort_by_key(|(k, _)| k.to_ascii_uppercase());
        for (mut k, v) in vars {
            k.push("=");
            k.push(v);
            environment.extend(wide(k));
        }
        environment.extend([0, 0]);
        let mut command = std::ffi::OsString::from("\"");
        command.push(exe);
        command.push("\"");
        for a in args {
            command.push(" ");
            command.push(a);
        }
        let mut command = wide(command);
        // Not the browser's own folder, which it would keep open.
        let folder = std::env::var_os("SystemRoot").map(wide);

        // SAFETY: every pointer is to something that outlives the call, strings end in zero,
        // and the handles returned are owned from here on.
        unsafe {
            let mut startup: STARTUPINFOEXW = std::mem::zeroed();
            startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup.StartupInfo.hStdInput = child_in.as_raw_handle();
            startup.StartupInfo.hStdOutput = child_out.as_raw_handle();
            startup.StartupInfo.hStdError = child_err.as_ref().map_or(null_mut(), |h| h.as_raw_handle());
            startup.lpAttributeList = attributes.0.as_mut_ptr().cast();
            let mut info: PROCESS_INFORMATION = std::mem::zeroed();
            check(CreateProcessAsUserW(
                token.as_raw_handle(),
                wide(exe).as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                1,
                DETACHED_PROCESS | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
                environment.as_ptr().cast(),
                folder.as_ref().map_or(null(), |f| f.as_ptr()),
                &startup.StartupInfo,
                &mut info,
            ))?;
            CloseHandle(info.hThread);
            Ok(super::Child {
                process: Process { handle: OwnedHandle::from_raw_handle(info.hProcess), id: info.dwProcessId },
                stdin: Some(Box::new(std::fs::File::from(stdin))),
                stdout: Some(Box::new(std::fs::File::from(stdout))),
            })
        }
    }

    pub struct Job(HANDLE);

    // The handle is only used through thread-safe kernel calls.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        pub fn new() -> Option<Job> {
            // SAFETY: plain Win32 calls with valid, owned buffers.
            unsafe {
                let h = CreateJobObjectW(null(), null());
                if h.is_null() {
                    return None;
                }
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                limits.BasicLimitInformation.LimitFlags =
                    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
                limits.ProcessMemoryLimit = RENDERER_MEMORY;
                let ok = SetInformationJobObject(
                    h,
                    JobObjectExtendedLimitInformation,
                    &limits as *const _ as *const _,
                    std::mem::size_of_val(&limits) as u32,
                );
                let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
                    UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
                        | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                        | JOB_OBJECT_UILIMIT_EXITWINDOWS
                        | JOB_OBJECT_UILIMIT_GLOBALATOMS
                        | JOB_OBJECT_UILIMIT_HANDLES
                        | JOB_OBJECT_UILIMIT_READCLIPBOARD
                        | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
                        | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
                };
                let ok2 = SetInformationJobObject(
                    h,
                    JobObjectBasicUIRestrictions,
                    &ui as *const _ as *const _,
                    std::mem::size_of_val(&ui) as u32,
                );
                if ok == 0 || ok2 == 0 {
                    tracing::warn!("couldn't configure the renderer job object fully");
                }
                Some(Job(h))
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: we own the handle. Closing it kills the renderers (KILL_ON_JOB_CLOSE).
            unsafe { CloseHandle(self.0) };
        }
    }

    pub fn lower_current_process() -> SandboxReport {
        let mut report = SandboxReport::default();
        // SAFETY: Win32 calls on our own process token with correctly sized buffers.
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_ADJUST_DEFAULT | TOKEN_QUERY, &mut token) == 0 {
                return report;
            }
            report.privileges_dropped = remove_privileges(token);

            let (mut inside, mut len) = (0u32, 0u32);
            report.app_container =
                GetTokenInformation(token, TokenIsAppContainer, (&raw mut inside).cast(), 4, &mut len) != 0 && inside != 0;

            // Low integrity (S-1-16-4096), which an AppContainer has already.
            let mut sid = [0u8; 64];
            let mut sid_len = sid.len() as u32;
            if CreateWellKnownSid(WinLowLabelSid, std::ptr::null_mut(), sid.as_mut_ptr() as *mut _, &mut sid_len) != 0 {
                let label =
                    TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: sid.as_mut_ptr() as *mut _, Attributes: SE_GROUP_INTEGRITY } };
                let size = std::mem::size_of::<TOKEN_MANDATORY_LABEL>() as u32 + sid_len;
                if SetTokenInformation(token, TokenIntegrityLevel, &label as *const _ as *const _, size) != 0 {
                    report.low_integrity = current_integrity_rid(token) == Some(0x1000);
                }
            }
            CloseHandle(token);
        }
        report.writes_blocked = probe_write_blocked();
        report
    }

    /// Takes every privilege off the token for good, except passing through folders to get
    /// at a file: everyone has that one, and without it an AppContainer doesn't get at
    /// Windows' own files.
    ///
    /// SAFETY: `token` is open for that.
    unsafe fn remove_privileges(token: HANDLE) -> bool {
        // SAFETY: the buffer is aligned for the structure, and as
        // large as the calls are told.
        unsafe {
            let mut buf = [0u32; 512];
            let mut len = 0;
            if GetTokenInformation(token, TokenPrivileges, buf.as_mut_ptr().cast(), size_of_val(&buf) as u32, &mut len) == 0 {
                return false;
            }
            let count = buf[0] as usize;
            let all = std::slice::from_raw_parts_mut((&raw mut buf[1]).cast::<LUID_AND_ATTRIBUTES>(), count.min(buf.len() / 3 - 1));
            for p in all {
                if (p.Luid.LowPart, p.Luid.HighPart) != (SE_CHANGE_NOTIFY_PRIVILEGE, 0) {
                    p.Attributes = SE_PRIVILEGE_REMOVED;
                }
            }
            AdjustTokenPrivileges(token, 0, buf.as_ptr().cast(), 0, null_mut(), null_mut()) != 0
                && GetTokenInformation(token, TokenPrivileges, buf.as_mut_ptr().cast(), size_of_val(&buf) as u32, &mut len) != 0
                && buf[0] <= 1
        }
    }

    /// The token's mandatory integrity RID (0x1000 = Low, 0x2000 = Medium).
    unsafe fn current_integrity_rid(token: HANDLE) -> Option<u32> {
        let mut buf = [0u8; 128];
        let mut len = 0u32;
        // SAFETY: the buffer outlives the call and `len` reports what was written.
        if unsafe { GetTokenInformation(token, TokenIntegrityLevel, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut len) } == 0 {
            return None;
        }
        // SAFETY: on success the buffer starts with a TOKEN_MANDATORY_LABEL whose SID points
        // into the same buffer. A SID's last sub-authority is the RID.
        unsafe {
            let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
            let sid = label.Label.Sid as *const u8;
            let count = *sid.add(1) as usize;
            let rid_ptr = sid.add(8 + (count - 1) * 4) as *const u32;
            Some(rid_ptr.read_unaligned())
        }
    }

    /// Tries to create a file in the user's temp folder; a Low-integrity process can't.
    fn probe_write_blocked() -> bool {
        let path = std::env::temp_dir().join(format!("oxide-sandbox-probe-{}", std::process::id()));
        match std::fs::File::create(&path) {
            Ok(_) => {
                let _ = std::fs::remove_file(&path);
                false
            }
            Err(e) => e.kind() == std::io::ErrorKind::PermissionDenied,
        }
    }
}

#[cfg(windows)]
pub use imp::Job;

#[cfg(not(windows))]
pub struct Job;

#[cfg(not(windows))]
impl Job {
    pub fn new() -> Option<Job> {
        Some(Job)
    }
}

/// Confines the current (renderer) process. Call before handling any page content.
pub fn lower_current_process() -> SandboxReport {
    #[cfg(windows)]
    {
        imp::lower_current_process()
    }
    #[cfg(not(windows))]
    {
        SandboxReport::default()
    }
}

/// What this process does can wait for what the user does.
pub fn lower_priority() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, SetPriorityClass};
        // SAFETY: a plain call on this process.
        unsafe { SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS) };
    }
}
