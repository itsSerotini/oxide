//! Splits CSS text into its rules, keeping each rule's own text: what the CSSOM
//! (`sheet.cssRules`, `insertRule`) works on. The cascade uses [`crate::parser`] instead.

/// One rule as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawRule<'a> {
    /// The selector, or `@name` and what follows it.
    pub prelude: &'a str,
    /// What's between the braces (`None`: the rule ended with a semicolon).
    pub block: Option<&'a str>,
}

/// Skips the string, comment or escape starting at `i`; returns where it ends (`i` if
/// nothing starts there).
fn skip(b: &[u8], i: usize) -> usize {
    match b[i] {
        b'\\' => (i + 2).min(b.len()),
        b'/' if b.get(i + 1) == Some(&b'*') => b[i + 2..].windows(2).position(|w| w == b"*/").map_or(b.len(), |e| i + 2 + e + 2),
        q @ (b'"' | b'\'') => {
            let mut j = i + 1;
            while j < b.len() {
                match b[j] {
                    b'\\' => j += 2,
                    // An unescaped newline ends a bad string.
                    b'\n' => return j,
                    c if c == q => return j + 1,
                    _ => j += 1,
                }
            }
            b.len()
        }
        _ => i,
    }
}

/// The rules in `css`. With `nested`, it is the block of a style rule: declarations in it
/// are left out.
pub fn split_rules(css: &str, nested: bool) -> Vec<RawRule<'_>> {
    // Every byte compared against is ASCII, so each cut is at a character boundary (an
    // escape can't end inside a character: only ASCII delimiters end a scan).
    let b = css.as_bytes();
    let slice = |a: usize, z: usize| css.get(a..z).unwrap_or("");
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_whitespace() || b[i] == b';' {
            i += 1;
            continue;
        }
        if b[i..].starts_with(b"/*") {
            i = skip(b, i);
            continue;
        }
        if b[i..].starts_with(b"<!--") || b[i..].starts_with(b"-->") {
            i += if b[i] == b'<' { 4 } else { 3 };
            continue;
        }
        let start = i;
        let at_rule = b[i] == b'@';
        let mut depth = 0usize;
        let mut end = None;
        while i < b.len() {
            let after = skip(b, i);
            if after != i {
                i = after;
                continue;
            }
            match b[i] {
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth = depth.saturating_sub(1),
                b'{' if depth == 0 => break,
                b';' if depth == 0 && (at_rule || nested) => {
                    end = Some(i);
                    break;
                }
                _ => {}
            }
            i += 1;
        }
        if end.is_some() || i >= b.len() {
            if at_rule {
                out.push(RawRule { prelude: slice(start, i.min(b.len())).trim(), block: None });
            }
            i += 1;
            continue;
        }
        let prelude = slice(start, i).trim();
        i += 1;
        let open = i;
        let mut braces = 1usize;
        while i < b.len() {
            let after = skip(b, i);
            if after != i {
                i = after;
                continue;
            }
            match b[i] {
                b'{' => braces += 1,
                b'}' => braces -= 1,
                _ => {}
            }
            if braces == 0 {
                break;
            }
            i += 1;
        }
        out.push(RawRule { prelude, block: Some(slice(open, i.min(b.len())).trim()) });
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(css: &str) -> Vec<(&str, Option<&str>)> {
        split_rules(css, false).into_iter().map(|r| (r.prelude, r.block)).collect()
    }

    #[test]
    fn rules_keep_their_text() {
        assert_eq!(
            split(
                "<!-- @import url(a;b.css) print; /* x{} */ a[b='}'] , .md\\:c { color: red; background: url(\"{\") } @media (x) { i{} b{} } -->"
            ),
            [
                ("@import url(a;b.css) print", None),
                ("a[b='}'] , .md\\:c", Some("color: red; background: url(\"{\")")),
                ("@media (x)", Some("i{} b{}")),
            ]
        );
    }

    #[test]
    fn unfinished_css_is_closed_at_the_end() {
        assert_eq!(split("a { b: c"), [("a", Some("b: c"))]);
        assert_eq!(split("@layer x"), [("@layer x", None)]);
        assert_eq!(split("a, b"), []);
        for s in ["\\", "a{\\", "\"\\", "/*", "a{'é\\é", "é{é", "@"] {
            split_rules(s, false);
            split_rules(s, true);
        }
    }

    #[test]
    fn nested_rules_are_found_among_declarations() {
        let r = split_rules("color: red; &:hover { color: blue } margin: 0; @media (x) { top: 0 }", true);
        assert_eq!(r.iter().map(|r| r.prelude).collect::<Vec<_>>(), ["&:hover", "@media (x)"]);
    }
}
