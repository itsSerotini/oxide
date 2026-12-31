//! A small, uniform stroke icon set drawn on a 24-unit grid with round caps, rendered as
//! SDF capsules at the theme's stroke width. One style, no fills, no emoji.

use oxide_gfx::{Color, Point, Quad, Rect};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Icon {
    ArrowLeft,
    ArrowRight,
    RotateCw,
    PanelLeft,
    Plus,
    X,
    Search,
    Lock,
    LockOpen,
    Globe,
    Star,
    Columns,
    Settings,
    Sun,
    Moon,
    Volume,
    VolumeOff,
    More,
    Layers,
    ChevronRight,
    ChevronDown,
    History,
    Bookmark,
    Maximize,
    Copy,
    Download,
    Folder,
    Shield,
    Command,
    CornerDownLeft,
    Check,
    Trash,
    Code,
    Crosshair,
    Home,
    Minus,
    ChevronUp,
    Pin,
    Eye,
    EyeOff,
    Key,
    Bell,
    Info,
    WinMinimize,
    WinMaximize,
    WinRestore,
    WinClose,
}

impl Icon {
    pub const ALL: &[Icon] = &[
        Icon::ArrowLeft,
        Icon::ArrowRight,
        Icon::RotateCw,
        Icon::PanelLeft,
        Icon::Plus,
        Icon::X,
        Icon::Search,
        Icon::Lock,
        Icon::LockOpen,
        Icon::Globe,
        Icon::Star,
        Icon::Columns,
        Icon::Settings,
        Icon::Sun,
        Icon::Moon,
        Icon::Volume,
        Icon::VolumeOff,
        Icon::More,
        Icon::Layers,
        Icon::ChevronRight,
        Icon::ChevronDown,
        Icon::History,
        Icon::Bookmark,
        Icon::Maximize,
        Icon::Copy,
        Icon::Download,
        Icon::Folder,
        Icon::Shield,
        Icon::Command,
        Icon::CornerDownLeft,
        Icon::Check,
        Icon::Trash,
        Icon::Code,
        Icon::Crosshair,
        Icon::Home,
        Icon::Minus,
        Icon::ChevronUp,
        Icon::Pin,
        Icon::Eye,
        Icon::EyeOff,
        Icon::Key,
        Icon::Bell,
        Icon::Info,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Icon::ArrowLeft => "arrow-left",
            Icon::ArrowRight => "arrow-right",
            Icon::RotateCw => "rotate-cw",
            Icon::PanelLeft => "panel-left",
            Icon::Plus => "plus",
            Icon::X => "x",
            Icon::Search => "search",
            Icon::Lock => "lock",
            Icon::LockOpen => "lock-open",
            Icon::Globe => "globe",
            Icon::Star => "star",
            Icon::Columns => "columns",
            Icon::Settings => "settings",
            Icon::Sun => "sun",
            Icon::Moon => "moon",
            Icon::Volume => "volume",
            Icon::VolumeOff => "volume-off",
            Icon::More => "more",
            Icon::Layers => "layers",
            Icon::ChevronRight => "chevron-right",
            Icon::ChevronDown => "chevron-down",
            Icon::History => "history",
            Icon::Bookmark => "bookmark",
            Icon::Maximize => "maximize",
            Icon::Copy => "copy",
            Icon::Download => "download",
            Icon::Folder => "folder",
            Icon::Shield => "shield",
            Icon::Command => "command",
            Icon::Check => "check",
            Icon::Trash => "trash",
            Icon::Code => "code",
            Icon::Crosshair => "crosshair",
            Icon::Home => "home",
            Icon::Minus => "minus",
            Icon::ChevronUp => "chevron-up",
            Icon::Pin => "pin",
            Icon::Eye => "eye",
            Icon::EyeOff => "eye-off",
            Icon::Key => "key",
            Icon::Bell => "bell",
            Icon::Info => "info",
            Icon::CornerDownLeft => "corner-down-left",
            Icon::WinMinimize => "win-minimize",
            Icon::WinMaximize => "win-maximize",
            Icon::WinRestore => "win-restore",
            Icon::WinClose => "win-close",
        }
    }

    /// Caption-button glyphs use a hairline stroke, like the native ones.
    pub fn is_caption(self) -> bool {
        matches!(self, Icon::WinMinimize | Icon::WinMaximize | Icon::WinRestore | Icon::WinClose)
    }
}

/// Collects strokes in 24-unit icon space.
struct Pen {
    segs: Vec<(Point, Point)>,
}

impl Pen {
    fn line(&mut self, pts: &[(f32, f32)]) {
        for w in pts.windows(2) {
            self.segs.push((Point::new(w[0].0, w[0].1), Point::new(w[1].0, w[1].1)));
        }
    }

    fn closed(&mut self, pts: &[(f32, f32)]) {
        self.line(pts);
        if let (Some(a), Some(b)) = (pts.last(), pts.first()) {
            self.line(&[*a, *b]);
        }
    }

    fn dot(&mut self, x: f32, y: f32) {
        self.segs.push((Point::new(x, y), Point::new(x, y)));
    }

    /// Elliptical arc; angles in degrees, y down (positive = clockwise on screen).
    fn ellipse_arc(&mut self, cx: f32, cy: f32, rx: f32, ry: f32, a0: f32, a1: f32) {
        let span = (a1 - a0).abs();
        let n = ((span / 15.0).ceil() as usize).max(2);
        let mut prev = None;
        for i in 0..=n {
            let a = (a0 + (a1 - a0) * i as f32 / n as f32).to_radians();
            let p = Point::new(cx + rx * a.cos(), cy + ry * a.sin());
            if let Some(q) = prev {
                self.segs.push((q, p));
            }
            prev = Some(p);
        }
    }

    fn arc(&mut self, cx: f32, cy: f32, r: f32, a0: f32, a1: f32) {
        self.ellipse_arc(cx, cy, r, r, a0, a1);
    }

    fn circle(&mut self, cx: f32, cy: f32, r: f32) {
        self.arc(cx, cy, r, 0.0, 360.0);
    }

    fn rrect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) {
        self.line(&[(x0 + r, y0), (x1 - r, y0)]);
        self.arc(x1 - r, y0 + r, r, -90.0, 0.0);
        self.line(&[(x1, y0 + r), (x1, y1 - r)]);
        self.arc(x1 - r, y1 - r, r, 0.0, 90.0);
        self.line(&[(x1 - r, y1), (x0 + r, y1)]);
        self.arc(x0 + r, y1 - r, r, 90.0, 180.0);
        self.line(&[(x0, y1 - r), (x0, y0 + r)]);
        self.arc(x0 + r, y0 + r, r, 180.0, 270.0);
    }

    fn rays(&mut self, cx: f32, cy: f32, r0: f32, r1: f32, n: usize, phase: f32) {
        for i in 0..n {
            let a = (phase + 360.0 * i as f32 / n as f32).to_radians();
            self.line(&[(cx + r0 * a.cos(), cy + r0 * a.sin()), (cx + r1 * a.cos(), cy + r1 * a.sin())]);
        }
    }

    fn speaker(&mut self) {
        self.closed(&[(11.0, 5.0), (6.0, 9.0), (3.0, 9.0), (3.0, 15.0), (6.0, 15.0), (11.0, 19.0)]);
    }
}

fn strokes(icon: Icon) -> Vec<(Point, Point)> {
    let mut p = Pen { segs: Vec::with_capacity(48) };
    match icon {
        Icon::ArrowLeft => {
            p.line(&[(19.0, 12.0), (5.0, 12.0)]);
            p.line(&[(12.0, 19.0), (5.0, 12.0), (12.0, 5.0)]);
        }
        Icon::ArrowRight => {
            p.line(&[(5.0, 12.0), (19.0, 12.0)]);
            p.line(&[(12.0, 5.0), (19.0, 12.0), (12.0, 19.0)]);
        }
        Icon::Info => {
            p.circle(12.0, 12.0, 9.0);
            p.line(&[(12.0, 11.0), (12.0, 16.5)]);
            p.line(&[(12.0, 7.5), (12.0, 7.6)]);
        }
        Icon::RotateCw => {
            p.arc(12.0, 12.0, 8.0, -60.0, 240.0);
            p.line(&[(20.5, 3.5), (20.0, 8.6), (15.0, 8.0)]);
        }
        Icon::PanelLeft => {
            p.rrect(3.0, 3.0, 21.0, 21.0, 2.5);
            p.line(&[(9.0, 3.0), (9.0, 21.0)]);
        }
        Icon::Plus => {
            p.line(&[(12.0, 5.0), (12.0, 19.0)]);
            p.line(&[(5.0, 12.0), (19.0, 12.0)]);
        }
        Icon::X => {
            p.line(&[(18.0, 6.0), (6.0, 18.0)]);
            p.line(&[(6.0, 6.0), (18.0, 18.0)]);
        }
        Icon::Search => {
            p.circle(11.0, 11.0, 7.0);
            p.line(&[(16.2, 16.2), (21.0, 21.0)]);
        }
        Icon::Lock => {
            p.rrect(4.0, 11.0, 20.0, 21.0, 2.0);
            p.line(&[(8.0, 11.0), (8.0, 7.0)]);
            p.arc(12.0, 7.0, 4.0, 180.0, 360.0);
            p.line(&[(16.0, 7.0), (16.0, 11.0)]);
        }
        Icon::LockOpen => {
            p.rrect(4.0, 11.0, 20.0, 21.0, 2.0);
            p.line(&[(8.0, 11.0), (8.0, 7.0)]);
            p.arc(12.0, 7.0, 4.0, 180.0, 330.0);
        }
        Icon::Globe => {
            p.circle(12.0, 12.0, 9.0);
            p.line(&[(3.0, 12.0), (21.0, 12.0)]);
            p.ellipse_arc(12.0, 12.0, 4.0, 9.0, 0.0, 360.0);
        }
        Icon::Star => {
            let mut pts = Vec::with_capacity(10);
            for i in 0..10 {
                let r = if i % 2 == 0 { 9.5 } else { 4.2 };
                let a = (-90.0 + 36.0 * i as f32).to_radians();
                pts.push((12.0 + r * a.cos(), 12.6 + r * a.sin()));
            }
            p.closed(&pts);
        }
        Icon::Columns => {
            p.rrect(3.0, 3.0, 21.0, 21.0, 2.5);
            p.line(&[(12.0, 3.0), (12.0, 21.0)]);
        }
        Icon::Settings => {
            p.circle(12.0, 12.0, 3.0);
            p.circle(12.0, 12.0, 7.0);
            p.rays(12.0, 12.0, 7.0, 9.5, 8, 22.5);
        }
        Icon::Sun => {
            p.circle(12.0, 12.0, 4.0);
            p.rays(12.0, 12.0, 7.0, 9.5, 8, 0.0);
        }
        Icon::Moon => {
            p.arc(12.0, 12.0, 8.0, 10.0, 260.0);
            p.arc(17.0, 7.0, 7.0, 204.3, 65.7);
        }
        Icon::Volume => {
            p.speaker();
            p.arc(11.0, 12.0, 4.5, -40.0, 40.0);
            p.arc(11.0, 12.0, 8.5, -45.0, 45.0);
        }
        Icon::VolumeOff => {
            p.speaker();
            p.line(&[(22.0, 9.0), (16.0, 15.0)]);
            p.line(&[(16.0, 9.0), (22.0, 15.0)]);
        }
        Icon::More => {
            p.dot(5.0, 12.0);
            p.dot(12.0, 12.0);
            p.dot(19.0, 12.0);
        }
        Icon::Layers => {
            p.closed(&[(12.0, 3.0), (21.0, 7.5), (12.0, 12.0), (3.0, 7.5)]);
            p.line(&[(3.0, 12.0), (12.0, 16.5), (21.0, 12.0)]);
            p.line(&[(3.0, 16.5), (12.0, 21.0), (21.0, 16.5)]);
        }
        Icon::ChevronRight => p.line(&[(9.0, 6.0), (15.0, 12.0), (9.0, 18.0)]),
        Icon::ChevronUp => p.line(&[(6.0, 15.0), (12.0, 9.0), (18.0, 15.0)]),
        Icon::Minus => p.line(&[(5.0, 12.0), (19.0, 12.0)]),
        Icon::Pin => {
            p.line(&[(8.0, 3.5), (16.0, 3.5)]);
            p.line(&[(9.5, 3.5), (9.5, 10.0), (6.0, 14.5), (18.0, 14.5), (14.5, 10.0), (14.5, 3.5)]);
            p.line(&[(12.0, 14.5), (12.0, 21.0)]);
        }
        Icon::Eye | Icon::EyeOff => {
            // (Two arcs that meet in its corners.)
            p.arc(12.0, 18.0, 11.0, -147.0, -33.0);
            p.arc(12.0, 6.0, 11.0, 33.0, 147.0);
            p.circle(12.0, 12.0, 2.2);
            if icon == Icon::EyeOff {
                p.line(&[(4.0, 3.5), (20.0, 20.5)]);
            }
        }
        Icon::Key => {
            p.circle(8.0, 15.5, 4.5);
            p.line(&[(11.2, 12.3), (20.0, 3.5)]);
            p.line(&[(16.5, 7.0), (19.5, 10.0)]);
        }
        Icon::Bell => {
            p.arc(12.0, 9.0, 6.0, 180.0, 360.0);
            p.line(&[(6.0, 9.0), (6.0, 13.0), (4.0, 17.0), (20.0, 17.0), (18.0, 13.0), (18.0, 9.0)]);
            p.line(&[(10.0, 20.5), (14.0, 20.5)]);
        }
        Icon::Home => {
            p.line(&[(3.0, 11.5), (12.0, 3.5), (21.0, 11.5)]);
            p.line(&[(5.5, 9.5), (5.5, 20.5), (18.5, 20.5), (18.5, 9.5)]);
            p.line(&[(10.0, 20.5), (10.0, 14.5), (14.0, 14.5), (14.0, 20.5)]);
        }
        Icon::ChevronDown => p.line(&[(6.0, 9.0), (12.0, 15.0), (18.0, 9.0)]),
        Icon::Check => p.line(&[(5.0, 12.5), (10.0, 17.5), (19.0, 7.0)]),
        Icon::Trash => {
            p.line(&[(4.0, 7.0), (20.0, 7.0)]);
            p.line(&[(9.0, 7.0), (9.0, 4.0), (15.0, 4.0), (15.0, 7.0)]);
            p.line(&[(6.0, 7.0), (7.0, 20.0), (17.0, 20.0), (18.0, 7.0)]);
            p.line(&[(10.0, 11.0), (10.0, 16.0)]);
            p.line(&[(14.0, 11.0), (14.0, 16.0)]);
        }
        Icon::Code => {
            p.line(&[(8.0, 7.0), (3.0, 12.0), (8.0, 17.0)]);
            p.line(&[(16.0, 7.0), (21.0, 12.0), (16.0, 17.0)]);
            p.line(&[(13.5, 5.0), (10.5, 19.0)]);
        }
        Icon::Crosshair => {
            p.circle(12.0, 12.0, 7.0);
            p.line(&[(12.0, 2.0), (12.0, 7.0)]);
            p.line(&[(12.0, 17.0), (12.0, 22.0)]);
            p.line(&[(2.0, 12.0), (7.0, 12.0)]);
            p.line(&[(17.0, 12.0), (22.0, 12.0)]);
        }
        Icon::History => {
            p.arc(12.0, 12.0, 9.0, -150.0, 180.0);
            p.line(&[(3.0, 6.5), (3.6, 10.5), (7.5, 10.0)]);
            p.line(&[(12.0, 7.0), (12.0, 12.0), (15.5, 14.0)]);
        }
        Icon::Bookmark => p.closed(&[(6.0, 3.0), (18.0, 3.0), (18.0, 21.0), (12.0, 16.5), (6.0, 21.0)]),
        Icon::Maximize => {
            p.line(&[(15.0, 3.0), (21.0, 3.0), (21.0, 9.0)]);
            p.line(&[(9.0, 21.0), (3.0, 21.0), (3.0, 15.0)]);
            p.line(&[(21.0, 15.0), (21.0, 21.0), (15.0, 21.0)]);
            p.line(&[(3.0, 9.0), (3.0, 3.0), (9.0, 3.0)]);
        }
        Icon::Copy => {
            p.rrect(9.0, 9.0, 21.0, 21.0, 2.0);
            p.line(&[(6.0, 15.0), (5.0, 15.0), (3.0, 13.0), (3.0, 5.0), (5.0, 3.0), (13.0, 3.0), (15.0, 5.0), (15.0, 6.0)]);
        }
        Icon::Download => {
            p.line(&[(12.0, 3.5), (12.0, 15.5)]);
            p.line(&[(7.0, 10.5), (12.0, 15.5), (17.0, 10.5)]);
            p.line(&[(4.0, 16.0), (4.0, 20.0), (20.0, 20.0), (20.0, 16.0)]);
        }
        Icon::Folder => p.closed(&[(3.0, 5.0), (9.5, 5.0), (12.0, 8.0), (21.0, 8.0), (21.0, 19.5), (3.0, 19.5)]),
        Icon::Shield => {
            p.closed(&[(12.0, 21.5), (7.0, 18.5), (4.5, 14.0), (4.5, 5.5), (12.0, 2.5), (19.5, 5.5), (19.5, 14.0), (17.0, 18.5)])
        }
        Icon::Command => {
            p.line(&[(9.0, 6.0), (9.0, 18.0)]);
            p.line(&[(15.0, 6.0), (15.0, 18.0)]);
            p.line(&[(6.0, 9.0), (18.0, 9.0)]);
            p.line(&[(6.0, 15.0), (18.0, 15.0)]);
            p.arc(6.0, 6.0, 3.0, 90.0, 360.0);
            p.arc(18.0, 6.0, 3.0, 180.0, 450.0);
            p.arc(18.0, 18.0, 3.0, 270.0, 540.0);
            p.arc(6.0, 18.0, 3.0, 0.0, 270.0);
        }
        Icon::CornerDownLeft => {
            p.line(&[(20.0, 4.0), (20.0, 11.0), (17.0, 14.0), (4.0, 14.0)]);
            p.line(&[(9.0, 9.0), (4.0, 14.0), (9.0, 19.0)]);
        }
        Icon::WinMinimize => p.line(&[(6.5, 12.0), (17.5, 12.0)]),
        Icon::WinMaximize => p.rrect(6.5, 6.5, 17.5, 17.5, 1.0),
        Icon::WinRestore => {
            p.rrect(6.5, 9.0, 15.0, 17.5, 1.0);
            p.line(&[(9.0, 6.5), (16.5, 6.5), (17.5, 7.5), (17.5, 15.0)]);
        }
        Icon::WinClose => {
            p.line(&[(7.0, 7.0), (17.0, 17.0)]);
            p.line(&[(17.0, 7.0), (7.0, 17.0)]);
        }
    }
    p.segs
}

/// Appends the icon's strokes, fitted into `rect`, to `out`.
///
/// `color` should be opaque (pre-flattened against the background) so overlapping
/// segment ends do not darken.
pub fn draw(out: &mut Vec<Quad>, icon: Icon, rect: Rect, stroke: f32, color: Color, clip: Rect) {
    let s = rect.w.min(rect.h) / 24.0;
    let ox = rect.x + (rect.w - 24.0 * s) * 0.5;
    let oy = rect.y + (rect.h - 24.0 * s) * 0.5;
    let map = |p: Point| Point::new(ox + p.x * s, oy + p.y * s);
    let width = if icon == Icon::More { stroke * 1.6 } else { stroke };
    // Geometry is built once per icon and reused every frame.
    thread_local! {
        static CACHE: std::cell::RefCell<std::collections::HashMap<Icon, Vec<(Point, Point)>>> =
            Default::default();
    }
    CACHE.with_borrow_mut(|cache| {
        for &(a, b) in cache.entry(icon).or_insert_with(|| strokes(icon)).iter() {
            out.push(Quad::segment(map(a), map(b), width, color).clip(clip));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_stays_inside_the_grid() {
        for &icon in Icon::ALL {
            let segs = strokes(icon);
            assert!(!segs.is_empty(), "{} has no strokes", icon.name());
            for (a, b) in segs {
                for p in [a, b] {
                    assert!(
                        (1.0..=23.0).contains(&p.x) && (1.0..=23.0).contains(&p.y),
                        "{} leaves the 24px grid at ({}, {})",
                        icon.name(),
                        p.x,
                        p.y
                    );
                }
            }
        }
    }
}
