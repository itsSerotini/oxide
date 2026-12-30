/// A point in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// An axis-aligned rectangle in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// Effectively unbounded; the default clip.
    pub const EVERYTHING: Rect = Rect::new(-1.0e6, -1.0e6, 2.0e6, 2.0e6);

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn center(&self) -> Point {
        Point::new(self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.x < self.right() && p.y >= self.y && p.y < self.bottom()
    }

    /// Shrinks every edge by `d` (grows when negative).
    pub fn inset(&self, d: f32) -> Rect {
        Rect::new(self.x + d, self.y + d, (self.w - 2.0 * d).max(0.0), (self.h - 2.0 * d).max(0.0))
    }

    pub fn inset_xy(&self, dx: f32, dy: f32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, (self.w - 2.0 * dx).max(0.0), (self.h - 2.0 * dy).max(0.0))
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let r = self.right().min(o.right());
        let b = self.bottom().min(o.bottom());
        Rect::new(x, y, (r - x).max(0.0), (b - y).max(0.0))
    }

    /// Scales about the centre (used for the 0.98 pressed micro-scale).
    pub fn scale_center(&self, s: f32) -> Rect {
        let c = self.center();
        Rect::new(c.x - self.w * s * 0.5, c.y - self.h * s * 0.5, self.w * s, self.h * s)
    }

    /// Everything `z` times as large, from the window's corner.
    pub fn zoomed(&self, z: f32) -> Rect {
        Rect::new(self.x * z, self.y * z, self.w * z, self.h * z)
    }

    pub fn translate(&self, dx: f32, dy: f32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }

    /// Splits off `w` from the left; returns `(left, rest)`.
    pub fn split_left(&self, w: f32) -> (Rect, Rect) {
        let w = w.min(self.w);
        (Rect::new(self.x, self.y, w, self.h), Rect::new(self.x + w, self.y, self.w - w, self.h))
    }

    /// Splits off `w` from the right; returns `(rest, right)`.
    pub fn split_right(&self, w: f32) -> (Rect, Rect) {
        let w = w.min(self.w);
        (Rect::new(self.x, self.y, self.w - w, self.h), Rect::new(self.right() - w, self.y, w, self.h))
    }

    /// Splits off `h` from the top; returns `(top, rest)`.
    pub fn split_top(&self, h: f32) -> (Rect, Rect) {
        let h = h.min(self.h);
        (Rect::new(self.x, self.y, self.w, h), Rect::new(self.x, self.y + h, self.w, self.h - h))
    }

    /// Splits off `h` from the bottom; returns `(rest, bottom)`.
    pub fn split_bottom(&self, h: f32) -> (Rect, Rect) {
        let h = h.min(self.h);
        (Rect::new(self.x, self.y, self.w, self.h - h), Rect::new(self.x, self.bottom() - h, self.w, h))
    }
}

/// A rounded rectangle that cuts things off: the box, and its corners (top left, top
/// right, bottom right, bottom left).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cut {
    pub rect: Rect,
    pub radii: [f32; 4],
}

impl Cut {
    /// Nothing is cut off.
    pub const NONE: Cut = Cut { rect: Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 }, radii: [0.0; 4] };

    pub fn is_none(&self) -> bool {
        self.radii == [0.0; 4]
    }

    pub fn zoomed(&self, z: f32) -> Cut {
        Cut { rect: self.rect.zoomed(z), radii: self.radii.map(|r| r * z) }
    }

    pub fn translate(&self, dx: f32, dy: f32) -> Cut {
        Cut { rect: self.rect.translate(dx, dy), ..*self }
    }

    /// What cuts off inside of both. (Of the corners in different places only the inner
    /// ones are kept: those of the outer box are seldom reached then.)
    pub fn within(&self, outer: &Cut) -> Cut {
        if self.is_none() {
            return *outer;
        }
        let corners = |c: &Cut| {
            let Rect { x, y, .. } = c.rect;
            [(x, y), (c.rect.right(), y), (c.rect.right(), c.rect.bottom()), (x, c.rect.bottom())]
        };
        let (here, there) = (corners(self), corners(outer));
        let mut cut = *self;
        for i in 0..4 {
            if (here[i].0 - there[i].0).abs() < 1.0 && (here[i].1 - there[i].1).abs() < 1.0 {
                cut.radii[i] = cut.radii[i].max(outer.radii[i]);
            }
        }
        cut
    }

    /// The box, and how round it is, as the shaders take it.
    pub(crate) fn floats(&self) -> [[f32; 4]; 2] {
        [[self.rect.x, self.rect.y, self.rect.w, self.rect.h], self.radii]
    }
}
