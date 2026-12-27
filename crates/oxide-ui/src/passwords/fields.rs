//! The fields of a page where somebody signs in, signs up or changes their password, found in
//! the document as the browser has it. No page is asked for them, and none hears of it.

use std::collections::HashSet;

use oxide_core::page::Page;
use oxide_html::{Document, NodeId, form};
use oxide_pass::Secret;

/// The fields that belong together: those of one form, or all that are in none.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Login {
    pub user: Option<NodeId>,
    /// For the password that somebody has.
    pub current: Vec<NodeId>,
    /// For one that they are to have from now on.
    pub new: Vec<NodeId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    User,
    Current,
    New,
}

impl Login {
    pub fn part(&self, n: NodeId) -> Option<Part> {
        match n {
            n if self.user == Some(n) => Some(Part::User),
            n if self.current.contains(&n) => Some(Part::Current),
            n if self.new.contains(&n) => Some(Part::New),
            _ => None,
        }
    }

    pub fn passwords(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.current.iter().chain(&self.new).copied()
    }

    /// The user name and the password that are in the fields now. (That of a new one, if there
    /// is one.)
    pub fn typed(&self, page: &Page) -> Option<(String, Secret)> {
        let value = |n: NodeId| page.form.value(&page.document, n);
        let password = self.new.iter().chain(&self.current).map(|n| Secret::new(value(*n))).find(|v| !v.is_empty())?;
        Some((self.user.map(value).unwrap_or_default().trim().to_string(), password))
    }
}

/// More fields than this in a page aren't looked at.
const MOST: usize = 2000;

struct Field {
    node: NodeId,
    form: Option<NodeId>,
    password: bool,
    /// Its `autocomplete`, in lower case.
    hint: String,
    /// It says that it is for a user name, by its name.
    named: bool,
    email: bool,
}

impl Field {
    fn has(&self, word: &str) -> bool {
        self.hint.split_ascii_whitespace().any(|w| w == word)
    }
}

/// `passwords`: fields that were for a password before, which a page may show in clear for a
/// moment.
fn field(doc: &Document, n: NodeId, passwords: &HashSet<NodeId>) -> Option<Field> {
    let e = doc.element(n)?;
    let ty = form::input_type(doc, n)?;
    if !matches!(ty.as_str(), "password" | "text" | "email" | "tel") || e.attr("disabled").is_some() || e.attr("readonly").is_some() {
        return None;
    }
    let hint = e.attr("autocomplete").unwrap_or_default().chars().take(200).collect::<String>().to_ascii_lowercase();
    // A code that counts once, or a card's.
    if hint.split_ascii_whitespace().any(|w| w == "one-time-code" || w.starts_with("cc-")) {
        return None;
    }
    let form = e.attr("form").and_then(|id| by_id(doc, id)).or_else(|| doc.ancestors(n).find(|a| is_form(doc, *a)));
    let named = [e.attr("name"), e.attr("id")].into_iter().flatten().any(|s| {
        let s = s.chars().take(100).collect::<String>().to_ascii_lowercase();
        ["user", "login", "email", "account", "identifier"].iter().any(|w| s.contains(w))
    });
    Some(Field { node: n, form, password: ty == "password" || passwords.contains(&n), hint, named, email: ty == "email" })
}

fn is_form(doc: &Document, n: NodeId) -> bool {
    doc.element(n).is_some_and(|e| &*e.name == "form")
}

fn by_id(doc: &Document, id: &str) -> Option<NodeId> {
    doc.elements_by_tag("form").find(|n| doc.element(*n).is_some_and(|e| e.id.as_deref() == Some(id)))
}

/// Its fields, also those in its shadow trees.
fn fields(doc: &Document, passwords: &HashSet<NodeId>) -> Vec<Field> {
    let trees = std::iter::once(Document::ROOT).chain(doc.shadow_hosts().filter_map(|h| doc.shadow_root(h)));
    let inputs = trees.flat_map(|t| doc.descendants(t)).filter(|n| doc.element(*n).is_some_and(|e| &*e.name == "input"));
    inputs.take(MOST).filter_map(|n| field(doc, n, passwords)).collect()
}

/// All of a page.
pub fn logins(doc: &Document, passwords: &HashSet<NodeId>) -> Vec<Login> {
    let all = fields(doc, passwords);
    let mut forms: Vec<Option<NodeId>> = Vec::new();
    for f in &all {
        if (f.password || f.has("username")) && !forms.contains(&f.form) {
            forms.push(f.form);
        }
    }
    forms.into_iter().map(|form| login(&all.iter().filter(|f| f.form == form).collect::<Vec<_>>())).collect()
}

fn login(all: &[&Field]) -> Login {
    let mut out = Login::default();
    let passwords: Vec<&&Field> = all.iter().filter(|f| f.password).collect();
    let said = |f: &Field| f.has("new-password") || f.has("current-password");
    let unsaid = passwords.iter().filter(|f| !said(f)).count();
    let another = passwords.iter().any(|f| said(f));
    let mut nth = 0;
    for f in &passwords {
        let new = match () {
            () if f.has("new-password") => true,
            () if f.has("current-password") => false,
            () => {
                nth += 1;
                // Two of them are one and the same, typed twice; of three the first is the old one.
                // (One beside the old one is a new one, and one beside that is it again.)
                another || unsaid == 2 || unsaid > 2 && nth > 1
            }
        };
        if new { &mut out.new } else { &mut out.current }.push(f.node);
    }
    let first = all.iter().position(|f| f.password).unwrap_or(all.len());
    let texts = || all.iter().enumerate().filter(|(_, f)| !f.password);
    out.user = texts()
        .find(|(_, f)| f.has("username"))
        // The nearest one before the password that says so, or else the nearest one.
        .or_else(|| texts().filter(|(i, f)| *i < first && (f.has("email") || f.named || f.email)).last())
        .or_else(|| texts().rfind(|(i, _)| *i < first))
        .map(|(_, f)| f.node);
    out
}

/// What somebody typed where a page asks for nothing but who they are: the first of two steps.
pub fn name_alone(page: &Page) -> Option<String> {
    let doc = &page.document;
    let all = fields(doc, &HashSet::new());
    if all.iter().any(|f| f.password) {
        return None;
    }
    let f = all.iter().find(|f| f.has("username")).or_else(|| all.iter().find(|f| f.has("email") || f.email || f.named))?;
    let v = page.form.value(doc, f.node).trim().to_string();
    (!v.is_empty() && v.len() <= 1000).then_some(v)
}

/// How long a new password may be, as the field says: at least, at most.
pub fn length(doc: &Document, n: NodeId) -> (Option<usize>, Option<usize>) {
    let of = |k| doc.element(n)?.attr(k)?.trim().parse::<usize>().ok().filter(|v| *v > 0);
    (of("minlength"), of("maxlength"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ids of the user's field, those for the password there is, and for a new one.
    fn found(html: &str) -> Vec<(String, String, String)> {
        let doc = oxide_html::parse(html);
        let id = |n: &NodeId| doc.element(*n).and_then(|e| e.id.as_deref().map(str::to_string)).unwrap_or_default();
        let ids = |v: &[NodeId]| v.iter().map(id).collect::<Vec<_>>().join(" ");
        logins(&doc, &HashSet::new()).iter().map(|l| (l.user.as_ref().map(id).unwrap_or_default(), ids(&l.current), ids(&l.new))).collect()
    }

    #[track_caller]
    fn is(html: &str, want: &[(&str, &str, &str)]) {
        let all = found(html);
        let all: Vec<_> = all.iter().map(|(a, b, c)| (a.as_str(), b.as_str(), c.as_str())).collect();
        assert_eq!(all, want);
    }

    #[test]
    fn a_sign_in_is_a_name_and_a_password() {
        is("<form><input id=u name=user><input id=p type=password></form>", &[("u", "p", "")]);
        is("<input id=q><form><input id=x type=hidden><input id=u type=email><input id=p type=PASSWORD></form>", &[("u", "p", "")]);
        is("<div><input id=u><input id=p type=password></div>", &[("u", "p", "")]);
        is("<form><input id=p type=password></form>", &[("", "p", "")]);
        is("<form><input id=u autocomplete='section-a username'></form>", &[("u", "", "")]);
        is("<form><input id=q name=q><input id=e type=email></form>", &[]);
        is("<form id=f></form><input id=u form=f><input id=p type=password form=f>", &[("u", "p", "")]);
    }

    #[test]
    fn a_new_password_is_told_from_the_old_one() {
        is("<form><input id=u><input id=a type=password><input id=b type=password></form>", &[("u", "", "a b")]);
        is("<form><input id=o type=password><input id=a type=password><input id=b type=password></form>", &[("", "o", "a b")]);
        is("<form><input id=m type=email><input id=a type=password autocomplete=new-password></form>", &[("m", "", "a")]);
        is("<form><input id=o type=password autocomplete=current-password><input id=a type=password></form>", &[("", "o", "a")]);
        is(
            "<form><input id=o type=password autocomplete=current-password><input id=a type=password autocomplete=new-password><input id=b type=password></form>",
            &[("", "o", "a b")],
        );
    }

    #[test]
    fn what_is_near_it_isnt_the_name() {
        is("<form><input id=mail type=email><input id=city><input id=p type=password></form>", &[("mail", "p", "")]);
        is("<form><input id=u name=login><input id=c autocomplete=one-time-code><input id=p type=password></form>", &[("u", "p", "")]);
        is("<form><input id=n autocomplete=cc-number><input id=p type=password disabled></form>", &[]);
        is("<form><input id=a type=password></form><form><input id=u><input id=b type=password></form>", &[("", "a", ""), ("u", "b", "")]);
    }
}
