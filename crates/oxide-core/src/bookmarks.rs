//! The user's bookmarks: links in folders, in the order the user gives them.
//!
//! There is one tree for all windows, in the profile. Everything that changes it is an
//! [`Edit`]: [`crate::profile::Profile::edit_bookmarks`] applies it to the tree as it is there
//! now, whatever other windows did to it in the meantime.

use std::collections::{HashMap, HashSet};

use url::Url;

use crate::bookmark_file::{self, Item, MAX_DEPTH, MAX_TITLE, MAX_URL};

/// The folder that the bar shows, and the one for the rest. Neither is a [`Mark`].
pub const BAR: i64 = 1;
pub const OTHER: i64 = 2;
/// The first number of a mark.
pub const FIRST: i64 = 10;
/// Links and folders together.
pub const MAX_MARKS: usize = 50_000;

/// A bookmark, or a folder of them (which has no address).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    pub id: i64,
    pub parent: i64,
    pub url: Option<String>,
    pub title: String,
    /// Unix ms.
    pub added: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// `at`: before the one that has this place in the folder; at the end without it.
    Add {
        parent: i64,
        at: Option<usize>,
        url: String,
        title: String,
    },
    AddFolder {
        parent: i64,
        at: Option<usize>,
        title: String,
    },
    Change {
        id: i64,
        title: Option<String>,
        url: Option<String>,
    },
    Move {
        ids: Vec<i64>,
        parent: i64,
        at: Option<usize>,
    },
    /// Folders go with all that is in them.
    Delete(Vec<i64>),
    /// Every bookmark of this address.
    Remove(String),
    /// By name, folders first.
    Sort(i64),
    /// What another browser had, in a folder of this name.
    Import {
        title: String,
        items: Vec<Item>,
    },
}

/// The tree. Marks of one folder are in their order, wherever others come between them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmarks {
    marks: Vec<Mark>,
    next: i64,
}

impl Default for Bookmarks {
    fn default() -> Self {
        Self { marks: Vec::new(), next: FIRST }
    }
}

/// Whether an address may be a bookmark of the user's own making: what they could type, and
/// nothing that is a script.
pub fn may_keep(url: &str) -> bool {
    url.len() <= MAX_URL && Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https" | "oxide" | "file" | "data" | "about"))
}

fn title(s: &str) -> String {
    let words: Vec<&str> = s.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty()).collect();
    words.join(" ").chars().take(MAX_TITLE).collect()
}

impl Bookmarks {
    /// `marks`: those of a folder in their order. `next`: the number of the next one.
    pub fn of(marks: Vec<Mark>, next: i64) -> Self {
        let next = marks.iter().map(|m| m.id + 1).fold(next.max(FIRST), i64::max);
        let mut b = Self { marks, next };
        b.mend();
        b
    }

    /// What damage has cut off its folder is at hand in the last one.
    fn mend(&mut self) {
        let folders: std::collections::HashMap<i64, i64> =
            self.marks.iter().filter(|m| m.url.is_none()).map(|m| (m.id, m.parent)).collect();
        for m in &mut self.marks {
            let mut at = m.parent;
            let mut steps = 0;
            while at != BAR && at != OTHER {
                steps += 1;
                match folders.get(&at) {
                    Some(&up) if steps <= MAX_DEPTH * 2 => at = up,
                    _ => {
                        m.parent = OTHER;
                        break;
                    }
                }
            }
        }
    }

    pub fn len(&self) -> usize {
        self.marks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.marks.is_empty()
    }

    pub fn next(&self) -> i64 {
        self.next
    }

    pub fn get(&self, id: i64) -> Option<&Mark> {
        self.marks.iter().find(|m| m.id == id)
    }

    pub fn is_folder(&self, id: i64) -> bool {
        id == BAR || id == OTHER || self.get(id).is_some_and(|m| m.url.is_none())
    }

    /// What is in a folder, in order.
    pub fn in_folder(&self, id: i64) -> impl Iterator<Item = &Mark> {
        self.marks.iter().filter(move |m| m.parent == id)
    }

    /// Every bookmark, folder or not.
    pub fn all(&self) -> &[Mark] {
        &self.marks
    }

    pub fn links(&self) -> impl Iterator<Item = (&str, &Mark)> {
        self.marks.iter().filter_map(|m| Some((m.url.as_deref()?, m)))
    }

    pub fn has(&self, url: &str) -> bool {
        self.links().any(|(u, _)| u == url)
    }

    /// The name of a folder.
    pub fn name(&self, id: i64) -> &str {
        match id {
            BAR => "Bookmarks bar",
            OTHER => "Other bookmarks",
            _ => self.get(id).map_or("", |m| &m.title),
        }
    }

    /// The folders around one, the outermost first, and itself.
    pub fn way_to(&self, id: i64) -> Vec<i64> {
        let mut way = vec![id];
        let mut at = id;
        while let Some(m) = self.get(at).filter(|_| way.len() <= MAX_DEPTH + 1) {
            at = m.parent;
            way.insert(0, at);
        }
        way
    }

    /// `id` and all in it.
    fn with_inside(&self, ids: &[i64]) -> std::collections::HashSet<i64> {
        let mut inside: std::collections::HashMap<i64, Vec<i64>> = Default::default();
        for m in &self.marks {
            inside.entry(m.parent).or_default().push(m.id);
        }
        let (mut all, mut todo) = (std::collections::HashSet::new(), ids.to_vec());
        while let Some(id) = todo.pop() {
            if all.insert(id) {
                todo.extend(inside.get(&id).into_iter().flatten());
            }
        }
        all
    }

    /// How many bookmarks go with these, not counting folders.
    pub fn count_in(&self, ids: &[i64]) -> usize {
        let all = self.with_inside(ids);
        self.marks.iter().filter(|m| m.url.is_some() && all.contains(&m.id)).count()
    }

    /// How deep folders go below each one that has any. (`parents`: whose each mark is.)
    fn heights(&self, parents: &HashMap<i64, i64>) -> HashMap<i64, usize> {
        let mut out: HashMap<i64, usize> = HashMap::new();
        for f in self.marks.iter().filter(|m| m.url.is_none()) {
            for (depth, up) in std::iter::successors(parents.get(&f.id), |p| parents.get(p)).take(MAX_DEPTH * 2).enumerate() {
                let h = out.entry(*up).or_default();
                *h = (*h).max(depth + 1);
            }
        }
        out
    }

    /// Puts marks into a folder, before the one with place `at` there.
    fn put(&mut self, new: Vec<Mark>, parent: i64, at: Option<usize>) {
        let place = at.and_then(|at| self.marks.iter().enumerate().filter(|(_, m)| m.parent == parent).nth(at)).map(|(i, _)| i);
        let i = place.unwrap_or(self.marks.len());
        self.marks.splice(i..i, new);
    }

    fn new_mark(&mut self, parent: i64, url: Option<String>, title: String, added: i64) -> Mark {
        let id = self.next;
        self.next += 1;
        Mark { id, parent, url, title, added }
    }

    /// Does it, as far as it can be done. False if nothing changed. `now`: Unix ms.
    pub fn apply(&mut self, edit: &Edit, now: i64) -> bool {
        match edit {
            Edit::Add { parent, at, url, title: t } => {
                if !self.is_folder(*parent) || !may_keep(url) || self.marks.len() >= MAX_MARKS {
                    return false;
                }
                let t = Some(title(t)).filter(|t| !t.is_empty()).unwrap_or_else(|| crate::title_for_url(url));
                let m = self.new_mark(*parent, Some(url.clone()), t, now);
                self.put(vec![m], *parent, *at);
                true
            }
            Edit::AddFolder { parent, at, title: t } => {
                if !self.is_folder(*parent) || self.marks.len() >= MAX_MARKS || self.way_to(*parent).len() > MAX_DEPTH {
                    return false;
                }
                let t = Some(title(t)).filter(|t| !t.is_empty()).unwrap_or_else(|| "New folder".into());
                let m = self.new_mark(*parent, None, t, now);
                self.put(vec![m], *parent, *at);
                true
            }
            Edit::Change { id, title: t, url } => {
                let Some(m) = self.marks.iter_mut().find(|m| m.id == *id) else { return false };
                let old = m.clone();
                if let Some(t) = t.as_deref().map(title).filter(|t| !t.is_empty()) {
                    m.title = t;
                }
                if let Some(u) = url.as_ref().filter(|u| m.url.is_some() && may_keep(u)) {
                    m.url = Some(u.clone());
                }
                *m != old
            }
            Edit::Move { ids, parent, at } => {
                if !self.is_folder(*parent) || self.way_to(*parent).iter().any(|w| ids.contains(w)) {
                    return false;
                }
                let depth = self.way_to(*parent).len();
                let parents: HashMap<i64, i64> = self.marks.iter().map(|m| (m.id, m.parent)).collect();
                let heights = self.heights(&parents);
                let folders: HashSet<i64> = self.marks.iter().filter(|m| m.url.is_none()).map(|m| m.id).collect();
                let fits = |id: i64| !folders.contains(&id) || depth + heights.get(&id).copied().unwrap_or(0) <= MAX_DEPTH;
                let moves: HashSet<i64> = ids.iter().copied().filter(|&id| parents.contains_key(&id) && fits(id)).collect();
                // What is in a folder that moves goes with it, and stays in it.
                let goes_along = |id: i64| std::iter::successors(parents.get(&id), |p| parents.get(p)).any(|p| moves.contains(p));
                // Which one of those that move each is.
                let mut nth: HashMap<i64, usize> = HashMap::new();
                for &id in ids.iter().filter(|id| moves.contains(id) && !goes_along(**id)) {
                    let n = nth.len();
                    nth.entry(id).or_insert(n);
                }
                if nth.is_empty() {
                    return false;
                }
                let before = self.marks.clone();
                // The place is meant as the folder is now, with those that move still there.
                let goal = at.and_then(|at| self.in_folder(*parent).skip(at).find(|m| !nth.contains_key(&m.id))).map(|m| m.id);
                let (mut moving, stay): (Vec<Mark>, Vec<Mark>) =
                    std::mem::take(&mut self.marks).into_iter().partition(|m| nth.contains_key(&m.id));
                self.marks = stay;
                moving.sort_by_key(|m| nth[&m.id]);
                moving.iter_mut().for_each(|m| m.parent = *parent);
                let i = goal.and_then(|g| self.marks.iter().position(|m| m.id == g)).unwrap_or(self.marks.len());
                self.marks.splice(i..i, moving);
                self.marks != before
            }
            Edit::Delete(ids) => {
                let ids: Vec<i64> = ids.iter().copied().filter(|&id| id >= FIRST).collect();
                let all = self.with_inside(&ids);
                let n = self.marks.len();
                self.marks.retain(|m| !all.contains(&m.id));
                self.marks.len() != n
            }
            Edit::Remove(url) => {
                let n = self.marks.len();
                self.marks.retain(|m| m.url.as_ref() != Some(url));
                self.marks.len() != n
            }
            Edit::Sort(folder) => {
                let mut sorted: Vec<Mark> = self.in_folder(*folder).cloned().collect();
                sorted.sort_by_cached_key(|m| (m.url.is_some(), m.title.to_lowercase()));
                let mut sorted = sorted.into_iter();
                let before = self.marks.clone();
                for m in self.marks.iter_mut().filter(|m| m.parent == *folder) {
                    *m = sorted.next().expect("as many as before");
                }
                self.marks != before
            }
            Edit::Import { title: t, items } => {
                if items.is_empty() || self.marks.len() >= MAX_MARKS {
                    return false;
                }
                let folder = self.new_mark(OTHER, None, title(t), now);
                let mut todo = vec![(folder.id, 2, items)];
                self.marks.push(folder);
                while let Some((parent, depth, items)) = todo.pop() {
                    for item in items {
                        if self.marks.len() >= MAX_MARKS {
                            return true;
                        }
                        match item {
                            // (Only what is of the web, whoever made the list.)
                            Item::Link { url, title: t, added } if bookmark_file::allowed(url) => {
                                let added = added.and_then(|a| a.checked_mul(1000)).filter(|a| (0..=now).contains(a)).unwrap_or(now);
                                let m = self.new_mark(parent, Some(url.clone()), title(t), added);
                                self.marks.push(m);
                            }
                            Item::Link { .. } => {}
                            Item::Folder { name, items } => {
                                let inside = if depth < MAX_DEPTH {
                                    let m = self.new_mark(parent, None, title(name), now);
                                    let id = m.id;
                                    self.marks.push(m);
                                    id
                                } else {
                                    parent
                                };
                                todo.push((inside, depth + 1, items));
                            }
                        }
                    }
                }
                true
            }
        }
    }

    /// A folder as other browsers take it.
    fn items_of(inside: &HashMap<i64, Vec<&Mark>>, id: i64, depth: usize) -> Vec<Item> {
        if depth > MAX_DEPTH + 2 {
            return Vec::new();
        }
        let item = |m: &Mark| match &m.url {
            Some(u) => Item::Link { url: u.clone(), title: m.title.clone(), added: Some(m.added / 1000) },
            None => Item::Folder { name: m.title.clone(), items: Self::items_of(inside, m.id, depth + 1) },
        };
        inside.get(&id).into_iter().flatten().map(|m| item(m)).collect()
    }

    /// All of it as a file for another browser, or for this one later.
    pub fn to_file(&self) -> String {
        let mut inside: HashMap<i64, Vec<&Mark>> = HashMap::new();
        self.marks.iter().for_each(|m| inside.entry(m.parent).or_default().push(m));
        let folder = |id| Item::Folder { name: self.name(id).into(), items: Self::items_of(&inside, id, 1) };
        bookmark_file::write(&[folder(BAR), folder(OTHER)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(b: &Bookmarks, folder: i64) -> Vec<&str> {
        b.in_folder(folder).map(|m| m.title.as_str()).collect()
    }

    fn with(names: &[&str]) -> Bookmarks {
        let mut b = Bookmarks::default();
        for n in names {
            assert!(b.apply(&Edit::Add { parent: BAR, at: None, url: format!("https://{n}.test/"), title: n.to_string() }, 5));
        }
        b
    }

    #[test]
    fn bookmarks_can_be_put_in_order() {
        let mut b = with(&["a", "b", "c", "d"]);
        let id = |b: &Bookmarks, n: &str| b.all().iter().find(|m| m.title == n).unwrap().id;
        let (x, y) = (id(&b, "c"), id(&b, "d"));
        assert!(b.apply(&Edit::Move { ids: vec![x, y], parent: BAR, at: Some(0) }, 0));
        assert_eq!(names(&b, BAR), ["c", "d", "a", "b"]);
        // Before itself, or the one after it, is where it is.
        assert!(!b.apply(&Edit::Move { ids: vec![y], parent: BAR, at: Some(1) }, 0));
        assert!(!b.apply(&Edit::Move { ids: vec![y], parent: BAR, at: Some(2) }, 0));
        assert!(b.apply(&Edit::AddFolder { parent: BAR, at: Some(1), title: " Read\n later ".into() }, 0));
        let folder = id(&b, "Read later");
        assert!(b.apply(&Edit::Move { ids: vec![x, y], parent: folder, at: None }, 0));
        assert_eq!((names(&b, BAR), names(&b, folder)), (vec!["Read later", "a", "b"], vec!["c", "d"]));
        assert_eq!(b.way_to(folder), [BAR, folder]);
        // Not into itself, nor what is in it.
        b.apply(&Edit::AddFolder { parent: folder, at: None, title: "in".into() }, 0);
        let inner = id(&b, "in");
        for to in [folder, inner] {
            assert!(!b.apply(&Edit::Move { ids: vec![folder], parent: to, at: None }, 0));
        }
        assert!(b.apply(&Edit::Sort(folder), 0) && names(&b, folder) == ["in", "c", "d"]);
        assert_eq!(b.count_in(&[folder]), 2);
        assert!(b.apply(&Edit::Delete(vec![folder, BAR]), 0));
        assert_eq!((b.len(), names(&b, BAR)), (2, vec!["a", "b"]));
    }

    #[test]
    fn edits_that_cannot_be_do_nothing() {
        let mut b = with(&["a"]);
        let before = b.clone();
        for url in ["javascript:alert(1)", "vbscript:x", "blob:https://a.test/1", "no address"] {
            assert!(!b.apply(&Edit::Add { parent: BAR, at: None, url: url.into(), title: "x".into() }, 0), "{url}");
            assert!(!b.apply(&Edit::Change { id: FIRST, title: None, url: Some(url.into()) }, 0), "{url}");
        }
        assert!(!b.apply(&Edit::Add { parent: 99, at: None, url: "https://x.test/".into(), title: "x".into() }, 0));
        assert!(!b.apply(&Edit::Add { parent: FIRST, at: None, url: "https://x.test/".into(), title: "x".into() }, 0));
        assert_eq!(b, before);
        // Folders have an end to how deep they go, also by moving.
        let mut at = OTHER;
        while b.apply(&Edit::AddFolder { parent: at, at: None, title: "f".into() }, 0) {
            at = b.next() - 1;
        }
        assert_eq!(b.way_to(at).len(), MAX_DEPTH + 1);
        b.apply(&Edit::AddFolder { parent: BAR, at: None, title: "g".into() }, 0);
        let g = b.next() - 1;
        let first = b.in_folder(OTHER).next().unwrap().id;
        assert!(!b.apply(&Edit::Move { ids: vec![first], parent: g, at: None }, 0));
    }

    #[test]
    fn an_import_keeps_its_folders_and_no_scripts() {
        let link = |u: &str| Item::Link { url: u.into(), title: "t".into(), added: Some(7) };
        let items = vec![
            link("https://a.test/"),
            Item::Folder { name: "F".into(), items: vec![link("javascript:alert(1)"), link("oxide://settings"), link("https://b.test/")] },
        ];
        let mut b = with(&["a"]);
        assert!(b.apply(&Edit::Import { title: "Imported".into(), items }, 1_000_000));
        let folder = b.in_folder(OTHER).next().unwrap().id;
        assert_eq!(names(&b, folder), ["t", "F"]);
        assert_eq!((b.links().count(), b.links().nth(1).unwrap().1.added), (3, 7000));
        // And out again.
        let again = bookmark_file::read(b.to_file().as_bytes()).unwrap();
        assert_eq!((again.links, again.skipped, again.items.len()), (3, 0, 2));
    }

    #[test]
    fn a_damaged_tree_can_be_read() {
        let m = |id, parent, url: Option<&str>| Mark { id, parent, url: url.map(Into::into), title: "x".into(), added: 0 };
        // Two folders in each other, one in a link, and one in nothing.
        let b =
            Bookmarks::of(vec![m(10, 11, None), m(11, 10, None), m(12, 13, None), m(13, BAR, Some("https://a.test/")), m(14, 77, None)], 0);
        assert_eq!(b.next(), 15);
        for mark in b.all() {
            assert!([BAR, OTHER].contains(&b.way_to(mark.id)[0]), "{mark:?}");
        }
    }
}
