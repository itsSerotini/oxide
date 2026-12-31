//! Design tokens: the only place colours, sizes, radii, type and motion are defined.
//! Widgets read from [`Theme`]; a literal hex value or pixel size inside a widget is a bug.

use oxide_gfx::{Color, FontRole, TextStyle};

use crate::motion::CubicBezier;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

/// Neutral surface ramp plus a single accent.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    /// Behind the web content: default page background for internal pages.
    pub bg_canvas: Color,
    /// Window chrome: sidebar and compact top bar share it so they read as one band.
    pub bg_sidebar: Color,
    /// Inputs, essentials tiles, cards.
    pub bg_surface: Color,
    /// Active tab, floating overlays.
    pub bg_elevated: Color,
    /// Neutral hover fill for rows that sit directly on the sidebar.
    pub bg_hover: Color,

    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_tertiary: Color,

    /// 1px hairline.
    pub border: Color,
    /// Hairline on elevated or focused surfaces.
    pub border_strong: Color,

    /// Oxidised copper. Focus rings, primary actions and progress only.
    pub accent: Color,
    pub on_accent: Color,

    /// Destructive affordances (caption close hover).
    pub danger: Color,
    pub on_danger: Color,

    /// Dims the window behind the command palette.
    pub scrim: Color,
    /// Floating overlays only.
    pub shadow: Color,

    /// Muted tints for generated favicon monograms. Desaturated on purpose.
    pub monogram: [Color; 6],
}

pub const ACCENT_COPPER: Color = Color::hex(0xD96B43);

impl Palette {
    pub const DARK: Palette = Palette {
        bg_canvas: Color::hex(0x18181B),
        bg_sidebar: Color::hex(0x101012),
        bg_surface: Color::hex(0x1A1A1D),
        bg_elevated: Color::hex(0x232327),
        bg_hover: Color::hex(0x1A1A1D),
        text_primary: Color::hex(0xEDEDEF),
        text_secondary: Color::hex(0xA1A1A9),
        text_tertiary: Color::hex(0x6B6B73),
        border: Color::rgba(1.0, 1.0, 1.0, 0.08),
        border_strong: Color::rgba(1.0, 1.0, 1.0, 0.12),
        accent: ACCENT_COPPER,
        on_accent: Color::hex(0x1A0E09),
        danger: Color::hex(0xC42B1C),
        on_danger: Color::hex(0xFFFFFF),
        scrim: Color::rgba(0.0, 0.0, 0.0, 0.45),
        shadow: Color::rgba(0.0, 0.0, 0.0, 0.55),
        monogram: [
            Color::hex(0x8A9AB0),
            Color::hex(0x8FA894),
            Color::hex(0xB3A07D),
            Color::hex(0xB8897A),
            Color::hex(0x9C8CA6),
            Color::hex(0x7FA3A2),
        ],
    };

    pub const LIGHT: Palette = Palette {
        bg_canvas: Color::hex(0xFFFFFF),
        bg_sidebar: Color::hex(0xEDEDEF),
        bg_surface: Color::hex(0xF6F6F7),
        bg_elevated: Color::hex(0xFFFFFF),
        bg_hover: Color::hex(0xE4E4E7),
        text_primary: Color::hex(0x1B1B1F),
        text_secondary: Color::hex(0x5D5D66),
        text_tertiary: Color::hex(0x8E8E96),
        border: Color::rgba(0.0, 0.0, 0.0, 0.08),
        border_strong: Color::rgba(0.0, 0.0, 0.0, 0.12),
        accent: Color::hex(0xC85A33),
        on_accent: Color::hex(0xFFFFFF),
        danger: Color::hex(0xC42B1C),
        on_danger: Color::hex(0xFFFFFF),
        scrim: Color::rgba(0.0, 0.0, 0.0, 0.16),
        shadow: Color::rgba(0.0, 0.0, 0.0, 0.18),
        monogram: [
            Color::hex(0x5B6B82),
            Color::hex(0x5E7A64),
            Color::hex(0x8A7550),
            Color::hex(0x91604F),
            Color::hex(0x705F7C),
            Color::hex(0x4F7675),
        ],
    };
}

/// 4px grid. Every spacing, size and offset in the chrome comes from here.
#[derive(Debug, Clone, Copy)]
pub struct Spacing {
    pub s1: f32,
    pub s2: f32,
    pub s3: f32,
    pub s4: f32,
    pub s5: f32,
    pub s6: f32,
    pub s8: f32,
    pub s10: f32,
    pub s12: f32,
}

impl Spacing {
    pub const GRID: f32 = 4.0;

    pub const DEFAULT: Spacing = Spacing { s1: 4.0, s2: 8.0, s3: 12.0, s4: 16.0, s5: 20.0, s6: 24.0, s8: 32.0, s10: 40.0, s12: 48.0 };

    /// Snaps a free value (e.g. a dragged sidebar width) onto the grid.
    pub fn snap(v: f32) -> f32 {
        (v / Self::GRID).round() * Self::GRID
    }
}

/// Fixed component dimensions, all multiples of 4.
#[derive(Debug, Clone, Copy)]
pub struct Sizes {
    pub titlebar: f32,
    pub tab: f32,
    pub group_header: f32,
    pub omnibox: f32,
    pub icon_button: f32,
    pub essential: f32,
    pub sidebar_default: f32,
    pub sidebar_min: f32,
    pub sidebar_max: f32,
    pub sidebar_footer: f32,
    pub caption_button: f32,
    pub viewport_inset: f32,
    pub palette_width: f32,
    pub palette_input: f32,
    pub palette_row: f32,
    pub palette_max_rows: usize,
    pub palette_top: f32,
    pub progress: f32,
    pub focus_ring: f32,
    pub hairline: f32,
    pub fade_mask: f32,
    pub tree_indent: f32,
    pub resize_grip: f32,
    /// Invisible window-edge resize zone of a borderless window.
    pub window_edge: f32,
}

impl Sizes {
    pub const DEFAULT: Sizes = Sizes {
        titlebar: 40.0,
        tab: 32.0,
        group_header: 28.0,
        omnibox: 36.0,
        icon_button: 28.0,
        essential: 44.0,
        sidebar_default: 248.0,
        sidebar_min: 200.0,
        sidebar_max: 400.0,
        sidebar_footer: 44.0,
        caption_button: 48.0,
        viewport_inset: 4.0,
        palette_width: 640.0,
        palette_input: 52.0,
        palette_row: 36.0,
        palette_max_rows: 9,
        palette_top: 0.18,
        progress: 2.0,
        focus_ring: 2.0,
        hairline: 1.0,
        fade_mask: 24.0,
        tree_indent: 12.0,
        resize_grip: 4.0,
        window_edge: 8.0,
    };
}

#[derive(Debug, Clone, Copy)]
pub struct Radii {
    pub xs: f32,
    pub sm: f32,
    pub md: f32,
    pub lg: f32,
    pub full: f32,
}

impl Radii {
    pub const DEFAULT: Radii = Radii { xs: 4.0, sm: 6.0, md: 8.0, lg: 12.0, full: 999.0 };
}

/// The type scale. Chrome uses 13/12/11 only; larger sizes are for internal pages.
#[derive(Debug, Clone, Copy)]
pub struct Typography {
    /// 13px medium: tab titles, primary controls.
    pub title: TextStyle,
    /// 13px regular: body copy in chrome.
    pub body: TextStyle,
    /// 12px regular: secondary metadata.
    pub meta: TextStyle,
    /// 12px mono: URLs.
    pub url: TextStyle,
    /// 11px semibold, uppercase, tracked: workspace and section headers.
    pub label: TextStyle,
    /// 11px mono: perf badges, shortcuts.
    pub badge: TextStyle,
    /// 15px: command palette input.
    pub input: TextStyle,
    /// 20px semibold: internal page section headings.
    pub heading: TextStyle,
    /// 28px semibold: internal page titles.
    pub display: TextStyle,
}

const fn style(size: f32, line_height: f32, weight: u16, role: FontRole, tracking: f32) -> TextStyle {
    TextStyle { size, line_height, weight, role, tracking, wrap: None, italic: false, features: 0 }
}

impl Typography {
    pub const DEFAULT: Typography = Typography {
        title: style(13.0, 16.0, 500, FontRole::Ui, 0.0),
        body: style(13.0, 20.0, 400, FontRole::Ui, 0.0),
        meta: style(12.0, 16.0, 400, FontRole::Ui, 0.0),
        url: style(12.0, 16.0, 400, FontRole::Mono, 0.0),
        label: style(11.0, 16.0, 600, FontRole::Ui, 0.06),
        badge: style(11.0, 16.0, 400, FontRole::Mono, 0.0),
        input: style(15.0, 20.0, 400, FontRole::Ui, 0.0),
        heading: style(20.0, 28.0, 600, FontRole::Ui, -0.01),
        display: style(28.0, 36.0, 600, FontRole::Ui, -0.02),
    };
}

#[derive(Debug, Clone, Copy)]
pub struct Iconography {
    pub size: f32,
    pub small: f32,
    pub stroke: f32,
    pub rest_opacity: f32,
    pub hover_opacity: f32,
}

impl Iconography {
    pub const DEFAULT: Iconography = Iconography { size: 16.0, small: 12.0, stroke: 1.5, rest_opacity: 0.7, hover_opacity: 1.0 };
}

/// Interaction state deltas, applied uniformly by every widget.
#[derive(Debug, Clone, Copy)]
pub struct States {
    /// Luminance shift on hover (+4%).
    pub hover: f32,
    /// Luminance shift while pressed (−2%).
    pub pressed: f32,
    /// Micro-scale while pressed.
    pub pressed_scale: f32,
    /// Opacity of hibernated tabs and disabled controls.
    pub dimmed: f32,
}

impl States {
    pub const DEFAULT: States = States { hover: 0.04, pressed: -0.02, pressed_scale: 0.98, dimmed: 0.45 };
}

#[derive(Debug, Clone, Copy)]
pub struct Motion {
    pub curve: CubicBezier,
    /// Hover and press feedback.
    pub fast: f32,
    /// Overlays: palette entrance, menus.
    pub base: f32,
    /// Layout changes: sidebar collapse, zen mode, split view.
    pub slow: f32,
    /// Smooth scrolling.
    pub scroll: f32,
    /// Caret blink half-period.
    pub caret_blink: f32,
}

impl Motion {
    pub const DEFAULT: Motion =
        Motion { curve: CubicBezier::EASE_OUT_EXPO_LIKE, fast: 0.120, base: 0.160, slow: 0.180, scroll: 0.180, caret_blink: 0.530 };
}

/// Every token for one appearance.
#[derive(Debug, Clone, Copy)]
pub struct DesignTokens {
    pub palette: Palette,
    pub space: Spacing,
    pub size: Sizes,
    pub radius: Radii,
    pub type_: Typography,
    pub icon: Iconography,
    pub state: States,
    pub motion: Motion,
}

/// The active appearance. Cheap to copy; widgets take `&Theme`.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub mode: ThemeMode,
    pub tokens: DesignTokens,
}

impl Theme {
    pub fn new(mode: ThemeMode) -> Self {
        let palette = match mode {
            ThemeMode::Dark => Palette::DARK,
            ThemeMode::Light => Palette::LIGHT,
        };
        Theme {
            mode,
            tokens: DesignTokens {
                palette,
                space: Spacing::DEFAULT,
                size: Sizes::DEFAULT,
                radius: Radii::DEFAULT,
                type_: Typography::DEFAULT,
                icon: Iconography::DEFAULT,
                state: States::DEFAULT,
                motion: Motion::DEFAULT,
            },
        }
    }

    pub fn p(&self) -> &Palette {
        &self.tokens.palette
    }

    /// Hover/pressed fill derived from the surface a control sits on.
    pub fn interactive_fill(&self, base: Color, hover: f32, pressed: f32) -> Color {
        let s = &self.tokens.state;
        // In light mode "lighter" reads as recessed, so hover darkens instead.
        let dir = if self.mode == ThemeMode::Dark { 1.0 } else { -1.0 };
        base.shade(dir * s.hover * hover).shade(dir * s.pressed * pressed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on_grid(v: f32) -> bool {
        (v / Spacing::GRID).fract() == 0.0
    }

    #[test]
    fn component_sizes_sit_on_the_4px_grid() {
        let s = Sizes::DEFAULT;
        for v in [
            s.titlebar,
            s.tab,
            s.group_header,
            s.omnibox,
            s.icon_button,
            s.essential,
            s.sidebar_default,
            s.sidebar_min,
            s.sidebar_max,
            s.sidebar_footer,
            s.caption_button,
            s.viewport_inset,
            s.palette_width,
            s.palette_input,
            s.palette_row,
            s.fade_mask,
            s.tree_indent,
            s.resize_grip,
        ] {
            assert!(on_grid(v), "{v} is off the 4px grid");
        }
        let sp = Spacing::DEFAULT;
        for v in [sp.s1, sp.s2, sp.s3, sp.s4, sp.s5, sp.s6, sp.s8, sp.s10, sp.s12] {
            assert!(on_grid(v));
        }
    }

    #[test]
    fn line_heights_sit_on_the_grid() {
        let t = Typography::DEFAULT;
        for s in [t.title, t.body, t.meta, t.url, t.label, t.badge, t.input, t.heading, t.display] {
            assert!(on_grid(s.line_height), "line height {} off grid", s.line_height);
        }
    }

    #[test]
    fn snap() {
        assert_eq!(Spacing::snap(249.0), 248.0);
        assert_eq!(Spacing::snap(250.5), 252.0);
    }
}
