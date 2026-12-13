//! Core Fyre bridge crate implementing VML 2.0 (`text/ratatui+vml`) and VSS 1.0 (`text/ratatui+vss`)
//! for native Ratatui (`ratatui 0.30.2`) applications.
//!
//! # Architecture
//! - [`types`] — Core DOM snapshots, [`RenderOp`], [`RenderCommit`], input events, dialogs,
//!   navigation events, connection states, and VML §5 4-tier lifecycle templates.
//! - [`profile`] — Terminal-authentic [`FyreClientProfile`] and RFC 9110 `Accept` negotiation.
//! - [`vml_parser`] — Strict case-preserving XML VML 2.0 parser with XXE/DTD guards.
//! - [`vss`] — Framework-agnostic VSS 1.0 Core parser, cascade engine, `@import`, `@layer`,
//!   `@media`, `@supports`, CSS nesting, `var()`/`attr()` with billion-laughs DoS protection,
//!   inline `style` folding, and interned style diffing.
//! - [`mock_host`] — Synchronous channel-based [`FyreHost`] trait and [`LocalVmlMockHost`]
//!   tailored for Ratatui's event loop.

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

pub mod mock_host;
pub mod profile;
pub mod types;
pub mod vml_parser;
pub mod vss;

pub use mock_host::{FyreHost, FyreHostEvent, FyreRouteResponse, LocalVmlMockHost};
pub use profile::{
    FyreClientProfile, FyreColorDepth, FyreColorScheme, FyreTerminalTarget, parse_accept_header,
};
pub use types::{
    FyreConnectionState, FyreControlState, FyreDiagnostic, FyreDiagnosticSeverity, FyreDialogKind,
    FyreDialogRequest, FyreDialogResponse, FyreInputEvent, FyreInteractionStates,
    FyreLifecyclePresentation, FyreLifecycleTemplate, FyreLifecycleTemplateKind,
    FyreLifecycleTemplateStore, FyreLifecycleTemplateTier, FyreNavigationEvent, FyreNodeId,
    FyreNodeKind, FyreSubtreeNode, FyreTabId, RenderCommit, RenderOp,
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
    VssInternedDiff, VssLoadedStylesheet, VssMediaCondition, VssMediaFeature, VssMediaQuery, VssMediaQueryList,
    VssNthExpr, VssParsedStylesheet, VssPseudoClass, VssRangeOp, VssResolutionResult,
    VssRuleStatement, VssSimpleSelector, VssSpecificity, VssStylesheetSource, VssSupportsCondition,
};
