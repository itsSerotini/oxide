//! Search engines: those Oxide knows and the user's own.

use super::Settings;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Engine {
    pub name: String,
    /// Typed before a space, it searches here.
    pub keyword: String,
    /// `%s` is what is searched for.
    pub url: String,
}

const KNOWN: &[(&str, &str, &str)] = &[
    ("DuckDuckGo", "d", "https://duckduckgo.com/?q=%s"),
    ("Google", "g", "https://www.google.com/search?q=%s"),
    ("Bing", "b", "https://www.bing.com/search?q=%s"),
    ("Brave Search", "br", "https://search.brave.com/search?q=%s"),
    ("Startpage", "s", "https://www.startpage.com/sp/search?query=%s"),
    ("Ecosia", "e", "https://www.ecosia.org/search?q=%s"),
    ("Qwant", "q", "https://www.qwant.com/?q=%s"),
    ("Wikipedia", "w", "https://en.wikipedia.org/w/index.php?search=%s"),
];

/// An engine of the user's as a line: `Name | keyword | address with %s`.
pub fn parse(line: &str) -> Option<Engine> {
    let mut parts = line.splitn(3, '|').map(str::trim);
    let (name, keyword, url) = (parts.next()?, parts.next()?, parts.next()?);
    let good = !name.is_empty() && name.len() <= 100 && keyword.len() <= 20 && url.len() <= 2048 && !keyword.contains(char::is_whitespace);
    let web =
        oxide_net::Url::parse(&url.replace("%s", "x")).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some());
    (good && web && url.contains("%s")).then(|| Engine { name: name.into(), keyword: keyword.to_lowercase(), url: url.into() })
}

pub fn all(s: &Settings) -> Vec<Engine> {
    let own = s.lines("search.own").filter_map(parse);
    let known = KNOWN.iter().map(|(n, k, u)| Engine { name: n.to_string(), keyword: k.to_string(), url: u.to_string() });
    // The user's go first: they can take a keyword or a name.
    let mut out: Vec<Engine> = own.collect();
    for e in known {
        if !out.iter().any(|o| o.name == e.name) {
            out.push(e);
        }
    }
    out
}

/// The one the user searches with.
pub fn chosen(s: &Settings) -> Engine {
    let mut all = all(s);
    let name = s.get("search.engine");
    let i = all.iter().position(|e| e.name == name).or_else(|| all.iter().position(|e| e.name == KNOWN[0].0)).unwrap_or(0);
    all.swap_remove(i)
}

impl Engine {
    pub fn search(&self, words: &str) -> String {
        let q: String = oxide_net::form_encode(words);
        self.url.replace("%s", &q)
    }
}

/// What typing something leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Typed {
    /// An address.
    Go(String),
    Search {
        with: Engine,
        words: String,
    },
}

impl Typed {
    pub fn url(&self) -> String {
        match self {
            Typed::Go(url) => url.clone(),
            Typed::Search { with, words } => with.search(words),
        }
    }
}

/// Reads what was typed in the address field.
pub fn typed(s: &Settings, input: &str) -> Typed {
    let input = input.trim();
    if let Some(url) = oxide_core::external::typed(input) {
        return Typed::Go(url);
    }
    if let Some(url) = oxide_core::as_address(input) {
        return Typed::Go(url);
    }
    if let Some((k, words)) = input.split_once(char::is_whitespace)
        && !words.trim().is_empty()
        && let Some(e) = all(s).into_iter().find(|e| !e.keyword.is_empty() && e.keyword == k.to_lowercase())
    {
        return Typed::Search { with: e, words: words.trim().into() };
    }
    Typed::Search { with: chosen(s), words: input.into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_typed_goes_somewhere_or_is_searched_for() {
        let mut s = Settings::default();
        assert_eq!(typed(&s, "example.com").url(), "https://example.com");
        assert_eq!(typed(&s, "oxide://settings").url(), "oxide://settings");
        assert_eq!(typed(&s, "rust & wgpu").url(), "https://duckduckgo.com/?q=rust+%26+wgpu");
        assert_eq!(typed(&s, "w ferric oxide").url(), "https://en.wikipedia.org/w/index.php?search=ferric+oxide");
        assert_eq!(typed(&s, "w").url(), "https://duckduckgo.com/?q=w");
        s.set("search.engine", "Ecosia");
        assert_eq!(typed(&s, "a b").url(), "https://www.ecosia.org/search?q=a+b");
        s.set("search.own", "Mine | w | https://my.test/%s/find\nbroken | x | nowhere\nNo place | y | https://my.test/");
        assert_eq!(s.lines("search.own").count(), 1);
        assert_eq!(typed(&s, "w a").url(), "https://my.test/a/find", "the user's keyword wins");
        s.set("search.engine", "Mine");
        assert_eq!(typed(&s, "a").url(), "https://my.test/a/find");
        s.reset("search.own");
        assert_eq!(chosen(&s).name, "DuckDuckGo", "an engine that is gone");
    }
}
