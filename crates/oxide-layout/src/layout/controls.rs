//! Painting form controls that aren't text: checkboxes, sliders, colours and files.

use oxide_css::ComputedStyle;
use oxide_css::values::Rgba;
use oxide_html::form::Gauge;

use super::Ctx;
use crate::boxes::{LayoutBox, Picker};
use crate::display::{BorderPaint, Deco, Fragment, Hit, Item, Join};
use crate::{FontSpec, Rect};

/// Oxide's accent marks what is chosen.
const ACCENT: Rgba = Rgba::rgb(0xD96B43);
const WHITE: Rgba = Rgba::rgb(0xffffff);
const GRAY: Rgba = Rgba::rgb(0x767676);

const GREEN: Rgba = Rgba::rgb(0x107c10);
const YELLOW: Rgba = Rgba::rgb(0xffb900);
const RED: Rgba = Rgba::rgb(0xd83b01);

/// The part of a slider that is moved.
pub(super) const THUMB: f32 = 16.0;
const TRACK: f32 = 4.0;

/// The button in an `<input type=file>`.
const CHOOSE: &str = "Choose file";
const CHOOSE_MANY: &str = "Choose files";
/// Around its text, and from there to the names.
const FILE_PAD: (f32, f32) = (8.0, 2.0);
const FILE_GAP: f32 = 8.0;

/// The room at the end of a date's field for the sign that opens its picker.
pub(super) const SIGN: f32 = 20.0;

/// The room beside the text of a control without a width.
pub(super) fn around(picker: Option<Picker>) -> f32 {
    if picker == Some(Picker::Menu) { SIGN } else { 0.0 }
}

/// The size of a `<progress>` or `<meter>` that styles leave to it.
pub(super) fn gauge_size(g: &Gauge, s: &ComputedStyle) -> (f32, f32) {
    (s.font_size * if g.worse.is_some() { 5.0 } else { 10.0 }, s.font_size)
}

impl Ctx<'_, '_> {
    fn write(&mut self, b: &LayoutBox, text: &str, font: FontSpec, color: Rgba, (x, y): (f32, f32), frag: &mut Fragment) {
        let item = Item::Text {
            x,
            y,
            width: self.m.width(text, &font),
            text: text.into(),
            baseline: self.m.baseline(&font),
            font,
            color,
            deco: Deco::NONE,
            look: None,
            link: Hit { link: b.link, node: b.node },
            source: None,
            before: Join::Break,
        };
        frag.inside().items.push(item);
    }

    pub(super) fn check(
        &mut self,
        b: &LayoutBox,
        s: &ComputedStyle,
        (checked, radio, mixed): (bool, bool, bool),
        r: Rect,
        frag: &mut Fragment,
    ) {
        let accent = s.text_look.accent.map_or(ACCENT, |c| s.resolve_color(c));
        let size = r.w.min(r.h).max(8.0);
        let rect = Rect::new(r.x, r.y + (r.h - size) / 2.0, size, size);
        let radius = [if radio { size / 2.0 } else { 2.5 }; 4];
        let inside = frag.inside();
        if mixed && !radio {
            inside.items.push(Item::Rect { rect, color: accent, radius });
            let (w, h) = (size * 0.6, 2.0);
            let dash = Rect::new(rect.x + (size - w) / 2.0, rect.y + (size - h) / 2.0, w, h);
            inside.items.push(Item::Rect { rect: dash, color: WHITE, radius: [1.0; 4] });
        } else if checked {
            inside.items.push(Item::Rect { rect, color: accent, radius });
            if radio {
                let d = size * 0.32;
                let dot = Rect::new(rect.x + d, rect.y + d, size - 2.0 * d, size - 2.0 * d);
                inside.items.push(Item::Rect { rect: dot, color: WHITE, radius: [size; 4] });
            } else {
                let font = FontSpec { size: size * 0.85, line_height: size, weight: 700, italic: false, ..FontSpec::of(s, self.m) };
                let tw = self.m.width("✓", &font);
                self.write(b, "✓", font, WHITE, (rect.x + (size - tw) / 2.0, rect.y), frag);
            }
        } else {
            inside.items.push(Item::Rect { rect, color: WHITE, radius });
            inside.items.push(Item::Border { rect, paint: BorderPaint::plain(1.0, GRAY, radius) });
        }
        frag.baseline = Some(rect.bottom() - 2.0);
    }

    /// `place`: how far along its value is, from 0 to 1.
    pub(super) fn slider(&mut self, s: &ComputedStyle, place: f32, disabled: bool, r: Rect, frag: &mut Fragment) {
        let y = r.y + (r.h - TRACK) / 2.0;
        let x = r.x + (r.w - THUMB).max(0.0) * place;
        let color = if disabled { GRAY } else { s.text_look.accent.map_or(ACCENT, |c| s.resolve_color(c)) };
        let line = Rgba { a: 90, ..GRAY };
        let round = [TRACK / 2.0; 4];
        let inside = frag.inside();
        inside.items.push(Item::Rect { rect: Rect::new(r.x, y, r.w, TRACK), color: line, radius: round });
        inside.items.push(Item::Rect { rect: Rect::new(r.x, y, x - r.x + THUMB / 2.0, TRACK), color, radius: round });
        let thumb = Rect::new(x, r.y + (r.h - THUMB) / 2.0, THUMB, THUMB);
        inside.items.push(Item::Rect { rect: thumb, color, radius: [THUMB / 2.0; 4] });
        frag.baseline = Some(r.bottom());
    }

    /// (Where nobody knows how far it is, a part in the middle: that others move it would
    /// have the page painted all the time.)
    pub(super) fn gauge(&mut self, s: &ComputedStyle, g: &Gauge, r: Rect, frag: &mut Fragment) {
        let color = match g.worse {
            Some(0) => GREEN,
            Some(1) => YELLOW,
            Some(_) => RED,
            None => s.text_look.accent.map_or(ACCENT, |c| s.resolve_color(c)),
        };
        // A page that draws its own has a background, and this fills it.
        let thick = if !s.appearance {
            r.h
        } else if g.worse.is_some() {
            r.h / 2.0
        } else {
            TRACK.min(r.h)
        };
        let line = Rect::new(r.x, r.y + (r.h - thick) / 2.0, r.w, thick);
        let radius = [if s.appearance { thick / 2.0 } else { 0.0 }; 4];
        let (from, to) = g.place.map_or((0.3, 0.7), |p| (0.0, p));
        let done = Rect::new(line.x + line.w * from, line.y, line.w * (to - from), thick);
        let inside = frag.inside();
        if s.appearance {
            inside.items.push(Item::Rect { rect: line, color: Rgba { a: 90, ..GRAY }, radius });
        }
        if done.w > 0.0 {
            inside.items.push(Item::Rect { rect: done, color, radius });
        }
        frag.baseline = Some(r.bottom());
    }

    pub(super) fn swatch(&mut self, color: Rgba, r: Rect, frag: &mut Fragment) {
        let radius = [2.0; 4];
        frag.inside().items.push(Item::Rect { rect: r, color, radius });
        frag.inside().items.push(Item::Border { rect: r, paint: BorderPaint::plain(1.0, GRAY, radius) });
        frag.baseline = Some(r.bottom());
    }

    /// The natural size of an `<input type=file>`.
    pub(super) fn file_size(&mut self, many: bool, s: &ComputedStyle) -> (f32, f32) {
        let font = FontSpec::of(s, self.m);
        (self.file_button(many, &font) + FILE_GAP + 13.0 * font.size, font.line_height + 2.0 * (FILE_PAD.1 + 1.0))
    }

    fn file_button(&mut self, many: bool, font: &FontSpec) -> f32 {
        self.m.width(if many { CHOOSE_MANY } else { CHOOSE }, font) + 2.0 * FILE_PAD.0
    }

    pub(super) fn file(&mut self, b: &LayoutBox, s: &ComputedStyle, (name, many): (&str, bool), r: Rect, frag: &mut Fragment) {
        let font = FontSpec::of(s, self.m);
        let height = font.line_height + 2.0 * (FILE_PAD.1 + 1.0);
        let button = Rect::new(r.x, r.y + (r.h - height) / 2.0, self.file_button(many, &font), height);
        let radius = [3.0; 4];
        frag.inside().items.push(Item::Rect { rect: button, color: Rgba::rgb(0xefefef), radius });
        frag.inside().items.push(Item::Border { rect: button, paint: BorderPaint::plain(1.0, GRAY, radius) });
        let y = button.y + FILE_PAD.1 + 1.0;
        frag.baseline = Some(y + self.m.baseline(&font));
        let color = if b.attrs.disabled { GRAY } else { Rgba::BLACK };
        self.write(b, if many { CHOOSE_MANY } else { CHOOSE }, font.clone(), color, (button.x + FILE_PAD.0, y), frag);
        let (x, name) = (button.right() + FILE_GAP, if name.is_empty() { "No file chosen" } else { name });
        let name = self.shorten(name, &font, r.right() - x);
        self.write(b, &name, font, s.color, (x, y), frag);
    }

    /// `text` with its middle left out if it is longer than `room`: the end of a file's
    /// name says what it is.
    fn shorten(&mut self, text: &str, font: &FontSpec, room: f32) -> String {
        let chars: Vec<char> = text.chars().take(500).collect();
        let whole: String = chars.iter().collect();
        if self.m.width(&whole, font) <= room {
            return whole;
        }
        let cut = |keep: usize| {
            let (a, b) = (keep.div_ceil(2), keep / 2);
            chars[..a].iter().chain(&['…']).chain(&chars[chars.len() - b..]).collect::<String>()
        };
        // The most characters that fit.
        let (mut fits, mut over) = (0, chars.len());
        while fits + 1 < over {
            let mid = (fits + over) / 2;
            if self.m.width(&cut(mid), font) <= room { fits = mid } else { over = mid }
        }
        cut(fits)
    }

    /// The sign at the end of a date's field: a calendar, or a clock; or at that of a menu.
    pub(super) fn sign(&mut self, picker: Picker, color: Rgba, field: Rect, frag: &mut Fragment) {
        let size = 12.0;
        let r = Rect::new(field.right() - size - 2.0, field.y + (field.h - size) / 2.0, size, size);
        let mut fill = |x: f32, y: f32, w: f32, h: f32| {
            frag.inside().items.push(Item::Rect { rect: Rect::new(r.x + x, r.y + y, w, h), color, radius: [0.0; 4] });
        };
        if picker == Picker::Menu {
            // An open corner that points down.
            for i in 0..5 {
                let (x, y) = (i as f32, 3.5 + i as f32);
                fill(1.0 + x, y, 1.6, 1.6);
                fill(9.4 - x, y, 1.6, 1.6);
            }
            return;
        }
        if picker == Picker::Time {
            fill(5.25, 2.5, 1.5, 4.5);
            fill(5.25, 5.5, 4.0, 1.5);
        } else {
            fill(1.0, 1.0, 10.0, 3.0);
            fill(3.0, 6.0, 2.0, 2.0);
            fill(7.0, 6.0, 2.0, 2.0);
        }
        let radius = [if picker == Picker::Time { size / 2.0 } else { 2.0 }; 4];
        frag.inside().items.push(Item::Border { rect: r, paint: BorderPaint::plain(1.25, color, radius) });
    }
}
