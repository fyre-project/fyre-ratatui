//! Framework-agnostic VSS 1.0 Core (`text/ratatui+vss`) parser, cascade engine, and interned style
//! differ, delegating comment stripping, URL sanitization, parsing, and cascade evaluation to the
//! shared Zig `crane-mock` engine.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, RwLock};

use crate::ffi;
use crate::profile::{FyreClientProfile, FyreColorDepth, FyreColorScheme, FyreTerminalTarget};
use crate::types::{FyreDiagnostic, FyreNodeId, FyreNodeKind, FyreSubtreeNode, RenderOp};
use crate::wire::{
    WireClientProfile, WireDialectCapabilities, WireReader, WireSubtreeNode, WireVssDiagnostic,
    WireVssResolveRequest, WireVssStatement, WireVssStylesheetSource, WireWriter,
};
use crate::{FYRE_DIALECT, VSS_GENERIC_MEDIA_TYPE};

/// Maximum UTF-8 byte length permitted for a single VSS stylesheet.
pub const MAX_STYLESHEET_BYTES: usize = 512_000;
/// Maximum CSS nesting / at-rule depth.
pub const MAX_NESTING_DEPTH: usize = 64;
/// Maximum recursive `@import` chain depth.
pub const MAX_IMPORT_DEPTH: usize = 8;
/// Maximum recursive `var()` / `attr()` substitution depth.
pub const MAX_VAR_EXPANSION_DEPTH: usize = 32;
/// Maximum expanded UTF-8 byte length for a single resolved modifier statement (billion-laughs guard).
pub const MAX_VAR_EXPANDED_BYTES: usize = 4_096;

pub(crate) type SignatureProbe = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Callback loader type used by [`LocalVssEngine::compile`] to resolve `@import` URLs.
pub type VssImportLoader<'a> = dyn Fn(&str) -> Option<VssLoadedStylesheet> + 'a;

/// Capability manifest describing the Ratatui VML elements, modifiers, and features supported
/// by the active renderer, used to evaluate `@supports (...)` queries with memoization.
#[derive(Clone)]
pub struct FyreDialectCapabilities {
    /// Active dialect identifier (`"ratatui"`).
    pub dialect: String,
    /// Supported VML element tag names (case-sensitive).
    pub supported_elements: HashSet<String>,
    /// Supported VSS modifier names (case-sensitive).
    pub supported_modifiers: HashSet<String>,
    /// Supported named features (e.g., `"borders"`, `"truecolor"`, `"unicode"`, `"mouse"`).
    pub supported_features: HashSet<String>,
    signature_probe: Option<SignatureProbe>,
    supports_cache: Arc<RwLock<HashMap<String, bool>>>,
}

impl std::fmt::Debug for FyreDialectCapabilities {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FyreDialectCapabilities")
            .field("dialect", &self.dialect)
            .field("supported_elements", &self.supported_elements.len())
            .field("supported_modifiers", &self.supported_modifiers.len())
            .field("supported_features", &self.supported_features.len())
            .finish()
    }
}

impl Default for FyreDialectCapabilities {
    fn default() -> Self {
        Self::ratatui_default()
    }
}

impl FyreDialectCapabilities {
    /// Creates an empty capability manifest for `dialect`.
    #[must_use]
    pub fn empty(dialect: impl Into<String>) -> Self {
        Self {
            dialect: dialect.into(),
            supported_elements: HashSet::new(),
            supported_modifiers: HashSet::new(),
            supported_features: HashSet::new(),
            signature_probe: None,
            supports_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Returns the default capability set for Fyre's native Ratatui (`ratatui 0.30.2`) renderer.
    #[must_use]
    pub fn ratatui_default() -> Self {
        const ELEMENTS: &[&str] = &[
            "vml", "body", "VStack", "HStack", "ZStack", "Grid", "Spacer", "Divider", "Block",
            "Paragraph", "Text", "Span", "Line", "Heading", "Badge", "Code", "Button", "Link",
            "TextInput", "TextArea", "SearchBar", "Checkbox", "Switch", "Toggle", "Slider", "Tabs",
            "Tab", "List", "ListItem", "Table", "Row", "Cell", "Gauge", "LineGauge", "Sparkline",
            "BarChart", "Chart", "Canvas", "ScrollView", "Scrollbar", "Modal", "Popup", "StatusBar",
            "Clear",
        ];
        const MODIFIERS: &[&str] = &[
            "fg", "bg", "bold", "dim", "italic", "underlined", "slow_blink", "rapid_blink",
            "reversed", "hidden", "crossed_out", "border", "borders", "border_type", "border_style",
            "title", "title_alignment", "padding", "margin", "width", "height", "min_width",
            "max_width", "min_height", "max_height", "flex", "gap", "align", "alignment", "wrap",
            "scroll", "highlight_style", "highlight_symbol", "gauge_style", "style",
        ];
        const FEATURES: &[&str] = &[
            "ratatui", "borders", "rounded-borders", "truecolor", "ansi256", "unicode", "mouse",
            "scroll", "sparkline", "barchart", "gauge", "table", "tabs",
        ];
        Self {
            dialect: FYRE_DIALECT.to_owned(),
            supported_elements: ELEMENTS.iter().copied().map(str::to_owned).collect(),
            supported_modifiers: MODIFIERS.iter().copied().map(str::to_owned).collect(),
            supported_features: FEATURES.iter().copied().map(str::to_owned).collect(),
            signature_probe: None,
            supports_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Registers an additional supported element name and clears the memoization cache.
    #[must_use]
    pub fn with_element(mut self, tag: impl Into<String>) -> Self {
        self.supported_elements.insert(tag.into());
        self.clear_cache();
        self
    }

    /// Registers an additional supported modifier name and clears the memoization cache.
    #[must_use]
    pub fn with_modifier(mut self, modifier: impl Into<String>) -> Self {
        self.supported_modifiers.insert(modifier.into());
        self.clear_cache();
        self
    }

    /// Registers an additional supported feature token and clears the memoization cache.
    #[must_use]
    pub fn with_feature(mut self, feature: impl Into<String>) -> Self {
        self.supported_features.insert(feature.into());
        self.clear_cache();
        self
    }

    /// Installs a custom signature probe invoked for `@supports (modifier(args))` queries.
    #[must_use]
    pub fn with_signature_probe(
        mut self,
        probe: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.signature_probe = Some(Arc::new(probe));
        self.clear_cache();
        self
    }

    /// Clears all memoized `@supports` results.
    pub fn clear_cache(&self) {
        if let Ok(mut guard) = self.supports_cache.write() {
            guard.clear();
        }
    }

    /// Returns the number of memoized `@supports` entries currently cached.
    #[must_use]
    pub fn cached_probe_count(&self) -> usize {
        self.supports_cache.read().map(|g| g.len()).unwrap_or(0)
    }

    /// Evaluates a parsed [`VssSupportsCondition`] with lock-disciplined memoization.
    #[must_use]
    pub fn evaluate_supports(&self, condition: &VssSupportsCondition) -> bool {
        match condition {
            VssSupportsCondition::Invalid => false,
            VssSupportsCondition::Not(inner) => {
                !matches!(inner.as_ref(), VssSupportsCondition::Invalid)
                    && !self.evaluate_supports(inner)
            }
            VssSupportsCondition::And(items) => {
                !items.is_empty() && items.iter().all(|c| self.evaluate_supports(c))
            }
            VssSupportsCondition::Or(items) => items.iter().any(|c| self.evaluate_supports(c)),
            VssSupportsCondition::Element(tag) => {
                self.memoize(&format!("element:{tag}"), || self.supported_elements.contains(tag))
            }
            VssSupportsCondition::Modifier { name, normalized_query, has_args } => {
                let key = if *has_args { format!("sig:{normalized_query}") } else { format!("mod:{name}") };
                self.memoize(&key, || {
                    if *has_args && let Some(ref probe) = self.signature_probe {
                        return probe(normalized_query);
                    }
                    self.supported_modifiers.contains(name) || self.supported_features.contains(name)
                })
            }
            VssSupportsCondition::Feature { name, value } => {
                let key = match value {
                    Some(v) => format!("feat:{name}:{v}"),
                    None => format!("feat:{name}"),
                };
                self.memoize(&key, || {
                    if let Some(ref probe) = self.signature_probe
                        && let Some(v) = value
                        && probe(&format!("{name}: {v}"))
                    {
                        return true;
                    }
                    let lower = name.to_ascii_lowercase();
                    self.supported_features.contains(&lower)
                        || self.supported_modifiers.contains(name)
                        || self.supported_modifiers.contains(&lower)
                })
            }
        }
    }

    pub(crate) fn probe_signature_memoized(&self, stmt: &str) -> bool {
        self.memoize(&format!("sig:{stmt}"), || {
            if let Some(ref probe) = self.signature_probe {
                probe(stmt)
            } else {
                let base = stmt.split('(').next().unwrap_or(stmt).trim();
                self.supported_modifiers.contains(base) || self.supported_features.contains(base)
            }
        })
    }

    pub(crate) fn has_signature_probe(&self) -> bool {
        self.signature_probe.is_some()
    }

    pub(crate) fn to_wire(&self) -> WireDialectCapabilities {
        let mut supported_elements: Vec<String> = self.supported_elements.iter().cloned().collect();
        supported_elements.sort();
        let mut supported_modifiers: Vec<String> = self
            .supported_modifiers
            .iter()
            .chain(self.supported_features.iter())
            .cloned()
            .collect();
        supported_modifiers.sort();
        supported_modifiers.dedup();
        WireDialectCapabilities {
            dialect: self.dialect.clone(),
            supported_elements,
            supported_modifiers,
            has_signature_probe: self.signature_probe.is_some(),
        }
    }

    pub(crate) fn memoized_probe_arc(&self) -> Option<SignatureProbe> {
        let probe = self.signature_probe.as_ref()?.clone();
        let cache = Arc::clone(&self.supports_cache);
        Some(Arc::new(move |stmt: &str| {
            let key = format!("sig:{stmt}");
            if let Ok(guard) = cache.read()
                && let Some(&cached) = guard.get(&key)
            {
                return cached;
            }
            let val = probe(stmt);
            if let Ok(mut guard) = cache.write() {
                guard.insert(key, val);
            }
            val
        }))
    }

    fn memoize(&self, key: &str, compute: impl FnOnce() -> bool) -> bool {
        if let Ok(guard) = self.supports_cache.read()
            && let Some(&cached) = guard.get(key)
        {
            return cached;
        }
        let value = compute();
        if let Ok(mut guard) = self.supports_cache.write() {
            guard.insert(key.to_owned(), value);
        }
        value
    }
}

/// CSS Selectors Level 4 specificity 3-tuple `(id, class/attr/pseudo, type)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct VssSpecificity(pub u32, pub u32, pub u32);

impl VssSpecificity {
    /// Zero specificity `(0, 0, 0)`.
    pub const ZERO: Self = Self(0, 0, 0);

    /// Adds two specificities component-wise.
    #[must_use]
    pub const fn add(self, other: Self) -> Self {
        Self(self.0 + other.0, self.1 + other.1, self.2 + other.2)
    }
}

/// Attribute selector comparison operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VssAttrOp {
    Exists,
    Equals,
    Includes,
    DashMatch,
    Prefix,
    Suffix,
    Substring,
}

/// Parsed `An+B` expression for `:nth-child(...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VssNthExpr {
    pub a: i32,
    pub b: i32,
}

impl VssNthExpr {
    /// Returns `true` if the 1-based element index matches `An+B` for some integer `n >= 0`.
    #[must_use]
    pub fn matches(self, one_based_index: usize) -> bool {
        let Ok(idx) = i64::try_from(one_based_index) else { return false };
        if idx < 1 {
            return false;
        }
        let (a, b) = (i64::from(self.a), i64::from(self.b));
        if a == 0 {
            return idx == b;
        }
        let diff = idx - b;
        diff % a == 0 && (diff / a) >= 0
    }
}

/// Supported CSS/VSS pseudo-classes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VssPseudoClass {
    Root,
    Focus,
    Hover,
    Active,
    Disabled,
    Checked,
    FirstChild,
    LastChild,
    OnlyChild,
    NthChild(VssNthExpr),
}

/// Single simple selector within a compound selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VssSimpleSelector {
    Type(String),
    Universal,
    Id(String),
    Class(String),
    Attribute { name: String, op: VssAttrOp, value: Option<String>, case_insensitive: bool },
    PseudoClass(VssPseudoClass),
}

/// Compound selector consisting of one or more simple selectors matching a single element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssCompoundSelector {
    pub simples: Vec<VssSimpleSelector>,
}

impl VssCompoundSelector {
    /// Computes the CSS Selectors Level 4 specificity of this compound selector.
    #[must_use]
    pub fn specificity(&self) -> VssSpecificity {
        self.simples.iter().fold(VssSpecificity::ZERO, |acc, s| match s {
            VssSimpleSelector::Id(_) => acc.add(VssSpecificity(1, 0, 0)),
            VssSimpleSelector::Class(_)
            | VssSimpleSelector::Attribute { .. }
            | VssSimpleSelector::PseudoClass(_) => acc.add(VssSpecificity(0, 1, 0)),
            VssSimpleSelector::Type(_) => acc.add(VssSpecificity(0, 0, 1)),
            VssSimpleSelector::Universal => acc,
        })
    }
}

/// Combinator linking two compound selectors in a complex selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VssCombinator {
    Descendant,
    Child,
    AdjacentSibling,
    GeneralSibling,
}

/// Complex selector representing `head (combinator compound)*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssComplexSelector {
    pub head: VssCompoundSelector,
    pub tail: Vec<(VssCombinator, VssCompoundSelector)>,
}

impl VssComplexSelector {
    /// Computes the total specificity across all compound selectors.
    #[must_use]
    pub fn specificity(&self) -> VssSpecificity {
        self.tail
            .iter()
            .fold(self.head.specificity(), |acc, (_, c)| acc.add(c.specificity()))
    }
}

/// Parsed `@supports` condition AST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VssSupportsCondition {
    Not(Box<Self>),
    And(Vec<Self>),
    Or(Vec<Self>),
    Element(String),
    Modifier { name: String, normalized_query: String, has_args: bool },
    Feature { name: String, value: Option<String> },
    Invalid,
}

/// Range comparison operator for numeric `@media` queries (e.g., `(cols >= 80)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VssRangeOp {
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
}

/// Parsed terminal `@media` feature expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VssMediaFeature {
    ColorScheme(FyreColorScheme),
    ColorDepth(FyreColorDepth),
    Target(FyreTerminalTarget),
    Cols(VssRangeOp, u16),
    Rows(VssRangeOp, u16),
    ReducedMotion(bool),
    Unicode(bool),
    Mouse(bool),
    Unknown,
}

/// Parsed `@media` boolean condition tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VssMediaCondition {
    Not(Box<Self>),
    And(Vec<Self>),
    Or(Vec<Self>),
    Feature(VssMediaFeature),
    Invalid,
}

/// Single media query within a comma-separated `@media` query list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssMediaQuery {
    pub negated: bool,
    pub media_type: Option<String>,
    pub condition: Option<VssMediaCondition>,
    pub invalid: bool,
}

/// Comma-separated list of `@media` queries (matches if ANY query matches).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssMediaQueryList {
    pub queries: Vec<VssMediaQuery>,
}

/// A custom property declaration (`--token: value;`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssCustomProperty {
    pub name: String,
    pub value: String,
}

/// Ordered statement inside a VSS rule or inline `style="..."` attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VssRuleStatement {
    Reset,
    Modifier(String),
}

/// Parsed `@import` directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssImportDirective {
    pub url: String,
    pub layer: Option<String>,
    pub media: Option<VssMediaQueryList>,
}

/// Top-level or nested AST item produced by [`LocalVssParser`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VssAstItem {
    Import(VssImportDirective),
    LayerOrder(Vec<String>),
    LayerBlock { name: Option<String>, items: Vec<Self> },
    MediaBlock { query: VssMediaQueryList, items: Vec<Self> },
    SupportsBlock { condition: VssSupportsCondition, items: Vec<Self> },
    StyleRule {
        selectors: Vec<VssComplexSelector>,
        custom_properties: Vec<VssCustomProperty>,
        statements: Vec<VssRuleStatement>,
    },
}

/// Output of [`LocalVssParser::parse_stylesheet`].
#[derive(Debug, Clone, Default)]
pub struct VssParsedStylesheet {
    pub items: Vec<VssAstItem>,
    pub diagnostics: Vec<FyreDiagnostic>,
}

/// Output of [`LocalVssParser::parse_inline_style`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VssInlineStyle {
    pub custom_properties: Vec<VssCustomProperty>,
    pub statements: Vec<VssRuleStatement>,
    pub diagnostics: Vec<FyreDiagnostic>,
}

/// Source stylesheet passed into [`LocalVssEngine::compile`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssStylesheetSource {
    pub css: String,
    pub url: Option<String>,
    pub content_type: Option<String>,
}

impl VssStylesheetSource {
    #[must_use]
    pub fn new(css: impl Into<String>) -> Self {
        Self { css: css.into(), url: None, content_type: None }
    }

    #[must_use]
    pub fn with_url(mut self, url: impl Into<String>) -> Self {
        self.url = Some(url.into());
        self
    }

    #[must_use]
    pub fn with_content_type(mut self, content_type: impl Into<String>) -> Self {
        self.content_type = Some(content_type.into());
        self
    }
}

/// Result returned by an external `@import` loader callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssLoadedStylesheet {
    pub css: String,
    pub content_type: Option<String>,
}

/// A compiled, layer-ranked, flat rule summary entry.
#[derive(Debug, Clone)]
pub struct VssCompiledRule {
    pub selectors: Vec<VssComplexSelector>,
    pub custom_properties: Vec<VssCustomProperty>,
    pub statements: Vec<VssRuleStatement>,
    pub layer_rank: usize,
    pub source_order: usize,
    pub media_guards: Vec<VssMediaQueryList>,
    pub supports_guards: Vec<VssSupportsCondition>,
}

/// Immutable compiled stylesheet bundle backed by `crane-mock`.
#[derive(Debug, Clone, Default)]
pub struct VssCompiledStylesheetSet {
    pub active_dialect: String,
    pub rules: Vec<VssCompiledRule>,
    pub diagnostics: Vec<FyreDiagnostic>,
    wire_sources: Vec<WireVssStylesheetSource>,
    wire_registry: BTreeMap<String, WireVssStylesheetSource>,
}

/// Output of a full VSS resolution pass over a DOM subtree.
#[derive(Debug, Clone, Default)]
pub struct VssResolutionResult {
    pub resolved_by_node: BTreeMap<FyreNodeId, Vec<String>>,
    pub diagnostics: Vec<FyreDiagnostic>,
}

/// Minimal interned diff output ready to include in an atomic [`crate::types::RenderCommit`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VssInternedDiff {
    pub style_table: Vec<String>,
    pub ops: Vec<RenderOp>,
}

impl VssInternedDiff {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

/// VSS 1.0 Core stylesheet & inline style parser backed by `crane-mock`.
pub struct LocalVssParser;

impl LocalVssParser {
    /// Strips an optional UTF-8 BOM and `/* ... */` comments via `crane_vss_strip_comments`.
    #[must_use]
    pub fn strip_comments(src: &str) -> String {
        ffi::vss_strip_comments(src).unwrap_or_else(|_| src.to_owned())
    }

    /// Parses a complete VSS 1.0 stylesheet via `crane_vss_parse`.
    #[must_use]
    pub fn parse_stylesheet(src: &str) -> VssParsedStylesheet {
        let normalized = normalize_ratatui_vss(src);
        let Ok(bytes) = ffi::vss_parse(&normalized, "") else {
            return VssParsedStylesheet::default();
        };
        let Ok(summary) = WireReader::new(bytes.as_slice()).read_vss_parsed_summary() else {
            return VssParsedStylesheet::default();
        };
        VssParsedStylesheet {
            items: Vec::new(),
            diagnostics: summary.diagnostics.iter().map(map_wire_diagnostic).collect(),
        }
    }

    /// Parses an inline `style="..."` attribute via `crane_vss_parse_inline_style`.
    #[must_use]
    pub fn parse_inline_style(raw: &str) -> VssInlineStyle {
        let normalized = normalize_ratatui_vss(raw);
        let Ok(bytes) = ffi::vss_parse_inline_style(&normalized) else {
            return VssInlineStyle::default();
        };
        let Ok(wire) = WireReader::new(bytes.as_slice()).read_vss_inline_style() else {
            return VssInlineStyle::default();
        };
        VssInlineStyle {
            custom_properties: wire
                .custom_properties
                .into_iter()
                .map(|(name, value)| VssCustomProperty { name, value })
                .collect(),
            statements: wire
                .statements
                .into_iter()
                .map(|st| match st {
                    WireVssStatement::Reset => VssRuleStatement::Reset,
                    WireVssStatement::Modifier(m) => VssRuleStatement::Modifier(m),
                })
                .collect(),
            diagnostics: wire.diagnostics.iter().map(map_wire_diagnostic).collect(),
        }
    }
}

/// Framework-agnostic VSS 1.0 Core compiler, cascade evaluator, and style differ backed by `crane-mock`.
pub struct LocalVssEngine;

impl LocalVssEngine {
    /// Checks whether a stylesheet MIME `Content-Type` is compatible with `active_dialect`.
    #[must_use]
    pub fn is_content_type_compatible(content_type: Option<&str>, active_dialect: &str) -> bool {
        let Some(raw) = content_type else { return true };
        let media = raw.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        if media.is_empty() || media == VSS_GENERIC_MEDIA_TYPE || media == "text/css" {
            return true;
        }
        let d = active_dialect.trim().to_ascii_lowercase();
        media == format!("text/{d}+vss") || media == format!("application/{d}+vss")
    }

    /// Compiles one or more ordered stylesheets, expanding `@import` chains (depth <= 8, cycle
    /// & scheme guarded via `crane_vss_resolve_url_ex`) and validating syntax via `crane_vss_parse`.
    #[must_use]
    pub fn compile(
        sources: &[VssStylesheetSource],
        active_dialect: &str,
        loader: Option<&VssImportLoader<'_>>,
    ) -> VssCompiledStylesheetSet {
        let dialect = active_dialect.trim().to_ascii_lowercase();
        let mut diagnostics = Vec::new();
        let mut wire_sources = Vec::new();
        let mut wire_registry: BTreeMap<String, WireVssStylesheetSource> = BTreeMap::new();
        let mut total_rules = 0usize;

        for source in sources {
            if !Self::is_content_type_compatible(source.content_type.as_deref(), &dialect) {
                diagnostics.push(FyreDiagnostic::info(
                    "vss.dialect-mismatch",
                    format!(
                        "Skipping stylesheet '{}' with foreign dialect Content-Type '{}'.",
                        source.url.as_deref().unwrap_or("<inline>"),
                        source.content_type.as_deref().unwrap_or("")
                    ),
                ));
                continue;
            }
            let normalized_body = normalize_ratatui_vss(&source.css);
            let base_url = source.url.as_deref().unwrap_or("");
            let mut active_imports = HashSet::new();
            if !base_url.is_empty() {
                let key = ffi::vss_resolve_url_ex(base_url, "", false)
                    .unwrap_or_else(|| base_url.to_owned());
                active_imports.insert(key);
            }
            inspect_and_collect_imports(
                &normalized_body,
                base_url,
                &dialect,
                loader,
                0,
                &mut active_imports,
                &mut wire_registry,
                &mut total_rules,
                &mut diagnostics,
            );
            wire_sources.push(WireVssStylesheetSource {
                url: base_url.to_owned(),
                content_type: source.content_type.clone(),
                body: normalized_body,
            });
        }

        let rules = (0..total_rules)
            .map(|idx| VssCompiledRule {
                selectors: Vec::new(),
                custom_properties: Vec::new(),
                statements: Vec::new(),
                layer_rank: usize::MAX,
                source_order: idx,
                media_guards: Vec::new(),
                supports_guards: Vec::new(),
            })
            .collect();

        VssCompiledStylesheetSet {
            active_dialect: dialect,
            rules,
            diagnostics,
            wire_sources,
            wire_registry,
        }
    }

    /// Resolves compiled stylesheets + inline styles across `tree` via `crane_vss_resolve`.
    #[must_use]
    pub fn resolve(
        tree: &FyreSubtreeNode,
        stylesheets: &VssCompiledStylesheetSet,
        profile: &FyreClientProfile,
        capabilities: &FyreDialectCapabilities,
    ) -> VssResolutionResult {
        let mut wire_root = WireSubtreeNode::from_fyre(tree);
        normalize_inline_styles_in_wire_tree(&mut wire_root);
        let mut wire_caps = capabilities.to_wire();
        if !stylesheets.active_dialect.is_empty() {
            wire_caps.dialect.clone_from(&stylesheets.active_dialect);
        }

        let req = WireVssResolveRequest {
            root: wire_root,
            stylesheets: stylesheets.wire_sources.clone(),
            registry: stylesheets.wire_registry.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            inline_blocks: Vec::new(),
            viewport_width: f64::from(profile.cols),
            viewport_height: f64::from(profile.rows),
            scale_factor: 1.0,
            color_scheme: profile.color_scheme,
            reduced_motion: profile.reduced_motion,
            high_contrast: false,
            profile: Some(WireClientProfile::from_fyre(profile)),
            capabilities: wire_caps,
        };
        let mut writer = WireWriter::new();
        writer.write_vss_resolve_request(&req);
        let req_bytes = writer.into_bytes();

        let probe_closure = |stmt: &str| capabilities.probe_signature_memoized(stmt);
        let probe_opt: Option<&dyn Fn(&str) -> bool> =
            capabilities.has_signature_probe().then_some(&probe_closure);

        let mut resolved_by_node = BTreeMap::new();
        populate_renderable_element_keys(tree, &mut resolved_by_node);

        let Ok(out_bytes) = ffi::vss_resolve(&req_bytes, probe_opt) else {
            return VssResolutionResult { resolved_by_node, diagnostics: Vec::new() };
        };
        let Ok(wire_res) = WireReader::new(out_bytes.as_slice()).read_vss_resolve_result() else {
            return VssResolutionResult { resolved_by_node, diagnostics: Vec::new() };
        };
        for (raw_id, indices) in &wire_res.node_style_indices {
            let stmts = indices
                .iter()
                .filter_map(|&idx| wire_res.style_table.get(idx as usize).cloned())
                .collect();
            resolved_by_node.insert(FyreNodeId(*raw_id), stmts);
        }
        VssResolutionResult {
            resolved_by_node,
            diagnostics: wire_res.diagnostics.iter().map(map_wire_diagnostic).collect(),
        }
    }

    /// Writes resolved styles onto `root` in-place and produces minimal interned diff operations.
    #[must_use]
    pub fn apply_and_diff(
        root: &mut FyreSubtreeNode,
        previous_styles: &BTreeMap<FyreNodeId, Vec<String>>,
        resolution: &VssResolutionResult,
    ) -> VssInternedDiff {
        apply_resolved_to_tree(root, &resolution.resolved_by_node);
        let mut style_table: Vec<String> = Vec::new();
        let mut intern_map: HashMap<String, usize> = HashMap::new();
        let mut ops: Vec<RenderOp> = Vec::new();

        for (&node_id, next_stmts) in &resolution.resolved_by_node {
            let prev = previous_styles.get(&node_id).map(Vec::as_slice).unwrap_or(&[]);
            if prev == next_stmts.as_slice() {
                continue;
            }
            if next_stmts.is_empty() {
                ops.push(RenderOp::ClearStyles { node_id });
            } else {
                let style_indices = next_stmts
                    .iter()
                    .map(|stmt| {
                        if let Some(&idx) = intern_map.get(stmt) {
                            idx
                        } else {
                            let idx = style_table.len();
                            style_table.push(stmt.clone());
                            intern_map.insert(stmt.clone(), idx);
                            idx
                        }
                    })
                    .collect();
                ops.push(RenderOp::SetInternedStyles { node_id, style_indices });
            }
        }
        for (&node_id, prev_stmts) in previous_styles {
            if !prev_stmts.is_empty() && !resolution.resolved_by_node.contains_key(&node_id) {
                ops.push(RenderOp::ClearStyles { node_id });
            }
        }
        VssInternedDiff { style_table, ops }
    }
}

fn populate_renderable_element_keys(
    root: &FyreSubtreeNode,
    out: &mut BTreeMap<FyreNodeId, Vec<String>>,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind == FyreNodeKind::Element
            && !matches!(
                node.tag.as_str(),
                "head" | "title" | "link" | "style" | "meta" | "script" | "template"
            )
        {
            out.entry(node.id).or_default();
        }
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
}

fn normalize_inline_styles_in_wire_tree(root: &mut WireSubtreeNode) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        for (k, v) in &mut node.attributes {
            if k == "style" && v.to_ascii_lowercase().contains("attr(") {
                *v = normalize_ratatui_vss(v);
            }
        }
        for child in &mut node.children {
            stack.push(child);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn inspect_and_collect_imports(
    normalized_css: &str,
    base_url: &str,
    active_dialect: &str,
    loader: Option<&VssImportLoader<'_>>,
    depth: usize,
    active_imports: &mut HashSet<String>,
    wire_registry: &mut BTreeMap<String, WireVssStylesheetSource>,
    total_rules: &mut usize,
    diagnostics: &mut Vec<FyreDiagnostic>,
) {
    if let Ok(bytes) = ffi::vss_parse(normalized_css, base_url)
        && let Ok(summary) = WireReader::new(bytes.as_slice()).read_vss_parsed_summary()
    {
        *total_rules += summary.total_rules as usize;
        for d in &summary.diagnostics {
            if !d.message.contains("@import with invalid URL") {
                diagnostics.push(map_wire_diagnostic(d));
            }
        }
    }

    let stripped = LocalVssParser::strip_comments(normalized_css);
    for raw_url in extract_leading_import_urls(&stripped) {
        let Some(resolved_url) = ffi::vss_resolve_url_ex(&raw_url, base_url, false) else {
            diagnostics.push(FyreDiagnostic::warning(
                "vss.blocked-import-scheme",
                format!("Blocked disallowed or invalid @import URL '{raw_url}'."),
            ));
            continue;
        };
        if depth + 1 > MAX_IMPORT_DEPTH {
            diagnostics.push(FyreDiagnostic::warning(
                "vss.import-depth-exceeded",
                format!("Exceeded maximum @import depth ({MAX_IMPORT_DEPTH}) importing '{resolved_url}'."),
            ));
            continue;
        }
        if !active_imports.insert(resolved_url.clone()) {
            diagnostics.push(FyreDiagnostic::warning(
                "vss.import-cycle",
                format!("Detected cyclic @import referencing '{resolved_url}'."),
            ));
            continue;
        }
        if let Some(loader_fn) = loader
            && let Some(loaded) = loader_fn(&resolved_url)
        {
            if !LocalVssEngine::is_content_type_compatible(
                loaded.content_type.as_deref(),
                active_dialect,
            ) {
                diagnostics.push(FyreDiagnostic::info(
                    "vss.dialect-mismatch",
                    format!(
                        "Skipping imported stylesheet '{resolved_url}' with foreign dialect Content-Type '{}'.",
                        loaded.content_type.as_deref().unwrap_or("")
                    ),
                ));
            } else {
                let norm_child = normalize_ratatui_vss(&loaded.css);
                wire_registry.insert(
                    resolved_url.clone(),
                    WireVssStylesheetSource {
                        url: resolved_url.clone(),
                        content_type: loaded.content_type.clone(),
                        body: norm_child.clone(),
                    },
                );
                inspect_and_collect_imports(
                    &norm_child,
                    &resolved_url,
                    active_dialect,
                    loader,
                    depth + 1,
                    active_imports,
                    wire_registry,
                    total_rules,
                    diagnostics,
                );
            }
        }
        active_imports.remove(&resolved_url);
    }
}

fn extract_leading_import_urls(stripped_css: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let bytes = stripped_css.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] != b'@' {
            break;
        }
        let start = i;
        let mut end = len;
        let mut is_block = false;
        while i < len {
            let b = bytes[i];
            if b == b'"' || b == b'\'' {
                i = skip_quoted(bytes, i);
                continue;
            }
            if b == b';' {
                end = i;
                i += 1;
                break;
            }
            if b == b'{' {
                is_block = true;
                break;
            }
            i += 1;
        }
        if is_block {
            break;
        }
        let stmt = stripped_css[start..end].trim();
        if stmt.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("@import")) {
            if let Some(url) = extract_import_target(stmt[7..].trim()) {
                urls.push(url);
            }
        } else if !stmt.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("@layer"))
            && !stmt.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("@charset"))
        {
            break;
        }
    }
    urls
}

fn extract_import_target(rest: &str) -> Option<String> {
    let bytes = rest.as_bytes();
    if bytes.first().is_some_and(|&b| b == b'"' || b == b'\'') {
        let end = skip_quoted(bytes, 0);
        return (end >= 2).then(|| unquote_css_string(&rest[..end]));
    }
    if bytes.get(..4).is_some_and(|p| p.eq_ignore_ascii_case(b"url("))
        && let Some(close) = find_matching_paren(bytes, 3)
    {
        return Some(unquote_css_string(rest[4..close].trim()));
    }
    None
}

fn unquote_css_string(raw: &str) -> String {
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        let mut out = String::with_capacity(raw.len() - 2);
        let mut chars = raw[1..raw.len() - 1].chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                if let Some(esc) = chars.next() {
                    out.push(esc);
                }
            } else {
                out.push(ch);
            }
        }
        out
    } else {
        raw.to_owned()
    }
}

pub(crate) fn map_wire_diagnostic(d: &WireVssDiagnostic) -> FyreDiagnostic {
    let msg = &d.message;
    if msg.contains("foreign dialect") {
        return FyreDiagnostic::info("vss.dialect-mismatch", msg.clone());
    }
    let code = if msg.contains("maximum size limit") {
        "vss.stylesheet-too-large"
    } else if msg.contains("nesting depth") {
        "vss.max-nesting-depth"
    } else if msg.contains("@import cycle") || msg.contains("cyclic @import") {
        "vss.import-cycle"
    } else if msg.contains("maximum @import depth") {
        "vss.import-depth-exceeded"
    } else if msg.contains("@import with invalid URL") {
        "vss.blocked-import-scheme"
    } else if msg.contains("4096") || msg.contains("maximum expanded modifier length") {
        "vss.var-byte-budget-exceeded"
    } else if msg.contains("cyclic custom property") {
        "vss.var-cycle"
    } else if msg.contains("substitution depth") {
        "vss.var-depth-exceeded"
    } else {
        "vss.diagnostic"
    };
    if d.severity >= 1 {
        FyreDiagnostic::error(code, msg.clone())
    } else {
        FyreDiagnostic::warning(code, msg.clone())
    }
}

/// Normalizes Ratatui VSS shorthand (`@media tty`, bare `@supports element(...)` / `(mod)`,
/// and untyped `attr(name, fallback)`) into canonical VSS 1.0 syntax for `crane-mock`.
pub(crate) fn normalize_ratatui_vss(css: &str) -> String {
    let bytes = css.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 32);
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            let next = skip_quoted(bytes, i);
            out.push_str(&css[i..next]);
            i = next;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = if i + 1 < len { i + 2 } else { len };
            out.push_str(&css[start..i]);
            continue;
        }
        if b == b'@'
            && bytes.get(i..i + 6).is_some_and(|s| s.eq_ignore_ascii_case(b"@media"))
            && (i + 6 == len || !is_css_ident_byte(bytes[i + 6]))
        {
            out.push_str(&css[i..i + 6]);
            i += 6;
            let end = scan_at_rule_prelude_end(bytes, i);
            out.push_str(&normalize_media_prelude(&css[i..end]));
            i = end;
            continue;
        }
        if b == b'@'
            && bytes.get(i..i + 9).is_some_and(|s| s.eq_ignore_ascii_case(b"@supports"))
            && (i + 9 == len || !is_css_ident_byte(bytes[i + 9]))
        {
            out.push_str(&css[i..i + 9]);
            i += 9;
            let end = scan_at_rule_prelude_end(bytes, i);
            out.push_str(&normalize_supports_prelude(&css[i..end]));
            i = end;
            continue;
        }
        if (b == b'a' || b == b'A')
            && bytes.get(i..i + 5).is_some_and(|s| s.eq_ignore_ascii_case(b"attr("))
            && (i == 0 || !is_css_ident_byte(bytes[i - 1]))
            && let Some(close) = find_matching_paren(bytes, i + 4)
        {
            out.push_str(&rewrite_attr_call(&css[i + 5..close]));
            i = close + 1;
            continue;
        }
        let ch_len = css[i..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&css[i..i + ch_len]);
        i += ch_len;
    }
    out
}

fn rewrite_attr_call(inner: &str) -> String {
    if inner.to_ascii_lowercase().contains("type(") {
        return format!("attr({inner})");
    }
    let bytes = inner.as_bytes();
    let (mut depth, mut i, mut comma) = (0usize, 0usize, None);
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth = depth.saturating_sub(1);
        } else if b == b',' && depth == 0 {
            comma = Some(i);
            break;
        }
        i += 1;
    }
    if let Some(pos) = comma {
        let (name, fb) = (inner[..pos].trim(), inner[pos + 1..].trim());
        if !name.is_empty() && !name.contains(char::is_whitespace) {
            return format!("attr({name} type(*), {fb})");
        }
    } else {
        let name = inner.trim();
        if !name.is_empty() && !name.contains(char::is_whitespace) {
            return format!("attr({name} type(*))");
        }
    }
    format!("attr({inner})")
}

fn normalize_media_prelude(prelude: &str) -> String {
    let bytes = prelude.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'('
            && let Some(close) = find_matching_paren(bytes, i)
        {
            out.push_str(&prelude[i..=close]);
            i = close + 1;
            continue;
        }
        if bytes[i].is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && is_css_ident_byte(bytes[i]) {
                i += 1;
            }
            let word = &prelude[start..i];
            if word.eq_ignore_ascii_case("tty") || word.eq_ignore_ascii_case("terminal") {
                out.push_str("screen");
            } else {
                out.push_str(word);
            }
            continue;
        }
        let ch_len = prelude[i..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&prelude[i..i + ch_len]);
        i += ch_len;
    }
    out
}

fn normalize_supports_prelude(prelude: &str) -> String {
    let bytes = prelude.as_bytes();
    let mut out = String::with_capacity(bytes.len() + 16);
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if (b == b'e' || b == b'E')
            && bytes.get(i..i + 8).is_some_and(|s| s.eq_ignore_ascii_case(b"element("))
            && (i == 0 || !is_css_ident_byte(bytes[i - 1]))
            && let Some(close) = find_matching_paren(bytes, i + 7)
        {
            out.push('(');
            out.push_str(&prelude[i..=close]);
            out.push(')');
            i = close + 1;
            continue;
        }
        if b == b'('
            && let Some(close) = find_matching_paren(bytes, i)
        {
            let inner = &prelude[i + 1..close];
            let trimmed = inner.trim();
            if !trimmed.is_empty() && trimmed.bytes().all(is_css_ident_byte) {
                out.push_str("(modifier(");
                out.push_str(trimmed);
                out.push_str("))");
            } else if trimmed.starts_with('(')
                || trimmed.to_ascii_lowercase().starts_with("not ")
                || trimmed.to_ascii_lowercase().starts_with("not(")
            {
                out.push('(');
                out.push_str(&normalize_supports_prelude(inner));
                out.push(')');
            } else {
                out.push_str(&prelude[i..=close]);
            }
            i = close + 1;
            continue;
        }
        let ch_len = prelude[i..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&prelude[i..i + ch_len]);
        i += ch_len;
    }
    out
}

fn skip_quoted(bytes: &[u8], start: usize) -> usize {
    let q = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        let c = bytes[i];
        i += 1;
        if c == q {
            break;
        }
    }
    i
}

fn scan_at_rule_prelude_end(bytes: &[u8], mut i: usize) -> usize {
    let mut depth = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth = depth.saturating_sub(1);
        } else if depth == 0 && (b == b'{' || b == b';') {
            break;
        }
        i += 1;
    }
    i
}

fn find_matching_paren(bytes: &[u8], open_idx: usize) -> Option<usize> {
    if bytes.get(open_idx) != Some(&b'(') {
        return None;
    }
    let (mut depth, mut i) = (0usize, open_idx);
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn is_css_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn apply_resolved_to_tree(
    node: &mut FyreSubtreeNode,
    resolved: &BTreeMap<FyreNodeId, Vec<String>>,
) {
    if let Some(stmts) = resolved.get(&node.id) {
        node.resolved_styles.clone_from(stmts);
    } else {
        node.resolved_styles.clear();
    }
    for child in &mut node.children {
        apply_resolved_to_tree(child, resolved);
    }
}
