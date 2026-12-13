//! Framework-agnostic VSS 1.0 Core (`text/ratatui+vss`) parser, cascade engine, and interned style differ.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, RwLock};

use crate::profile::{FyreClientProfile, FyreColorDepth, FyreColorScheme, FyreTerminalTarget};
use crate::types::{
    FyreControlState, FyreDiagnostic, FyreInteractionStates, FyreNodeId, FyreNodeKind,
    FyreSubtreeNode, RenderOp,
};
use crate::vml_parser::parse_bool_attr;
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

type SignatureProbe = Arc<dyn Fn(&str) -> bool + Send + Sync>;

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
    /// Optional signature-level probe for parameterized `@supports (modifier(args))` queries.
    signature_probe: Option<SignatureProbe>,
    /// Thread-safe memoization cache for `@supports` queries.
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
        let elements = [
            "vml",
            "body",
            "VStack",
            "HStack",
            "ZStack",
            "Grid",
            "Spacer",
            "Divider",
            "Block",
            "Paragraph",
            "Text",
            "Span",
            "Line",
            "Heading",
            "Badge",
            "Code",
            "Button",
            "Link",
            "TextInput",
            "TextArea",
            "SearchBar",
            "Checkbox",
            "Switch",
            "Toggle",
            "Slider",
            "Tabs",
            "Tab",
            "List",
            "ListItem",
            "Table",
            "Row",
            "Cell",
            "Gauge",
            "LineGauge",
            "Sparkline",
            "BarChart",
            "Chart",
            "Canvas",
            "ScrollView",
            "Scrollbar",
            "Modal",
            "Popup",
            "StatusBar",
            "Clear",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        let modifiers = [
            "fg",
            "bg",
            "bold",
            "dim",
            "italic",
            "underlined",
            "slow_blink",
            "rapid_blink",
            "reversed",
            "hidden",
            "crossed_out",
            "border",
            "borders",
            "border_type",
            "border_style",
            "title",
            "title_alignment",
            "padding",
            "margin",
            "width",
            "height",
            "min_width",
            "max_width",
            "min_height",
            "max_height",
            "flex",
            "gap",
            "align",
            "alignment",
            "wrap",
            "scroll",
            "highlight_style",
            "highlight_symbol",
            "gauge_style",
            "style",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        let features = [
            "ratatui",
            "borders",
            "rounded-borders",
            "truecolor",
            "ansi256",
            "unicode",
            "mouse",
            "scroll",
            "sparkline",
            "barchart",
            "gauge",
            "table",
            "tabs",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        Self {
            dialect: FYRE_DIALECT.to_owned(),
            supported_elements: elements,
            supported_modifiers: modifiers,
            supported_features: features,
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
        self.supports_cache
            .read()
            .map(|guard| guard.len())
            .unwrap_or(0)
    }

    /// Evaluates a parsed [`VssSupportsCondition`] with lock-disciplined memoization.
    #[must_use]
    pub fn evaluate_supports(&self, condition: &VssSupportsCondition) -> bool {
        match condition {
            VssSupportsCondition::Invalid => false,
            VssSupportsCondition::Not(inner) => {
                if matches!(inner.as_ref(), VssSupportsCondition::Invalid) {
                    false
                } else {
                    !self.evaluate_supports(inner)
                }
            }
            VssSupportsCondition::And(items) => {
                !items.is_empty() && items.iter().all(|c| self.evaluate_supports(c))
            }
            VssSupportsCondition::Or(items) => items.iter().any(|c| self.evaluate_supports(c)),
            VssSupportsCondition::Element(tag) => {
                let key = format!("element:{tag}");
                self.memoize(&key, || self.supported_elements.contains(tag))
            }
            VssSupportsCondition::Modifier {
                name,
                normalized_query,
                has_args,
            } => {
                let key = if *has_args {
                    format!("sig:{normalized_query}")
                } else {
                    format!("mod:{name}")
                };
                self.memoize(&key, || {
                    if *has_args
                        && let Some(ref probe) = self.signature_probe
                    {
                        return probe(normalized_query);
                    }
                    self.supported_modifiers.contains(name)
                        || self.supported_features.contains(name)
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
                    {
                        let query = format!("{name}: {v}");
                        if probe(&query) {
                            return true;
                        }
                    }
                    let lower = name.to_ascii_lowercase();
                    self.supported_features.contains(&lower)
                        || self.supported_modifiers.contains(name)
                        || self.supported_modifiers.contains(&lower)
                })
            }
        }
    }

    fn memoize(&self, key: &str, compute: impl FnOnce() -> bool) -> bool {
        if let Ok(guard) = self.supports_cache.read()
            && let Some(&cached) = guard.get(key)
        {
            return cached;
        }
        // Compute outside lock to guarantee zero re-entrant deadlocks.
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
    /// `[attr]`
    Exists,
    /// `[attr="val"]`
    Equals,
    /// `[attr~="val"]`
    Includes,
    /// `[attr|="val"]`
    DashMatch,
    /// `[attr^="val"]`
    Prefix,
    /// `[attr$="val"]`
    Suffix,
    /// `[attr*="val"]`
    Substring,
}

/// Parsed `An+B` expression for `:nth-child(...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VssNthExpr {
    /// Step coefficient `A`.
    pub a: i32,
    /// Offset `B`.
    pub b: i32,
}

impl VssNthExpr {
    /// Returns `true` if the 1-based element index matches `An+B` for some integer `n >= 0`.
    #[must_use]
    pub fn matches(self, one_based_index: usize) -> bool {
        let Ok(idx) = i64::try_from(one_based_index) else {
            return false;
        };
        if idx < 1 {
            return false;
        }
        let a = i64::from(self.a);
        let b = i64::from(self.b);
        if a == 0 {
            return idx == b;
        }
        let diff = idx - b;
        if diff % a != 0 {
            return false;
        }
        (diff / a) >= 0
    }
}

/// Supported CSS/VSS pseudo-classes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VssPseudoClass {
    /// `:root`
    Root,
    /// `:focus`
    Focus,
    /// `:hover`
    Hover,
    /// `:active`
    Active,
    /// `:disabled`
    Disabled,
    /// `:checked`
    Checked,
    /// `:first-child`
    FirstChild,
    /// `:last-child`
    LastChild,
    /// `:only-child`
    OnlyChild,
    /// `:nth-child(An+B)`
    NthChild(VssNthExpr),
}

/// Single simple selector within a compound selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VssSimpleSelector {
    /// Exact case-sensitive element tag selector (`Block`, `Button`).
    Type(String),
    /// Universal selector (`*`).
    Universal,
    /// Exact case-sensitive ID selector (`#header`).
    Id(String),
    /// Exact case-sensitive class selector (`.primary`).
    Class(String),
    /// Attribute selector (`[attr]`, `[attr^="foo"]`, etc.).
    Attribute {
        /// Case-sensitive attribute name.
        name: String,
        /// Matching operator.
        op: VssAttrOp,
        /// Target value (present for all operators except `Exists`).
        value: Option<String>,
        /// Case-insensitive comparison flag (`i`).
        case_insensitive: bool,
    },
    /// Pseudo-class selector (`:focus`, `:nth-child(2n+1)`, etc.).
    PseudoClass(VssPseudoClass),
}

/// Compound selector consisting of one or more simple selectors matching a single element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssCompoundSelector {
    /// Simple selectors that must all match the element.
    pub simples: Vec<VssSimpleSelector>,
}

impl VssCompoundSelector {
    /// Computes the CSS Selectors Level 4 specificity of this compound selector.
    #[must_use]
    pub fn specificity(&self) -> VssSpecificity {
        let mut total = VssSpecificity::ZERO;
        for simple in &self.simples {
            match simple {
                VssSimpleSelector::Id(_) => total = total.add(VssSpecificity(1, 0, 0)),
                VssSimpleSelector::Class(_)
                | VssSimpleSelector::Attribute { .. }
                | VssSimpleSelector::PseudoClass(_) => total = total.add(VssSpecificity(0, 1, 0)),
                VssSimpleSelector::Type(_) => total = total.add(VssSpecificity(0, 0, 1)),
                VssSimpleSelector::Universal => {}
            }
        }
        total
    }
}

/// Combinator linking two compound selectors in a complex selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VssCombinator {
    /// Descendant (`A B`).
    Descendant,
    /// Direct child (`A > B`).
    Child,
    /// Immediately following element sibling (`A + B`).
    AdjacentSibling,
    /// Any following element sibling (`A ~ B`).
    GeneralSibling,
}

/// Complex selector representing `head (combinator compound)*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssComplexSelector {
    /// Leftmost compound selector.
    pub head: VssCompoundSelector,
    /// Remaining `(combinator, compound)` pairs from left to right.
    pub tail: Vec<(VssCombinator, VssCompoundSelector)>,
}

impl VssComplexSelector {
    /// Computes the total specificity across all compound selectors.
    #[must_use]
    pub fn specificity(&self) -> VssSpecificity {
        let mut total = self.head.specificity();
        for (_, compound) in &self.tail {
            total = total.add(compound.specificity());
        }
        total
    }
}

/// Parsed `@supports` condition AST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VssSupportsCondition {
    /// Negation `not (...)`.
    Not(Box<Self>),
    /// Logical conjunction `(...) and (...)`.
    And(Vec<Self>),
    /// Logical disjunction `(...) or (...)`.
    Or(Vec<Self>),
    /// Element capability check `element(Tag)` or `selector(Tag)`.
    Element(String),
    /// Modifier capability check `modifier(fg)` / `(fg(cyan))` / `(.border(rounded))`.
    Modifier {
        /// Base modifier identifier without leading dot or argument list.
        name: String,
        /// Canonical normalized query string for memoization & signature probes.
        normalized_query: String,
        /// `true` when parentheses/arguments were supplied (triggering signature probe if present).
        has_args: bool,
    },
    /// Named feature check `(feature: value)` or `(feature)`.
    Feature {
        /// Feature name.
        name: String,
        /// Optional feature value.
        value: Option<String>,
    },
    /// Unparseable condition (always evaluates to `false`, even under `not`).
    Invalid,
}

/// Range comparison operator for numeric `@media` queries (e.g., `(cols >= 80)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VssRangeOp {
    /// `=`
    Eq,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
}

/// Parsed terminal `@media` feature expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VssMediaFeature {
    /// `(color-scheme: dark|light)`
    ColorScheme(FyreColorScheme),
    /// `(color-depth: truecolor|256|16|mono)`
    ColorDepth(FyreColorDepth),
    /// `(target: desktop|narrow|tmux|ssh|dumb)`
    Target(FyreTerminalTarget),
    /// `(cols: N)`, `(min-cols: N)`, `(max-cols: N)`, `(cols >= N)`, etc.
    Cols(VssRangeOp, u16),
    /// `(rows: N)`, `(min-rows: N)`, `(max-rows: N)`, `(rows >= N)`, etc.
    Rows(VssRangeOp, u16),
    /// `(prefers-reduced-motion: reduce|no-preference)` / `(reduced-motion: true|false)`
    ReducedMotion(bool),
    /// `(unicode: true|false)`
    Unicode(bool),
    /// `(mouse: true|false)`
    Mouse(bool),
    /// Unknown or unrecognized media feature (evaluates to Kleene `Unknown`).
    Unknown,
}

/// Parsed `@media` boolean condition tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VssMediaCondition {
    /// Negation `not (...)`.
    Not(Box<Self>),
    /// Conjunction `(...) and (...)`.
    And(Vec<Self>),
    /// Disjunction `(...) or (...)`.
    Or(Vec<Self>),
    /// Atomic feature predicate.
    Feature(VssMediaFeature),
    /// Unparseable condition (Kleene `Unknown`).
    Invalid,
}

/// Single media query within a comma-separated `@media` query list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssMediaQuery {
    /// Leading `not` modifier.
    pub negated: bool,
    /// Optional media type (`all`, `screen`, `tty`, `terminal`, `print`, ...).
    pub media_type: Option<String>,
    /// Optional feature condition tree.
    pub condition: Option<VssMediaCondition>,
    /// Marks malformed media query.
    pub invalid: bool,
}

/// Comma-separated list of `@media` queries (matches if ANY query matches).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssMediaQueryList {
    /// Individual queries in the list.
    pub queries: Vec<VssMediaQuery>,
}

/// A custom property declaration (`--token: value;`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssCustomProperty {
    /// Property name including leading `--`.
    pub name: String,
    /// Raw unexpanded value.
    pub value: String,
}

/// Ordered statement inside a VSS rule or inline `style="..."` attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VssRuleStatement {
    /// Clears all earlier cascade statements (`reset;`).
    Reset,
    /// Ordered modifier call or property statement (e.g., `fg(cyan)`, `bold()`, `border(rounded)`).
    Modifier(String),
}

/// Parsed `@import` directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssImportDirective {
    /// Target stylesheet URL/path.
    pub url: String,
    /// Optional `layer(...)` wrapper name (empty string for anonymous `layer`).
    pub layer: Option<String>,
    /// Optional media query guard.
    pub media: Option<VssMediaQueryList>,
}

/// Top-level or nested AST item produced by [`LocalVssParser`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VssAstItem {
    /// `@import ...;`
    Import(VssImportDirective),
    /// `@layer a, b, c;` ordering pre-declaration.
    LayerOrder(Vec<String>),
    /// `@layer name { ... }` (or anonymous `@layer { ... }` when `name` is `None`).
    LayerBlock {
        /// Optional dot-separated layer name.
        name: Option<String>,
        /// Items contained inside the layer block.
        items: Vec<Self>,
    },
    /// `@media (...) { ... }`
    MediaBlock {
        /// Parsed media query list.
        query: VssMediaQueryList,
        /// Items contained inside the media block.
        items: Vec<Self>,
    },
    /// `@supports (...) { ... }`
    SupportsBlock {
        /// Parsed supports condition.
        condition: VssSupportsCondition,
        /// Items contained inside the supports block.
        items: Vec<Self>,
    },
    /// Resolved style rule (nested selectors already desugared into flat complex selectors).
    StyleRule {
        /// Selector list matching this rule.
        selectors: Vec<VssComplexSelector>,
        /// Custom property declarations (`--*`) in declaration order.
        custom_properties: Vec<VssCustomProperty>,
        /// Ordered modifier & `reset;` statements.
        statements: Vec<VssRuleStatement>,
    },
}

/// Output of [`LocalVssParser::parse_stylesheet`].
#[derive(Debug, Clone, Default)]
pub struct VssParsedStylesheet {
    /// Parsed AST items in source order.
    pub items: Vec<VssAstItem>,
    /// Diagnostics emitted during parsing.
    pub diagnostics: Vec<FyreDiagnostic>,
}

/// Output of [`LocalVssParser::parse_inline_style`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VssInlineStyle {
    /// Custom property declarations (`--*`).
    pub custom_properties: Vec<VssCustomProperty>,
    /// Ordered modifier & `reset;` statements.
    pub statements: Vec<VssRuleStatement>,
    /// Diagnostics emitted while parsing inline style.
    pub diagnostics: Vec<FyreDiagnostic>,
}

/// Source stylesheet passed into [`LocalVssEngine::compile`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssStylesheetSource {
    /// Raw VSS/CSS source text.
    pub css: String,
    /// Optional stylesheet URL/path (used for relative `@import` resolution and cycle detection).
    pub url: Option<String>,
    /// Optional MIME type (e.g., `"text/ratatui+vss"`, `"application/ratatui+vss"`, `"text/vss"`).
    pub content_type: Option<String>,
}

impl VssStylesheetSource {
    /// Convenience constructor for an inline or untyped stylesheet.
    #[must_use]
    pub fn new(css: impl Into<String>) -> Self {
        Self {
            css: css.into(),
            url: None,
            content_type: None,
        }
    }

    /// Attaches a URL/path to this stylesheet source.
    #[must_use]
    pub fn with_url(mut self, url: impl Into<String>) -> Self {
        self.url = Some(url.into());
        self
    }

    /// Attaches a MIME `Content-Type` to this stylesheet source.
    #[must_use]
    pub fn with_content_type(mut self, content_type: impl Into<String>) -> Self {
        self.content_type = Some(content_type.into());
        self
    }
}

/// Result returned by an external `@import` loader callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssLoadedStylesheet {
    /// Loaded VSS/CSS body.
    pub css: String,
    /// Optional `Content-Type` returned for the imported stylesheet.
    pub content_type: Option<String>,
}

/// A compiled, layer-ranked, flat rule ready for fast cascade evaluation.
#[derive(Debug, Clone)]
pub struct VssCompiledRule {
    /// Parsed selector list for this rule.
    pub selectors: Vec<VssComplexSelector>,
    /// Custom property declarations in declaration order.
    pub custom_properties: Vec<VssCustomProperty>,
    /// Ordered modifier statements and `reset;` directives.
    pub statements: Vec<VssRuleStatement>,
    /// Flattened CSS Cascade 5 layer precedence (`usize::MAX` for unlayered rules).
    pub layer_rank: usize,
    /// Monotonic document-order tie-breaker.
    pub source_order: usize,
    /// Enclosing `@media` guards that must all evaluate to `true`.
    pub media_guards: Vec<VssMediaQueryList>,
    /// Enclosing `@supports` guards that must all evaluate to `true`.
    pub supports_guards: Vec<VssSupportsCondition>,
}

/// Immutable compiled stylesheet bundle ready for repeated cascade evaluations across frames/resizes.
#[derive(Debug, Clone, Default)]
pub struct VssCompiledStylesheetSet {
    /// Active dialect identifier (`"ratatui"`).
    pub active_dialect: String,
    /// Compiled rules in source order.
    pub rules: Vec<VssCompiledRule>,
    /// Diagnostics emitted during compilation (import cycles, dialect mismatches, parse warnings).
    pub diagnostics: Vec<FyreDiagnostic>,
}

/// Output of a full VSS resolution pass over a DOM subtree.
#[derive(Debug, Clone, Default)]
pub struct VssResolutionResult {
    /// Resolved modifier statements per node ID.
    pub resolved_by_node: BTreeMap<FyreNodeId, Vec<String>>,
    /// Diagnostics emitted during resolution (e.g., cyclic `var()`, byte limit reached).
    pub diagnostics: Vec<FyreDiagnostic>,
}

/// Minimal interned diff output ready to include in an atomic [`crate::types::RenderCommit`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VssInternedDiff {
    /// Deduplicated table of resolved modifier statement strings.
    pub style_table: Vec<String>,
    /// Minimal `SetInternedStyles` / `ClearStyles` operations for changed nodes.
    pub ops: Vec<RenderOp>,
}

impl VssInternedDiff {
    /// Returns `true` when no node styles changed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

/// VSS 1.0 Core stylesheet & inline style parser.
pub struct LocalVssParser;

impl LocalVssParser {
    /// Strips an optional UTF-8 BOM and `/* ... */` comments while preserving string literals and
    /// `//` URLs intact.
    #[must_use]
    pub fn strip_comments(src: &str) -> String {
        let without_bom = src.strip_prefix('\u{FEFF}').unwrap_or(src);
        let bytes = without_bom.as_bytes();
        let len = bytes.len();
        let mut out = String::with_capacity(len);
        let mut i = 0usize;
        let mut active_quote: Option<u8> = None;

        while i < len {
            let b = bytes[i];
            if let Some(q) = active_quote {
                if b == b'\\' && i + 1 < len {
                    let next_len = char_len_at(without_bom, i + 1);
                    out.push_str(&without_bom[i..i + 1 + next_len]);
                    i += 1 + next_len;
                    continue;
                }
                let ch_len = char_len_at(without_bom, i);
                out.push_str(&without_bom[i..i + ch_len]);
                if b == q {
                    active_quote = None;
                }
                i += ch_len;
                continue;
            }

            if b == b'"' || b == b'\'' {
                active_quote = Some(b);
                out.push(b as char);
                i += 1;
                continue;
            }

            if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                if i + 1 < len {
                    i += 2;
                } else {
                    break;
                }
                continue;
            }

            let ch_len = char_len_at(without_bom, i);
            out.push_str(&without_bom[i..i + ch_len]);
            i += ch_len;
        }

        out
    }

    /// Parses a complete VSS 1.0 stylesheet into AST items and diagnostics.
    #[must_use]
    pub fn parse_stylesheet(src: &str) -> VssParsedStylesheet {
        if src.len() > MAX_STYLESHEET_BYTES {
            return VssParsedStylesheet {
                items: Vec::new(),
                diagnostics: vec![FyreDiagnostic::warning(
                    "vss.stylesheet-too-large",
                    format!(
                        "Stylesheet exceeded maximum size budget ({} > {MAX_STYLESHEET_BYTES} bytes).",
                        src.len()
                    ),
                )],
            };
        }

        let cleaned = Self::strip_comments(src);
        let mut parser = VssScanner::new(&cleaned);
        let items = parser.parse_item_list(None, 0);
        VssParsedStylesheet {
            items,
            diagnostics: parser.diagnostics,
        }
    }

    /// Parses an inline `style="..."` attribute supporting custom properties, `reset;`,
    /// `.dot().chaining()`, and `semicolon; separated` statements.
    #[must_use]
    pub fn parse_inline_style(raw: &str) -> VssInlineStyle {
        let cleaned = Self::strip_comments(raw);
        let mut scanner = VssScanner::new(&cleaned);
        scanner.parse_inline_declarations()
    }
}

/// Framework-agnostic VSS 1.0 Core compiler, selector matcher, cascade evaluator, and style differ.
pub struct LocalVssEngine;

impl LocalVssEngine {
    /// Checks whether a stylesheet MIME `Content-Type` is compatible with `active_dialect`.
    ///
    /// Accepts `None`/empty, generic `text/vss` / `text/css`, `text/<dialect>+vss`, and legacy
    /// `application/<dialect>+vss`. Rejects `text/<other>+vss` and `application/<other>+vss`.
    #[must_use]
    pub fn is_content_type_compatible(
        content_type: Option<&str>,
        active_dialect: &str,
    ) -> bool {
        let Some(raw) = content_type else {
            return true;
        };
        let media = raw
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if media.is_empty() || media == VSS_GENERIC_MEDIA_TYPE || media == "text/css" {
            return true;
        }
        let dialect = active_dialect.trim().to_ascii_lowercase();
        media == format!("text/{dialect}+vss") || media == format!("application/{dialect}+vss")
    }

    /// Compiles one or more ordered stylesheets, expanding `@import` chains (depth <= 8, cycle
    /// & scheme guarded), filtering dialect-mismatched stylesheets, and resolving `@layer` ranks.
    #[must_use]
    pub fn compile(
        sources: &[VssStylesheetSource],
        active_dialect: &str,
        loader: Option<&VssImportLoader<'_>>,
    ) -> VssCompiledStylesheetSet {
        let dialect = active_dialect.trim().to_ascii_lowercase();
        let mut compiler = StylesheetCompiler::new(dialect, loader);
        for source in sources {
            let mut active_imports = HashSet::new();
            if let Some(ref url) = source.url {
                active_imports.insert(normalize_import_key(url));
            }
            compiler.process_source(
                &source.css,
                source.url.as_deref(),
                source.content_type.as_deref(),
                0,
                &[],
                &[],
                0,
                &mut active_imports,
            );
        }
        compiler.finish()
    }

    /// Resolves compiled stylesheets + inline styles across `tree` for the given `profile` and
    /// `capabilities`.
    #[must_use]
    pub fn resolve(
        tree: &FyreSubtreeNode,
        stylesheets: &VssCompiledStylesheetSet,
        profile: &FyreClientProfile,
        capabilities: &FyreDialectCapabilities,
    ) -> VssResolutionResult {
        let mut diagnostics = Vec::new();

        // Filter active rules by @media and @supports once per pass.
        let active_rules: Vec<&VssCompiledRule> = stylesheets
            .rules
            .iter()
            .filter(|rule| {
                rule.media_guards
                    .iter()
                    .all(|mq| evaluate_media_query_list(mq, profile))
                    && rule
                        .supports_guards
                        .iter()
                        .all(|sq| capabilities.evaluate_supports(sq))
            })
            .collect();

        // Build flat iterative DOM index for fast ancestor/sibling selector matching.
        let flat = FlatDomIndex::build(tree);
        let mut resolved_by_node = BTreeMap::new();
        let mut custom_props_by_index: Vec<BTreeMap<String, String>> =
            vec![BTreeMap::new(); flat.nodes.len()];

        // Top-down traversal in pre-order (flat.nodes is already in pre-order!).
        for idx in 0..flat.nodes.len() {
            let entry = &flat.nodes[idx];
            if entry.node.kind != FyreNodeKind::Element {
                continue;
            }
            if is_non_renderable_metadata_tag(&entry.node.tag) {
                continue;
            }

            // Inherit custom properties from nearest Element parent.
            let mut custom_props = entry
                .parent_index
                .map(|p| custom_props_by_index[p].clone())
                .unwrap_or_default();

            // Match active rules against this element.
            let mut matched: Vec<(usize, VssSpecificity, usize, &VssCompiledRule)> = Vec::new();
            for rule in &active_rules {
                let mut best_spec: Option<VssSpecificity> = None;
                for selector in &rule.selectors {
                    if matches_complex_selector(&flat, idx, selector) {
                        let spec = selector.specificity();
                        if best_spec.is_none_or(|prev| spec > prev) {
                            best_spec = Some(spec);
                        }
                    }
                }
                if let Some(spec) = best_spec {
                    matched.push((rule.layer_rank, spec, rule.source_order, *rule));
                }
            }

            // Sort by CSS Cascade 5 tuple: (layer_rank, specificity, source_order).
            matched.sort_by_key(|(layer_rank, spec, source_order, _)| {
                (*layer_rank, *spec, *source_order)
            });

            // Phase 1: Collect custom property declarations in cascade order.
            for &(_, _, _, rule) in &matched {
                for prop in &rule.custom_properties {
                    custom_props.insert(prop.name.clone(), prop.value.clone());
                }
            }

            // Parse inline style="..." if present.
            let raw_inline = entry
                .node
                .inline_style
                .as_deref()
                .or_else(|| entry.node.attr("style"));
            let parsed_inline = raw_inline.map(LocalVssParser::parse_inline_style);
            if let Some(ref inline) = parsed_inline {
                for diag in &inline.diagnostics {
                    diagnostics.push(diag.clone().with_node(entry.node.id));
                }
                for prop in &inline.custom_properties {
                    custom_props.insert(prop.name.clone(), prop.value.clone());
                }
            }

            // Store inherited custom properties for descendants.
            custom_props_by_index[idx] = custom_props.clone();

            // Phase 2: Execute ordered modifier statements + `reset;` + `var()`/`attr()` + inline folding.
            let mut statements: Vec<String> = Vec::new();
            for &(_, _, _, rule) in &matched {
                apply_rule_statements(
                    &rule.statements,
                    &mut statements,
                    &custom_props,
                    &entry.node.attributes,
                    entry.node.id,
                    &mut diagnostics,
                );
            }

            if let Some(ref inline) = parsed_inline {
                apply_rule_statements(
                    &inline.statements,
                    &mut statements,
                    &custom_props,
                    &entry.node.attributes,
                    entry.node.id,
                    &mut diagnostics,
                );
            }

            resolved_by_node.insert(entry.node.id, statements);
        }

        VssResolutionResult {
            resolved_by_node,
            diagnostics,
        }
    }

    /// Writes resolved styles onto `root` in-place, interns unique modifier strings into
    /// `style_table`, and builds minimal [`RenderOp::SetInternedStyles`] / [`RenderOp::ClearStyles`]
    /// diff operations relative to `previous_styles`.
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
            let prev = previous_styles
                .get(&node_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if prev == next_stmts.as_slice() {
                continue;
            }
            if next_stmts.is_empty() {
                ops.push(RenderOp::ClearStyles { node_id });
            } else {
                let mut indices = Vec::with_capacity(next_stmts.len());
                for stmt in next_stmts {
                    let idx = if let Some(&existing) = intern_map.get(stmt) {
                        existing
                    } else {
                        let new_idx = style_table.len();
                        style_table.push(stmt.clone());
                        intern_map.insert(stmt.clone(), new_idx);
                        new_idx
                    };
                    indices.push(idx);
                }
                ops.push(RenderOp::SetInternedStyles {
                    node_id,
                    style_indices: indices,
                });
            }
        }

        // Clear styles for nodes that were styled before and are no longer in resolution.
        for (&node_id, prev_stmts) in previous_styles {
            if !prev_stmts.is_empty() && !resolution.resolved_by_node.contains_key(&node_id) {
                ops.push(RenderOp::ClearStyles { node_id });
            }
        }

        VssInternedDiff { style_table, ops }
    }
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

fn is_non_renderable_metadata_tag(tag: &str) -> bool {
    matches!(tag, "head" | "link" | "meta" | "title" | "script" | "style")
}

// ============================================================================
// Stylesheet Compiler (@import, @layer, Dialect Filtering)
// ============================================================================

#[derive(Default)]
struct LayerNode {
    children_order: Vec<String>,
    children: HashMap<String, usize>,
}

struct PendingRule {
    selectors: Vec<VssComplexSelector>,
    custom_properties: Vec<VssCustomProperty>,
    statements: Vec<VssRuleStatement>,
    layer_node_id: usize,
    source_order: usize,
    media_guards: Vec<VssMediaQueryList>,
    supports_guards: Vec<VssSupportsCondition>,
}

struct StylesheetCompiler<'a> {
    active_dialect: String,
    loader: Option<&'a VssImportLoader<'a>>,
    layers: Vec<LayerNode>,
    anon_counter: usize,
    pending_rules: Vec<PendingRule>,
    next_source_order: usize,
    diagnostics: Vec<FyreDiagnostic>,
}

impl<'a> StylesheetCompiler<'a> {
    fn new(active_dialect: String, loader: Option<&'a VssImportLoader<'a>>) -> Self {
        Self {
            active_dialect,
            loader,
            layers: vec![LayerNode::default()], // Node 0 = unlayered root
            anon_counter: 0,
            pending_rules: Vec::new(),
            next_source_order: 0,
            diagnostics: Vec::new(),
        }
    }

    fn ensure_layer_path(&mut self, parent_layer: usize, dotted_name: Option<&str>) -> usize {
        match dotted_name {
            None => {
                let anon = format!("__anon_{}", self.anon_counter);
                self.anon_counter += 1;
                self.ensure_child_layer(parent_layer, &anon)
            }
            Some(raw) => {
                let mut cur = parent_layer;
                for seg in raw.split('.').map(str::trim).filter(|s| !s.is_empty()) {
                    cur = self.ensure_child_layer(cur, seg);
                }
                cur
            }
        }
    }

    fn ensure_child_layer(&mut self, parent_layer: usize, segment: &str) -> usize {
        if let Some(&existing) = self.layers[parent_layer].children.get(segment) {
            return existing;
        }
        let new_id = self.layers.len();
        self.layers.push(LayerNode::default());
        self.layers[parent_layer]
            .children_order
            .push(segment.to_owned());
        self.layers[parent_layer]
            .children
            .insert(segment.to_owned(), new_id);
        new_id
    }

    #[allow(clippy::too_many_arguments)]
    fn process_source(
        &mut self,
        css: &str,
        url: Option<&str>,
        content_type: Option<&str>,
        layer_node_id: usize,
        media_guards: &[VssMediaQueryList],
        supports_guards: &[VssSupportsCondition],
        import_depth: usize,
        active_imports: &mut HashSet<String>,
    ) {
        if !LocalVssEngine::is_content_type_compatible(content_type, &self.active_dialect) {
            let ct = content_type.unwrap_or("<unknown>");
            let label = url.unwrap_or("<inline>");
            self.diagnostics.push(FyreDiagnostic::info(
                "vss.dialect-mismatch",
                format!(
                    "Skipping stylesheet '{label}' with Content-Type '{ct}' (active dialect: '{}').",
                    self.active_dialect
                ),
            ));
            return;
        }

        let parsed = LocalVssParser::parse_stylesheet(css);
        self.diagnostics.extend(parsed.diagnostics);
        self.process_items(
            &parsed.items,
            url,
            layer_node_id,
            media_guards,
            supports_guards,
            import_depth,
            active_imports,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn process_items(
        &mut self,
        items: &[VssAstItem],
        base_url: Option<&str>,
        layer_node_id: usize,
        media_guards: &[VssMediaQueryList],
        supports_guards: &[VssSupportsCondition],
        import_depth: usize,
        active_imports: &mut HashSet<String>,
    ) {
        for item in items {
            match item {
                VssAstItem::Import(imp) => {
                    self.handle_import(
                        imp,
                        base_url,
                        layer_node_id,
                        media_guards,
                        supports_guards,
                        import_depth,
                        active_imports,
                    );
                }
                VssAstItem::LayerOrder(names) => {
                    for name in names {
                        self.ensure_layer_path(layer_node_id, Some(name));
                    }
                }
                VssAstItem::LayerBlock { name, items } => {
                    let target_layer = self.ensure_layer_path(layer_node_id, name.as_deref());
                    self.process_items(
                        items,
                        base_url,
                        target_layer,
                        media_guards,
                        supports_guards,
                        import_depth,
                        active_imports,
                    );
                }
                VssAstItem::MediaBlock { query, items } => {
                    let mut next_media = media_guards.to_vec();
                    next_media.push(query.clone());
                    self.process_items(
                        items,
                        base_url,
                        layer_node_id,
                        &next_media,
                        supports_guards,
                        import_depth,
                        active_imports,
                    );
                }
                VssAstItem::SupportsBlock { condition, items } => {
                    let mut next_supports = supports_guards.to_vec();
                    next_supports.push(condition.clone());
                    self.process_items(
                        items,
                        base_url,
                        layer_node_id,
                        media_guards,
                        &next_supports,
                        import_depth,
                        active_imports,
                    );
                }
                VssAstItem::StyleRule {
                    selectors,
                    custom_properties,
                    statements,
                } => {
                    let order = self.next_source_order;
                    self.next_source_order += 1;
                    self.pending_rules.push(PendingRule {
                        selectors: selectors.clone(),
                        custom_properties: custom_properties.clone(),
                        statements: statements.clone(),
                        layer_node_id,
                        source_order: order,
                        media_guards: media_guards.to_vec(),
                        supports_guards: supports_guards.to_vec(),
                    });
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_import(
        &mut self,
        imp: &VssImportDirective,
        base_url: Option<&str>,
        layer_node_id: usize,
        media_guards: &[VssMediaQueryList],
        supports_guards: &[VssSupportsCondition],
        import_depth: usize,
        active_imports: &mut HashSet<String>,
    ) {
        if is_blocked_import_url(&imp.url) {
            self.diagnostics.push(FyreDiagnostic::warning(
                "vss.blocked-import-scheme",
                format!("Blocked disallowed @import URL scheme '{}'.", imp.url),
            ));
            return;
        }

        if import_depth >= MAX_IMPORT_DEPTH {
            self.diagnostics.push(FyreDiagnostic::warning(
                "vss.import-depth-exceeded",
                format!(
                    "Maximum @import depth ({MAX_IMPORT_DEPTH}) exceeded while importing '{}'.",
                    imp.url
                ),
            ));
            return;
        }

        let resolved_url = resolve_import_url(base_url, &imp.url);
        let key = normalize_import_key(&resolved_url);
        if active_imports.contains(&key) {
            self.diagnostics.push(FyreDiagnostic::warning(
                "vss.import-cycle",
                format!("Detected cyclic @import for '{resolved_url}'; skipping."),
            ));
            return;
        }

        let Some(loader) = self.loader else {
            self.diagnostics.push(FyreDiagnostic::info(
                "vss.import-no-loader",
                format!("No stylesheet loader configured to fetch @import '{resolved_url}'."),
            ));
            return;
        };

        let Some(loaded) = loader(&resolved_url).or_else(|| loader(&imp.url)) else {
            self.diagnostics.push(FyreDiagnostic::warning(
                "vss.import-not-found",
                format!("Could not load @import stylesheet '{resolved_url}'."),
            ));
            return;
        };

        let target_layer = match imp.layer.as_deref() {
            None => layer_node_id,
            Some("") => self.ensure_layer_path(layer_node_id, None),
            Some(name) => self.ensure_layer_path(layer_node_id, Some(name)),
        };

        let mut next_media = media_guards.to_vec();
        if let Some(ref mq) = imp.media {
            next_media.push(mq.clone());
        }

        active_imports.insert(key.clone());
        self.process_source(
            &loaded.css,
            Some(&resolved_url),
            loaded.content_type.as_deref(),
            target_layer,
            &next_media,
            supports_guards,
            import_depth + 1,
            active_imports,
        );
        active_imports.remove(&key);
    }

    fn finish(self) -> VssCompiledStylesheetSet {
        // Assign CSS Cascade 5 layer ranks via post-order traversal of layer tree.
        // Root node 0 (unlayered) gets usize::MAX so unlayered rules always beat layered rules.
        let mut ranks = vec![usize::MAX; self.layers.len()];
        let mut next_rank = 0usize;
        assign_layer_ranks(&self.layers, 0, &mut ranks, &mut next_rank);
        ranks[0] = usize::MAX;

        let rules = self
            .pending_rules
            .into_iter()
            .map(|r| VssCompiledRule {
                selectors: r.selectors,
                custom_properties: r.custom_properties,
                statements: r.statements,
                layer_rank: ranks[r.layer_node_id],
                source_order: r.source_order,
                media_guards: r.media_guards,
                supports_guards: r.supports_guards,
            })
            .collect();

        VssCompiledStylesheetSet {
            active_dialect: self.active_dialect,
            rules,
            diagnostics: self.diagnostics,
        }
    }
}

fn assign_layer_ranks(
    layers: &[LayerNode],
    node_id: usize,
    ranks: &mut [usize],
    next_rank: &mut usize,
) {
    for child_name in &layers[node_id].children_order {
        if let Some(&child_id) = layers[node_id].children.get(child_name) {
            assign_layer_ranks(layers, child_id, ranks, next_rank);
        }
    }
    if node_id != 0 {
        ranks[node_id] = *next_rank;
        *next_rank += 1;
    }
}

fn is_blocked_import_url(raw: &str) -> bool {
    let trimmed: String = raw
        .chars()
        .filter(|c| !c.is_control() && !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    trimmed.starts_with("javascript:")
        || trimmed.starts_with("vbscript:")
        || trimmed.starts_with("file:")
}

fn normalize_import_key(url: &str) -> String {
    url.trim().to_owned()
}

fn resolve_import_url(base_url: Option<&str>, target: &str) -> String {
    let target = target.trim();
    if target.starts_with('/')
        || target.contains("://")
        || target.starts_with("data:")
        || base_url.is_none()
    {
        return target.to_owned();
    }
    let base = base_url.unwrap_or("");
    if let Some((dir, _)) = base.rsplit_once('/') {
        if dir.is_empty() {
            format!("/{target}")
        } else {
            format!("{dir}/{target}")
        }
    } else {
        target.to_owned()
    }
}

// ============================================================================
// Recursive-Descent VSS Parser (Nesting, @import, @layer, @media, @supports)
// ============================================================================

struct VssScanner<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    diagnostics: Vec<FyreDiagnostic>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyTerminator {
    OpenBrace,
    Semicolon,
    CloseBrace,
    Eof,
}

impl<'a> VssScanner<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            diagnostics: Vec::new(),
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_item_list(
        &mut self,
        parent_selectors: Option<&[VssComplexSelector]>,
        depth: usize,
    ) -> Vec<VssAstItem> {
        let mut emitted = Vec::new();
        let mut pending_custom_props = Vec::new();
        let mut pending_statements = Vec::new();

        let flush_pending = |emitted: &mut Vec<VssAstItem>,
                             props: &mut Vec<VssCustomProperty>,
                             stmts: &mut Vec<VssRuleStatement>| {
            if let Some(selectors) = parent_selectors
                && (!props.is_empty() || !stmts.is_empty())
            {
                emitted.push(VssAstItem::StyleRule {
                    selectors: selectors.to_vec(),
                    custom_properties: std::mem::take(props),
                    statements: std::mem::take(stmts),
                });
            }
        };

        while !self.is_eof() {
            self.skip_ws();
            let Some(b) = self.peek() else {
                break;
            };

            if b == b'}' {
                if parent_selectors.is_some() || depth > 0 {
                    self.pos += 1;
                    break;
                }
                // Stray top-level '}' -> skip safely.
                self.pos += 1;
                continue;
            }

            if b == b';' {
                self.pos += 1;
                continue;
            }

            // At-rules: @import, @layer, @media, @supports
            if b == b'@' {
                flush_pending(
                    &mut emitted,
                    &mut pending_custom_props,
                    &mut pending_statements,
                );
                if let Some(item) = self.parse_at_rule(parent_selectors, depth) {
                    emitted.push(item);
                }
                continue;
            }

            // Inside a style rule body: check for custom properties and `reset;` first.
            if parent_selectors.is_some() {
                if let Some(prop) = self.try_parse_custom_property() {
                    pending_custom_props.push(prop);
                    continue;
                }
                if self.try_parse_reset_directive() {
                    pending_statements.push(VssRuleStatement::Reset);
                    continue;
                }
            }

            let (raw, term, balanced) = self.scan_until_delimiter();
            let trimmed = raw.trim();

            match term {
                BodyTerminator::OpenBrace => {
                    flush_pending(
                        &mut emitted,
                        &mut pending_custom_props,
                        &mut pending_statements,
                    );
                    if depth >= MAX_NESTING_DEPTH {
                        self.diagnostics.push(FyreDiagnostic::warning(
                            "vss.max-nesting-depth",
                            format!("Maximum VSS nesting depth ({MAX_NESTING_DEPTH}) exceeded."),
                        ));
                        self.skip_balanced_block();
                        continue;
                    }

                    let selectors_opt = if let Some(parents) = parent_selectors {
                        parse_and_desugar_nested_selectors(trimmed, parents)
                    } else {
                        parse_selector_list(trimmed)
                    };

                    let Some(selectors) = selectors_opt else {
                        self.diagnostics.push(FyreDiagnostic::warning(
                            "vss.invalid-selector",
                            format!("Invalid selector '{trimmed}'; skipping rule block."),
                        ));
                        self.skip_balanced_block();
                        continue;
                    };

                    // Consume '{'
                    if self.peek() == Some(b'{') {
                        self.pos += 1;
                    }
                    let nested = self.parse_item_list(Some(&selectors), depth + 1);
                    emitted.extend(nested);
                }
                BodyTerminator::Semicolon => {
                    if self.peek() == Some(b';') {
                        self.pos += 1;
                    }
                    if parent_selectors.is_some() && !trimmed.is_empty() {
                        if balanced {
                            push_modifier_statements(trimmed, &mut pending_statements);
                        } else {
                            self.diagnostics.push(FyreDiagnostic::warning(
                                "vss.unbalanced-statement",
                                format!("Unbalanced tokens in statement '{trimmed}'; skipping."),
                            ));
                        }
                    }
                }
                BodyTerminator::CloseBrace | BodyTerminator::Eof => {
                    if parent_selectors.is_some() && !trimmed.is_empty() {
                        if balanced {
                            push_modifier_statements(trimmed, &mut pending_statements);
                        } else {
                            self.diagnostics.push(FyreDiagnostic::warning(
                                "vss.unbalanced-statement",
                                format!("Unbalanced tokens in statement '{trimmed}'; skipping."),
                            ));
                        }
                    }
                    if term == BodyTerminator::CloseBrace && self.peek() == Some(b'}') {
                        self.pos += 1;
                    }
                    break;
                }
            }
        }

        flush_pending(
            &mut emitted,
            &mut pending_custom_props,
            &mut pending_statements,
        );
        emitted
    }

    fn parse_inline_declarations(&mut self) -> VssInlineStyle {
        let mut custom_properties = Vec::new();
        let mut statements = Vec::new();

        while !self.is_eof() {
            self.skip_ws();
            let Some(b) = self.peek() else {
                break;
            };
            if b == b';' {
                self.pos += 1;
                continue;
            }
            if let Some(prop) = self.try_parse_custom_property() {
                custom_properties.push(prop);
                continue;
            }
            if self.try_parse_reset_directive() {
                statements.push(VssRuleStatement::Reset);
                continue;
            }

            let (raw, term, balanced) = self.scan_inline_statement();
            if term == BodyTerminator::Semicolon && self.peek() == Some(b';') {
                self.pos += 1;
            }
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                if balanced {
                    push_modifier_statements(trimmed, &mut statements);
                } else {
                    self.diagnostics.push(FyreDiagnostic::warning(
                        "vss.unbalanced-inline",
                        format!("Unbalanced tokens in inline style '{trimmed}'; skipping."),
                    ));
                }
            }
        }

        VssInlineStyle {
            custom_properties,
            statements,
            diagnostics: std::mem::take(&mut self.diagnostics),
        }
    }

    fn parse_at_rule(
        &mut self,
        parent_selectors: Option<&[VssComplexSelector]>,
        depth: usize,
    ) -> Option<VssAstItem> {
        debug_assert_eq!(self.peek(), Some(b'@'));
        self.pos += 1; // consume '@'
        let name_start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }
        let rule_name = self.src[name_start..self.pos].to_ascii_lowercase();
        let (prelude, term, _balanced) = self.scan_until_delimiter();
        let prelude = prelude.trim();

        match rule_name.as_str() {
            "import" => {
                if term == BodyTerminator::Semicolon && self.peek() == Some(b';') {
                    self.pos += 1;
                } else if term == BodyTerminator::OpenBrace {
                    self.skip_balanced_block();
                    return None;
                }
                match parse_import_prelude(prelude) {
                    Some(imp) => Some(VssAstItem::Import(imp)),
                    None => {
                        self.diagnostics.push(FyreDiagnostic::warning(
                            "vss.invalid-import",
                            format!("Malformed @import rule: '@import {prelude}'."),
                        ));
                        None
                    }
                }
            }
            "layer" => match term {
                BodyTerminator::Semicolon => {
                    if self.peek() == Some(b';') {
                        self.pos += 1;
                    }
                    let names: Vec<String> = prelude
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect();
                    if names.is_empty() {
                        None
                    } else {
                        Some(VssAstItem::LayerOrder(names))
                    }
                }
                BodyTerminator::OpenBrace => {
                    if depth >= MAX_NESTING_DEPTH {
                        self.diagnostics.push(FyreDiagnostic::warning(
                            "vss.max-nesting-depth",
                            format!("Maximum VSS nesting depth ({MAX_NESTING_DEPTH}) exceeded."),
                        ));
                        self.skip_balanced_block();
                        return None;
                    }
                    self.pos += 1; // consume '{'
                    let items = self.parse_item_list(parent_selectors, depth + 1);
                    let name = if prelude.is_empty() {
                        None
                    } else {
                        Some(prelude.to_owned())
                    };
                    Some(VssAstItem::LayerBlock { name, items })
                }
                _ => None,
            },
            "media" => {
                if term != BodyTerminator::OpenBrace {
                    if term == BodyTerminator::Semicolon && self.peek() == Some(b';') {
                        self.pos += 1;
                    }
                    return None;
                }
                if depth >= MAX_NESTING_DEPTH {
                    self.diagnostics.push(FyreDiagnostic::warning(
                        "vss.max-nesting-depth",
                        format!("Maximum VSS nesting depth ({MAX_NESTING_DEPTH}) exceeded."),
                    ));
                    self.skip_balanced_block();
                    return None;
                }
                self.pos += 1; // consume '{'
                let query = parse_media_query_list(prelude);
                let items = self.parse_item_list(parent_selectors, depth + 1);
                Some(VssAstItem::MediaBlock { query, items })
            }
            "supports" => {
                if term != BodyTerminator::OpenBrace {
                    if term == BodyTerminator::Semicolon && self.peek() == Some(b';') {
                        self.pos += 1;
                    }
                    return None;
                }
                if depth >= MAX_NESTING_DEPTH {
                    self.diagnostics.push(FyreDiagnostic::warning(
                        "vss.max-nesting-depth",
                        format!("Maximum VSS nesting depth ({MAX_NESTING_DEPTH}) exceeded."),
                    ));
                    self.skip_balanced_block();
                    return None;
                }
                self.pos += 1; // consume '{'
                let condition = parse_supports_condition(prelude);
                let items = self.parse_item_list(parent_selectors, depth + 1);
                Some(VssAstItem::SupportsBlock { condition, items })
            }
            _ => {
                // Unknown at-rule: skip cleanly.
                if term == BodyTerminator::OpenBrace {
                    self.skip_balanced_block();
                } else if term == BodyTerminator::Semicolon && self.peek() == Some(b';') {
                    self.pos += 1;
                }
                None
            }
        }
    }

    fn try_parse_custom_property(&mut self) -> Option<VssCustomProperty> {
        let saved = self.pos;
        if !self.src[self.pos..].starts_with("--") {
            return None;
        }
        self.pos += 2;
        let name_end_start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == name_end_start {
            self.pos = saved;
            return None;
        }
        let name = self.src[saved..self.pos].to_owned();
        self.skip_ws();
        if self.peek() != Some(b':') {
            self.pos = saved;
            return None;
        }
        self.pos += 1; // consume ':'

        let val_start = self.pos;
        let mut paren_depth = 0usize;
        let mut bracket_depth = 0usize;
        let mut brace_depth = 0usize;
        let mut quote: Option<u8> = None;

        while let Some(b) = self.peek() {
            if let Some(q) = quote {
                if b == b'\\' && self.pos + 1 < self.bytes.len() {
                    self.pos += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                self.pos += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => paren_depth += 1,
                b'[' => bracket_depth += 1,
                b'{' => brace_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b']' => bracket_depth = bracket_depth.saturating_sub(1),
                b'}' => {
                    if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 {
                        break;
                    }
                    brace_depth = brace_depth.saturating_sub(1);
                }
                b';' if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 => break,
                _ => {}
            }
            self.pos += 1;
        }

        let value = self.src[val_start..self.pos].trim().to_owned();
        if self.peek() == Some(b';') {
            self.pos += 1;
        }
        Some(VssCustomProperty { name, value })
    }

    fn try_parse_reset_directive(&mut self) -> bool {
        let saved = self.pos;
        if !self.src[self.pos..].starts_with("reset") {
            return false;
        }
        self.pos += 5;
        // Must not be followed by identifier chars (e.g. `reset_all()` is not `reset;`).
        if let Some(b) = self.peek()
            && (b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'(')
        {
            self.pos = saved;
            return false;
        }
        self.skip_ws();
        match self.peek() {
            Some(b';') => {
                self.pos += 1;
                true
            }
            Some(b'}') | None => true,
            _ => {
                self.pos = saved;
                false
            }
        }
    }

    fn scan_until_delimiter(&mut self) -> (&'a str, BodyTerminator, bool) {
        let start = self.pos;
        let mut paren_depth = 0usize;
        let mut bracket_depth = 0usize;
        let mut quote: Option<u8> = None;
        let mut balanced = true;

        while let Some(b) = self.peek() {
            if let Some(q) = quote {
                if b == b'\\' && self.pos + 1 < self.bytes.len() {
                    self.pos += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                self.pos += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => paren_depth += 1,
                b'[' => bracket_depth += 1,
                b')' => {
                    if paren_depth == 0 {
                        balanced = false;
                    } else {
                        paren_depth -= 1;
                    }
                }
                b']' => {
                    if bracket_depth == 0 {
                        balanced = false;
                    } else {
                        bracket_depth -= 1;
                    }
                }
                b'{' if paren_depth == 0 && bracket_depth == 0 => {
                    return (
                        &self.src[start..self.pos],
                        BodyTerminator::OpenBrace,
                        balanced && quote.is_none(),
                    );
                }
                b';' if paren_depth == 0 && bracket_depth == 0 => {
                    return (
                        &self.src[start..self.pos],
                        BodyTerminator::Semicolon,
                        balanced && quote.is_none(),
                    );
                }
                b'}' if paren_depth == 0 && bracket_depth == 0 => {
                    return (
                        &self.src[start..self.pos],
                        BodyTerminator::CloseBrace,
                        balanced && quote.is_none(),
                    );
                }
                _ => {}
            }
            self.pos += 1;
        }

        if paren_depth != 0 || bracket_depth != 0 || quote.is_some() {
            balanced = false;
        }
        (&self.src[start..self.pos], BodyTerminator::Eof, balanced)
    }

    fn scan_inline_statement(&mut self) -> (&'a str, BodyTerminator, bool) {
        let start = self.pos;
        let mut paren_depth = 0usize;
        let mut bracket_depth = 0usize;
        let mut brace_depth = 0usize;
        let mut quote: Option<u8> = None;
        let mut balanced = true;

        while let Some(b) = self.peek() {
            if let Some(q) = quote {
                if b == b'\\' && self.pos + 1 < self.bytes.len() {
                    self.pos += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                self.pos += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => paren_depth += 1,
                b'[' => bracket_depth += 1,
                b'{' => brace_depth += 1,
                b')' => {
                    if paren_depth == 0 {
                        balanced = false;
                    } else {
                        paren_depth -= 1;
                    }
                }
                b']' => {
                    if bracket_depth == 0 {
                        balanced = false;
                    } else {
                        bracket_depth -= 1;
                    }
                }
                b'}' => {
                    if brace_depth == 0 {
                        balanced = false;
                    } else {
                        brace_depth -= 1;
                    }
                }
                b';' if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 => {
                    return (
                        &self.src[start..self.pos],
                        BodyTerminator::Semicolon,
                        balanced && quote.is_none(),
                    );
                }
                _ => {}
            }
            self.pos += 1;
        }

        if paren_depth != 0 || bracket_depth != 0 || brace_depth != 0 || quote.is_some() {
            balanced = false;
        }
        (&self.src[start..self.pos], BodyTerminator::Eof, balanced)
    }

    fn skip_balanced_block(&mut self) {
        if self.peek() != Some(b'{') {
            return;
        }
        let mut depth = 0usize;
        let mut quote: Option<u8> = None;
        while let Some(b) = self.peek() {
            if let Some(q) = quote {
                if b == b'\\' && self.pos + 1 < self.bytes.len() {
                    self.pos += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                self.pos += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'{' => depth += 1,
                b'}' => {
                    depth = depth.saturating_sub(1);
                    self.pos += 1;
                    if depth == 0 {
                        return;
                    }
                    continue;
                }
                _ => {}
            }
            self.pos += 1;
        }
    }
}

/// Splits top-level `.dot().chaining()` calls into normalized individual modifier statements,
/// while preserving `prop: value`, numbers like `padding(1.5)`, and quoted strings intact.
fn push_modifier_statements(raw: &str, out: &mut Vec<VssRuleStatement>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }

    let bytes = trimmed.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut quote: Option<u8> = None;

    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => paren_depth += 1,
            b'[' => bracket_depth += 1,
            b'{' => brace_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b']' => bracket_depth = bracket_depth.saturating_sub(1),
            b'}' => brace_depth = brace_depth.saturating_sub(1),
            b'.' if paren_depth == 0
                && bracket_depth == 0
                && brace_depth == 0
                && i + 1 < bytes.len()
                && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_') =>
            {
                let seg = trimmed[start..i].trim();
                if !seg.is_empty() {
                    parts.push(seg);
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }

    let tail = trimmed[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }

    for part in parts {
        if part == "reset" {
            out.push(VssRuleStatement::Reset);
        } else {
            out.push(VssRuleStatement::Modifier(part.to_owned()));
        }
    }
}

// ============================================================================
// @import Prelude Parsing
// ============================================================================

fn parse_import_prelude(prelude: &str) -> Option<VssImportDirective> {
    let s = prelude.trim();
    if s.is_empty() {
        return None;
    }

    let (url, rest) = if s.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("url(")) {
        let close = find_matching_paren(s, 3)?;
        let inner = s[4..close].trim();
        let unquoted = strip_quotes(inner);
        (unquoted, s[close + 1..].trim())
    } else if s.starts_with('"') || s.starts_with('\'') {
        let quote = s.as_bytes()[0];
        let end = find_closing_quote(s, 0, quote)?;
        let inner = unescape_css_string(&s[1..end]);
        (inner, s[end + 1..].trim())
    } else {
        return None;
    };

    if url.is_empty() {
        return None;
    }

    let mut remaining = rest;
    let mut layer: Option<String> = None;

    if remaining
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("layer"))
    {
        let after = &remaining[5..];
        if after.starts_with('(') {
            let close = find_matching_paren(after, 0)?;
            layer = Some(after[1..close].trim().to_owned());
            remaining = after[close + 1..].trim();
        } else if after.is_empty() || after.as_bytes()[0].is_ascii_whitespace() {
            layer = Some(String::new());
            remaining = after.trim();
        }
    }

    let media = if remaining.is_empty() {
        None
    } else {
        Some(parse_media_query_list(remaining))
    };

    Some(VssImportDirective { url, layer, media })
}

// ============================================================================
// Selector Parser & CSS Nesting Desugaring
// ============================================================================

fn parse_and_desugar_nested_selectors(
    raw: &str,
    parents: &[VssComplexSelector],
) -> Option<Vec<VssComplexSelector>> {
    let nested_parts = split_top_level(raw, b',');
    if nested_parts.is_empty() {
        return None;
    }
    let parent_strs: Vec<String> = parents.iter().map(format_complex_selector).collect();
    let mut expanded = Vec::new();

    for part in nested_parts {
        let part = part.trim();
        if part.is_empty() {
            return None;
        }
        let has_amp = contains_top_level_char(part, b'&');
        for parent_str in &parent_strs {
            let combined = if has_amp {
                replace_top_level_amp(part, parent_str)
            } else {
                format!("{parent_str} {part}")
            };
            let parsed = parse_complex_selector(&combined)?;
            expanded.push(parsed);
        }
    }

    if expanded.is_empty() {
        None
    } else {
        Some(expanded)
    }
}

fn format_complex_selector(sel: &VssComplexSelector) -> String {
    let mut out = format_compound_selector(&sel.head);
    for (comb, comp) in &sel.tail {
        match comb {
            VssCombinator::Descendant => out.push(' '),
            VssCombinator::Child => out.push_str(" > "),
            VssCombinator::AdjacentSibling => out.push_str(" + "),
            VssCombinator::GeneralSibling => out.push_str(" ~ "),
        }
        out.push_str(&format_compound_selector(comp));
    }
    out
}

fn format_compound_selector(comp: &VssCompoundSelector) -> String {
    let mut out = String::new();
    for s in &comp.simples {
        match s {
            VssSimpleSelector::Type(t) => out.push_str(t),
            VssSimpleSelector::Universal => out.push('*'),
            VssSimpleSelector::Id(id) => {
                out.push('#');
                out.push_str(id);
            }
            VssSimpleSelector::Class(c) => {
                out.push('.');
                out.push_str(c);
            }
            VssSimpleSelector::Attribute {
                name,
                op,
                value,
                case_insensitive,
            } => {
                out.push('[');
                out.push_str(name);
                if let Some(val) = value {
                    let op_str = match op {
                        VssAttrOp::Exists => "",
                        VssAttrOp::Equals => "=",
                        VssAttrOp::Includes => "~=",
                        VssAttrOp::DashMatch => "|=",
                        VssAttrOp::Prefix => "^=",
                        VssAttrOp::Suffix => "$=",
                        VssAttrOp::Substring => "*=",
                    };
                    out.push_str(op_str);
                    out.push('"');
                    for ch in val.chars() {
                        if ch == '"' || ch == '\\' {
                            out.push('\\');
                        }
                        out.push(ch);
                    }
                    out.push('"');
                    if *case_insensitive {
                        out.push_str(" i");
                    }
                }
                out.push(']');
            }
            VssSimpleSelector::PseudoClass(pc) => match pc {
                VssPseudoClass::Root => out.push_str(":root"),
                VssPseudoClass::Focus => out.push_str(":focus"),
                VssPseudoClass::Hover => out.push_str(":hover"),
                VssPseudoClass::Active => out.push_str(":active"),
                VssPseudoClass::Disabled => out.push_str(":disabled"),
                VssPseudoClass::Checked => out.push_str(":checked"),
                VssPseudoClass::FirstChild => out.push_str(":first-child"),
                VssPseudoClass::LastChild => out.push_str(":last-child"),
                VssPseudoClass::OnlyChild => out.push_str(":only-child"),
                VssPseudoClass::NthChild(expr) => {
                    out.push_str(&format!(":nth-child({}n+{})", expr.a, expr.b));
                }
            },
        }
    }
    out
}

fn contains_top_level_char(s: &str, needle: u8) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => paren += 1,
            b'[' => bracket += 1,
            b')' => paren = paren.saturating_sub(1),
            b']' => bracket = bracket.saturating_sub(1),
            c if c == needle && paren == 0 && bracket == 0 => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

fn replace_top_level_amp(s: &str, replacement: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + replacement.len());
    let mut i = 0;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                let next_len = char_len_at(s, i + 1);
                out.push_str(&s[i..i + 1 + next_len]);
                i += 1 + next_len;
                continue;
            }
            if b == q {
                quote = None;
            }
            let ch_len = char_len_at(s, i);
            out.push_str(&s[i..i + ch_len]);
            i += ch_len;
            continue;
        }
        match b {
            b'"' | b'\'' => {
                quote = Some(b);
                out.push(b as char);
                i += 1;
            }
            b'(' => {
                paren += 1;
                out.push('(');
                i += 1;
            }
            b'[' => {
                bracket += 1;
                out.push('[');
                i += 1;
            }
            b')' => {
                paren = paren.saturating_sub(1);
                out.push(')');
                i += 1;
            }
            b']' => {
                bracket = bracket.saturating_sub(1);
                out.push(']');
                i += 1;
            }
            b'&' if paren == 0 && bracket == 0 => {
                out.push_str(replacement);
                i += 1;
            }
            _ => {
                let ch_len = char_len_at(s, i);
                out.push_str(&s[i..i + ch_len]);
                i += ch_len;
            }
        }
    }
    out
}

fn parse_selector_list(raw: &str) -> Option<Vec<VssComplexSelector>> {
    let parts = split_top_level(raw, b',');
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            return None;
        }
        out.push(parse_complex_selector(trimmed)?);
    }
    if out.is_empty() { None } else { Some(out) }
}

fn parse_complex_selector(raw: &str) -> Option<VssComplexSelector> {
    let mut p = SelectorParser::new(raw.trim());
    let head = p.parse_compound()?;
    let mut tail = Vec::new();

    loop {
        let saw_ws = p.skip_ws();
        if p.is_eof() {
            break;
        }
        let combinator = match p.peek() {
            Some(b'>') => {
                p.pos += 1;
                p.skip_ws();
                VssCombinator::Child
            }
            Some(b'+') => {
                p.pos += 1;
                p.skip_ws();
                VssCombinator::AdjacentSibling
            }
            Some(b'~') => {
                p.pos += 1;
                p.skip_ws();
                VssCombinator::GeneralSibling
            }
            Some(_) if saw_ws => VssCombinator::Descendant,
            _ => return None,
        };
        let next = p.parse_compound()?;
        tail.push((combinator, next));
    }

    Some(VssComplexSelector { head, tail })
}

struct SelectorParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> SelectorParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) -> bool {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.pos > start
    }

    fn parse_ident(&mut self) -> Option<String> {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80 {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            None
        } else {
            Some(self.src[start..self.pos].to_owned())
        }
    }

    fn parse_compound(&mut self) -> Option<VssCompoundSelector> {
        let mut simples = Vec::new();

        // Optional leading type selector or universal `*`.
        if let Some(b) = self.peek() {
            if b == b'*' {
                self.pos += 1;
                simples.push(VssSimpleSelector::Universal);
            } else if b.is_ascii_alphabetic() || b == b'_' || b >= 0x80 {
                let tag = self.parse_ident()?;
                simples.push(VssSimpleSelector::Type(tag));
            }
        }

        // Zero or more `#id`, `.class`, `[attr...]`, `:pseudo`.
        while let Some(b) = self.peek() {
            match b {
                b'#' => {
                    self.pos += 1;
                    let id = self.parse_ident()?;
                    simples.push(VssSimpleSelector::Id(id));
                }
                b'.' => {
                    self.pos += 1;
                    let cls = self.parse_ident()?;
                    simples.push(VssSimpleSelector::Class(cls));
                }
                b'[' => {
                    simples.push(self.parse_attr_selector()?);
                }
                b':' => {
                    self.pos += 1;
                    if self.peek() == Some(b':') {
                        // Pseudo-elements are not matched as pseudo-classes.
                        return None;
                    }
                    simples.push(VssSimpleSelector::PseudoClass(self.parse_pseudo_class()?));
                }
                _ => break,
            }
        }

        if simples.is_empty() {
            None
        } else {
            Some(VssCompoundSelector { simples })
        }
    }

    fn parse_attr_selector(&mut self) -> Option<VssSimpleSelector> {
        debug_assert_eq!(self.peek(), Some(b'['));
        self.pos += 1;
        self.skip_ws();
        let name = self.parse_ident()?;
        self.skip_ws();

        if self.peek() == Some(b']') {
            self.pos += 1;
            return Some(VssSimpleSelector::Attribute {
                name,
                op: VssAttrOp::Exists,
                value: None,
                case_insensitive: false,
            });
        }

        let op = match self.peek()? {
            b'=' => {
                self.pos += 1;
                VssAttrOp::Equals
            }
            b'~' if self.bytes.get(self.pos + 1) == Some(&b'=') => {
                self.pos += 2;
                VssAttrOp::Includes
            }
            b'|' if self.bytes.get(self.pos + 1) == Some(&b'=') => {
                self.pos += 2;
                VssAttrOp::DashMatch
            }
            b'^' if self.bytes.get(self.pos + 1) == Some(&b'=') => {
                self.pos += 2;
                VssAttrOp::Prefix
            }
            b'$' if self.bytes.get(self.pos + 1) == Some(&b'=') => {
                self.pos += 2;
                VssAttrOp::Suffix
            }
            b'*' if self.bytes.get(self.pos + 1) == Some(&b'=') => {
                self.pos += 2;
                VssAttrOp::Substring
            }
            _ => return None,
        };

        self.skip_ws();
        let value = match self.peek()? {
            q @ (b'"' | b'\'') => {
                let end = find_closing_quote(self.src, self.pos, q)?;
                let decoded = unescape_css_string(&self.src[self.pos + 1..end]);
                self.pos = end + 1;
                decoded
            }
            _ => {
                let start = self.pos;
                while let Some(b) = self.peek() {
                    if b.is_ascii_whitespace() || b == b']' {
                        break;
                    }
                    self.pos += 1;
                }
                if self.pos == start {
                    return None;
                }
                self.src[start..self.pos].to_owned()
            }
        };

        self.skip_ws();
        let mut case_insensitive = false;
        if let Some(flag @ (b'i' | b'I' | b's' | b'S')) = self.peek() {
            case_insensitive = matches!(flag, b'i' | b'I');
            self.pos += 1;
            self.skip_ws();
        }

        if self.peek() != Some(b']') {
            return None;
        }
        self.pos += 1;

        Some(VssSimpleSelector::Attribute {
            name,
            op,
            value: Some(value),
            case_insensitive,
        })
    }

    fn parse_pseudo_class(&mut self) -> Option<VssPseudoClass> {
        let name = self.parse_ident()?.to_ascii_lowercase();
        match name.as_str() {
            "root" => Some(VssPseudoClass::Root),
            "focus" => Some(VssPseudoClass::Focus),
            "hover" => Some(VssPseudoClass::Hover),
            "active" => Some(VssPseudoClass::Active),
            "disabled" => Some(VssPseudoClass::Disabled),
            "checked" => Some(VssPseudoClass::Checked),
            "first-child" => Some(VssPseudoClass::FirstChild),
            "last-child" => Some(VssPseudoClass::LastChild),
            "only-child" => Some(VssPseudoClass::OnlyChild),
            "nth-child" => {
                if self.peek() != Some(b'(') {
                    return None;
                }
                let close = find_matching_paren(self.src, self.pos)?;
                let arg = self.src[self.pos + 1..close].trim();
                self.pos = close + 1;
                let expr = parse_nth_expr(arg)?;
                Some(VssPseudoClass::NthChild(expr))
            }
            _ => None,
        }
    }
}

fn parse_nth_expr(raw: &str) -> Option<VssNthExpr> {
    let s: String = raw
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    if s == "odd" {
        return Some(VssNthExpr { a: 2, b: 1 });
    }
    if s == "even" {
        return Some(VssNthExpr { a: 2, b: 0 });
    }
    if let Some((a_part, b_part)) = s.split_once('n') {
        let a = match a_part {
            "" | "+" => 1,
            "-" => -1,
            other => other.parse::<i32>().ok()?,
        };
        let b = if b_part.is_empty() {
            0
        } else {
            b_part.parse::<i32>().ok()?
        };
        Some(VssNthExpr { a, b })
    } else {
        let b = s.parse::<i32>().ok()?;
        Some(VssNthExpr { a: 0, b })
    }
}

// ============================================================================
// @media Parser & Evaluator (Kleene 3-valued logic)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kleene {
    Yes,
    No,
    Unknown,
}

impl Kleene {
    const fn not(self) -> Self {
        match self {
            Self::Yes => Self::No,
            Self::No => Self::Yes,
            Self::Unknown => Self::Unknown,
        }
    }

    const fn and(self, rhs: Self) -> Self {
        match (self, rhs) {
            (Self::No, _) | (_, Self::No) => Self::No,
            (Self::Yes, Self::Yes) => Self::Yes,
            _ => Self::Unknown,
        }
    }

    const fn or(self, rhs: Self) -> Self {
        match (self, rhs) {
            (Self::Yes, _) | (_, Self::Yes) => Self::Yes,
            (Self::No, Self::No) => Self::No,
            _ => Self::Unknown,
        }
    }
}

fn parse_media_query_list(raw: &str) -> VssMediaQueryList {
    let parts = split_top_level(raw, b',');
    let mut queries = Vec::new();
    for part in parts {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            queries.push(parse_single_media_query(trimmed));
        }
    }
    if queries.is_empty() {
        queries.push(VssMediaQuery {
            negated: false,
            media_type: Some("all".to_owned()),
            condition: None,
            invalid: false,
        });
    }
    VssMediaQueryList { queries }
}

fn parse_single_media_query(raw: &str) -> VssMediaQuery {
    let mut s = raw.trim();
    let mut negated = false;

    if let Some(rest) = strip_leading_keyword(s, "not") {
        // Distinguish `not (cond)` vs `not screen and (cond)`.
        if rest.starts_with('(') {
            let cond = parse_media_condition(s);
            return VssMediaQuery {
                negated: false,
                media_type: None,
                condition: Some(cond),
                invalid: false,
            };
        }
        negated = true;
        s = rest;
    } else if let Some(rest) = strip_leading_keyword(s, "only") {
        s = rest;
    }

    if s.starts_with('(') {
        let cond = parse_media_condition(s);
        return VssMediaQuery {
            negated,
            media_type: None,
            condition: Some(cond),
            invalid: false,
        };
    }

    // Parse leading media type (`all`, `screen`, `tty`, `terminal`, `print`, ...).
    let type_end = s
        .find(|c: char| c.is_ascii_whitespace() || c == '(')
        .unwrap_or(s.len());
    let media_type = s[..type_end].to_ascii_lowercase();
    let rest = s[type_end..].trim();

    if rest.is_empty() {
        return VssMediaQuery {
            negated,
            media_type: Some(media_type),
            condition: None,
            invalid: false,
        };
    }

    if let Some(after_and) = strip_leading_keyword(rest, "and") {
        let cond = parse_media_condition(after_and);
        VssMediaQuery {
            negated,
            media_type: Some(media_type),
            condition: Some(cond),
            invalid: false,
        }
    } else {
        VssMediaQuery {
            negated: false,
            media_type: None,
            condition: None,
            invalid: true,
        }
    }
}

fn parse_media_condition(raw: &str) -> VssMediaCondition {
    let s = raw.trim();
    if s.is_empty() {
        return VssMediaCondition::Invalid;
    }

    // Split top-level `or` first (lower precedence), then `and`.
    let or_parts = split_top_level_keyword(s, "or");
    if or_parts.len() > 1 {
        let items = or_parts
            .into_iter()
            .map(parse_media_condition)
            .collect::<Vec<_>>();
        return VssMediaCondition::Or(items);
    }

    let and_parts = split_top_level_keyword(s, "and");
    if and_parts.len() > 1 {
        let items = and_parts
            .into_iter()
            .map(parse_media_condition)
            .collect::<Vec<_>>();
        return VssMediaCondition::And(items);
    }

    if let Some(rest) = strip_leading_keyword(s, "not") {
        return VssMediaCondition::Not(Box::new(parse_media_condition(rest)));
    }

    if s.starts_with('(') && find_matching_paren(s, 0) == Some(s.len() - 1) {
        let inner = s[1..s.len() - 1].trim();
        // Check if inner is a compound condition like `((color-scheme: dark) and (min-cols: 80))` or `not (...)`.
        if inner.starts_with('(')
            || strip_leading_keyword(inner, "not").is_some()
            || split_top_level_keyword(inner, "and").len() > 1
            || split_top_level_keyword(inner, "or").len() > 1
        {
            return parse_media_condition(inner);
        }
        return parse_media_feature_expr(inner);
    }

    VssMediaCondition::Invalid
}

fn parse_media_feature_expr(inner: &str) -> VssMediaCondition {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return VssMediaCondition::Invalid;
    }

    // Colon form: `feature: value`
    if let Some((raw_name, raw_val)) = trimmed.split_once(':') {
        let name = raw_name.trim().to_ascii_lowercase();
        let val = raw_val.trim().to_ascii_lowercase();
        let feature = match name.as_str() {
            "color-scheme" => FyreColorScheme::from_wire(&val)
                .map(VssMediaFeature::ColorScheme)
                .unwrap_or(VssMediaFeature::Unknown),
            "color-depth" => FyreColorDepth::from_wire(&val)
                .map(VssMediaFeature::ColorDepth)
                .unwrap_or(VssMediaFeature::Unknown),
            "target" => FyreTerminalTarget::from_wire(&val)
                .map(VssMediaFeature::Target)
                .unwrap_or(VssMediaFeature::Unknown),
            "min-cols" => parse_u16_dim(&val)
                .map(|n| VssMediaFeature::Cols(VssRangeOp::Ge, n))
                .unwrap_or(VssMediaFeature::Unknown),
            "max-cols" => parse_u16_dim(&val)
                .map(|n| VssMediaFeature::Cols(VssRangeOp::Le, n))
                .unwrap_or(VssMediaFeature::Unknown),
            "cols" => parse_u16_dim(&val)
                .map(|n| VssMediaFeature::Cols(VssRangeOp::Eq, n))
                .unwrap_or(VssMediaFeature::Unknown),
            "min-rows" => parse_u16_dim(&val)
                .map(|n| VssMediaFeature::Rows(VssRangeOp::Ge, n))
                .unwrap_or(VssMediaFeature::Unknown),
            "max-rows" => parse_u16_dim(&val)
                .map(|n| VssMediaFeature::Rows(VssRangeOp::Le, n))
                .unwrap_or(VssMediaFeature::Unknown),
            "rows" => parse_u16_dim(&val)
                .map(|n| VssMediaFeature::Rows(VssRangeOp::Eq, n))
                .unwrap_or(VssMediaFeature::Unknown),
            "prefers-reduced-motion" => match val.as_str() {
                "reduce" => VssMediaFeature::ReducedMotion(true),
                "no-preference" => VssMediaFeature::ReducedMotion(false),
                _ => VssMediaFeature::Unknown,
            },
            "reduced-motion" => parse_media_bool(&val)
                .map(VssMediaFeature::ReducedMotion)
                .unwrap_or(VssMediaFeature::Unknown),
            "unicode" => parse_media_bool(&val)
                .map(VssMediaFeature::Unicode)
                .unwrap_or(VssMediaFeature::Unknown),
            "mouse" => parse_media_bool(&val)
                .map(VssMediaFeature::Mouse)
                .unwrap_or(VssMediaFeature::Unknown),
            _ => VssMediaFeature::Unknown,
        };
        return VssMediaCondition::Feature(feature);
    }

    // Range syntax: `cols >= 100`, `rows < 30`, etc.
    for (op_str, op) in [
        (">=", VssRangeOp::Ge),
        ("<=", VssRangeOp::Le),
        (">", VssRangeOp::Gt),
        ("<", VssRangeOp::Lt),
        ("=", VssRangeOp::Eq),
    ] {
        if let Some((lhs, rhs)) = trimmed.split_once(op_str) {
            let name = lhs.trim().to_ascii_lowercase();
            let val = rhs.trim();
            if let Some(n) = parse_u16_dim(val) {
                return match name.as_str() {
                    "cols" => VssMediaCondition::Feature(VssMediaFeature::Cols(op, n)),
                    "rows" => VssMediaCondition::Feature(VssMediaFeature::Rows(op, n)),
                    _ => VssMediaCondition::Feature(VssMediaFeature::Unknown),
                };
            }
        }
    }

    // Boolean feature context: `(unicode)`, `(mouse)`, `(prefers-reduced-motion)`
    match trimmed.to_ascii_lowercase().as_str() {
        "unicode" => VssMediaCondition::Feature(VssMediaFeature::Unicode(true)),
        "mouse" => VssMediaCondition::Feature(VssMediaFeature::Mouse(true)),
        "prefers-reduced-motion" | "reduced-motion" => {
            VssMediaCondition::Feature(VssMediaFeature::ReducedMotion(true))
        }
        _ => VssMediaCondition::Feature(VssMediaFeature::Unknown),
    }
}

fn parse_u16_dim(raw: &str) -> Option<u16> {
    let stripped = raw
        .trim()
        .strip_suffix("ch")
        .or_else(|| raw.trim().strip_suffix("cols"))
        .or_else(|| raw.trim().strip_suffix("rows"))
        .unwrap_or(raw.trim());
    stripped.trim().parse::<u16>().ok()
}

fn parse_media_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

fn evaluate_media_query_list(list: &VssMediaQueryList, profile: &FyreClientProfile) -> bool {
    list.queries
        .iter()
        .any(|q| evaluate_single_media_query(q, profile))
}

fn evaluate_single_media_query(query: &VssMediaQuery, profile: &FyreClientProfile) -> bool {
    if query.invalid {
        return false;
    }
    let mut res = Kleene::Yes;
    if let Some(ref mt) = query.media_type {
        res = match mt.as_str() {
            "all" | "screen" | "tty" | "terminal" => Kleene::Yes,
            _ => Kleene::No,
        };
    }
    if let Some(ref cond) = query.condition {
        res = res.and(evaluate_media_condition(cond, profile));
    }
    if query.negated {
        res = res.not();
    }
    res == Kleene::Yes
}

fn evaluate_media_condition(cond: &VssMediaCondition, profile: &FyreClientProfile) -> Kleene {
    match cond {
        VssMediaCondition::Invalid => Kleene::Unknown,
        VssMediaCondition::Not(inner) => evaluate_media_condition(inner, profile).not(),
        VssMediaCondition::And(items) => {
            let mut acc = Kleene::Yes;
            for item in items {
                acc = acc.and(evaluate_media_condition(item, profile));
                if acc == Kleene::No {
                    break;
                }
            }
            acc
        }
        VssMediaCondition::Or(items) => {
            let mut acc = Kleene::No;
            for item in items {
                acc = acc.or(evaluate_media_condition(item, profile));
                if acc == Kleene::Yes {
                    break;
                }
            }
            acc
        }
        VssMediaCondition::Feature(feat) => evaluate_media_feature(feat, profile),
    }
}

fn evaluate_media_feature(feat: &VssMediaFeature, profile: &FyreClientProfile) -> Kleene {
    let matched = match feat {
        VssMediaFeature::ColorScheme(s) => profile.color_scheme == *s,
        VssMediaFeature::ColorDepth(d) => profile.color_depth == *d,
        VssMediaFeature::Target(t) => profile.target == *t,
        VssMediaFeature::Cols(op, n) => compare_range(profile.cols, *op, *n),
        VssMediaFeature::Rows(op, n) => compare_range(profile.rows, *op, *n),
        VssMediaFeature::ReducedMotion(rm) => profile.reduced_motion == *rm,
        VssMediaFeature::Unicode(u) => profile.unicode == *u,
        VssMediaFeature::Mouse(m) => profile.mouse == *m,
        VssMediaFeature::Unknown => return Kleene::Unknown,
    };
    if matched { Kleene::Yes } else { Kleene::No }
}

const fn compare_range(actual: u16, op: VssRangeOp, target: u16) -> bool {
    match op {
        VssRangeOp::Eq => actual == target,
        VssRangeOp::Lt => actual < target,
        VssRangeOp::Le => actual <= target,
        VssRangeOp::Gt => actual > target,
        VssRangeOp::Ge => actual >= target,
    }
}

// ============================================================================
// @supports Parser
// ============================================================================

fn parse_supports_condition(raw: &str) -> VssSupportsCondition {
    let s = raw.trim();
    if s.is_empty() {
        return VssSupportsCondition::Invalid;
    }

    let or_parts = split_top_level_keyword(s, "or");
    if or_parts.len() > 1 {
        return VssSupportsCondition::Or(
            or_parts.into_iter().map(parse_supports_condition).collect(),
        );
    }

    let and_parts = split_top_level_keyword(s, "and");
    if and_parts.len() > 1 {
        return VssSupportsCondition::And(
            and_parts
                .into_iter()
                .map(parse_supports_condition)
                .collect(),
        );
    }

    if let Some(rest) = strip_leading_keyword(s, "not") {
        return VssSupportsCondition::Not(Box::new(parse_supports_condition(rest)));
    }

    // Functional probes: `element(Block)`, `selector(Block)`, `modifier(fg)` / `modifier(border(rounded))`
    if let Some(open) = s.find('(')
        && find_matching_paren(s, open) == Some(s.len() - 1)
    {
        let fn_name = s[..open].trim().to_ascii_lowercase();
        let inner = s[open + 1..s.len() - 1].trim();
        match fn_name.as_str() {
            "" => {
                // Parenthesized expression: could be nested boolean OR atomic probe.
                if inner.starts_with('(')
                    || strip_leading_keyword(inner, "not").is_some()
                    || split_top_level_keyword(inner, "and").len() > 1
                    || split_top_level_keyword(inner, "or").len() > 1
                {
                    return parse_supports_condition(inner);
                }
                return parse_supports_atomic(inner);
            }
            "element" | "selector" => {
                if inner.is_empty() {
                    return VssSupportsCondition::Invalid;
                }
                return VssSupportsCondition::Element(inner.to_owned());
            }
            "modifier" => {
                return parse_supports_modifier(inner);
            }
            _ => {
                return parse_supports_modifier(s);
            }
        }
    }

    VssSupportsCondition::Invalid
}

fn parse_supports_atomic(inner: &str) -> VssSupportsCondition {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return VssSupportsCondition::Invalid;
    }

    // `element(Tag)` / `selector(Tag)` / `modifier(...)` wrapped inside parens.
    if let Some(open) = trimmed.find('(')
        && find_matching_paren(trimmed, open) == Some(trimmed.len() - 1)
    {
        let fn_name = trimmed[..open].trim().to_ascii_lowercase();
        let arg = trimmed[open + 1..trimmed.len() - 1].trim();
        if fn_name == "element" || fn_name == "selector" {
            return VssSupportsCondition::Element(arg.to_owned());
        }
        if fn_name == "modifier" {
            return parse_supports_modifier(arg);
        }
        return parse_supports_modifier(trimmed);
    }

    // `feature: value`
    if let Some((name, val)) = trimmed.split_once(':') {
        let name = name.trim();
        let val = val.trim();
        if !name.is_empty() {
            return VssSupportsCondition::Feature {
                name: name.to_owned(),
                value: if val.is_empty() {
                    None
                } else {
                    Some(val.to_owned())
                },
            };
        }
    }

    // Bare modifier or feature name (e.g., `(bold)` or `(.bold)`).
    parse_supports_modifier(trimmed)
}

fn parse_supports_modifier(raw: &str) -> VssSupportsCondition {
    let cleaned = raw.trim().strip_prefix('.').unwrap_or(raw.trim()).trim();
    if cleaned.is_empty() {
        return VssSupportsCondition::Invalid;
    }
    if let Some(open) = cleaned.find('(') {
        if find_matching_paren(cleaned, open) == Some(cleaned.len() - 1) {
            let name = cleaned[..open].trim();
            if name.is_empty() {
                return VssSupportsCondition::Invalid;
            }
            let args = cleaned[open + 1..cleaned.len() - 1].trim();
            let normalized = format!("{name}({args})");
            return VssSupportsCondition::Modifier {
                name: name.to_owned(),
                normalized_query: normalized,
                has_args: !args.is_empty(),
            };
        }
        return VssSupportsCondition::Invalid;
    }
    VssSupportsCondition::Modifier {
        name: cleaned.to_owned(),
        normalized_query: cleaned.to_owned(),
        has_args: false,
    }
}

// ============================================================================
// Iterative Flat DOM Index & Selector Matcher
// ============================================================================

struct FlatNode<'a> {
    node: &'a FyreSubtreeNode,
    parent_index: Option<usize>,
    prev_element_sibling: Option<usize>,
    element_index_in_parent: usize, // 1-based among Element siblings
    element_sibling_count: usize,
    is_root_element: bool,
}

struct FlatDomIndex<'a> {
    nodes: Vec<FlatNode<'a>>,
}

impl<'a> FlatDomIndex<'a> {
    fn build(root: &'a FyreSubtreeNode) -> Self {
        let mut nodes: Vec<FlatNode<'a>> = Vec::new();
        // Iterative pre-order walk: stack holds (node, parent_index, element_pos, element_count, prev_elem_sibling)
        let root_is_elem = root.kind == FyreNodeKind::Element;
        struct Frame<'a> {
            node: &'a FyreSubtreeNode,
            parent_index: Option<usize>,
            element_pos: usize,
            element_count: usize,
            is_root_element: bool,
        }

        let mut stack = vec![Frame {
            node: root,
            parent_index: None,
            element_pos: 1,
            element_count: 1,
            is_root_element: root_is_elem,
        }];

        // Track last emitted element child index per parent index for O(1) prev_element_sibling links.
        let mut last_elem_child: HashMap<Option<usize>, usize> = HashMap::new();

        while let Some(frame) = stack.pop() {
            let my_idx = nodes.len();
            let prev_elem = if frame.node.kind == FyreNodeKind::Element {
                last_elem_child.insert(frame.parent_index, my_idx)
            } else {
                None
            };

            nodes.push(FlatNode {
                node: frame.node,
                parent_index: frame.parent_index,
                prev_element_sibling: prev_elem,
                element_index_in_parent: frame.element_pos,
                element_sibling_count: frame.element_count,
                is_root_element: frame.is_root_element,
            });

            let elem_count = frame
                .node
                .children
                .iter()
                .filter(|c| c.kind == FyreNodeKind::Element)
                .count();
            let mut next_elem_pos = elem_count;
            let parent_for_children = if frame.node.kind == FyreNodeKind::Element {
                Some(my_idx)
            } else {
                frame.parent_index
            };
            let child_is_root = !root_is_elem && frame.parent_index.is_none();

            for child in frame.node.children.iter().rev() {
                let (pos, is_root) = if child.kind == FyreNodeKind::Element {
                    let p = next_elem_pos;
                    next_elem_pos = next_elem_pos.saturating_sub(1);
                    (p, child_is_root && elem_count == 1)
                } else {
                    (0, false)
                };
                stack.push(Frame {
                    node: child,
                    parent_index: parent_for_children,
                    element_pos: pos,
                    element_count: elem_count,
                    is_root_element: is_root,
                });
            }
        }

        Self { nodes }
    }
}

fn matches_complex_selector(
    flat: &FlatDomIndex<'_>,
    node_idx: usize,
    selector: &VssComplexSelector,
) -> bool {
    // Match right-to-left for optimal early-out.
    let mut parts: Vec<&VssCompoundSelector> = Vec::with_capacity(selector.tail.len() + 1);
    parts.push(&selector.head);
    for (_, c) in &selector.tail {
        parts.push(c);
    }
    let combinators: Vec<VssCombinator> = selector.tail.iter().map(|(c, _)| *c).collect();

    matches_right_to_left(flat, node_idx, &parts, &combinators, parts.len() - 1)
}

fn matches_right_to_left(
    flat: &FlatDomIndex<'_>,
    node_idx: usize,
    parts: &[&VssCompoundSelector],
    combinators: &[VssCombinator],
    part_idx: usize,
) -> bool {
    if !matches_compound(flat, node_idx, parts[part_idx]) {
        return false;
    }
    if part_idx == 0 {
        return true;
    }

    let comb = combinators[part_idx - 1];
    match comb {
        VssCombinator::Child => {
            let Some(parent) = flat.nodes[node_idx].parent_index else {
                return false;
            };
            matches_right_to_left(flat, parent, parts, combinators, part_idx - 1)
        }
        VssCombinator::Descendant => {
            let mut cur = flat.nodes[node_idx].parent_index;
            while let Some(ancestor) = cur {
                if matches_right_to_left(flat, ancestor, parts, combinators, part_idx - 1) {
                    return true;
                }
                cur = flat.nodes[ancestor].parent_index;
            }
            false
        }
        VssCombinator::AdjacentSibling => {
            let Some(prev) = flat.nodes[node_idx].prev_element_sibling else {
                return false;
            };
            matches_right_to_left(flat, prev, parts, combinators, part_idx - 1)
        }
        VssCombinator::GeneralSibling => {
            let mut cur = flat.nodes[node_idx].prev_element_sibling;
            while let Some(prev) = cur {
                if matches_right_to_left(flat, prev, parts, combinators, part_idx - 1) {
                    return true;
                }
                cur = flat.nodes[prev].prev_element_sibling;
            }
            false
        }
    }
}

fn matches_compound(
    flat: &FlatDomIndex<'_>,
    node_idx: usize,
    compound: &VssCompoundSelector,
) -> bool {
    let entry = &flat.nodes[node_idx];
    let node = entry.node;
    if node.kind != FyreNodeKind::Element {
        return false;
    }

    for simple in &compound.simples {
        let matched = match simple {
            VssSimpleSelector::Universal => true,
            VssSimpleSelector::Type(tag) => node.tag == *tag,
            VssSimpleSelector::Id(id) => node.id_attr() == Some(id.as_str()),
            VssSimpleSelector::Class(cls) => node.has_class(cls),
            VssSimpleSelector::Attribute {
                name,
                op,
                value,
                case_insensitive,
            } => matches_attribute(node, name, *op, value.as_deref(), *case_insensitive),
            VssSimpleSelector::PseudoClass(pc) => matches_pseudo_class(entry, pc),
        };
        if !matched {
            return false;
        }
    }
    true
}

fn matches_attribute(
    node: &FyreSubtreeNode,
    name: &str,
    op: VssAttrOp,
    expected: Option<&str>,
    case_insensitive: bool,
) -> bool {
    let Some(actual) = node.attr(name) else {
        return false;
    };
    if op == VssAttrOp::Exists {
        return true;
    }
    let Some(exp) = expected else {
        return false;
    };

    let (actual_cmp, exp_cmp): (std::borrow::Cow<'_, str>, std::borrow::Cow<'_, str>) =
        if case_insensitive {
            (
                std::borrow::Cow::Owned(actual.to_ascii_lowercase()),
                std::borrow::Cow::Owned(exp.to_ascii_lowercase()),
            )
        } else {
            (
                std::borrow::Cow::Borrowed(actual),
                std::borrow::Cow::Borrowed(exp),
            )
        };

    match op {
        VssAttrOp::Exists => true,
        VssAttrOp::Equals => actual_cmp == exp_cmp,
        VssAttrOp::Includes => {
            !exp_cmp.is_empty()
                && !exp_cmp.chars().any(char::is_whitespace)
                && actual_cmp.split_whitespace().any(|tok| tok == exp_cmp.as_ref())
        }
        VssAttrOp::DashMatch => {
            actual_cmp == exp_cmp
                || actual_cmp
                    .strip_prefix(exp_cmp.as_ref())
                    .is_some_and(|rest| rest.starts_with('-'))
        }
        VssAttrOp::Prefix => !exp_cmp.is_empty() && actual_cmp.starts_with(exp_cmp.as_ref()),
        VssAttrOp::Suffix => !exp_cmp.is_empty() && actual_cmp.ends_with(exp_cmp.as_ref()),
        VssAttrOp::Substring => !exp_cmp.is_empty() && actual_cmp.contains(exp_cmp.as_ref()),
    }
}

fn matches_pseudo_class(entry: &FlatNode<'_>, pc: &VssPseudoClass) -> bool {
    let node = entry.node;
    match pc {
        VssPseudoClass::Root => entry.is_root_element,
        VssPseudoClass::Focus => {
            node.interaction_states.contains(FyreInteractionStates::FOCUS)
                || node.attr("focused").is_some_and(parse_bool_attr)
        }
        VssPseudoClass::Hover => {
            node.interaction_states.contains(FyreInteractionStates::HOVER)
                || node.attr("hover").is_some_and(parse_bool_attr)
        }
        VssPseudoClass::Active => {
            node.interaction_states.contains(FyreInteractionStates::ACTIVE)
                || node.attr("active").is_some_and(parse_bool_attr)
        }
        VssPseudoClass::Disabled => {
            node.interaction_states
                .contains(FyreInteractionStates::DISABLED)
                || node.attr("disabled").is_some_and(parse_bool_attr)
        }
        VssPseudoClass::Checked => {
            node.interaction_states
                .contains(FyreInteractionStates::CHECKED)
                || matches!(node.control_state, Some(FyreControlState::Bool(true)))
                || node.attr("checked").is_some_and(parse_bool_attr)
        }
        VssPseudoClass::FirstChild => entry.element_index_in_parent == 1,
        VssPseudoClass::LastChild => {
            entry.element_sibling_count > 0
                && entry.element_index_in_parent == entry.element_sibling_count
        }
        VssPseudoClass::OnlyChild => {
            entry.element_index_in_parent == 1 && entry.element_sibling_count == 1
        }
        VssPseudoClass::NthChild(expr) => expr.matches(entry.element_index_in_parent),
    }
}

// ============================================================================
// Statement Execution + Bounded var() / attr() Expansion
// ============================================================================

fn apply_rule_statements(
    rule_stmts: &[VssRuleStatement],
    acc: &mut Vec<String>,
    custom_props: &BTreeMap<String, String>,
    attributes: &BTreeMap<String, String>,
    node_id: FyreNodeId,
    diagnostics: &mut Vec<FyreDiagnostic>,
) {
    for stmt in rule_stmts {
        match stmt {
            VssRuleStatement::Reset => acc.clear(),
            VssRuleStatement::Modifier(raw) => {
                let mut active_vars = HashSet::new();
                let expanded = expand_functions(
                    raw,
                    custom_props,
                    attributes,
                    0,
                    &mut active_vars,
                    node_id,
                    diagnostics,
                );
                let trimmed = expanded.trim();
                if !trimmed.is_empty() {
                    acc.push(trimmed.to_owned());
                }
            }
        }
    }
}

fn expand_functions(
    input: &str,
    custom_props: &BTreeMap<String, String>,
    attributes: &BTreeMap<String, String>,
    depth: usize,
    active_vars: &mut HashSet<String>,
    node_id: FyreNodeId,
    diagnostics: &mut Vec<FyreDiagnostic>,
) -> String {
    if depth > MAX_VAR_EXPANSION_DEPTH {
        diagnostics.push(
            FyreDiagnostic::warning(
                "vss.var-depth-exceeded",
                format!(
                    "Maximum var()/attr() expansion depth ({MAX_VAR_EXPANSION_DEPTH}) exceeded."
                ),
            )
            .with_node(node_id),
        );
        return String::new();
    }

    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len.min(MAX_VAR_EXPANDED_BYTES));
    let mut i = 0usize;
    let mut quote: Option<u8> = None;

    while i < len {
        if out.len() > MAX_VAR_EXPANDED_BYTES {
            diagnostics.push(
                FyreDiagnostic::warning(
                    "vss.var-byte-budget-exceeded",
                    format!(
                        "Expanded VSS statement exceeded maximum byte cap ({MAX_VAR_EXPANDED_BYTES} bytes); truncating."
                    ),
                )
                .with_node(node_id),
            );
            out.truncate(floor_char_boundary(&out, MAX_VAR_EXPANDED_BYTES));
            return out;
        }

        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < len {
                let next_len = char_len_at(input, i + 1);
                out.push_str(&input[i..i + 1 + next_len]);
                i += 1 + next_len;
                continue;
            }
            if b == q {
                quote = None;
            }
            let ch_len = char_len_at(input, i);
            out.push_str(&input[i..i + ch_len]);
            i += ch_len;
            continue;
        }

        if b == b'"' || b == b'\'' {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }

        let prev_is_ident = i > 0
            && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_' || bytes[i - 1] == b'-');

        if !prev_is_ident
            && input[i..]
                .get(..4)
                .is_some_and(|p| p.eq_ignore_ascii_case("var("))
            && let Some(close) = find_matching_paren(input, i + 3)
        {
            let inner = &input[i + 4..close];
            let replacement = resolve_var_call(
                inner,
                custom_props,
                attributes,
                depth,
                active_vars,
                node_id,
                diagnostics,
            );
            if out.len().saturating_add(replacement.len()) > MAX_VAR_EXPANDED_BYTES {
                diagnostics.push(
                    FyreDiagnostic::warning(
                        "vss.var-byte-budget-exceeded",
                        format!(
                            "Expanded VSS statement exceeded maximum byte cap ({MAX_VAR_EXPANDED_BYTES} bytes); truncating."
                        ),
                    )
                    .with_node(node_id),
                );
                let remaining = MAX_VAR_EXPANDED_BYTES.saturating_sub(out.len());
                let cut = floor_char_boundary(&replacement, remaining);
                out.push_str(&replacement[..cut]);
                return out;
            }
            out.push_str(&replacement);
            i = close + 1;
            continue;
        }

        if !prev_is_ident
            && input[i..]
                .get(..5)
                .is_some_and(|p| p.eq_ignore_ascii_case("attr("))
            && let Some(close) = find_matching_paren(input, i + 4)
        {
            let inner = &input[i + 5..close];
            let replacement = resolve_attr_call(
                inner,
                custom_props,
                attributes,
                depth,
                active_vars,
                node_id,
                diagnostics,
            );
            if out.len().saturating_add(replacement.len()) > MAX_VAR_EXPANDED_BYTES {
                diagnostics.push(
                    FyreDiagnostic::warning(
                        "vss.var-byte-budget-exceeded",
                        format!(
                            "Expanded VSS statement exceeded maximum byte cap ({MAX_VAR_EXPANDED_BYTES} bytes); truncating."
                        ),
                    )
                    .with_node(node_id),
                );
                let remaining = MAX_VAR_EXPANDED_BYTES.saturating_sub(out.len());
                let cut = floor_char_boundary(&replacement, remaining);
                out.push_str(&replacement[..cut]);
                return out;
            }
            out.push_str(&replacement);
            i = close + 1;
            continue;
        }

        let ch_len = char_len_at(input, i);
        out.push_str(&input[i..i + ch_len]);
        i += ch_len;
    }

    out
}

fn resolve_var_call(
    inner: &str,
    custom_props: &BTreeMap<String, String>,
    attributes: &BTreeMap<String, String>,
    depth: usize,
    active_vars: &mut HashSet<String>,
    node_id: FyreNodeId,
    diagnostics: &mut Vec<FyreDiagnostic>,
) -> String {
    let (raw_name, fallback) = split_first_top_level_comma(inner);
    let var_name = raw_name.trim();
    if !var_name.starts_with("--") {
        return fallback
            .map(|fb| {
                expand_functions(
                    fb.trim(),
                    custom_props,
                    attributes,
                    depth + 1,
                    active_vars,
                    node_id,
                    diagnostics,
                )
            })
            .unwrap_or_default();
    }

    if active_vars.contains(var_name) {
        diagnostics.push(
            FyreDiagnostic::warning(
                "vss.var-cycle",
                format!("Detected cyclic custom property reference '{var_name}'."),
            )
            .with_node(node_id),
        );
        return fallback
            .map(|fb| {
                expand_functions(
                    fb.trim(),
                    custom_props,
                    attributes,
                    depth + 1,
                    active_vars,
                    node_id,
                    diagnostics,
                )
            })
            .unwrap_or_default();
    }

    if let Some(val) = custom_props.get(var_name) {
        active_vars.insert(var_name.to_owned());
        let resolved = expand_functions(
            val,
            custom_props,
            attributes,
            depth + 1,
            active_vars,
            node_id,
            diagnostics,
        );
        active_vars.remove(var_name);
        if !resolved.trim().is_empty() {
            return resolved;
        }
    }

    fallback
        .map(|fb| {
            expand_functions(
                fb.trim(),
                custom_props,
                attributes,
                depth + 1,
                active_vars,
                node_id,
                diagnostics,
            )
        })
        .unwrap_or_default()
}

fn resolve_attr_call(
    inner: &str,
    custom_props: &BTreeMap<String, String>,
    attributes: &BTreeMap<String, String>,
    depth: usize,
    active_vars: &mut HashSet<String>,
    node_id: FyreNodeId,
    diagnostics: &mut Vec<FyreDiagnostic>,
) -> String {
    let (raw_name, fallback) = split_first_top_level_comma(inner);
    // Strip optional CSS type annotation (e.g. `attr(data-color string, cyan)` -> `data-color`).
    let attr_name = raw_name.split_whitespace().next().unwrap_or("").trim();
    if !attr_name.is_empty()
        && let Some(val) = attributes.get(attr_name)
    {
        return val.clone();
    }
    fallback
        .map(|fb| {
            expand_functions(
                fb.trim(),
                custom_props,
                attributes,
                depth + 1,
                active_vars,
                node_id,
                diagnostics,
            )
        })
        .unwrap_or_default()
}

// ============================================================================
// Low-level String / Delimiter Utilities
// ============================================================================

fn char_len_at(s: &str, byte_idx: usize) -> usize {
    s[byte_idx..].chars().next().map_or(1, char::len_utf8)
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn find_closing_quote(s: &str, open_idx: usize, quote: u8) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = open_idx + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_matching_paren(s: &str, open_idx: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.get(open_idx) != Some(&b'(') {
        return None;
    }
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = open_idx;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => depth += 1,
            b')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn strip_quotes(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        unescape_css_string(&s[1..s.len() - 1])
    } else {
        s.to_owned()
    }
}

fn unescape_css_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(escaped) = chars.next() {
                out.push(escaped);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn split_top_level(s: &str, delim: u8) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => paren += 1,
            b'[' => bracket += 1,
            b')' => paren = paren.saturating_sub(1),
            b']' => bracket = bracket.saturating_sub(1),
            c if c == delim && paren == 0 && bracket == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(&s[start..]);
    parts
}

fn split_first_top_level_comma(s: &str) -> (&str, Option<&str>) {
    let bytes = s.as_bytes();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => paren += 1,
            b'[' => bracket += 1,
            b')' => paren = paren.saturating_sub(1),
            b']' => bracket = bracket.saturating_sub(1),
            b',' if paren == 0 && bracket == 0 => {
                return (&s[..i], Some(&s[i + 1..]));
            }
            _ => {}
        }
        i += 1;
    }
    (s, None)
}

fn strip_leading_keyword<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    let trimmed = s.trim_start();
    if trimmed.len() < kw.len() || !trimmed[..kw.len()].eq_ignore_ascii_case(kw) {
        return None;
    }
    let after = &trimmed[kw.len()..];
    if after.is_empty()
        || after
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'(')
    {
        Some(after.trim_start())
    } else {
        None
    }
}

fn split_top_level_keyword<'a>(s: &'a str, kw: &str) -> Vec<&'a str> {
    let bytes = s.as_bytes();
    let kw_len = kw.len();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => {
                quote = Some(b);
                i += 1;
                continue;
            }
            b'(' => {
                paren += 1;
                i += 1;
                continue;
            }
            b'[' => {
                bracket += 1;
                i += 1;
                continue;
            }
            b')' => {
                paren = paren.saturating_sub(1);
                i += 1;
                continue;
            }
            b']' => {
                bracket = bracket.saturating_sub(1);
                i += 1;
                continue;
            }
            _ => {}
        }

        if paren == 0 && bracket == 0 && i + kw_len <= bytes.len() {
            let before_ok =
                i > start && (bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b')');
            let after_ok = i + kw_len < bytes.len()
                && (bytes[i + kw_len].is_ascii_whitespace() || bytes[i + kw_len] == b'(');
            if before_ok && after_ok && s[i..i + kw_len].eq_ignore_ascii_case(kw) {
                parts.push(s[start..i].trim());
                i += kw_len;
                start = i;
                continue;
            }
        }
        i += 1;
    }

    parts.push(s[start..].trim());
    parts
}
