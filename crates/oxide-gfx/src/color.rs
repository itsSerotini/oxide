/// A non-premultiplied sRGB colour with straight alpha.
///
/// Oxide composites in sRGB space, as browsers do, so a token such as
/// `rgba(255,255,255,0.08)` looks the same here as it would in CSS.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const TRANSPARENT: Color = Color::rgba(0.0, 0.0, 0.0, 0.0);
    pub const WHITE: Color = Color::rgba(1.0, 1.0, 1.0, 1.0);
    pub const BLACK: Color = Color::rgba(0.0, 0.0, 0.0, 1.0);

    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    /// `0xRRGGBB`, fully opaque.
    pub const fn hex(rgb: u32) -> Self {
        Self::rgba(
            ((rgb >> 16) & 0xff) as f32 / 255.0,
            ((rgb >> 8) & 0xff) as f32 / 255.0,
            (rgb & 0xff) as f32 / 255.0,
            1.0,
        )
    }

    pub const fn with_alpha(self, a: f32) -> Self {
        Self::rgba(self.r, self.g, self.b, a)
    }

    pub fn fade(self, factor: f32) -> Self {
        self.with_alpha(self.a * factor)
    }

    /// Linear interpolation of every channel.
    pub fn mix(self, other: Color, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        Self::rgba(
            self.r + (other.r - self.r) * t,
            self.g + (other.g - self.g) * t,
            self.b + (other.b - self.b) * t,
            self.a + (other.a - self.a) * t,
        )
    }

    /// Paints `top` over this colour and returns the opaque-ish result. Used to
    /// pre-flatten translucent strokes so overlapping icon segments do not double up.
    pub fn over(self, top: Color) -> Self {
        let a = top.a + self.a * (1.0 - top.a);
        if a <= 0.0 {
            return Color::TRANSPARENT;
        }
        let ch = |t: f32, b: f32| (t * top.a + b * self.a * (1.0 - top.a)) / a;
        Self::rgba(ch(top.r, self.r), ch(top.g, self.g), ch(top.b, self.b), a)
    }

    /// Shifts luminance by `amount` (−1..1) towards white or black.
    pub fn shade(self, amount: f32) -> Self {
        if amount >= 0.0 {
            self.mix(Color::WHITE.with_alpha(self.a), amount)
        } else {
            self.mix(Color::BLACK.with_alpha(self.a), -amount)
        }
    }

    pub fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }

    pub fn to_wgpu(self) -> wgpu::Color {
        wgpu::Color { r: self.r as f64, g: self.g as f64, b: self.b as f64, a: self.a as f64 }
    }

    pub fn to_glyphon(self) -> glyphon::Color {
        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        glyphon::Color::rgba(q(self.r), q(self.g), q(self.b), q(self.a))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_roundtrip() {
        let c = Color::hex(0xD96B43);
        assert_eq!(c.to_glyphon(), glyphon::Color::rgba(0xD9, 0x6B, 0x43, 0xFF));
    }

    #[test]
    fn over_opaque_base_is_opaque() {
        let c = Color::hex(0x101010).over(Color::WHITE.with_alpha(0.5));
        assert!((c.a - 1.0).abs() < 1e-6);
        assert!((c.r - (0.5 + 0.5 * 16.0 / 255.0)).abs() < 1e-4);
    }
}
