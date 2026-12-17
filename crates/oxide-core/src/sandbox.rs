//! Process confinement for renderers.
//!
//! On Windows:
//! - **Browser side** ([`Job`]): every renderer is put in one job object that kills
//!   renderers when the browser exits, caps their memory, and denies clipboard, desktop
//!   and global-atom access (`JOB_OBJECT_UILIMIT_*`).
//! - **Renderer side** ([`lower_current_process`]): before reading any page content the
//!   renderer disables all its privileges and drops its token to *Low* integrity, so it
//!   can't write to the user's files or registry, or message the browser's windows.
//!
//! Renderers also never open sockets: all network access goes through the browser.
//! Elsewhere these are no-ops (the report says so).

use crate::ipc::SandboxReport;

#[cfg(windows)]
mod imp {
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, CreateWellKnownSid, GetTokenInformation, SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_ADJUST_DEFAULT,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel, WinLowLabelSid,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOB_OBJECT_UILIMIT_DESKTOP, JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS,
        JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_HANDLES, JOB_OBJECT_UILIMIT_READCLIPBOARD, JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS,
        JOB_OBJECT_UILIMIT_WRITECLIPBOARD, JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    use crate::ipc::SandboxReport;

    /// `SE_GROUP_INTEGRITY` (winnt.h): marks the SID as the integrity label.
    const SE_GROUP_INTEGRITY: u32 = 0x20;

    /// Per-renderer memory cap.
    const RENDERER_MEMORY: usize = 4 << 30;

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

        pub fn assign(&self, child: &std::process::Child) -> bool {
            // SAFETY: both handles are valid for the duration of the call.
            unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle() as HANDLE) != 0 }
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
            // Disable every privilege the token holds.
            report.privileges_dropped = AdjustTokenPrivileges(token, 1, null(), 0, std::ptr::null_mut(), std::ptr::null_mut()) != 0;

            // Low integrity (S-1-16-4096).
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

    pub fn assign(&self, _child: &std::process::Child) -> bool {
        false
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
