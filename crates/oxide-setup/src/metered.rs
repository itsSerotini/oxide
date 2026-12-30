//! Whether the connection to the internet costs by use, as Windows knows it: a phone's, or one
//! the user marked so in Windows' settings.

/// `false` as well if Windows doesn't say. Asks another process: not for the window's thread.
#[cfg(windows)]
pub fn now() -> bool {
    use windows::Win32::Networking::NetworkListManager::{
        INetworkCostManager, NLM_CONNECTION_COST_FIXED, NLM_CONNECTION_COST_OVERDATALIMIT, NLM_CONNECTION_COST_ROAMING,
        NLM_CONNECTION_COST_VARIABLE, NetworkListManager,
    };
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
    // SAFETY: plain COM calls; what is begun is ended, after the object is gone.
    unsafe {
        let begun = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let cost = || -> windows::core::Result<u32> {
            let m: INetworkCostManager = CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL)?;
            let mut cost = 0;
            m.GetCost(&mut cost, std::ptr::null())?;
            Ok(cost)
        };
        let cost = cost().unwrap_or(0);
        if begun {
            CoUninitialize();
        }
        let by_use =
            [NLM_CONNECTION_COST_FIXED, NLM_CONNECTION_COST_VARIABLE, NLM_CONNECTION_COST_OVERDATALIMIT, NLM_CONNECTION_COST_ROAMING];
        by_use.iter().any(|c| cost & c.0 as u32 != 0)
    }
}

#[cfg(not(windows))]
pub fn now() -> bool {
    false
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn windows_answers() {
        // (Whatever it says: it differs from computer to computer.)
        let _ = super::now();
    }
}
