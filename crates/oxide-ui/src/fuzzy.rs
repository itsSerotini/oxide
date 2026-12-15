//! Subsequence fuzzy matching for the command palette.
//!
//! Scores reward contiguous runs, matches at word starts and a matching prefix, and
//! penalise gaps, so "gh" ranks "GitHub" above "the graph".

/// Returns `None` if `query` is not a case-insensitive subsequence of `candidate`.
/// Higher is better. An empty query matches everything with score 0.
pub fn score(query: &str, candidate: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let mut q = query.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).peekable();
    q.peek()?;

    let mut total = 0i32;
    let mut prev_matched = false;
    let mut prev_char: Option<char> = None;
    let mut gap = 0i32;
    let mut first_match: Option<usize> = None;

    for (i, c) in candidate.chars().enumerate() {
        let Some(&want) = q.peek() else { break };
        let lc = c.to_lowercase().next().unwrap_or(c);
        if lc == want {
            q.next();
            first_match.get_or_insert(i);
            let word_start = match prev_char {
                None => true,
                Some(p) => !p.is_alphanumeric() || (p.is_lowercase() && c.is_uppercase()),
            };
            total += 16;
            if prev_matched {
                total += 24;
            }
            if word_start {
                total += 20;
            }
            total -= gap.min(12);
            gap = 0;
            prev_matched = true;
        } else {
            prev_matched = false;
            gap += 1;
        }
        prev_char = Some(c);
    }
    if q.peek().is_some() {
        return None;
    }
    if first_match == Some(0) {
        total += 24;
    }
    // Prefer shorter candidates when everything else ties.
    total -= (candidate.chars().count() as i32 / 8).min(8);
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subsequence_required() {
        assert!(score("gth", "GitHub").is_some());
        assert!(score("xyz", "GitHub").is_none());
        assert_eq!(score("", "anything"), Some(0));
    }

    #[test]
    fn prefers_word_starts_and_runs() {
        let a = score("gh", "GitHub").unwrap();
        let b = score("gh", "the graph").unwrap();
        assert!(a > b, "{a} <= {b}");
        let c = score("new", "New Tab").unwrap();
        let d = score("new", "Rename window").unwrap_or(i32::MIN);
        assert!(c > d);
    }

    #[test]
    fn case_and_spaces_ignored() {
        assert!(score("toggle side", "Toggle Sidebar").is_some());
        assert!(score("TOGGLE", "toggle sidebar").is_some());
    }
}
