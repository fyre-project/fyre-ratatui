//! Core Fyre bridge crate implementing VML 2.0 (`text/ratatui+vml`) and VSS 1.0 (`text/ratatui+vss`)
//! for native Ratatui (`ratatui 0.30.2`) applications, backed by the shared Zig `crane-mock` (`v0.2.0`) engine.
//!
//! Maintains **0 external crate dependencies** (only Rust `std` + `libcrane_mock.a` FFI).
//!
//! # Architecture
//! - [`types`] — Core DOM snapshots, all 13 [`RenderOp`]s, [`RenderCommit`], input events, dialogs,
//!   navigation events, connection states, unified `FYRE-*` diagnostic taxonomy + dedupe ring,
//!   `DialectManifest`, DevTools structs, and VML §5 4-tier per-origin disk-cached lifecycle templates.
//! - [`geometry`] — Thread-safe [`GeometrySnapshot`] binding all 14 `crane_geometry_*` C ABI functions.
//! - [`json`] — Minimal zero-dependency RFC 8259 JSON parser, validator, and formatter.
//! - [`profile`] — Terminal-authentic [`FyreClientProfile`], OSC-11/COLORFGBG color-scheme parsers,
//!   and RFC 9110 `Accept` negotiation delegated to `crane-mock`.
//! - [`vml_parser`] — Strict case-preserving XML VML 2.0 parser/serializer with XXE/DTD guards
//!   delegated to `crane-mock`.
//! - [`vss`] — Framework-agnostic VSS 1.0 Core parser, cascade engine, `@import`, `@layer`,
//!   `@media`, `@supports`, CSS nesting, `var()`/`attr()` with billion-laughs DoS protection,
//!   inline `style` folding, and interned style diffing delegated to `crane-mock`.
//! - [`mock_host`] — Synchronous channel-based [`FyreHost`] trait and [`LocalVmlMockHost`]
//!   wrapping `crane_mock_host_t` (`v0.2.0`) for Ratatui's event loop.

/// Canonical Fyre dialect identifier for Ratatui.
pub const FYRE_DIALECT: &str = "ratatui";
/// Primary VML 2.0 MIME media type for Ratatui.
pub const VML_MEDIA_TYPE: &str = "text/ratatui+vml";
/// Legacy VML 2.0 MIME media type for Ratatui.
pub const VML_LEGACY_MEDIA_TYPE: &str = "application/ratatui+vml";
/// Primary VSS 1.0 MIME media type for Ratatui.
pub const VSS_MEDIA_TYPE: &str = "text/ratatui+vss";
/// Legacy VSS 1.0 MIME media type for Ratatui.
pub const VSS_LEGACY_MEDIA_TYPE: &str = "application/ratatui+vss";
/// Dialect-agnostic VSS MIME media type.
pub const VSS_GENERIC_MEDIA_TYPE: &str = "text/vss";

pub(crate) mod ffi;
pub mod geometry;
pub mod json;
pub mod mock_host;
pub mod profile;
pub mod types;
pub mod vml_parser;
pub mod vss;
pub(crate) mod wire;

/// Returns the version string reported by the linked shared Zig `crane-mock` static library.
#[must_use]
pub fn crane_mock_version() -> &'static str {
    ffi::mock_version()
}

pub use geometry::{FyreRect, FyreScrollMetrics, FyreViewportMetrics, GeometrySnapshot};
pub use json::{JsonValue, map_to_json, write_json_string};
pub use mock_host::{
    CapabilityHookFn, FyreHost, FyreHostEvent, FyreRouteResponse, LocalVmlMockHost,
    NativeFunctionHookFn,
};
pub use profile::{
    FyreClientProfile, FyreColorDepth, FyreColorScheme, FyreTerminalTarget, parse_accept_header,
    parse_colorfgbg, parse_osc11_rgb_response, resolve_color_scheme_with_osc11,
};
pub use types::{
    FyreConnectionState, FyreConsoleLevel, FyreConsoleMessage, FyreControlState,
    FyreControlStateSchema, FyreDevToolsInfo, FyreDevToolsOptions, FyreDiagnostic,
    FyreDiagnosticLog, FyreDiagnosticSeverity, FyreDialectManifest, FyreDialogKind,
    FyreDialogRequest, FyreDialogResponse, FyreElementDefinitionSpec, FyreImePhase,
    FyreInputEvent, FyreInteractionStates, FyreLifecyclePresentation, FyreLifecycleTemplate,
    FyreLifecycleTemplateKind, FyreLifecycleTemplateStore, FyreLifecycleTemplateTier,
    FyreMemoryPressureLevel, FyreNavigationEvent, FyreNavigationKind, FyreNodeId, FyreNodeKind,
    FyrePresentationHint, FyreReachabilityState, FyreScrollAnchor, FyreSubtreeNode, FyreTabId,
    FyreUserPreferences, LIFECYCLE_CACHE_SCHEMA_VERSION, MAX_DIAGNOSTIC_DEDUPE_KEYS,
    MAX_LIFECYCLE_CACHE_BYTES_PER_ORIGIN, MAX_LIFECYCLE_CACHED_ORIGINS, RenderCommit, RenderOp,
    diag_codes, validate_custom_event_json,
};
pub use vml_parser::{
    LocalVmlParser, MAX_VML_NESTING_DEPTH, ParsedVmlDocument, VmlHeadMetadata,
    VmlInlineStyleSheet, VmlMetaTag, VmlParseError, VmlStylesheetLink,
};
pub use vss::{
    FyreDialectCapabilities, LocalVssEngine, LocalVssParser, MAX_IMPORT_DEPTH, MAX_NESTING_DEPTH,
    MAX_STYLESHEET_BYTES, MAX_VAR_EXPANDED_BYTES, MAX_VAR_EXPANSION_DEPTH, VssAstItem, VssAttrOp,
    VssCombinator, VssCompiledRule, VssCompiledStylesheetSet, VssComplexSelector,
    VssCompoundSelector, VssCustomProperty, VssImportDirective, VssImportLoader, VssInlineStyle,
    VssInternedDiff, VssLoadedStylesheet, VssMediaCondition, VssMediaFeature, VssMediaQuery,
    VssMediaQueryList, VssNthExpr, VssParsedStylesheet, VssPseudoClass, VssRangeOp,
    VssResolutionResult, VssRuleStatement, VssSimpleSelector, VssSpecificity,
    VssStylesheetSource, VssSupportsCondition,
};
