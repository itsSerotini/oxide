//! Making the password stores of several devices alike. This is only what doesn't need a
//! network: there is no Oxide Account yet, and nothing in Oxide sends any of it anywhere.
//!
//! Whoever stands between the devices gets [`Record`]s, which are locked with a key it doesn't
//! have. It can hold them back or give old ones again, which [`join`] sees by their version.
//! It can't change one, make one up, or delete one: even the mark that an entry is gone is
//! locked with that key.

use crate::store::{Id, Store, StoreError};

/// An entry as it leaves the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub id: Id,
    /// One more with every change.
    pub version: u64,
    /// Who changed it last: a random number.
    pub device: Id,
    pub deleted: bool,
    /// Locked, with all of the above.
    pub data: Vec<u8>,
}

/// Which of two states of an entry counts. It is the same one whoever asks and in any order,
/// and no clock has a say: the one that was changed more often, and of two that were changed
/// as often at the same time the one of the higher device.
pub fn join<'a>(a: &'a Record, b: &'a Record) -> &'a Record {
    let of = |r: &'a Record| (r.version, r.device, r.deleted, &r.data);
    if of(a) >= of(b) { a } else { b }
}

/// Where the records of a user's devices meet.
pub trait SyncTarget {
    type Error;

    /// Everything it has.
    fn fetch(&mut self) -> Result<Vec<Record>, Self::Error>;
    /// Keeps these, each only if [`join`] prefers it to what is there.
    fn put(&mut self, records: &[Record]) -> Result<(), Self::Error>;
}

#[derive(Debug)]
pub enum SyncError<E> {
    Store(StoreError),
    Target(E),
}

/// Makes the store and the target alike.
pub fn sync<T: SyncTarget>(store: &mut Store, target: &mut T) -> Result<(), SyncError<T::Error>> {
    let theirs = target.fetch().map_err(SyncError::Target)?;
    store.take(&theirs).map_err(SyncError::Store)?;
    let mut known: std::collections::HashMap<Id, &Record> = std::collections::HashMap::new();
    for r in &theirs {
        // (It may send one more than once.)
        known.entry(r.id).and_modify(|k| *k = join(k, r)).or_insert(r);
    }
    let mut mine = store.records().map_err(SyncError::Store)?;
    mine.retain(|m| known.get(&m.id) != Some(&m));
    target.put(&mine).map_err(SyncError::Target)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::origin::Origin;
    use crate::secret::Secret;
    use crate::store::tests::{Fake, Folder, open};

    /// Stands in for the server.
    #[derive(Default)]
    struct InMemory(HashMap<Id, Record>);

    impl SyncTarget for InMemory {
        type Error = ();
        fn fetch(&mut self) -> Result<Vec<Record>, ()> {
            Ok(self.0.values().cloned().collect())
        }
        fn put(&mut self, records: &[Record]) -> Result<(), ()> {
            for r in records {
                let best = self.0.get(&r.id).map_or(r, |have| join(have, r)).clone();
                self.0.insert(r.id, best);
            }
            Ok(())
        }
    }

    fn sorted(s: &mut Store) -> Vec<(Id, String, String)> {
        let ids: Vec<Id> = s.list().unwrap().0.iter().map(|l| l.id).collect();
        let mut all: Vec<_> = ids
            .iter()
            .map(|id| {
                let f = s.get(id).unwrap();
                (*id, f.username, f.password.show().to_string())
            })
            .collect();
        all.sort();
        all
    }

    #[test]
    fn two_stores_become_the_same() {
        let dir = Folder::new("sync");
        let mut a = open(&dir.0.join("a.db"));
        let origin = Origin::parse("https://shop.test").unwrap();
        let p = Secret::new;
        let one = a.save(&origin, "ann", &p("qwolverine-1")).unwrap();
        let mut b = a.twin(&dir.0.join("b.db"), Box::new(Fake(2))).unwrap();
        let mut server = InMemory::default();
        let mut round = |a: &mut Store, b: &mut Store| {
            for _ in 0..2 {
                sync(a, &mut server).unwrap();
                sync(b, &mut server).unwrap();
            }
            assert_eq!(sorted(a), sorted(b));
            // It has seen nothing it could read.
            for r in server.0.values() {
                for word in [&b"qwolverine"[..], b"ann", b"bob", b"shop"] {
                    assert!(!r.data.windows(word.len()).any(|w| w == word));
                }
            }
        };
        round(&mut a, &mut b);
        assert_eq!(sorted(&mut b), [(one, "ann".into(), "qwolverine-1".into())]);
        // Each adds one and both change the same; then one deletes what the other has.
        let two = b.save(&origin, "bob", &p("qwolverine-2")).unwrap();
        a.set_password_of(&one, &p("from a"), |_| true).unwrap();
        b.set_password_of(&one, &p("from b"), |_| true).unwrap();
        round(&mut a, &mut b);
        assert_eq!(sorted(&mut a).len(), 2);
        a.delete(&two).unwrap();
        round(&mut a, &mut b);
        assert_eq!(sorted(&mut b).len(), 1);
        // The one that was changed more often counts, whoever comes first.
        b.set_password_of(&one, &p("x"), |_| true).unwrap();
        b.set_password_of(&one, &p("newest"), |_| true).unwrap();
        a.set_password_of(&one, &p("older"), |_| true).unwrap();
        round(&mut a, &mut b);
        assert_eq!(sorted(&mut a)[0].2, "newest");
    }

    #[test]
    fn a_server_can_change_nothing() {
        let dir = Folder::new("sync-bad");
        let mut a = open(&dir.0.join("a.db"));
        let origin = Origin::parse("https://shop.test").unwrap();
        let one = a.save(&origin, "ann", &Secret::new("one")).unwrap();
        let two = a.save(&origin, "bob", &Secret::new("two")).unwrap();
        let old = a.records().unwrap();
        a.set_password_of(&one, &Secret::new("new"), |_| true).unwrap();
        let before = sorted(&mut a);
        let of = |id: Id| old.iter().find(|r| r.id == id).unwrap().clone();
        let bad = [
            Record { version: 99, ..of(one) },
            Record { version: 99, deleted: true, ..of(one) },
            Record { id: two, version: 99, ..of(one) },
            Record { device: [9; 16], version: 1, ..of(two) },
            Record { id: [7; 16], ..of(two) },
            Record { version: u64::MAX, data: Vec::new(), ..of(one) },
        ];
        assert_eq!(a.take(&bad).unwrap(), 0);
        assert_eq!(a.take(&old).unwrap(), 0, "nor bring back what was");
        // Not even to a device that has yet to hear what became of it.
        let mut late = a.twin(&dir.0.join("late.db"), Box::new(Fake(2))).unwrap();
        a.delete(&two).unwrap();
        let mut all = a.records().unwrap();
        all.extend(old.clone());
        late.take(&all).unwrap();
        assert_eq!(late.records().unwrap(), a.records().unwrap());
        let before: Vec<_> = before.into_iter().filter(|e| e.0 != two).collect();
        assert_eq!(sorted(&mut late), before);
        assert_eq!(sorted(&mut a), before);
        // Another user's records aren't of this store.
        let mut other = open(&dir.0.join("b.db"));
        other.save(&origin, "eve", &Secret::new("eve")).unwrap();
        assert_eq!(a.take(&other.records().unwrap()).unwrap(), 0);
    }

    #[test]
    fn joining_is_the_same_in_any_order() {
        let r = |version, device, deleted, data: u8| Record { id: [1; 16], version, device: [device; 16], deleted, data: vec![data] };
        let all = [r(1, 1, false, 1), r(2, 1, false, 1), r(2, 2, false, 1), r(2, 2, true, 1), r(2, 2, true, 2), r(3, 1, true, 0)];
        for a in &all {
            assert_eq!(join(a, a), a);
            for b in &all {
                assert_eq!(join(a, b), join(b, a));
                for c in &all {
                    assert_eq!(join(join(a, b), c), join(a, join(b, c)));
                }
            }
        }
    }
}
