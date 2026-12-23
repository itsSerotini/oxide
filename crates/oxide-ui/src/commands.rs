//! Browser commands: everything reachable from a shortcut, a button or the palette.

use crate::icons::Icon;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    NewTab,
    CloseTab,
    Reload,
    Back,
    Forward,
    DuplicateTab,
    NextTab,
    PrevTab,
    ToggleMute,
    ToggleSidebar,
    ToggleZen,
    ToggleSplit,
    ToggleTheme,
    FollowSystemTheme,
    OpenAddress,
    OpenDesignSystem,
    About,
    ClearBrowsingData,
    Downloads,
    AdBlocker,
    CheckForUpdates,
    ToggleDevTools,
    PickElement,
    SwitchWorkspace(usize),
}

impl Command {
    /// Commands listed in the palette (workspace switching is added per workspace).
    pub const PALETTE: &[Command] = &[
        Command::NewTab,
        Command::CloseTab,
        Command::Reload,
        Command::DuplicateTab,
        Command::ToggleSidebar,
        Command::ToggleZen,
        Command::ToggleSplit,
        Command::ToggleMute,
        Command::ToggleTheme,
        Command::FollowSystemTheme,
        Command::OpenDesignSystem,
        Command::Back,
        Command::Forward,
        Command::About,
        Command::Downloads,
        Command::AdBlocker,
        Command::ClearBrowsingData,
        Command::CheckForUpdates,
        Command::ToggleDevTools,
        Command::PickElement,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Command::NewTab => "New Tab",
            Command::CloseTab => "Close Tab",
            Command::Reload => "Reload Page",
            Command::Back => "Go Back",
            Command::Forward => "Go Forward",
            Command::DuplicateTab => "Duplicate Tab",
            Command::NextTab => "Next Tab",
            Command::PrevTab => "Previous Tab",
            Command::ToggleMute => "Mute / Unmute Tab",
            Command::ToggleSidebar => "Toggle Sidebar",
            Command::ToggleZen => "Toggle Zen Mode",
            Command::ToggleSplit => "Toggle Split View",
            Command::ToggleTheme => "Switch Light / Dark",
            Command::FollowSystemTheme => "Follow System Appearance",
            Command::OpenAddress => "Open Address",
            Command::OpenDesignSystem => "Open Design System",
            Command::About => "About Oxide",
            Command::ClearBrowsingData => "Clear Browsing Data…",
            Command::Downloads => "Downloads",
            Command::AdBlocker => "Ad Blocker",
            Command::CheckForUpdates => "Check for Updates",
            Command::ToggleDevTools => "Toggle Developer Tools",
            Command::PickElement => "Inspect Element",
            Command::SwitchWorkspace(_) => "Switch Workspace",
        }
    }

    pub fn shortcut(self) -> &'static str {
        match self {
            Command::NewTab => "Ctrl T",
            Command::CloseTab => "Ctrl W",
            Command::Reload => "Ctrl R",
            Command::Back => "Alt ←",
            Command::Forward => "Alt →",
            Command::NextTab => "Ctrl Tab",
            Command::PrevTab => "Ctrl Shift Tab",
            Command::ToggleSidebar => "Ctrl B",
            Command::ToggleZen => "Ctrl Alt S",
            Command::ToggleSplit => "Ctrl \\",
            Command::OpenAddress => "Ctrl L",
            Command::ClearBrowsingData => "Ctrl Shift Del",
            Command::Downloads => "Ctrl J",
            Command::ToggleDevTools => "F12",
            Command::PickElement => "Ctrl Shift C",
            Command::SwitchWorkspace(0) => "Alt 1",
            Command::SwitchWorkspace(1) => "Alt 2",
            Command::SwitchWorkspace(2) => "Alt 3",
            _ => "",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Command::NewTab => Icon::Plus,
            Command::CloseTab => Icon::X,
            Command::Reload => Icon::RotateCw,
            Command::Back => Icon::ArrowLeft,
            Command::Forward => Icon::ArrowRight,
            Command::DuplicateTab => Icon::Copy,
            Command::NextTab => Icon::ChevronRight,
            Command::PrevTab => Icon::ArrowLeft,
            Command::ToggleMute => Icon::VolumeOff,
            Command::ToggleSidebar => Icon::PanelLeft,
            Command::ToggleZen => Icon::Maximize,
            Command::ToggleSplit => Icon::Columns,
            Command::ToggleTheme => Icon::Moon,
            Command::FollowSystemTheme => Icon::Sun,
            Command::OpenAddress => Icon::Search,
            Command::OpenDesignSystem => Icon::Layers,
            Command::About => Icon::Shield,
            Command::ClearBrowsingData => Icon::Trash,
            Command::Downloads => Icon::Download,
            Command::AdBlocker => Icon::Shield,
            Command::CheckForUpdates => Icon::RotateCw,
            Command::ToggleDevTools => Icon::Code,
            Command::PickElement => Icon::Crosshair,
            Command::SwitchWorkspace(_) => Icon::Layers,
        }
    }
}
