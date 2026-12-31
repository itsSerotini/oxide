//! Oxide browser chrome.
//!
//! - [`tokens`]: the design system (palette, 4px grid, type scale, motion).
//! - [`ui`]: an immediate-mode layer on top of `oxide-gfx` scenes.
//! - [`chrome`] / [`pages`]: the sidebar, compact top bar, framed viewport, palette.
//! - [`app`]: the borderless window and on-demand frame scheduling.

pub mod app;
pub mod arrange;
pub mod brand;
pub mod capture;
pub mod chrome;
pub mod clear_data;
mod clicks;
pub mod commands;
pub mod complaint;
pub mod devtools;
pub mod downloads;
pub mod find;
pub mod fuzzy;
pub mod gradient;
pub mod icons;
pub mod layout;
pub mod library;
mod lines;
mod looks_wrong;
pub mod motion;
pub mod notices;
pub mod page_menu;
pub mod pages;
pub mod palette;
pub mod passwords;
pub mod pickers;
pub mod popups;
pub mod questions;
pub mod scrolling;
pub mod select_popup;
pub mod settings;
pub mod settings_page;
pub mod shell;
pub mod shield;
pub mod text_field;
pub mod tokens;
pub mod ui;
pub mod updates;
pub mod webview;
pub mod widgets;

pub use app::{Opening, run, run_with, run_with_options};
pub use tokens::{DesignTokens, Theme, ThemeMode};

#[cfg(test)]
mod window_tests;
