//! The one way to passwords, whoever keeps them. The browser asks a [`PasswordSource`] and
//! offers only what it can do; Oxide's own store is one like any other.

use crate::make::Rules;
use crate::origin::Origin;
use crate::secret::Secret;
use crate::store::{State, Store, StoreError};

/// The managers there are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    Oxide,
    KeePassXc,
    /// Passwords are neither kept nor filled.
    None,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Oxide, Kind::KeePassXc, Kind::None];

    /// As the setting has it.
    pub fn key(self) -> &'static str {
        match self {
            Kind::Oxide => "oxide",
            Kind::KeePassXc => "keepassxc",
            Kind::None => "none",
        }
    }

    pub fn from_key(k: &str) -> Self {
        Self::ALL.into_iter().find(|s| s.key() == k).unwrap_or_default()
    }

    pub fn title(self) -> &'static str {
        match self {
            Kind::Oxide => "Oxide Password Manager",
            Kind::KeePassXc => "KeePassXC",
            Kind::None => "None",
        }
    }
}

/// What a source can do besides finding and filling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Can {
    pub save: bool,
    pub change: bool,
    pub make: bool,
    /// Its entries are shown and changed in Oxide.
    pub list: bool,
}

/// Whether it can be asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ready {
    Yes,
    /// It takes a password that the user types here.
    NeedsPassword,
    /// The user opens it in its own window.
    Closed,
    /// The user has to connect the two first.
    Unlinked,
}

/// One of the user's accounts, for the list at a field. (No password: that comes once the
/// user has chosen.)
#[derive(Clone, PartialEq, Eq)]
pub struct Choice {
    /// The source's own number for it.
    pub id: String,
    pub username: String,
    /// What it is called there, or for which origin it is, if that isn't the page's.
    pub about: String,
    /// It is of another page of the same site.
    pub other: bool,
}

impl std::fmt::Debug for Choice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Choice(…)")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("{0}")]
    Other(&'static str),
    #[error("KeePassXC is closed, or its browser integration is off. It is under Settings > Browser Integration there.")]
    Absent,
    #[error("The database in KeePassXC is locked.")]
    Closed,
    #[error("Connect Oxide with KeePassXC first.")]
    Unlinked,
    #[error("That was refused in KeePassXC.")]
    Refused,
    #[error("KeePassXC didn't answer.")]
    Silent,
}

pub trait PasswordSource: Send {
    fn can(&self) -> Can;
    fn ready(&mut self) -> Result<Ready, SourceError>;
    /// Opens it: with the password the user typed, or by asking them in its own window.
    fn open(&mut self, password: Option<&Secret>) -> Result<(), SourceError>;
    /// What there is for a page.
    fn find(&mut self, page: &Origin) -> Result<Vec<Choice>, SourceError>;
    /// The user name and password of the one the user has chosen for this page.
    fn get(&mut self, page: &Origin, id: &str) -> Result<(String, Secret), SourceError>;
    fn save(&mut self, page: &Origin, username: &str, password: &Secret) -> Result<(), SourceError>;
    /// Gives an entry another password.
    fn change(&mut self, page: &Origin, id: &str, username: &str, password: &Secret) -> Result<(), SourceError>;
    fn make(&mut self, rules: Rules) -> Result<Secret, SourceError>;
}

/// Oxide's own.
pub struct Own<'a> {
    pub store: &'a mut Store,
    /// Entries of other origins of the same site are offered too.
    pub wide: bool,
}

fn number(id: &str) -> Result<crate::store::Id, SourceError> {
    u128::from_str_radix(id, 16).map(u128::to_be_bytes).map_err(|_| StoreError::Gone.into())
}

/// The number of an entry as text.
pub fn text(id: &crate::store::Id) -> String {
    format!("{:032x}", u128::from_be_bytes(*id))
}

impl PasswordSource for Own<'_> {
    fn can(&self) -> Can {
        Can { save: true, change: true, make: true, list: true }
    }

    fn ready(&mut self) -> Result<Ready, SourceError> {
        Ok(match self.store.state()? {
            State::New | State::Open => Ready::Yes,
            State::Locked => Ready::NeedsPassword,
        })
    }

    fn open(&mut self, password: Option<&Secret>) -> Result<(), SourceError> {
        Ok(self.store.unlock(password.ok_or(StoreError::Locked)?)?)
    }

    fn find(&mut self, page: &Origin) -> Result<Vec<Choice>, SourceError> {
        let about = |l: &crate::store::Login| if l.origin == *page { l.name.clone() } else { l.origin.to_string() };
        Ok(self
            .store
            .find(page, self.wide)?
            .into_iter()
            .map(|l| Choice { id: text(&l.id), about: about(&l), other: l.origin != *page, username: l.username })
            .collect())
    }

    fn get(&mut self, page: &Origin, id: &str) -> Result<(String, Secret), SourceError> {
        let f = self.store.get(&number(id)?)?;
        // (It may have been changed since the list was shown.)
        if !f.origin.is_for(page, self.wide) {
            return Err(StoreError::Gone.into());
        }
        Ok((f.username, f.password))
    }

    fn save(&mut self, page: &Origin, username: &str, password: &Secret) -> Result<(), SourceError> {
        self.store.save(page, username, password)?;
        Ok(())
    }

    fn change(&mut self, page: &Origin, id: &str, _: &str, password: &Secret) -> Result<(), SourceError> {
        Ok(self.store.set_password_of(&number(id)?, password, |o| o.is_for(page, self.wide))?)
    }

    fn make(&mut self, rules: Rules) -> Result<Secret, SourceError> {
        Ok(crate::make::password(rules))
    }
}

/// What to ask the user after they signed in somewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offer {
    /// It is known as it is.
    Nothing,
    New,
    /// Another password for this entry.
    Change(String),
}

/// Compares what was sent with what is known. Without a user name (a page that asks for the
/// new password alone) the one entry there is is meant, if there is one. One of another page
/// of the site is never changed from here: the question names only this page.
pub fn offer(source: &mut dyn PasswordSource, page: &Origin, username: &str, password: &Secret) -> Result<Offer, SourceError> {
    let can = source.can();
    let all = source.find(page)?;
    let same: Vec<&Choice> = match username {
        "" if all.len() == 1 && !all[0].other => all.iter().collect(),
        _ => all.iter().filter(|c| c.username == username).collect(),
    };
    for c in &same {
        if source.get(page, &c.id)?.1 == *password {
            return Ok(Offer::Nothing);
        }
    }
    Ok(match same.iter().find(|c| !c.other) {
        Some(c) if can.change => Offer::Change(c.id.clone()),
        None if can.save => Offer::New,
        _ => Offer::Nothing,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{Folder, open};

    #[test]
    fn a_password_is_offered_once_and_changed_where_it_is() {
        let dir = Folder::new("offer");
        let mut store = open(&dir.0.join("p.db"));
        let mut s = Own { store: &mut store, wide: false };
        let page = Origin::parse("https://a.test").unwrap();
        let p = Secret::new;
        assert_eq!(offer(&mut s, &page, "ann", &p("1")).unwrap(), Offer::New);
        s.save(&page, "ann", &p("1")).unwrap();
        assert_eq!(offer(&mut s, &page, "ann", &p("1")).unwrap(), Offer::Nothing);
        assert_eq!(offer(&mut s, &page, "bob", &p("1")).unwrap(), Offer::New);
        let Offer::Change(id) = offer(&mut s, &page, "ann", &p("2")).unwrap() else { panic!() };
        assert_eq!(offer(&mut s, &page, "", &p("2")).unwrap(), Offer::Change(id.clone()), "there is only one it can be");
        s.change(&page, &id, "ann", &p("2")).unwrap();
        assert_eq!(s.get(&page, &id).unwrap().1.show(), "2");
        s.save(&page, "bob", &p("3")).unwrap();
        assert_eq!(offer(&mut s, &page, "", &p("4")).unwrap(), Offer::New);
        // Not for another page, though somebody has its number.
        let other = Origin::parse("https://b.test").unwrap();
        assert!(s.get(&other, &id).is_err() && s.change(&other, &id, "ann", &p("5")).is_err() && s.get(&page, "x").is_err());
    }
}
