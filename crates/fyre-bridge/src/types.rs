//! Core Fyre bridge data types for VML 2.0 (`text/ratatui+vml`) and VSS 1.0 (`text/ratatui+vss`).

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::json::JsonValue;
use crate::profile::FyreColorScheme;
use crate::{FYRE_DIALECT, VML_MEDIA_TYPE, VSS_MEDIA_TYPE};

/// Maximum UTF-8 JSON bytes persisted per origin for Tier 2 lifecycle templates (128 KiB).
pub const MAX_LIFECYCLE_CACHE_BYTES_PER_ORIGIN: usize = 128 * 1024;
/// Maximum number of origins retained in the Tier 2 lifecycle LRU cache.
pub const MAX_LIFECYCLE_CACHED_ORIGINS: usize = 32;
/// On-disk JSON schema version for Tier 2 lifecycle caches.
pub const LIFECYCLE_CACHE_SCHEMA_VERSION: u32 = 1;
/// Maximum deduplicated diagnostic keys retained in [`FyreDiagnosticLog`].
pub const MAX_DIAGNOSTIC_DEDUPE_KEYS: usize = 1024;

/// Unified Fyre diagnostic code constants shared across Fyre native clients.
pub mod diag_codes {
    /// Unregistered / unknown VML element tag.
    pub const TAG_UNKNOWN: &str = "FYRE-TAG-001";
    /// VML element tag casing typo (e.g., `<text>` instead of `<Text>`).
    pub const TAG_CASING: &str = "FYRE-TAG-002";
    /// Unsupported tag context or missing required slot/parent.
    pub const TAG_CONTEXT: &str = "FYRE-TAG-003";
    /// Unknown VSS modifier name.
    pub const MOD_UNKNOWN: &str = "FYRE-MOD-001";
    /// Invalid VSS modifier syntax or argument value.
    pub const MOD_INVALID_ARG: &str = "FYRE-MOD-002";
    /// VSS modifier applied in an unsupported element context.
    pub const MOD_CONTEXT_MISMATCH: &str = "FYRE-MOD-003";
    /// Inline style >32 KiB or >128 modifiers per node cap exceeded.
    pub const MOD_LIMIT_EXCEEDED: &str = "FYRE-MOD-004";
    /// Invalid/unsafe attribute value sanitized (NaN/Inf/negative/out-of-range/unsafe URL).
    pub const ATTR_SANITIZED: &str = "FYRE-ATTR-001";
    /// Fault isolated inside a custom widget renderer (panic or error).
    pub const VIEW_FAULT: &str = "FYRE-VIEW-001";
    /// Invalid JSON payload rejected on `CustomEvent`.
    pub const EVT_INVALID_JSON: &str = "FYRE-EVT-001";
    /// Event dispatch error or frozen snapshot input suppression.
    pub const EVT_DISPATCH: &str = "FYRE-EVT-002";
    /// Navigation, deep-link, history, or restorable session state error.
    pub const NAV_ERROR: &str = "FYRE-NAV-003";
    /// RenderCommit sequence gap or wrap detected -> resync requested.
    pub const BRIDGE_SEQUENCE_GAP: &str = "FYRE-BRIDGE-001";
    /// Host console message forwarded from `CRANE_EVENT_CONSOLE`.
    pub const CONSOLE_MESSAGE: &str = "FYRE-CONSOLE-001";
    /// DevTools server startup, transport, or JSON-RPC error.
    pub const DEVTOOLS_ERROR: &str = "FYRE-DEVTOOLS-001";
}

/// Unique identifier for a DOM/VML node within a tab's document tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct FyreNodeId(pub u64);

impl fmt::Display for FyreNodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "node#{}", self.0)
    }
}

/// Unique identifier for a tab managed by a Fyre host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct FyreTabId(pub u64);

impl fmt::Display for FyreTabId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "tab#{}", self.0)
    }
}

/// Structural kind of a node in a [`FyreSubtreeNode`] tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FyreNodeKind {
    /// A case-sensitive VML element node (e.g., `Block`, `Paragraph`, `Button`).
    Element,
    /// A text content node.
    Text,
    /// A grouping fragment (e.g., document root wrapper or template fragment).
    Fragment,
}

/// Bitmask of interactive and pseudo-class states currently active on a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FyreInteractionStates(u8);

impl FyreInteractionStates {
    /// No active interaction states.
    pub const NONE: Self = Self(0);
    /// Pointer or cursor hover state (`:hover`).
    pub const HOVER: Self = Self(1 << 0);
    /// Pressed/active state (`:active`).
    pub const ACTIVE: Self = Self(1 << 1);
    /// Keyboard focus state (`:focus`).
    pub const FOCUS: Self = Self(1 << 2);
    /// Disabled control state (`:disabled`).
    pub const DISABLED: Self = Self(1 << 3);
    /// Checked/toggled control state (`:checked`).
    pub const CHECKED: Self = Self(1 << 4);

    /// Returns the raw bit representation.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Returns `true` if no state flags are set.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if all bits in `flag` are present in `self`.
    #[must_use]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }

    /// Returns the union of two state masks.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns `self` with all bits from `other` cleared.
    #[must_use]
    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Inserts all bits from `flag` into `self`.
    pub fn insert(&mut self, flag: Self) {
        self.0 |= flag.0;
    }

    /// Clears all bits from `flag` in `self`.
    pub fn remove(&mut self, flag: Self) {
        self.0 &= !flag.0;
    }

    /// Sets or clears `flag` based on `enabled`.
    pub fn set(&mut self, flag: Self, enabled: bool) {
        if enabled {
            self.insert(flag);
        } else {
            self.remove(flag);
        }
    }
}

/// Live value synchronized between a Fyre host and native interactive controls.
#[derive(Debug, Clone, PartialEq)]
pub enum FyreControlState {
    /// Text field / input string value.
    Text(String),
    /// Text field with explicit cursor/selection range (`selectionStart`, `selectionEnd`).
    TextWithSelection {
        value: String,
        selection_start: Option<i32>,
        selection_end: Option<i32>,
    },
    /// Boolean toggle / checkbox value.
    Bool(bool),
    /// Numeric slider / gauge / stepper value.
    Number(f64),
    /// Numeric control with optional `min`, `max`, and `step` bounds.
    NumberWithBounds {
        value: f64,
        min: Option<f64>,
        max: Option<f64>,
        step: Option<f64>,
    },
    /// Selected item/tab identifier.
    Selection(String),
}

impl FyreControlState {
    /// Constructs a text control state with optional selection bounds.
    #[must_use]
    pub fn text_with_selection(
        value: impl Into<String>,
        selection_start: Option<i32>,
        selection_end: Option<i32>,
    ) -> Self {
        if selection_start.is_none() && selection_end.is_none() {
            Self::Text(value.into())
        } else {
            Self::TextWithSelection { value: value.into(), selection_start, selection_end }
        }
    }

    /// Constructs a numeric control state with optional `min`/`max`/`step` bounds.
    #[must_use]
    pub const fn number_with_bounds(
        value: f64,
        min: Option<f64>,
        max: Option<f64>,
        step: Option<f64>,
    ) -> Self {
        if min.is_none() && max.is_none() && step.is_none() {
            Self::Number(value)
        } else {
            Self::NumberWithBounds { value, min, max, step }
        }
    }

    /// Returns the text value if this is a text control state.
    #[must_use]
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(s) | Self::TextWithSelection { value: s, .. } => Some(s.as_str()),
            _ => None,
        }
    }

    /// Returns `selectionStart` if present on a text control state.
    #[must_use]
    pub const fn selection_start(&self) -> Option<i32> {
        match self {
            Self::TextWithSelection { selection_start, .. } => *selection_start,
            _ => None,
        }
    }

    /// Returns `selectionEnd` if present on a text control state.
    #[must_use]
    pub const fn selection_end(&self) -> Option<i32> {
        match self {
            Self::TextWithSelection { selection_end, .. } => *selection_end,
            _ => None,
        }
    }

    /// Returns the numeric value if this is a numeric control state.
    #[must_use]
    pub const fn as_number(&self) -> Option<f64> {
        match self {
            Self::Number(n) | Self::NumberWithBounds { value: n, .. } => Some(*n),
            _ => None,
        }
    }

    /// Returns the numeric minimum bound, if any.
    #[must_use]
    pub const fn min(&self) -> Option<f64> {
        match self {
            Self::NumberWithBounds { min, .. } => *min,
            _ => None,
        }
    }

    /// Returns the numeric maximum bound, if any.
    #[must_use]
    pub const fn max(&self) -> Option<f64> {
        match self {
            Self::NumberWithBounds { max, .. } => *max,
            _ => None,
        }
    }

    /// Returns the numeric step increment, if any.
    #[must_use]
    pub const fn step(&self) -> Option<f64> {
        match self {
            Self::NumberWithBounds { step, .. } => *step,
            _ => None,
        }
    }

    /// Returns the boolean checked value if this is a `Bool` state.
    #[must_use]
    pub const fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// Returns the selected string value if this is a `Selection` state.
    #[must_use]
    pub fn as_selection(&self) -> Option<&str> {
        match self {
            Self::Selection(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

/// Immutable snapshot of a VML node and its descendant subtree.
#[derive(Debug, Clone, PartialEq)]
pub struct FyreSubtreeNode {
    /// Unique identifier for this node within its tab.
    pub id: FyreNodeId,
    /// Structural node kind.
    pub kind: FyreNodeKind,
    /// Exact case-preserved VML element tag name (empty for `Text`/`Fragment`).
    pub tag: String,
    /// Text content (populated for `Text` nodes).
    pub text: String,
    /// Case-preserved XML attributes in deterministic sorted order.
    pub attributes: BTreeMap<String, String>,
    /// Ordered child nodes.
    pub children: Vec<FyreSubtreeNode>,
    /// Raw inline `style="..."` attribute value if present.
    pub inline_style: Option<String>,
    /// Resolved, cascade-ordered VSS modifier statements (`var()`/`attr()` expanded).
    pub resolved_styles: Vec<String>,
    /// Inferred or synchronized live control state, if applicable.
    pub control_state: Option<FyreControlState>,
    /// Active interaction/pseudo-class states (`:focus`, `:disabled`, `:checked`, etc.).
    pub interaction_states: FyreInteractionStates,
}

impl FyreSubtreeNode {
    /// Constructs a new element node with the given ID and exact-case tag name.
    #[must_use]
    pub fn element(id: FyreNodeId, tag: impl Into<String>) -> Self {
        Self {
            id,
            kind: FyreNodeKind::Element,
            tag: tag.into(),
            text: String::new(),
            attributes: BTreeMap::new(),
            children: Vec::new(),
            inline_style: None,
            resolved_styles: Vec::new(),
            control_state: None,
            interaction_states: FyreInteractionStates::NONE,
        }
    }

    /// Constructs a new text node with the given ID and text content.
    #[must_use]
    pub fn text(id: FyreNodeId, text: impl Into<String>) -> Self {
        Self {
            id,
            kind: FyreNodeKind::Text,
            tag: String::new(),
            text: text.into(),
            attributes: BTreeMap::new(),
            children: Vec::new(),
            inline_style: None,
            resolved_styles: Vec::new(),
            control_state: None,
            interaction_states: FyreInteractionStates::NONE,
        }
    }

    /// Constructs a new fragment node with the given ID and children.
    #[must_use]
    pub fn fragment(id: FyreNodeId, children: Vec<FyreSubtreeNode>) -> Self {
        Self {
            id,
            kind: FyreNodeKind::Fragment,
            tag: String::new(),
            text: String::new(),
            attributes: BTreeMap::new(),
            children,
            inline_style: None,
            resolved_styles: Vec::new(),
            control_state: None,
            interaction_states: FyreInteractionStates::NONE,
        }
    }

    /// Builder helper attaching an attribute (syncing `inline_style` when `name == "style"`).
    #[must_use]
    pub fn with_attr(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let key = name.into();
        let val = value.into();
        if key == "style" {
            self.inline_style = Some(val.clone());
        }
        self.attributes.insert(key, val);
        self
    }

    /// Builder helper setting children.
    #[must_use]
    pub fn with_children(mut self, children: Vec<FyreSubtreeNode>) -> Self {
        self.children = children;
        self
    }

    /// Returns the value of attribute `name`, if present.
    #[must_use]
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attributes.get(name).map(String::as_str)
    }

    /// Returns the `id` attribute value, if present.
    #[must_use]
    pub fn id_attr(&self) -> Option<&str> {
        self.attr("id")
    }

    /// Iterates over whitespace-separated CSS class tokens in the `class` attribute.
    pub fn classes(&self) -> impl Iterator<Item = &str> {
        self.attr("class").into_iter().flat_map(str::split_whitespace)
    }

    /// Returns `true` if the `class` attribute contains the exact case-sensitive token `class_name`.
    #[must_use]
    pub fn has_class(&self, class_name: &str) -> bool {
        self.classes().any(|c| c == class_name)
    }

    /// Collects concatenated descendant text content iteratively.
    #[must_use]
    pub fn text_content(&self) -> String {
        let mut out = String::new();
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if node.kind == FyreNodeKind::Text {
                out.push_str(&node.text);
            }
            for child in node.children.iter().rev() {
                stack.push(child);
            }
        }
        out
    }

    /// Finds a node in this subtree by its [`FyreNodeId`] iteratively.
    #[must_use]
    pub fn find_by_id(&self, id: FyreNodeId) -> Option<&Self> {
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if node.id == id {
                return Some(node);
            }
            for child in node.children.iter().rev() {
                stack.push(child);
            }
        }
        None
    }

    /// Finds a mutable node in this subtree by its [`FyreNodeId`].
    pub fn find_by_id_mut(&mut self, id: FyreNodeId) -> Option<&mut Self> {
        if self.id == id {
            return Some(self);
        }
        for child in &mut self.children {
            if let Some(found) = child.find_by_id_mut(id) {
                return Some(found);
            }
        }
        None
    }

    /// Finds the first element node in this subtree whose `id` XML attribute equals `attr_id`.
    #[must_use]
    pub fn find_by_attr_id(&self, attr_id: &str) -> Option<&Self> {
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if node.kind == FyreNodeKind::Element && node.id_attr() == Some(attr_id) {
                return Some(node);
            }
            for child in node.children.iter().rev() {
                stack.push(child);
            }
        }
        None
    }

    /// Counts all nodes in this subtree iteratively.
    #[must_use]
    pub fn node_count(&self) -> usize {
        let mut count = 0usize;
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            count += 1;
            for child in &node.children {
                stack.push(child);
            }
        }
        count
    }

    /// Returns the maximum [`FyreNodeId`] anywhere in this subtree.
    #[must_use]
    pub fn max_node_id(&self) -> FyreNodeId {
        let mut max_id = self.id.0;
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if node.id.0 > max_id {
                max_id = node.id.0;
            }
            for child in &node.children {
                stack.push(child);
            }
        }
        FyreNodeId(max_id)
    }

    /// Clones this subtree while reassigning fresh sequential [`FyreNodeId`]s starting at `next_id`.
    #[must_use]
    pub fn clone_with_fresh_ids(&self, next_id: &mut u64) -> Self {
        let assigned = *next_id;
        *next_id = next_id.saturating_add(1);
        let children = self.children.iter().map(|c| c.clone_with_fresh_ids(next_id)).collect();
        Self {
            id: FyreNodeId(assigned),
            kind: self.kind,
            tag: self.tag.clone(),
            text: self.text.clone(),
            attributes: self.attributes.clone(),
            children,
            inline_style: self.inline_style.clone(),
            resolved_styles: self.resolved_styles.clone(),
            control_state: self.control_state.clone(),
            interaction_states: self.interaction_states,
        }
    }

    pub(crate) fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        #[allow(clippy::cast_precision_loss)]
        map.insert("id".to_owned(), JsonValue::Number(self.id.0 as f64));
        let kind_str = match self.kind {
            FyreNodeKind::Element => "element",
            FyreNodeKind::Text => "text",
            FyreNodeKind::Fragment => "fragment",
        };
        map.insert("kind".to_owned(), JsonValue::String(kind_str.to_owned()));
        if !self.tag.is_empty() {
            map.insert("tag".to_owned(), JsonValue::String(self.tag.clone()));
        }
        if !self.text.is_empty() {
            map.insert("text".to_owned(), JsonValue::String(self.text.clone()));
        }
        if !self.attributes.is_empty() {
            let attrs: BTreeMap<String, JsonValue> = self
                .attributes
                .iter()
                .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
                .collect();
            map.insert("attributes".to_owned(), JsonValue::Object(attrs));
        }
        if !self.resolved_styles.is_empty() {
            let styles = self.resolved_styles.iter().cloned().map(JsonValue::String).collect();
            map.insert("resolvedStyles".to_owned(), JsonValue::Array(styles));
        }
        if !self.children.is_empty() {
            let kids = self.children.iter().map(Self::to_json_value).collect();
            map.insert("children".to_owned(), JsonValue::Array(kids));
        }
        JsonValue::Object(map)
    }

    pub(crate) fn from_json_value(val: &JsonValue) -> Option<Self> {
        let obj = val.as_object()?;
        let id = FyreNodeId(obj.get("id").and_then(JsonValue::as_u64).unwrap_or(1));
        let kind = match obj.get("kind").and_then(JsonValue::as_str).unwrap_or("element") {
            "text" => FyreNodeKind::Text,
            "fragment" => FyreNodeKind::Fragment,
            _ => FyreNodeKind::Element,
        };
        let tag = obj.get("tag").and_then(JsonValue::as_str).unwrap_or("").to_owned();
        let text = obj.get("text").and_then(JsonValue::as_str).unwrap_or("").to_owned();
        let mut attributes = BTreeMap::new();
        if let Some(attr_obj) = obj.get("attributes").and_then(JsonValue::as_object) {
            for (k, v) in attr_obj {
                if let Some(s) = v.as_str() {
                    attributes.insert(k.clone(), s.to_owned());
                }
            }
        }
        let inline_style = attributes.get("style").cloned();
        let resolved_styles = obj
            .get("resolvedStyles")
            .and_then(JsonValue::as_array)
            .map(|arr| arr.iter().filter_map(JsonValue::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        let children = obj
            .get("children")
            .and_then(JsonValue::as_array)
            .map(|arr| arr.iter().filter_map(Self::from_json_value).collect())
            .unwrap_or_default();
        let control_state = (kind == FyreNodeKind::Element)
            .then(|| crate::vml_parser::infer_control_state(&tag, &attributes))
            .flatten();
        let interaction_states = if kind == FyreNodeKind::Element {
            crate::vml_parser::infer_interaction_states(&attributes, control_state.as_ref())
        } else {
            FyreInteractionStates::NONE
        };
        Some(Self {
            id,
            kind,
            tag,
            text,
            attributes,
            children,
            inline_style,
            resolved_styles,
            control_state,
            interaction_states,
        })
    }
}

/// Alignment anchor for [`RenderOp::ScrollIntoView`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum FyreScrollAnchor {
    #[default]
    Top = 0,
    Center = 1,
    Bottom = 2,
    Leading = 3,
    Trailing = 4,
    Nearest = 5,
}

impl FyreScrollAnchor {
    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Top),
            1 => Some(Self::Center),
            2 => Some(Self::Bottom),
            3 => Some(Self::Leading),
            4 => Some(Self::Trailing),
            5 => Some(Self::Nearest),
            _ => None,
        }
    }
}

/// Atomic mutation operation applied to a tab's rendered document tree (all 13 `crane-mock` ops).
#[derive(Debug, Clone, PartialEq)]
pub enum RenderOp {
    /// Replaces the entire tab root with a new subtree (`ResetDocument`).
    ReplaceRoot { root: FyreSubtreeNode },
    /// Stages or registers a detached node before inserting it into the tree.
    CreateNode { node: FyreSubtreeNode },
    /// Inserts a previously created node as a child of `parent_id` at `index`.
    InsertChild { parent_id: FyreNodeId, child_id: FyreNodeId, index: usize },
    /// Removes a node and its descendants from the tree.
    RemoveNode { node_id: FyreNodeId },
    /// Sets or updates an exact-case attribute on a node.
    SetAttribute { node_id: FyreNodeId, name: String, value: String },
    /// Removes an attribute from a node.
    RemoveAttribute { node_id: FyreNodeId, name: String },
    /// Replaces the text content of a text node (or sets text on an element).
    SetText { node_id: FyreNodeId, text: String },
    /// Updates live interactive control state directly (`SetControlState`).
    SetControlState { node_id: FyreNodeId, state: FyreControlState },
    /// Programmatically moves keyboard focus to `node_id` or clears focus (`SetFocus`).
    SetFocus { node_id: Option<FyreNodeId> },
    /// Updates interactive pseudo-class state bitmask (`SetInteractionStates`).
    SetInteractionStates { node_id: FyreNodeId, states: FyreInteractionStates },
    /// Scrolls a scrollable container to `(x, y)` (`ScrollTo`).
    ScrollTo { node_id: FyreNodeId, x: f64, y: f64, animated: bool },
    /// Scrolls a node into view according to `anchor` (`ScrollIntoView`).
    ScrollIntoView { node_id: FyreNodeId, anchor: FyreScrollAnchor, animated: bool },
    /// Assigns resolved VSS modifier statements by indexing into [`RenderCommit::style_table`].
    SetInternedStyles { node_id: FyreNodeId, style_indices: Vec<usize> },
    /// Clears all resolved VSS modifier statements from a node.
    ClearStyles { node_id: FyreNodeId },
}

/// Severity level for diagnostics emitted during VML parsing, VSS cascade, or host navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FyreDiagnosticSeverity {
    /// Informational diagnostic (e.g., skipped stylesheet for another dialect).
    Info,
    /// Recoverable warning (e.g., cyclic `@import`, invalid selector, capped `var()`).
    Warning,
    /// Fatal or high-severity error.
    Error,
}

/// Structured diagnostic record attached to parses, style resolutions, and commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreDiagnostic {
    /// Severity level.
    pub severity: FyreDiagnosticSeverity,
    /// Stable machine-readable diagnostic code (e.g., `"FYRE-TAG-001"`, `"FYRE-MOD-004"`).
    pub code: String,
    /// Human-readable description.
    pub message: String,
    /// Optional associated DOM node ID.
    pub node_id: Option<FyreNodeId>,
}

impl FyreDiagnostic {
    /// Constructs an informational diagnostic.
    #[must_use]
    pub fn info(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: FyreDiagnosticSeverity::Info,
            code: code.into(),
            message: message.into(),
            node_id: None,
        }
    }

    /// Constructs a warning diagnostic.
    #[must_use]
    pub fn warning(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: FyreDiagnosticSeverity::Warning,
            code: code.into(),
            message: message.into(),
            node_id: None,
        }
    }

    /// Constructs an error diagnostic.
    #[must_use]
    pub fn error(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: FyreDiagnosticSeverity::Error,
            code: code.into(),
            message: message.into(),
            node_id: None,
        }
    }

    /// Attaches a node ID to this diagnostic.
    #[must_use]
    pub fn with_node(mut self, node_id: FyreNodeId) -> Self {
        self.node_id = Some(node_id);
        self
    }

    /// Produces a stable deduplication key `(code, node_id, message)`.
    #[must_use]
    pub fn dedupe_key(&self) -> (String, Option<FyreNodeId>, String) {
        (self.code.clone(), self.node_id, self.message.clone())
    }
}

/// Unified diagnostic collector featuring a 1024-key FIFO deduplication ring and optional stderr sink.
#[derive(Debug, Clone)]
pub struct FyreDiagnosticLog {
    entries: Vec<FyreDiagnostic>,
    ring_order: VecDeque<(String, Option<FyreNodeId>, String)>,
    ring_set: HashSet<(String, Option<FyreNodeId>, String)>,
    max_keys: usize,
    stderr_sink: bool,
}

impl Default for FyreDiagnosticLog {
    fn default() -> Self {
        Self::new()
    }
}

impl FyreDiagnosticLog {
    /// Creates a new [`FyreDiagnosticLog`] with a 1024-key dedupe ring (honoring `FYRE_DIAGNOSTICS_STDERR=1`).
    #[must_use]
    pub fn new() -> Self {
        let stderr_sink = env::var("FYRE_DIAGNOSTICS_STDERR")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
        Self {
            entries: Vec::new(),
            ring_order: VecDeque::with_capacity(MAX_DIAGNOSTIC_DEDUPE_KEYS),
            ring_set: HashSet::with_capacity(MAX_DIAGNOSTIC_DEDUPE_KEYS),
            max_keys: MAX_DIAGNOSTIC_DEDUPE_KEYS,
            stderr_sink,
        }
    }

    /// Creates a log with a custom dedupe ring capacity (useful for tests).
    #[must_use]
    pub fn with_capacity(max_keys: usize) -> Self {
        let cap = max_keys.max(1);
        Self {
            entries: Vec::new(),
            ring_order: VecDeque::with_capacity(cap),
            ring_set: HashSet::with_capacity(cap),
            max_keys: cap,
            stderr_sink: false,
        }
    }

    /// Enables or disables mirroring new deduplicated diagnostics to `stderr`.
    pub fn set_stderr_sink(&mut self, enabled: bool) {
        self.stderr_sink = enabled;
    }

    /// Returns whether mirroring to `stderr` is currently enabled.
    #[must_use]
    pub const fn stderr_sink_enabled(&self) -> bool {
        self.stderr_sink
    }

    /// Records `diag` if its dedupe key is not currently in the 1024-key ring.
    /// Returns `true` if newly recorded, `false` if deduplicated.
    pub fn record(&mut self, diag: FyreDiagnostic) -> bool {
        let key = diag.dedupe_key();
        if self.ring_set.contains(&key) {
            return false;
        }
        if self.ring_order.len() >= self.max_keys
            && let Some(evicted) = self.ring_order.pop_front()
        {
            self.ring_set.remove(&evicted);
        }
        self.ring_order.push_back(key.clone());
        self.ring_set.insert(key);
        if self.stderr_sink {
            let sev = match diag.severity {
                FyreDiagnosticSeverity::Info => "INFO",
                FyreDiagnosticSeverity::Warning => "WARN",
                FyreDiagnosticSeverity::Error => "ERROR",
            };
            if let Some(nid) = diag.node_id {
                eprintln!("[{sev}][{}][{nid}] {}", diag.code, diag.message);
            } else {
                eprintln!("[{sev}][{}] {}", diag.code, diag.message);
            }
        }
        self.entries.push(diag);
        true
    }

    /// Records a batch of diagnostics, returning how many unique diagnostics were added.
    pub fn record_all(&mut self, diags: impl IntoIterator<Item = FyreDiagnostic>) -> usize {
        let mut added = 0usize;
        for d in diags {
            if self.record(d) {
                added += 1;
            }
        }
        added
    }

    /// Returns all recorded unique diagnostics.
    #[must_use]
    pub fn entries(&self) -> &[FyreDiagnostic] {
        &self.entries
    }

    /// Returns the number of active keys in the dedupe ring.
    #[must_use]
    pub fn dedupe_ring_len(&self) -> usize {
        self.ring_set.len()
    }

    /// Clears recorded entries and resets the dedupe ring.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.ring_order.clear();
        self.ring_set.clear();
    }
}

/// Ordered, atomic batch of [`RenderOp`] mutations emitted for a tab.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderCommit {
    /// Target tab identifier.
    pub tab_id: FyreTabId,
    /// Monotonically increasing revision / sequence number for this tab.
    pub revision: u64,
    /// Ordered mutation operations to apply atomically.
    pub ops: Vec<RenderOp>,
    /// Deduplicated interned VSS modifier statement table referenced by [`RenderOp::SetInternedStyles`].
    pub style_table: Vec<String>,
    /// Diagnostics collected while producing this commit.
    pub diagnostics: Vec<FyreDiagnostic>,
}

impl RenderCommit {
    /// Resolves interned `style_indices` against `self.style_table`, skipping any out-of-range index.
    #[must_use]
    pub fn resolve_styles<'a>(&'a self, indices: &[usize]) -> Vec<&'a str> {
        indices
            .iter()
            .filter_map(|&idx| self.style_table.get(idx).map(String::as_str))
            .collect()
    }
}

/// Composition phase for [`FyreInputEvent::Ime`] (including terminal bracketed paste).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FyreImePhase {
    Start = 0,
    Update = 1,
    End = 2,
}

/// Interactive user input event dispatched from the Ratatui UI layer to a Fyre host.
#[derive(Debug, Clone, PartialEq)]
pub enum FyreInputEvent {
    /// Primary activation (Enter/Space/click) on an interactive element.
    Activate { node_id: FyreNodeId },
    /// Value change emitted by an interactive control (input, toggle, slider, selection).
    EditControl { node_id: FyreNodeId, state: FyreControlState },
    /// Application-defined custom event with key/value payload.
    CustomEvent { node_id: FyreNodeId, name: String, payload: BTreeMap<String, String> },
    /// Application-defined custom event carrying a raw JSON payload (validated -> `FYRE-EVT-001`).
    CustomEventJson { node_id: FyreNodeId, name: String, detail_json: String },
    /// Keyboard focus changed to `node_id` (or cleared when `None`).
    FocusChanged { node_id: Option<FyreNodeId> },
    /// Pointer hover state transition on `node_id` (`MouseEventKind::Moved`).
    Hover { node_id: FyreNodeId, is_hovering: bool },
    /// IME or bracketed-paste text composition event.
    Ime { node_id: FyreNodeId, phase: FyreImePhase, text: String },
    /// Declarative `$binding` two-way attribute mutation event.
    AttributeMutation {
        node_id: FyreNodeId,
        name: String,
        value: Option<String>,
        event_name: String,
        detail_json: Option<String>,
    },
    /// Vertical scroll offset change on a scrollable container.
    Scroll { node_id: FyreNodeId, offset_y: i32 },
    /// Raw keyboard key press delivered to the focused node or document.
    KeyPress { node_id: Option<FyreNodeId>, key: String },
}

/// Validates a `CustomEvent` JSON payload per RFC 8259, returning a `FYRE-EVT-001` diagnostic on error.
pub fn validate_custom_event_json(
    node_id: FyreNodeId,
    event_name: &str,
    json: &str,
) -> Result<(), FyreDiagnostic> {
    JsonValue::validate(json).map_err(|err| {
        FyreDiagnostic::warning(
            diag_codes::EVT_INVALID_JSON,
            format!("Invalid JSON payload for CustomEvent '{event_name}': {err}"),
        )
        .with_node(node_id)
    })
}

/// Kind of modal dialog requested by a Fyre host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FyreDialogKind {
    /// Single-button informational alert.
    Alert(String),
    /// Two-button confirmation dialog.
    Confirm(String),
    /// Text-entry prompt with optional initial default value.
    Prompt { message: String, default_text: String },
}

/// Modal dialog request awaiting a [`FyreDialogResponse`] from the UI layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreDialogRequest {
    pub id: u64,
    pub tab_id: FyreTabId,
    pub kind: FyreDialogKind,
}

/// User response resolving a [`FyreDialogRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FyreDialogResponse {
    Accepted(Option<String>),
    Dismissed,
}

/// Console log severity forwarded from `CRANE_EVENT_CONSOLE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FyreConsoleLevel {
    Debug = 0,
    Log = 1,
    Info = 2,
    Warning = 3,
    Error = 4,
}

impl FyreConsoleLevel {
    #[must_use]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Debug,
            1 => Self::Log,
            2 => Self::Info,
            3 => Self::Warning,
            4 => Self::Error,
            _ => Self::Log,
        }
    }

    #[must_use]
    pub const fn to_diagnostic_severity(self) -> FyreDiagnosticSeverity {
        match self {
            Self::Debug | Self::Log | Self::Info => FyreDiagnosticSeverity::Info,
            Self::Warning => FyreDiagnosticSeverity::Warning,
            Self::Error => FyreDiagnosticSeverity::Error,
        }
    }
}

/// Console event surfaced from `crane-mock` (`FYRE-CONSOLE-001`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreConsoleMessage {
    pub level: FyreConsoleLevel,
    pub message: String,
}

impl FyreConsoleMessage {
    /// Converts this console message into a unified `FYRE-CONSOLE-001` [`FyreDiagnostic`].
    #[must_use]
    pub fn to_diagnostic(&self) -> FyreDiagnostic {
        FyreDiagnostic {
            severity: self.level.to_diagnostic_severity(),
            code: diag_codes::CONSOLE_MESSAGE.to_owned(),
            message: self.message.clone(),
            node_id: None,
        }
    }
}

/// Presentation hint carried on navigation commits (`crane-mock` `PresentationHint`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum FyrePresentationHint {
    #[default]
    None = 0,
    Push = 1,
    Replace = 2,
    Sheet = 3,
    FullScreenCover = 4,
    PopToRoot = 5,
}

impl FyrePresentationHint {
    #[must_use]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Push,
            2 => Self::Replace,
            3 => Self::Sheet,
            4 => Self::FullScreenCover,
            5 => Self::PopToRoot,
            _ => Self::None,
        }
    }
}

/// Kind of navigation transition (`crane-mock` `NavigationKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum FyreNavigationKind {
    #[default]
    Committed = 0,
    SameDocumentPush = 1,
    SameDocumentReplace = 2,
    SameDocumentTraverse = 3,
}

impl FyreNavigationKind {
    #[must_use]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::SameDocumentPush,
            2 => Self::SameDocumentReplace,
            3 => Self::SameDocumentTraverse,
            _ => Self::Committed,
        }
    }
}

/// Navigation lifecycle event emitted by a Fyre host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FyreNavigationEvent {
    /// Navigation to `url` has begun.
    Started { tab_id: FyreTabId, url: String },
    /// Navigation completed and committed to session history.
    Committed {
        tab_id: FyreTabId,
        url: String,
        title: Option<String>,
        entry_index: usize,
        can_go_back: bool,
        can_go_forward: bool,
        presentation_hint: FyrePresentationHint,
        navigation_kind: FyreNavigationKind,
    },
    /// Navigation failed due to offline state, HTTP error, or parse failure.
    Failed { tab_id: FyreTabId, url: String, status_code: Option<u16>, message: String },
}

/// Connection and reachability state for a tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FyreConnectionState {
    /// Initial cold-launch state before first document fetch (`LifecycleKind::Launch`).
    Launch,
    /// Currently establishing a connection or loading a document.
    Connecting,
    /// Live document loaded and connected.
    Connected,
    /// Disconnected / offline state.
    Disconnected { reason: Option<String> },
    /// Server or navigation error state.
    Error { status_code: Option<u16>, message: String, failed_url: Option<String> },
}

/// User appearance and accessibility preferences pushed to `crane_mock_host_set_preferences`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FyreUserPreferences {
    pub color_scheme: FyreColorScheme,
    pub reduced_motion: bool,
    pub high_contrast: bool,
}

/// Network reachability snapshot pushed to `crane_mock_host_set_network_reachability`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreReachabilityState {
    pub is_connected: bool,
    pub is_expensive: bool,
    pub is_constrained: bool,
    pub interface_kind: String,
}

impl Default for FyreReachabilityState {
    fn default() -> Self {
        Self {
            is_connected: true,
            is_expensive: false,
            is_constrained: false,
            interface_kind: "terminal".to_owned(),
        }
    }
}

/// Memory pressure severity forwarded to `crane_mock_host_notify_memory_pressure`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FyreMemoryPressureLevel {
    Normal = 0,
    Warning = 1,
    Critical = 2,
}

/// Control state schema identifier for [`FyreElementDefinitionSpec`] (wire `0..=7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum FyreControlStateSchema {
    #[default]
    None = 0,
    Text = 1,
    Checked = 2,
    Selection = 3,
    Numeric = 4,
    Date = 5,
    MultiDate = 6,
    Color = 7,
}

impl FyreControlStateSchema {
    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::None),
            1 => Some(Self::Text),
            2 => Some(Self::Checked),
            3 => Some(Self::Selection),
            4 => Some(Self::Numeric),
            5 => Some(Self::Date),
            6 => Some(Self::MultiDate),
            7 => Some(Self::Color),
            _ => None,
        }
    }
}

/// Custom or built-in VML element metadata exported in [`FyreDialectManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FyreElementDefinitionSpec {
    pub tag_name: String,
    pub observed_attributes: Vec<String>,
    pub form_associated: bool,
    pub control_state_schema: FyreControlStateSchema,
    pub default_aria_role: String,
    pub template_slots: Vec<String>,
    pub context_specific_modifiers: bool,
    pub js_properties: Vec<String>,
    pub js_methods: Vec<String>,
    pub dispatched_events: Vec<String>,
}

/// Complete dialect capability & custom-element manifest (`FYRE_WIRE_V1` magic `0x46595201`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreDialectManifest {
    pub dialect: String,
    pub content_type: String,
    pub vss_media_type: String,
    pub elements: Vec<FyreElementDefinitionSpec>,
    pub modifiers: Vec<String>,
    pub native_functions: Vec<String>,
    pub capability_ids: Vec<String>,
}

impl Default for FyreDialectManifest {
    fn default() -> Self {
        Self {
            dialect: FYRE_DIALECT.to_owned(),
            content_type: VML_MEDIA_TYPE.to_owned(),
            vss_media_type: VSS_MEDIA_TYPE.to_owned(),
            elements: Vec::new(),
            modifiers: Vec::new(),
            native_functions: Vec::new(),
            capability_ids: Vec::new(),
        }
    }
}

/// DevTools & MCP startup options (`crane_mock_host_start_devtools`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreDevToolsOptions {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub enable_mcp: bool,
    pub mcp_port: u16,
}

impl Default for FyreDevToolsOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            host: "127.0.0.1".to_owned(),
            port: 9222,
            enable_mcp: true,
            mcp_port: 9223,
        }
    }
}

/// Active DevTools & MCP endpoint info returned by `crane_mock_host_start_devtools` / query 15.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FyreDevToolsInfo {
    pub active: bool,
    pub inspector_url: String,
    pub frontend_url: String,
    pub mcp_url: String,
    pub port: u16,
}

/// VML 2.0 §5 lifecycle template kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FyreLifecycleTemplateKind {
    /// Initial launch splash template (`name="launch"`).
    Launch,
    /// Loading / connecting state template (`name="connecting"`).
    Connecting,
    /// Offline / disconnected state template (`name="disconnected"`).
    Disconnected,
    /// Generic server / transport error template (`name="error"`).
    Error,
    /// HTTP 404 Not Found template (`name="not-found"`).
    NotFound,
}

impl FyreLifecycleTemplateKind {
    /// Parses a `<template name="...">` attribute into a lifecycle template kind.
    #[must_use]
    pub fn from_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "launch" | "splash" => Some(Self::Launch),
            "connecting" => Some(Self::Connecting),
            "disconnected" | "offline" => Some(Self::Disconnected),
            "error" => Some(Self::Error),
            "not-found" | "not_found" | "notfound" | "404" => Some(Self::NotFound),
            _ => None,
        }
    }

    /// Returns the canonical wire name for this lifecycle template kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Launch => "launch",
            Self::Connecting => "connecting",
            Self::Disconnected => "disconnected",
            Self::Error => "error",
            Self::NotFound => "not-found",
        }
    }
}

/// Presentation strategy for rendering a lifecycle template (VML 2.0 §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FyreLifecyclePresentation {
    /// Choose automatically (`Overlay` when a live view exists, `Replace` otherwise).
    #[default]
    Automatic,
    /// Render over the current view while preserving the live document underneath.
    Overlay,
    /// Replace the viewport entirely with the lifecycle template.
    Replace,
}

impl FyreLifecyclePresentation {
    /// Parses a `<template presentation="...">` attribute value.
    #[must_use]
    pub fn from_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "automatic" | "auto" => Some(Self::Automatic),
            "overlay" => Some(Self::Overlay),
            "replace" => Some(Self::Replace),
            _ => None,
        }
    }

    /// Returns the canonical wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::Overlay => "overlay",
            Self::Replace => "replace",
        }
    }
}

/// Parsed lifecycle `<template>` definition (VML 2.0 §5).
#[derive(Debug, Clone, PartialEq)]
pub struct FyreLifecycleTemplate {
    pub kind: FyreLifecycleTemplateKind,
    pub presentation: FyreLifecyclePresentation,
    pub root: FyreSubtreeNode,
}

impl FyreLifecycleTemplate {
    fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("kind".to_owned(), JsonValue::String(self.kind.as_str().to_owned()));
        map.insert(
            "presentation".to_owned(),
            JsonValue::String(self.presentation.as_str().to_owned()),
        );
        map.insert("root".to_owned(), self.root.to_json_value());
        JsonValue::Object(map)
    }

    fn from_json_value(val: &JsonValue) -> Option<Self> {
        let obj = val.as_object()?;
        let kind = FyreLifecycleTemplateKind::from_name(obj.get("kind")?.as_str()?)?;
        let presentation = obj
            .get("presentation")
            .and_then(JsonValue::as_str)
            .and_then(FyreLifecyclePresentation::from_name)
            .unwrap_or(FyreLifecyclePresentation::Automatic);
        let root = FyreSubtreeNode::from_json_value(obj.get("root")?)?;
        Some(Self { kind, presentation, root })
    }
}

/// Resolution tier in the VML 2.0 §5 4-tier lifecycle template cascade.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FyreLifecycleTemplateTier {
    /// Tier 1 (highest): `<template>` declared in the currently active document's `<head>`.
    LiveHead,
    /// Tier 2: `<template>` persisted per-origin on disk (`~/.cache/fyre/lifecycle/`).
    PersistedHead,
    /// Tier 3: Application-bundled override supplied by the host application.
    AppBundled,
    /// Tier 4 (lowest): Built-in Ratatui fallback template.
    BuiltIn,
}

/// VML 2.0 §5 4-tier lifecycle template store with per-origin Tier 2 on-disk JSON persistence
/// (`~/.cache/fyre/lifecycle/` or configurable cache dir, ≤128 KiB/origin, max 32 origins LRU,
/// `schemaVersion = 1`).
#[derive(Debug, Clone)]
pub struct FyreLifecycleTemplateStore {
    active_origin: String,
    live_head: BTreeMap<FyreLifecycleTemplateKind, FyreLifecycleTemplate>,
    persisted_by_origin: BTreeMap<String, BTreeMap<FyreLifecycleTemplateKind, FyreLifecycleTemplate>>,
    origin_lru: VecDeque<String>,
    app_bundled: BTreeMap<FyreLifecycleTemplateKind, FyreLifecycleTemplate>,
    built_in: BTreeMap<FyreLifecycleTemplateKind, FyreLifecycleTemplate>,
    cache_dir: Option<PathBuf>,
}

impl Default for FyreLifecycleTemplateStore {
    fn default() -> Self {
        Self::new()
    }
}

impl FyreLifecycleTemplateStore {
    /// Returns the default Tier 2 lifecycle disk cache directory (`~/.cache/fyre/ratatui/lifecycle`).
    #[must_use]
    pub fn default_cache_dir() -> PathBuf {
        if let Ok(explicit) = env::var("FYRE_LIFECYCLE_CACHE_DIR")
            && !explicit.trim().is_empty()
        {
            return PathBuf::from(explicit);
        }
        if let Ok(xdg) = env::var("XDG_CACHE_HOME")
            && !xdg.trim().is_empty()
        {
            return PathBuf::from(xdg).join("fyre").join("ratatui").join("lifecycle");
        }
        if let Ok(home) = env::var("HOME")
            && !home.trim().is_empty()
        {
            return PathBuf::from(home)
                .join(".cache")
                .join("fyre")
                .join("ratatui")
                .join("lifecycle");
        }
        env::temp_dir().join("fyre-ratatui-lifecycle-cache")
    }

    /// Creates a new in-memory lifecycle template store pre-populated with Tier 4 built-ins.
    #[must_use]
    pub fn new() -> Self {
        let mut built_in = BTreeMap::new();
        built_in.insert(
            FyreLifecycleTemplateKind::Launch,
            build_builtin_template(
                FyreLifecycleTemplateKind::Launch,
                FyreLifecyclePresentation::Replace,
                "Launching Fyre...",
                "Initializing Ratatui text/ratatui+vml runtime.",
            ),
        );
        built_in.insert(
            FyreLifecycleTemplateKind::Connecting,
            build_builtin_template(
                FyreLifecycleTemplateKind::Connecting,
                FyreLifecyclePresentation::Overlay,
                "Connecting...",
                "Loading VML document over text/ratatui+vml.",
            ),
        );
        built_in.insert(
            FyreLifecycleTemplateKind::Disconnected,
            build_builtin_template(
                FyreLifecycleTemplateKind::Disconnected,
                FyreLifecyclePresentation::Automatic,
                "Disconnected",
                "The connection is offline. Press 'r' to retry or open a cached route.",
            ),
        );
        built_in.insert(
            FyreLifecycleTemplateKind::Error,
            build_builtin_template(
                FyreLifecycleTemplateKind::Error,
                FyreLifecyclePresentation::Replace,
                "Service Error",
                "Unable to load the requested route. Press 'r' to retry.",
            ),
        );
        built_in.insert(
            FyreLifecycleTemplateKind::NotFound,
            build_builtin_template(
                FyreLifecycleTemplateKind::NotFound,
                FyreLifecyclePresentation::Replace,
                "404 Not Found",
                "The requested VML route could not be found.",
            ),
        );

        Self {
            active_origin: "local".to_owned(),
            live_head: BTreeMap::new(),
            persisted_by_origin: BTreeMap::new(),
            origin_lru: VecDeque::new(),
            app_bundled: BTreeMap::new(),
            built_in,
            cache_dir: None,
        }
    }

    /// Creates a store backed by the default per-origin disk cache (`~/.cache/fyre/lifecycle/`).
    #[must_use]
    pub fn with_default_disk_cache() -> Self {
        Self::with_cache_dir(Self::default_cache_dir())
    }

    /// Creates a store backed by a custom per-origin on-disk JSON cache directory.
    #[must_use]
    pub fn with_cache_dir(dir: impl Into<PathBuf>) -> Self {
        let mut store = Self::new();
        store.set_cache_dir(Some(dir.into()));
        store
    }

    /// Configures or disables on-disk Tier 2 JSON persistence.
    pub fn set_cache_dir(&mut self, dir: Option<PathBuf>) {
        self.cache_dir = dir;
        if self.cache_dir.is_some() {
            let origin = self.active_origin.clone();
            self.load_origin_from_disk(&origin);
        }
    }

    /// Returns the configured Tier 2 cache directory, if disk persistence is enabled.
    #[must_use]
    pub fn cache_dir(&self) -> Option<&Path> {
        self.cache_dir.as_deref()
    }

    /// Returns the currently active origin key used for Tier 2 lookups and writes.
    #[must_use]
    pub fn active_origin(&self) -> &str {
        &self.active_origin
    }

    /// Extracts a canonical origin key from `url` (e.g., `"https://app.fyre.dev:443"` or `"local"`).
    #[must_use]
    pub fn origin_from_url(url: &str) -> String {
        let trimmed = url.trim();
        if let Some((scheme, rest)) = trimmed.split_once("://") {
            let authority = rest.split('/').next().unwrap_or("");
            if !scheme.is_empty() && !authority.is_empty() {
                return format!("{}://{}", scheme.to_ascii_lowercase(), authority.to_ascii_lowercase());
            }
        }
        "local".to_owned()
    }

    /// Switches the active origin, loading any persisted Tier 2 templates from disk if present.
    pub fn set_active_origin(&mut self, origin: impl Into<String>) {
        let norm = origin.into();
        let key = if norm.trim().is_empty() { "local".to_owned() } else { norm };
        self.active_origin.clone_from(&key);
        if !self.persisted_by_origin.contains_key(&key) {
            self.load_origin_from_disk(&key);
        } else {
            self.touch_origin_lru(&key);
        }
    }

    /// Switches the active origin derived from `url`.
    pub fn set_origin_from_url(&mut self, url: &str) {
        self.set_active_origin(Self::origin_from_url(url));
    }

    /// Returns the number of cached origins currently held in the Tier 2 LRU table.
    #[must_use]
    pub fn cached_origin_count(&self) -> usize {
        self.persisted_by_origin.len()
    }

    /// Replaces Tier 1 live `<head>` templates for the active document.
    /// When `persist` is `true`, saves them to Tier 2 for the active origin (and flushes to disk if enabled).
    pub fn set_live_templates(&mut self, templates: Vec<FyreLifecycleTemplate>, persist: bool) {
        self.live_head.clear();
        let origin = self.active_origin.clone();
        let mut persisted_any = false;
        for template in templates {
            if persist {
                self.persisted_by_origin
                    .entry(origin.clone())
                    .or_default()
                    .insert(template.kind, template.clone());
                persisted_any = true;
            }
            self.live_head.insert(template.kind, template);
        }
        if persisted_any {
            self.touch_origin_lru(&origin);
            self.evict_excess_origins();
            self.save_origin_to_disk(&origin);
        }
    }

    /// Clears Tier 1 live `<head>` templates (leaving Tier 2 persisted templates intact).
    pub fn clear_live_templates(&mut self) {
        self.live_head.clear();
    }

    /// Sets or replaces a single Tier 2 persisted `<head>` template for the active origin.
    pub fn set_persisted_template(&mut self, template: FyreLifecycleTemplate) {
        let origin = self.active_origin.clone();
        self.set_persisted_template_for_origin(&origin, template);
    }

    /// Sets or replaces a single Tier 2 persisted `<head>` template for an explicit `origin`.
    pub fn set_persisted_template_for_origin(
        &mut self,
        origin: &str,
        template: FyreLifecycleTemplate,
    ) {
        let key = if origin.trim().is_empty() { "local" } else { origin };
        self.persisted_by_origin
            .entry(key.to_owned())
            .or_default()
            .insert(template.kind, template);
        self.touch_origin_lru(key);
        self.evict_excess_origins();
        self.save_origin_to_disk(key);
    }

    /// Clears all Tier 2 persisted `<head>` templates across memory and configured disk directory.
    pub fn clear_persisted_templates(&mut self) {
        let origins: Vec<String> = self.persisted_by_origin.keys().cloned().collect();
        self.persisted_by_origin.clear();
        self.origin_lru.clear();
        if let Some(ref dir) = self.cache_dir {
            for origin in origins {
                let _ = fs::remove_file(origin_cache_path(dir, &origin));
            }
        }
    }

    /// Flushes all in-memory Tier 2 origin caches to disk when a cache directory is configured.
    pub fn flush_to_disk(&self) {
        if self.cache_dir.is_none() {
            return;
        }
        for origin in self.persisted_by_origin.keys() {
            self.save_origin_to_disk(origin);
        }
    }

    /// Registers a Tier 3 application-bundled lifecycle template.
    pub fn set_app_bundled_template(&mut self, template: FyreLifecycleTemplate) {
        self.app_bundled.insert(template.kind, template);
    }

    /// Removes a Tier 3 application-bundled lifecycle template.
    pub fn remove_app_bundled_template(&mut self, kind: FyreLifecycleTemplateKind) {
        self.app_bundled.remove(&kind);
    }

    /// Resolves the highest-precedence template for `kind` along with the winning tier.
    #[must_use]
    pub fn resolve(
        &self,
        kind: FyreLifecycleTemplateKind,
    ) -> Option<(&FyreLifecycleTemplate, FyreLifecycleTemplateTier)> {
        if let Some(t) = self.live_head.get(&kind) {
            return Some((t, FyreLifecycleTemplateTier::LiveHead));
        }
        if let Some(origin_map) = self.persisted_by_origin.get(&self.active_origin)
            && let Some(t) = origin_map.get(&kind)
        {
            return Some((t, FyreLifecycleTemplateTier::PersistedHead));
        }
        if let Some(t) = self.app_bundled.get(&kind) {
            return Some((t, FyreLifecycleTemplateTier::AppBundled));
        }
        self.built_in.get(&kind).map(|t| (t, FyreLifecycleTemplateTier::BuiltIn))
    }

    /// Resolves only the winning [`FyreLifecycleTemplate`] for `kind`.
    #[must_use]
    pub fn resolve_template(
        &self,
        kind: FyreLifecycleTemplateKind,
    ) -> Option<&FyreLifecycleTemplate> {
        self.resolve(kind).map(|(t, _)| t)
    }

    fn touch_origin_lru(&mut self, origin: &str) {
        self.origin_lru.retain(|o| o != origin);
        self.origin_lru.push_back(origin.to_owned());
    }

    fn evict_excess_origins(&mut self) {
        while self.origin_lru.len() > MAX_LIFECYCLE_CACHED_ORIGINS {
            if let Some(evicted) = self.origin_lru.pop_front() {
                self.persisted_by_origin.remove(&evicted);
                if let Some(ref dir) = self.cache_dir {
                    let _ = fs::remove_file(origin_cache_path(dir, &evicted));
                }
            }
        }
    }

    fn save_origin_to_disk(&self, origin: &str) {
        let Some(ref dir) = self.cache_dir else {
            return;
        };
        let Some(templates) = self.persisted_by_origin.get(origin) else {
            return;
        };
        let mut root_obj = BTreeMap::new();
        root_obj.insert(
            "schemaVersion".to_owned(),
            JsonValue::Number(f64::from(LIFECYCLE_CACHE_SCHEMA_VERSION)),
        );
        root_obj.insert("origin".to_owned(), JsonValue::String(origin.to_owned()));
        let arr: Vec<JsonValue> = templates.values().map(FyreLifecycleTemplate::to_json_value).collect();
        root_obj.insert("templates".to_owned(), JsonValue::Array(arr));

        let payload = JsonValue::Object(root_obj).to_json_string();
        if payload.len() > MAX_LIFECYCLE_CACHE_BYTES_PER_ORIGIN {
            return;
        }
        if fs::create_dir_all(dir).is_err() {
            return;
        }
        let target = origin_cache_path(dir, origin);
        static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = target.with_extension(format!("json.{}.{}.tmp", std::process::id(), seq));
        if fs::write(&tmp, payload.as_bytes()).is_ok()
            && fs::rename(&tmp, &target).is_err()
        {
            let _ = fs::remove_file(&tmp);
        }
    }

    fn load_origin_from_disk(&mut self, origin: &str) {
        let Some(ref dir) = self.cache_dir else {
            return;
        };
        let path = origin_cache_path(dir, origin);
        let Ok(raw) = fs::read_to_string(&path) else {
            return;
        };
        if raw.len() > MAX_LIFECYCLE_CACHE_BYTES_PER_ORIGIN {
            return;
        }
        let Ok(json) = JsonValue::parse(&raw) else {
            return;
        };
        let version = json.get("schemaVersion").and_then(JsonValue::as_u64);
        if version != Some(u64::from(LIFECYCLE_CACHE_SCHEMA_VERSION)) {
            return;
        }
        let Some(items) = json.get("templates").and_then(JsonValue::as_array) else {
            return;
        };
        let mut loaded = BTreeMap::new();
        for item in items {
            if let Some(tpl) = FyreLifecycleTemplate::from_json_value(item) {
                loaded.insert(tpl.kind, tpl);
            }
        }
        if !loaded.is_empty() {
            self.persisted_by_origin.insert(origin.to_owned(), loaded);
            self.touch_origin_lru(origin);
            self.evict_excess_origins();
        }
    }
}

fn origin_cache_path(dir: &Path, origin: &str) -> PathBuf {
    // Deterministic FNV-1a 64-bit hash + sanitized readable prefix (zero external deps).
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in origin.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let slug: String = origin
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
        .take(32)
        .collect();
    dir.join(format!("{slug}_{hash:016x}.json"))
}

fn build_builtin_template(
    kind: FyreLifecycleTemplateKind,
    presentation: FyreLifecyclePresentation,
    title: &str,
    body: &str,
) -> FyreLifecycleTemplate {
    let text_node = FyreSubtreeNode::text(FyreNodeId(3), body);
    let paragraph = FyreSubtreeNode::element(FyreNodeId(2), "Paragraph")
        .with_attr("wrap", "true")
        .with_children(vec![text_node]);
    let block = FyreSubtreeNode::element(FyreNodeId(1), "Block")
        .with_attr("title", title)
        .with_attr("borders", "all")
        .with_attr("data-lifecycle", kind.as_str())
        .with_children(vec![paragraph]);

    FyreLifecycleTemplate { kind, presentation, root: block }
}
