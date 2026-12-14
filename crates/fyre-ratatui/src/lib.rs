//! Native Ratatui 0.30.2 renderer and runtime for Fyre VML 2.0 (`text/ratatui+vml`)
//! and VSS 1.0 (`text/ratatui+vss`).
//!
//! # Modules
//! - [`capabilities`] — [`FyreCapability`] trait and 4 built-in TUI capabilities (OSC-52 clipboard,
//!   BEL/flash haptics, OSC-9/777/99 notifications, interactive TUI file picker).
//! - [`registry`] — Public [`FyreElementRegistry`], [`FyreElementDescriptor`], panic/Result fault
//!   isolation (`FYRE-VIEW-001`), native functions, and [`SafeAttributes`] (`FYRE-ATTR-001`).
//! - [`store`] — O(1) reactive DOM store applying all 13 atomic [`fyre_bridge::RenderOp`]s,
//!   sequence-gap validation (`FYRE-BRIDGE-001`), WAI-ARIA attributes, and `$binding` updates.
//! - [`style`] — Authentic Ratatui VSS modifier parser, custom [`ModifierRegistry`], 512-entry
//!   LRU cache, 32 KiB inline cap, 128-modifier cap, color-depth adapter, and style resolver.
//! - [`media`] — `<AsyncImage>` half-block/ASCII renderer with bounded LRU cache and `<Image>` icons.
//! - [`runtime`] — Deep-link router, 64 KiB restorable session state, reachability monitor, and
//!   OSC-11 light/dark terminal color scheme detection.
//! - [`devtools`] — Local HTTP/JSON-RPC/MCP [`FyreDevToolsServer`] backed by `crane-mock`.
//! - [`engine`] — [`FyreTabSession`], [`FyreEngine`], and [`dialect_capabilities()`].
//! - [`renderer`] — Native Ratatui 0.30.2 `Frame` widget renderer, hit-testing, geometry sync,
//!   WAI-ARIA live regions, presentations (`Sheet` / `FullScreenCover`), and `NodeHighlightOverlay`.
//! - [`testing`] — Deterministic `TestBackend` snapshot and ANSI dump helpers.

pub use fyre_bridge;

pub mod capabilities;
pub mod devtools;
pub mod engine;
pub mod media;
pub mod registry;
pub mod renderer;
pub mod runtime;
pub mod store;
pub mod style;
pub mod testing;

pub use capabilities::{
    BellHapticsCapability, FILE_PICKER_CAPABILITY_ID, FyreCapability, FyreCapabilityRegistry,
    Osc52ClipboardCapability, OscNotificationCapability, OscNotificationProtocol,
    TuiFilePickerCapability, TuiFilePickerModal, canonical_capability_id,
};
pub use devtools::{DevToolsSnapshot, FyreDevToolsServer};
pub use engine::{
    FrozenBackSnapshot, FyreEngine, FyreTabSession, MAX_FROZEN_SNAPSHOTS, dialect_capabilities,
};
pub use media::{
    CachedImageEntry, FyreImageBitmap, FyreImageCache, MAX_CACHED_IMAGE_BYTES, MAX_CACHED_IMAGES,
    decode_image_bytes, generate_sample_bitmap, render_image_alt_fallback,
    render_image_loading_placeholder, resolve_system_icon,
};
pub use registry::{
    CustomWidgetRenderFn, FyreElementDescriptor, FyreElementRegistry, NativeFunctionCallback,
    SafeAttributes, ThrowingWidgetRenderFn, builtin_element_specs,
};
pub use renderer::{
    LIFECYCLE_NODE_ID_BASE, RenderContext, centered_rect, display_width, rect_contains,
    render_session, render_session_to_buffer,
};
pub use runtime::{
    FyreDeepLinkRouter, FyreReachabilityMonitor, FyreRestorableSessionState,
    MAX_RESTORABLE_STATE_BYTES, RestorableTabState, detect_terminal_profile,
    probe_terminal_color_scheme,
};
pub use store::{FyreAriaAttributes, FyrePendingScroll, FyreStore, StoredNode};
pub use style::{
    CustomModifierFn, MAX_INLINE_STYLE_BYTES, MAX_MODIFIERS_PER_NODE, MODIFIER_CACHE_CAPACITY,
    ModifierRegistry, RatatuiBorderSpec, RatatuiPadding, RatatuiResolvedStyle, RatatuiSize,
    adapt_color, apply_element_attributes, parse_alignment, parse_and_apply_modifiers, parse_color,
    parse_padding, parse_size, probe_modifier_signature, resolve_node_style,
    split_modifier_statements,
};
pub use testing::{
    buffer_to_ansi, buffer_to_string, render_to_ansi, render_to_buffer, render_to_string,
};
