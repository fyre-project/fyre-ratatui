//! Full 16-screen interactive TUI showcase kit for Fyre Ratatui (`text/ratatui+vml`, `text/ratatui+vss`).

pub mod app;
pub mod controller;
pub mod fixtures;
pub mod routes;
pub mod vss_fixtures;

pub use app::{SIDEBAR_BREAKPOINT_COLS, ShowcaseApp};
pub use controller::{InspectorTab, ShellFocus, ShowcaseController};
pub use fixtures::{ResiliencyFault, ShowcaseState};
pub use routes::{ShowcaseRoute, TargetPreset};
pub use vss_fixtures::{RATATUI_VSS, TOKENS_VSS};
