//! What is wrong with a field of a form that wasn't sent, said at the field. The browser draws
//! it over the page, which only says what it reads.

use oxide_core::TabId;
use oxide_gfx::{Quad, Rect};

use crate::shell::Shell;
use crate::ui::Ui;

/// How long it is shown, in seconds.
const SHOWN: f64 = 6.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Complaint {
    pub tab: TabId,
    pub nav: u64,
    pub node: oxide_html::NodeId,
    pub text: String,
    /// When it goes, on the page's clock; known once it was painted.
    pub until: Option<f64>,
}

pub fn draw(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32) {
    let Some(c) = &shell.complaint else { return };
    let until = c.until.unwrap_or(ui.clock + SHOWN);
    let field = crate::select_popup::anchor(shell, c.tab, c.node).filter(|_| shell.on_screen(c.tab, c.nav));
    let Some(field) = field.filter(|_| ui.clock < until && !(c.until.is_some() && ui.input.pressed)) else {
        shell.complaint = None;
        return;
    };
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let pad = tk.space.s3;
    let most = (w - 2.0 * tk.space.s4 - 2.0 * pad).clamp(40.0, 320.0);
    let style = oxide_gfx::TextStyle { wrap: Some(most), ..tk.type_.body };
    let size = ui.measure(&style, &c.text);
    let (pw, ph) = ((size.width + 2.0 * pad).ceil(), (size.height + 2.0 * tk.space.s2).ceil());
    // Below the field if it fits, else above it.
    let gap = tk.space.s2;
    let below = field.bottom() + gap;
    let y = if below + ph <= h { below } else { (field.y - ph - gap).max(0.0) };
    let x = field.x.min(w - pw).max(0.0);
    let r = Rect::new(x.round(), y.round(), pw, ph);
    ui.quad(Quad::shadow(r.translate(0.0, 4.0), tk.radius.md, 12.0, p.shadow));
    ui.panel(r, p.bg_elevated, tk.radius.md, p.accent);
    ui.text_at(&style, &c.text, r.x + pad, r.y + tk.space.s2, p.text_primary);
    ui.animate_at(Some(until + 0.01));
    if let Some(c) = &mut shell.complaint {
        c.until = Some(until);
    }
}
