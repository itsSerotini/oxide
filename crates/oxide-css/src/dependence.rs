//! What a cascade depends on besides the document: media query results and viewport
//! units. The browser compares these before and after a viewport change, and re-runs
//! the cascade only if one of them changed.

use std::collections::HashSet;

use oxide_html::{Atom, Document};

use crate::media::MediaContext;
use crate::parser::{ComponentValue, Condition, Declaration, Rule, Stylesheet, Within, parse_style_attribute};
use crate::selector::{Pseudo, Selector};
use crate::tokenizer::Token;

/// The result of every media condition the cascade over `sheets` evaluates (sheet
/// conditions and `@media` rules, the user-agent sheet's included), in a fixed order.
/// Two contexts give equal vectors exactly when they select the same rules.
pub fn media_results(sheets: &[&Stylesheet], ctx: &MediaContext) -> Vec<bool> {
    fn walk(rules: &[Rule], ctx: &MediaContext, out: &mut Vec<bool>) {
        for r in rules {
            match r {
                Rule::Media { media, .. } | Rule::Import { media, .. } => out.push(media.matches(ctx)),
                _ => {}
            }
            walk(r.inside(), ctx, out);
        }
    }
    let mut out = Vec::new();
    for s in crate::style::user_agent_sheets().iter().chain(sheets) {
        out.extend(s.conditions.iter().map(|m| m.matches(ctx)));
        walk(&s.rules, ctx, &mut out);
    }
    out
}

/// The attributes that rules in `sheets` select on: changing any other one (but `id`,
/// `class`, `style`…) restyles nothing.
pub fn selected_attributes<'a>(sheets: impl IntoIterator<Item = &'a Stylesheet>) -> HashSet<Atom> {
    fn in_selectors<'a>(selectors: impl IntoIterator<Item = &'a Selector>, out: &mut HashSet<Atom>) {
        for c in selectors.into_iter().flat_map(|s| s.compounds.iter()) {
            for a in &c.attrs {
                if !out.contains(&a.name) {
                    out.insert(a.name.clone());
                }
            }
            for p in &c.pseudos {
                let more: &[&str] = match p {
                    Pseudo::Lang(_) => &["lang"],
                    Pseudo::Rtl(_) => &["dir"],
                    Pseudo::Open => &["open"],
                    Pseudo::PlaceholderShown => &["placeholder", "value"],
                    Pseudo::Flagged(_) => &["value"],
                    Pseudo::Valid(_) | Pseudo::UserValid(_) | Pseudo::InRange(_) => &["type", "readonly", "min", "max", "disabled"],
                    Pseudo::List => &["multiple", "size"],
                    _ => &[],
                };
                out.extend(more.iter().map(|a| Atom::from(*a)));
                if let Pseudo::Not(l)
                | Pseudo::Is(l)
                | Pseudo::Where(l)
                | Pseudo::Has(l)
                | Pseudo::Host(Some(l))
                | Pseudo::NthOf { of: l, .. } = p
                {
                    in_selectors(l, out);
                }
            }
        }
    }
    fn in_rules(rules: &[Rule], out: &mut HashSet<Atom>) {
        for r in rules {
            if let Rule::Style(s) = r {
                in_selectors(s.selectors.iter().chain(crate::scope::selectors(s.within.as_deref())), out);
            }
            in_rules(r.inside(), out);
        }
    }
    let mut out = HashSet::new();
    for s in sheets {
        in_rules(&s.rules, &mut out);
    }
    out
}

/// Whether any declaration in `sheets`, or any `style` attribute in `doc` (its shadow
/// trees included, whose sheets are to be among `sheets`), uses a
/// viewport unit (`vw`, `vh`, `vmin`, `vmax`, `vi`, `vb` and their `s`/`l`/`d` forms):
/// then every viewport size change changes computed values.
pub fn uses_viewport_units(sheets: &[&Stylesheet], doc: &Document) -> bool {
    fn in_values(values: &[ComponentValue]) -> bool {
        values.iter().any(|v| match v {
            ComponentValue::Token(Token::Dimension(_, unit)) => is_viewport_unit(unit),
            ComponentValue::Function { args, .. } => in_values(args),
            ComponentValue::Block { contents, .. } => in_values(contents),
            ComponentValue::Token(_) => false,
        })
    }
    fn in_decls(decls: &[Declaration]) -> bool {
        decls.iter().any(|d| in_values(&d.value))
    }
    fn in_rules(rules: &[Rule]) -> bool {
        rules.iter().any(|r| match r {
            Rule::Style(s) => {
                let css = s.block.text();
                (mentions_viewport_unit(css) || mentions_container_unit(css)) && s.block.any(|d| in_values(&d.value))
            }
            r => in_rules(r.inside()),
        })
    }
    sheets.iter().any(|s| in_rules(&s.rules))
        || std::iter::once(Document::ROOT)
            .chain(doc.shadow_hosts().filter_map(|h| doc.shadow_root(h)))
            .flat_map(|root| doc.descendants(root))
            .filter_map(|n| doc.element(n)?.attr("style"))
            .any(|s| in_decls(&parse_style_attribute(s)))
}

/// Whether any rule in `sheets` has a size that is a share of a container's (`cqw`…).
pub fn uses_container_units<'a>(sheets: impl IntoIterator<Item = &'a Stylesheet>) -> bool {
    fn in_rules(rules: &[Rule]) -> bool {
        rules.iter().any(|r| match r {
            Rule::Style(s) => mentions_container_unit(s.block.text()),
            Rule::Keyframes(_, frames) => frames.iter().any(|f| mentions_container_unit(f.block.text())),
            r => in_rules(r.inside()),
        })
    }
    sheets.into_iter().any(|s| in_rules(&s.rules))
}

/// Whether any rule goes by the size of what is around (`@container`, `cqw`…).
pub fn asks_for_containers(sheets: &[Stylesheet]) -> bool {
    fn asks(within: &Option<std::sync::Arc<Within>>) -> bool {
        std::iter::successors(within.as_ref(), |w| w.outer.as_ref()).any(|w| matches!(w.rule, Condition::Container(_)))
    }
    fn in_rules(rules: &[Rule]) -> bool {
        rules.iter().any(|r| match r {
            Rule::Style(s) => asks(&s.within),
            r => in_rules(r.inside()),
        })
    }
    sheets.iter().any(|s| in_rules(&s.rules)) || uses_container_units(sheets)
}

/// Whether text could contain one: a digit, then `cq`.
pub fn mentions_container_unit(css: &str) -> bool {
    let b = css.as_bytes();
    let at = |i: usize| b[i].is_ascii_digit() && b.get(i + 1..i + 3).is_some_and(|u| u.eq_ignore_ascii_case(b"cq"));
    // (Escapes can spell anything, but nobody does.)
    (0..b.len()).any(at)
}

/// Whether any rule could have something transition or animate.
pub fn names_motion(sheets: &[Stylesheet]) -> bool {
    fn in_rules(rules: &[Rule]) -> bool {
        rules.iter().any(|r| match r {
            Rule::Style(s) => ["transition", "animation"].iter().any(|w| s.block.text().contains(w)),
            r => in_rules(r.inside()),
        })
    }
    sheets.iter().any(|s| in_rules(&s.rules))
}

/// Whether text could contain a viewport unit: a digit, then the unit's `v` (after an `s`,
/// `l` or `d`). An escape could spell anything.
fn mentions_viewport_unit(css: &str) -> bool {
    let b = css.as_bytes();
    b.iter().enumerate().any(|(i, c)| match c {
        b'\\' => true,
        b'v' | b'V' => {
            let digit = |back: usize| i.checked_sub(back).is_some_and(|k| b[k].is_ascii_digit());
            digit(1) || (digit(2) && matches!(b[i - 1] | 0x20, b's' | b'l' | b'd'))
        }
        _ => false,
    })
}

fn is_viewport_unit(unit: &str) -> bool {
    let u = unit.to_ascii_lowercase();
    let base = u.strip_prefix(['s', 'l', 'd']).filter(|b| b.starts_with('v')).unwrap_or(&u);
    // (Outside of any container, those of one are the viewport's.)
    matches!(base, "vw" | "vh" | "vmin" | "vmax" | "vi" | "vb" | "cqw" | "cqh" | "cqi" | "cqb" | "cqmin" | "cqmax")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_stylesheet;

    fn ctx(width: f32) -> MediaContext {
        MediaContext { width, height: 800.0, ..Default::default() }
    }

    #[test]
    fn media_results_change_only_across_breakpoints() {
        let mut s = parse_stylesheet("p{color:red} @media (max-width: 600px) { p{color:blue} @media (min-width: 400px) {b{}} }");
        let small = media_results(&[&s], &ctx(500.0));
        assert_eq!(small, media_results(&[&s], &ctx(550.0)), "same side of every breakpoint");
        assert_ne!(small, media_results(&[&s], &ctx(700.0)));
        assert_ne!(small, media_results(&[&s], &ctx(300.0)), "nested queries count");
        // A sheet-level condition (from <link media>) counts too.
        s.conditions.push(crate::media::MediaList::parse(&crate::parser::parse_values("(min-width: 1000px)")));
        assert_ne!(media_results(&[&s], &ctx(900.0)), media_results(&[&s], &ctx(1100.0)));
    }

    #[test]
    fn viewport_units_are_found_anywhere() {
        let plain = oxide_html::parse("<p style='width: 10px'>x</p>");
        assert!(!uses_viewport_units(&[&parse_stylesheet("p{width:50%;margin:1em}")], &plain));
        assert!(uses_viewport_units(&[&parse_stylesheet("@media screen { p{height:calc(100dvh - 2em)} }")], &plain));
        assert!(uses_viewport_units(&[&parse_stylesheet(":root{--w: 5vmin}")], &plain));
        assert!(uses_viewport_units(&[&parse_stylesheet("p{width:5DVW} b{visibility:hidden}")], &plain));
        assert!(uses_viewport_units(&[&parse_stylesheet(r"p{width:5\76 w}")], &plain));
        assert!(!uses_viewport_units(&[&parse_stylesheet("p{background:url(a5vw)}")], &plain));
        let inline = oxide_html::parse("<p style='width: 50vw'>x</p>");
        assert!(uses_viewport_units(&[], &inline));
        assert!(!is_viewport_unit("px") && !is_viewport_unit("deg") && is_viewport_unit("SVH"));
    }
}
