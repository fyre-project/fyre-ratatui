//! Native Ratatui 0.30.2 renderer and runtime for Fyre VML 2.0 (`text/ratatui+vml`)
//! and VSS 1.0 (`text/ratatui+vss`).
//!
//! # Modules
//! - [`store`] — O(1) reactive DOM store applying atomic [`fyre_bridge::RenderCommit`] operations.
//! - [`style`] — Authentic Ratatui VSS modifier parser, color-depth adapter, and style resolver.
//! - [`engine`] — [`FyreTabSession`], [`FyreEngine`], and [`dialect_capabilities()`].
//! - [`renderer`] — Native Ratatui 0.30.2 `Frame` widget renderer, hit-testing, and overlays.
//! - [`testing`] — Deterministic `TestBackend` snapshot and ANSI dump helpers.

pub use fyre_bridge;

pub mod engine;
pub mod renderer;
pub mod store;
pub mod style;
pub mod testing;

pub use engine::{FyreEngine, FyreTabSession, dialect_capabilities};
pub use renderer::{
    RenderContext, centered_rect, rect_contains, render_session, render_session_to_buffer,
};
pub use store::{FyreStore, StoredNode};
pub use style::{
    RatatuiBorderSpec, RatatuiPadding, RatatuiResolvedStyle, RatatuiSize, adapt_color,
    apply_element_attributes, parse_alignment, parse_and_apply_modifiers, parse_color,
    parse_padding, parse_size, probe_modifier_signature, resolve_node_style,
    split_modifier_statements,
};
pub use testing::{
    buffer_to_ansi, buffer_to_string, render_to_ansi, render_to_buffer, render_to_string,
};
