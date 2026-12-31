//! `@supports` conditions (CSS Conditional Rules): what Oxide can do.
//!
//! The answer is that of the cascade ([`supports`](crate::style::supports)): a declaration
//! counts if Oxide does something with it, a selector if rules with it are applied.

use crate::parser::{ComponentValue as CV, declaration};
use crate::selector;
use crate::tokenizer::Token;

/// Groups in groups looked into (more: not supported).
const MAX_DEPTH: usize = 32;

/// Whether what an `@supports` rule asks for is there. A condition that can't be read is
/// not met.
pub fn matches(condition: &[CV]) -> bool {
    evaluate(condition, 0).unwrap_or(false)
}

/// `CSS.supports(text)`: a condition, or a declaration without its parentheses.
pub fn matches_text(text: &str) -> bool {
    let v = crate::parser::parse_values(text);
    matches(&v) || matches(&[CV::Block { open: '(', contents: v }])
}

/// `None`: not a condition.
fn evaluate(c: &[CV], depth: usize) -> Option<bool> {
    boolean(c, &mut |c| Some(in_parens(c, depth)))
}

/// `not X`, `X and Y and …`, `X or Y or …`, given what each `X` comes to.
pub(crate) fn boolean(c: &[CV], each: &mut dyn FnMut(&CV) -> Option<bool>) -> Option<bool> {
    let c: Vec<&CV> = c.iter().filter(|c| !c.is_ws()).collect();
    let word = |c: &CV, w: &str| c.ident().is_some_and(|i| i.eq_ignore_ascii_case(w));
    if let [first, rest @ ..] = &c[..]
        && word(first, "not")
    {
        let [x] = rest else { return None };
        return Some(!each(x)?);
    }
    let mut it = c.into_iter();
    let mut met = each(it.next()?)?;
    let mut all = None;
    while let Some(op) = it.next() {
        let and = match () {
            _ if word(op, "and") => true,
            _ if word(op, "or") => false,
            _ => return None,
        };
        // Mixed, they need parentheses.
        if all.is_some_and(|a| a != and) {
            return None;
        }
        all = Some(and);
        let x = each(it.next()?)?;
        met = if and { met && x } else { met || x };
    }
    Some(met)
}

fn in_parens(c: &CV, depth: usize) -> bool {
    match c {
        CV::Block { open: '(', contents } => {
            let mut words = contents.iter().filter(|c| !c.is_ws());
            let named = words.next().is_some_and(|c| c.ident().is_some());
            if named && matches!(words.next(), Some(CV::Token(Token::Colon))) {
                return declaration(contents).is_some_and(|d| crate::style::supports_value(&d.name, &d.value));
            }
            depth < MAX_DEPTH && evaluate(contents, depth + 1).unwrap_or(false)
        }
        CV::Function { name, args } => match name.to_ascii_lowercase().as_str() {
            "selector" => selector::parse_list(args).is_some_and(|l| l.len() == 1 && l[0].is_applied()),
            "font-format" => font_word(args).is_some_and(|w| matches!(w.as_str(), "opentype" | "truetype" | "woff" | "woff2")),
            "font-tech" => font_word(args).is_some_and(|w| matches!(w.as_str(), "features-opentype" | "variations")),
            _ => false,
        },
        _ => false,
    }
}

fn font_word(args: &[CV]) -> Option<String> {
    crate::values::keyword(args)
}

#[cfg(test)]
mod tests {
    use super::matches_text;

    #[test]
    fn conditions_answer_for_what_oxide_does() {
        for (condition, met) in [
            ("(display: grid)", true),
            ("display: grid", true),
            ("(display: nope)", false),
            ("not (display: nope)", true),
            ("not not (display: grid)", false),
            ("(display: grid) and (not (backdrop-filter: blurred(1px)))", true),
            ("(display: grid) and (color: red) and (float: middle)", false),
            ("(display: nope) or (color: red !important)", true),
            ("((display: nope) or (color: red)) and (top: 0)", true),
            ("(display: grid) and (color: red) or (top: 0)", false),
            ("(--x: anything at all)", true),
            ("(--x:)", true),
            ("selector(a > b:hover)", true),
            ("selector(a, b)", false),
            ("selector(::-webkit-scrollbar)", true),
            ("selector(::who-knows)", false),
            ("selector(:nope)", false),
            ("(selector(:has(a)))", true),
            ("font-format(woff2)", true),
            ("font-tech(color-COLRv1)", false),
            ("who-knows(1)", false),
            ("not who-knows(1)", true),
            ("(who knows)", false),
            ("", false),
            ("()", false),
            ("(display: grid) nonsense", false),
        ] {
            assert_eq!(matches_text(condition), met, "{condition}");
        }
        assert!(!matches_text(&"(".repeat(100_000)));
    }
}
