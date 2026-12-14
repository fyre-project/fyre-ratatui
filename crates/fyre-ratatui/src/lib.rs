//! Native Ratatui 0.30.2 renderer and runtime for Fyre VML 2.1 (`text/ratatui+vml`)
//! and VSS 1.1 (`text/ratatui+vss`), conforming to `client-spec` v1.2.0 and backed by the
//! shared hardened `fyre-bridge` (`v0.3.0`) + Zig `crane-mock` `v0.3.0` engine.
//!
//! # Modules
//! - [`capabilities`] — [`FyreCapability`] trait, terminal control-sequence sanitizers, and all 7
//!   canonical `fyre.*` capabilities (`fyre.clipboard`, `fyre.filePicker`, `fyre.share`,
//!   `fyre.haptics`, `fyre.geolocation`, `fyre.motion`, `fyre.notifications`).
//! - [`registry`] — Public [`FyreElementRegistry`], [`FyreElementDescriptor`], panic/Result fault
//!   isolation (`FYRE-VIEW-001`), native functions, 1:1 `DialectManifest`, and [`SafeAttributes`].
//! - [`store`] — Hardened transactional DOM store backed by [`fyre_bridge::NodeStore`],
//!   enforcing atomic commit rollback, `u64::MAX -> 1` sequence wraparound, cycle rejection,
//!   WAI-ARIA metadata, and strict unidirectional control state.
//! - [`style`] — Authentic Ratatui VSS modifier parser, custom [`ModifierRegistry`], 512-entry
//!   LRU cache, 32 KiB inline cap, 128-modifier cap, color-depth adapter, and style resolver.
//! - [`media`] — Hardened `<AsyncImage>` half-block/ASCII renderer with bounded LRU cache,
//!   URL/SSRF/CRLF validation, and `<Image>` system icons.
//! - [`runtime`] — Hardened deep-link router, 64 KiB restorable session state, reachability
//!   monitor, terminal profile helpers, and OSC-11 light/dark color scheme detection.
//! - `devtools` (`#[cfg(debug_assertions)]` only) — Hardened loopback-only HTTP/JSON-RPC/MCP
//!   server enforcing 256-bit Bearer token auth (`401`) and strict Origin/Host checks (`403`).
//! - [`engine`] — [`FyreTabSession`], [`FyreEngine`], and [`dialect_capabilities()`].
//! - [`renderer`] — Native Ratatui 0.30.2 `Frame` widget renderer with O(visible_rows) viewport
//!   windowing (`<List>`, `<LazyVStack>`, `<Table>`, `<ScrollView>`), O(N) geometry & focus
//!   capture, WAI-ARIA live regions, and presentations (`Sheet` / `FullScreenCover`).
//! - [`testing`] — Deterministic `TestBackend` snapshot and ANSI dump helpers.

pub use fyre_bridge;

/// Canonical Fyre dialect token for Ratatui (`SPEC.md` §2.1).
pub const FYRE_DIALECT: &str = "ratatui";
/// Canonical VML 2.1 media type for Ratatui (`SPEC.md` §2.1).
pub const VML_MEDIA_TYPE: &str = "text/ratatui+vml";
/// Canonical VSS 1.1 media type for Ratatui (`SPEC.md` §2.1).
pub const VSS_MEDIA_TYPE: &str = "text/ratatui+vss";

pub mod capabilities;
#[cfg(all(debug_assertions, not(doctest)))]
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
    BellHapticsCapability, CLIPBOARD_CAPABILITY_ID, FILE_PICKER_CAPABILITY_ID, FyreCapability,
    FyreCapabilityRegistry, GEOLOCATION_CAPABILITY_ID, HAPTICS_CAPABILITY_ID,
    MOTION_CAPABILITY_ID, NOTIFICATIONS_CAPABILITY_ID, Osc52ClipboardCapability,
    OscNotificationCapability, OscNotificationProtocol, SHARE_CAPABILITY_ID,
    TuiFilePickerCapability, TuiFilePickerModal, TuiShareCapability,
    UnavailableGeolocationCapability, UnavailableMotionCapability, is_canonical_capability_id,
    sanitize_terminal_multiline, sanitize_terminal_text,
};
#[cfg(all(debug_assertions, not(doctest)))]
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
    probe_terminal_color_scheme, profile_color_depth, profile_cols, profile_mouse, profile_rows,
    profile_term, profile_unicode,
};
pub use store::{FyreAriaAttributes, FyrePendingScroll, FyreStore, StoredNode};
pub use style::{
    BUILTIN_MODIFIERS, CustomModifierFn, MAX_INLINE_STYLE_BYTES, MAX_MODIFIERS_PER_NODE,
    MODIFIER_CACHE_CAPACITY, ModifierRegistry, RatatuiBorderSpec, RatatuiPadding,
    RatatuiResolvedStyle, RatatuiSize, adapt_color, apply_element_attributes, parse_alignment,
    parse_and_apply_modifiers, parse_color, parse_padding, parse_size, probe_modifier_signature,
    resolve_node_style, split_modifier_statements,
};
pub use testing::{
    buffer_to_ansi, buffer_to_string, render_to_ansi, render_to_buffer, render_to_string,
};
