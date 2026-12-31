//! Makes sure that the user themself is there, before a password is shown: with Windows Hello,
//! or with the password of their Windows account where there is none.

/// What came of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verified {
    Yes,
    No,
    /// This system has no way to ask.
    CantAsk,
}

/// Asks for it. The number is that of the window it is for.
pub type Verifier = Box<dyn FnMut(isize) -> Verified + Send>;

#[cfg(not(windows))]
pub fn with_system(_: isize) -> Verified {
    Verified::CantAsk
}

/// Asks the user, over the window. It waits for them.
#[cfg(windows)]
pub fn with_system(window: isize) -> Verified {
    if std::env::var_os("OXIDE_CAPTURE").is_some() {
        tracing::info!("captured window: skipping system verification dialog");
        return Verified::CantAsk;
    }
    windows_impl::hello(window).unwrap_or_else(|| windows_impl::password(window))
}

/// Whether the other end of this pipe is a program of the same user, and no less trusted than
/// programs usually are: anybody on this computer can make a pipe of any name.
#[cfg(windows)]
pub fn is_served_by_us(pipe: &std::fs::File) -> bool {
    windows_impl::is_served_by_us(pipe)
}

#[cfg(windows)]
mod windows_impl {
    use std::ffi::c_void;

    use windows::Security::Credentials::UI::{UserConsentVerificationResult as Said, UserConsentVerifier};
    use windows::Win32::System::WinRT::{IUserConsentVerifierInterop, RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCOUNT_RESTRICTION, ERROR_CANCELLED, ERROR_LOGON_FAILURE, ERROR_SUCCESS, GetLastError, HANDLE,
    };
    use windows_sys::Win32::Security::Credentials::{
        CRED_PACK_PROTECTED_CREDENTIALS, CREDUI_INFOW, CREDUIWIN_ENUMERATE_CURRENT_USER, CredUIPromptForWindowsCredentialsW,
        CredUnPackAuthenticationBufferW,
    };
    use windows_sys::Win32::Security::{
        EqualSid, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT,
        LogonUserW, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenIntegrityLevel, TokenUser,
    };
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
    use zeroize::Zeroizing;

    use super::Verified;

    const WHY: &str = "Oxide wants to show your passwords.";

    /// `None`: it isn't set up here.
    pub fn hello(window: isize) -> Option<Verified> {
        // SAFETY: this thread waits for nothing else, and undoes it if it did it.
        let began = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
        let ask = || -> windows::core::Result<Said> {
            let by = windows::core::factory::<UserConsentVerifier, IUserConsentVerifierInterop>()?;
            let window = windows::Win32::Foundation::HWND(window as *mut c_void);
            // SAFETY: the window is this process's; if it has gone the call fails.
            let op: windows_future::IAsyncOperation<Said> =
                unsafe { by.RequestVerificationForWindowAsync(window, &windows::core::HSTRING::from(WHY)) }?;
            op.join()
        };
        let said = ask();
        if began {
            // SAFETY: see above.
            unsafe { RoUninitialize() };
        }
        match said {
            Ok(Said::Verified) => Some(Verified::Yes),
            Ok(Said::DeviceNotPresent | Said::NotConfiguredForUser | Said::DisabledByPolicy) | Err(_) => None,
            Ok(_) => Some(Verified::No),
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// Asks for the password in Windows' own window, and has Windows check it.
    pub fn password(window: isize) -> Verified {
        let (caption, why) = (wide("Oxide"), wide(WHY));
        let mut before = 0;
        for _ in 0..3 {
            let info = CREDUI_INFOW {
                cbSize: size_of::<CREDUI_INFOW>() as u32,
                hwndParent: window as _,
                pszMessageText: why.as_ptr(),
                pszCaptionText: caption.as_ptr(),
                hbmBanner: std::ptr::null_mut(),
            };
            let (mut package, mut out, mut size) = (0u32, std::ptr::null_mut::<c_void>(), 0u32);
            // SAFETY: the texts end with zeros and outlive the call; what comes out is copied,
            // wiped and freed below.
            let packed = unsafe {
                let said = CredUIPromptForWindowsCredentialsW(
                    &info,
                    before,
                    &mut package,
                    std::ptr::null(),
                    0,
                    &mut out,
                    &mut size,
                    std::ptr::null_mut(),
                    CREDUIWIN_ENUMERATE_CURRENT_USER,
                );
                match said {
                    ERROR_SUCCESS if !out.is_null() => {}
                    ERROR_CANCELLED => return Verified::No,
                    _ => return Verified::CantAsk,
                }
                let there = std::slice::from_raw_parts_mut(out.cast::<u8>(), size as usize);
                let copy = Zeroizing::new(there.to_vec());
                zeroize::Zeroize::zeroize(there);
                CoTaskMemFree(out);
                copy
            };
            match try_password(&packed) {
                Ok(()) => return Verified::Yes,
                Err(e) => before = if e == 0 { ERROR_LOGON_FAILURE } else { e },
            }
        }
        Verified::No
    }

    /// Whether these are the name and password of the user this runs as (`Err`: what Windows
    /// says).
    fn try_password(packed: &[u8]) -> Result<(), u32> {
        let [mut user, mut domain, mut password] = [const { Vec::new() }; 3].map(|_: Vec<u16>| Zeroizing::new(vec![0u16; 1024]));
        let [mut nu, mut nd, mut np] = [1024u32; 3];
        // SAFETY: each buffer is as long as its number says.
        let good = unsafe {
            CredUnPackAuthenticationBufferW(
                CRED_PACK_PROTECTED_CREDENTIALS,
                packed.as_ptr().cast(),
                packed.len() as u32,
                user.as_mut_ptr(),
                &mut nu,
                domain.as_mut_ptr(),
                &mut nd,
                password.as_mut_ptr(),
                &mut np,
            )
        };
        if good == 0 {
            // SAFETY: asks for a number.
            return Err(unsafe { GetLastError() });
        }
        // `DOMAIN\user` comes as one.
        if let Some(at) = user.iter().position(|c| *c == u16::from(b'\\')) {
            let (d, u) = (user[..at].to_vec(), user[at + 1..].to_vec());
            *domain = d.into_iter().chain([0]).collect();
            *user = u;
        }
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: the texts end with zeros (the buffers were zeros before), and the token is
        // closed once it was compared.
        unsafe {
            let d = if domain.first().is_none_or(|c| *c == 0) { std::ptr::null() } else { domain.as_ptr() };
            if LogonUserW(user.as_ptr(), d, password.as_ptr(), LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT, &mut token) == 0 {
                let e = GetLastError();
                // An account without a password can't sign in this way, which is how it is known
                // to have none. There is nothing to ask for then.
                let none = e == ERROR_ACCOUNT_RESTRICTION && password[0] == 0 && is_own_name(&user);
                return if none { Ok(()) } else { Err(e) };
            }
            let mut own: HANDLE = std::ptr::null_mut();
            let same = OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut own) != 0 && same_user(token, own);
            if !own.is_null() {
                CloseHandle(own);
            }
            CloseHandle(token);
            if same { Ok(()) } else { Err(ERROR_LOGON_FAILURE) }
        }
    }

    fn is_own_name(user: &[u16]) -> bool {
        let name = String::from_utf16_lossy(user.split(|c| *c == 0).next().unwrap_or_default());
        std::env::var("USERNAME").is_ok_and(|own| own.eq_ignore_ascii_case(&name))
    }

    /// The user of a token. (Of `u64`s, so that it lies where it has to.)
    fn user_of(token: HANDLE) -> Option<Vec<u64>> {
        let mut b = vec![0u64; 64];
        let mut n = 0;
        // SAFETY: the buffer is as long as is said.
        let good = unsafe { GetTokenInformation(token, TokenUser, b.as_mut_ptr().cast(), (b.len() * 8) as u32, &mut n) };
        (good != 0).then_some(b)
    }

    pub fn is_served_by_us(pipe: &std::fs::File) -> bool {
        use std::os::windows::io::AsRawHandle;
        const MEDIUM: u32 = 0x2000;
        let mut pid = 0;
        // SAFETY: the pipe is open for as long as this takes; what is opened here is closed here.
        unsafe {
            if GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) == 0 {
                return false;
            }
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return false;
            }
            let (mut theirs, mut own): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
            let open = OpenProcessToken(process, TOKEN_QUERY, &mut theirs) != 0
                && OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut own) != 0;
            let good = open && same_user(theirs, own) && trust_of(theirs).is_some_and(|t| t >= MEDIUM);
            for h in [theirs, own, process] {
                if !h.is_null() {
                    CloseHandle(h);
                }
            }
            good
        }
    }

    /// The integrity level of a token.
    fn trust_of(token: HANDLE) -> Option<u32> {
        let mut b = [0u64; 32];
        let mut n = 0;
        // SAFETY: the buffer is as long as is said, and Windows puts a `TOKEN_MANDATORY_LABEL` at
        // its start, whose SID is in the same buffer and has at least one part.
        unsafe {
            if GetTokenInformation(token, TokenIntegrityLevel, b.as_mut_ptr().cast(), size_of_val(&b) as u32, &mut n) == 0 {
                return None;
            }
            let sid = (*b.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
            let last = (*GetSidSubAuthorityCount(sid)).checked_sub(1)?;
            Some(*GetSidSubAuthority(sid, last.into()))
        }
    }

    fn same_user(a: HANDLE, b: HANDLE) -> bool {
        let (Some(a), Some(b)) = (user_of(a), user_of(b)) else { return false };
        // SAFETY: Windows has put a `TOKEN_USER` at the start of each, whose SID is in the same
        // buffer.
        unsafe { EqualSid((*a.as_ptr().cast::<TOKEN_USER>()).User.Sid, (*b.as_ptr().cast::<TOKEN_USER>()).User.Sid) != 0 }
    }
}
