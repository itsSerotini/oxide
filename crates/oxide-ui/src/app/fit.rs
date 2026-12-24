//! Where a new window goes: the system chooses the place, and here it is made to fit on the
//! screen, beside the taskbar. (Its last row has buttons that would lie behind that.)

use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::window::Window;

/// A place on the screen: left, top, width, height.
type Area = (i32, i32, i32, i32);

/// `window` as it fits into `free`: smaller only if it has to be.
fn fit(window: Area, free: Area) -> Area {
    let (w, h) = (window.2.min(free.2), window.3.min(free.3));
    let along = |at: i32, len: i32, from: i32, room: i32| at.min(from + room - len).max(from);
    (along(window.0, w, free.0, free.2), along(window.1, h, free.1, free.3), w, h)
}

/// Moves a window that isn't shown yet to where all of it can be seen.
pub(super) fn onto_screen(window: &Window) {
    let (Some(free), Ok(at)) = (free_area(window), window.outer_position()) else { return };
    let (outer, inner) = (window.outer_size(), window.inner_size());
    let now = (at.x, at.y, outer.width as i32, outer.height as i32);
    let to = fit(now, free);
    if (to.2, to.3) != (now.2, now.3) {
        // (What is around the content stays as it is.)
        let less = |inner: u32, was: i32, is: i32| inner.saturating_sub((was - is) as u32);
        let _ = window.request_inner_size(PhysicalSize::new(less(inner.width, now.2, to.2), less(inner.height, now.3, to.3)));
    }
    if (to.0, to.1) != (now.0, now.1) {
        window.set_outer_position(PhysicalPosition::new(to.0, to.1));
    }
}

/// The screen a window is on, without the taskbar.
#[cfg(windows)]
fn free_area(window: &Window) -> Option<Area> {
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::Win32(h) = window.window_handle().ok()?.as_raw() else { return None };
    // SAFETY: the window is there, and `info` says how large it is.
    unsafe {
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        let monitor = MonitorFromWindow(h.hwnd.get() as _, MONITOR_DEFAULTTONEAREST);
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return None;
        }
        let r = info.rcWork;
        Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
    }
}

/// Elsewhere the system sees to that.
#[cfg(not(windows))]
fn free_area(_: &Window) -> Option<Area> {
    None
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn a_window_fits_on_the_screen() {
        let free = (0, 0, 1920, 1040);
        assert_eq!(fit((130, 130, 1360, 860), free), (130, 130, 1360, 860), "one that fits stays");
        assert_eq!(fit((130, 300, 1360, 860), free), (130, 180, 1360, 860), "one that is too low goes up");
        assert_eq!(fit((130, 130, 1360, 860), (0, 0, 1520, 775)), (130, 0, 1360, 775));
        assert_eq!(fit((130, 130, 1360, 860), (0, 0, 1280, 672)), (0, 0, 1280, 672), "a small laptop");
        // A second screen on the left, and a taskbar at the top.
        assert_eq!(fit((-1900, 10, 1360, 860), (-1920, 48, 1920, 1032)), (-1900, 48, 1360, 860));
    }
}
