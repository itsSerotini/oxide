//! Oxide's colours and measures, for the setup program. The browser's design tokens
//! (`oxide-ui/src/tokens.rs`) are where they come from; a test there compares them. They
//! aren't taken from that crate, as it brings the whole browser along.

use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor,
    SYS_COLOR_INDEX,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SystemParametersInfoW};
use windows::core::{PCWSTR, w};

/// `0xRRGGBB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    pub dark: bool,
    pub canvas: u32,
    pub surface: u32,
    pub hover: u32,
    pub text: u32,
    pub text_2: u32,
    /// The line around things, already mixed with the canvas.
    pub line: u32,
    pub accent: u32,
    pub on_accent: u32,
}

/// The parts of [`Look`] that the browser has, too: for its test.
pub const DARK: Look = Look {
    dark: true,
    canvas: 0x18181B,
    surface: 0x1A1A1D,
    hover: 0x232327,
    text: 0xEDEDEF,
    text_2: 0xA1A1A9,
    line: 0x434345,
    accent: 0xD96B43,
    on_accent: 0x1A0E09,
};
pub const LIGHT: Look = Look {
    dark: false,
    canvas: 0xFFFFFF,
    surface: 0xF6F6F7,
    hover: 0xE4E4E7,
    text: 0x1B1B1F,
    text_2: 0x5D5D66,
    line: 0xC9C9CC,
    accent: 0xC85A33,
    on_accent: 0xFFFFFF,
};

pub const PAD: f32 = 32.0;
pub const GAP: f32 = 12.0;
pub const RADIUS: f32 = 8.0;
pub const RADIUS_SMALL: f32 = 4.0;
pub const BUTTON: f32 = 32.0;
pub const TICK: f32 = 16.0;
/// Size, line height and weight.
pub type Type = (f32, f32, i32);
pub const DISPLAY: Type = (28.0, 36.0, 600);
pub const TITLE: Type = (13.0, 16.0, 500);
pub const BODY: Type = (13.0, 20.0, 400);
pub const META: Type = (12.0, 16.0, 400);

fn dword(key: PCWSTR, name: PCWSTR) -> Option<u32> {
    let (mut v, mut len) = (0u32, 4u32);
    // SAFETY: `v` has the size it is given.
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_REG_DWORD, None, Some((&raw mut v).cast()), Some(&mut len)) };
    r.is_ok().then_some(v)
}

/// How much larger the user has text made, for all programs: 1 to 2.25.
pub fn text_scale() -> f32 {
    let percent = dword(w!(r"Software\Microsoft\Accessibility"), w!("TextScaleFactor")).unwrap_or(100);
    percent.clamp(100, 225) as f32 / 100.0
}

/// As Windows is: dark, light, or in the colours of a contrast theme.
pub fn now() -> Look {
    match std::env::var("OXIDE_SETUP_LOOK").as_deref() {
        Ok("dark") => return DARK,
        Ok("light") => return LIGHT,
        _ => {}
    }
    let mut c = HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    // SAFETY: the structure has the size it says.
    let known = unsafe { SystemParametersInfoW(SPI_GETHIGHCONTRAST, c.cbSize, Some((&raw mut c).cast()), Default::default()) };
    if known.is_ok() && c.dwFlags.contains(HCF_HIGHCONTRASTON) {
        // SAFETY: a plain call. (It says BGR.)
        let of = |i: SYS_COLOR_INDEX| unsafe { GetSysColor(i) }.swap_bytes() >> 8;
        let canvas = of(COLOR_WINDOW);
        return Look {
            dark: canvas & 0xFF < 0x80,
            canvas,
            surface: of(COLOR_BTNFACE),
            hover: of(COLOR_BTNFACE),
            text: of(COLOR_WINDOWTEXT),
            text_2: if of(COLOR_GRAYTEXT) == canvas { of(COLOR_BTNTEXT) } else { of(COLOR_WINDOWTEXT) },
            line: of(COLOR_WINDOWTEXT),
            accent: of(COLOR_HIGHLIGHT),
            on_accent: of(COLOR_HIGHLIGHTTEXT),
        };
    }
    let light = dword(w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"), w!("AppsUseLightTheme")).unwrap_or(1);
    if light == 0 { DARK } else { LIGHT }
}
