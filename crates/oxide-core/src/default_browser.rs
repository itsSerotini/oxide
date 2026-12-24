//! Whether the links of other programs open in Oxide, and where the user changes that. The
//! choice is theirs alone: Oxide only looks, and opens the page of Windows' settings for it.
//! What is written, and what never is: [`oxide_setup::browser`].

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// Links open in Oxide.
    Chosen,
    /// They open in another browser.
    Other,
    /// This Oxide can't be chosen, and why.
    Cannot(&'static str),
}

#[cfg(windows)]
mod system {
    use oxide_setup::SETUP;
    use oxide_setup::browser::{Chosen, chosen, open_choice};
    use oxide_setup::install::{Place, register_browser};

    use super::Standing;

    /// Where this Oxide is installed, if it is.
    fn place() -> Result<Place, &'static str> {
        let not = "Only an installed Oxide can open the links of other programs.";
        let exe = std::env::current_exe().map_err(|_| not)?;
        let dir = exe.parent().filter(|d| d.join(SETUP).exists()).ok_or(not)?;
        let place = Place::of(dir).map_err(|_| not)?;
        if place.root().is_some() { Err("This Oxide is only being tried out: Windows doesn't know of it.") } else { Ok(place) }
    }

    /// Takes a moment.
    pub fn look() -> Standing {
        match place() {
            Err(why) => Standing::Cannot(why),
            Ok(_) if chosen() == Chosen::Oxide => Standing::Chosen,
            Ok(_) => Standing::Other,
        }
    }

    /// Opens the page of Windows' settings where the user chooses. Oxide is on the list there.
    pub fn choose() -> Result<(), String> {
        let place = place()?;
        // An older version may have installed it, or something may have taken it away.
        register_browser(&place).and_then(|()| open_choice()).map_err(|e| format!("{e:#}"))
    }
}

#[cfg(not(windows))]
mod system {
    const NOT: &str = "Oxide can't be chosen on this system yet.";

    pub fn look() -> super::Standing {
        super::Standing::Cannot(NOT)
    }

    pub fn choose() -> Result<(), String> {
        Err(NOT.into())
    }
}

pub use system::{choose, look};

#[cfg(test)]
mod tests {
    /// This program is in no folder of Oxide's: nothing is registered, and no window opens.
    #[test]
    fn what_is_not_installed_cannot_be_chosen() {
        assert!(matches!(super::look(), super::Standing::Cannot(_)));
        assert!(super::choose().is_err());
    }
}
