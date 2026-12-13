//! Core Fyre bridge data types for VML 2.0 (`text/ratatui+vml`) and VSS 1.0 (`text/ratatui+vss`).

use std::collections::BTreeMap;
use std::fmt;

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
    /// Boolean toggle / checkbox value.
    Bool(bool),
    /// Numeric slider / gauge / stepper value.
    Number(f64),
    /// Selected item/tab identifier.
    Selection(String),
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
        self.attr("class")
            .into_iter()
            .flat_map(str::split_whitespace)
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
        let children = self
            .children
            .iter()
            .map(|c| c.clone_with_fresh_ids(next_id))
            .collect();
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
}

/// Atomic mutation operation applied to a tab's rendered document tree.
#[derive(Debug, Clone, PartialEq)]
pub enum RenderOp {
    /// Replaces the entire tab root with a new subtree.
    ReplaceRoot {
        /// New root subtree.
        root: FyreSubtreeNode,
    },
    /// Stages or registers a detached node before inserting it into the tree.
    CreateNode {
        /// Newly created node (may itself contain a subtree).
        node: FyreSubtreeNode,
    },
    /// Inserts a previously created node as a child of `parent_id` at `index`.
    InsertChild {
        /// Parent node ID.
        parent_id: FyreNodeId,
        /// Child node ID created via [`RenderOp::CreateNode`].
        child_id: FyreNodeId,
        /// Zero-based insertion index (clamped to parent child count).
        index: usize,
    },
    /// Removes a node and its descendants from the tree.
    RemoveNode {
        /// Target node ID to remove.
        node_id: FyreNodeId,
    },
    /// Sets or updates an exact-case attribute on a node.
    SetAttribute {
        /// Target node ID.
        node_id: FyreNodeId,
        /// Attribute name.
        name: String,
        /// Attribute value.
        value: String,
    },
    /// Removes an attribute from a node.
    RemoveAttribute {
        /// Target node ID.
        node_id: FyreNodeId,
        /// Attribute name.
        name: String,
    },
    /// Replaces the text content of a text node (or sets text on an element).
    SetText {
        /// Target node ID.
        node_id: FyreNodeId,
        /// New text value.
        text: String,
    },
    /// Assigns resolved VSS modifier statements by indexing into [`RenderCommit::style_table`].
    SetInternedStyles {
        /// Target node ID.
        node_id: FyreNodeId,
        /// Indices into [`RenderCommit::style_table`].
        style_indices: Vec<usize>,
    },
    /// Clears all resolved VSS modifier statements from a node.
    ClearStyles {
        /// Target node ID.
        node_id: FyreNodeId,
    },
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
    /// Stable machine-readable diagnostic code (e.g., `"vss.dialect-mismatch"`).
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
}

/// Ordered, atomic batch of [`RenderOp`] mutations emitted for a tab.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderCommit {
    /// Target tab identifier.
    pub tab_id: FyreTabId,
    /// Monotonically increasing revision number for this tab.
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

/// Interactive user input event dispatched from the Ratatui UI layer to a Fyre host.
#[derive(Debug, Clone, PartialEq)]
pub enum FyreInputEvent {
    /// Primary activation (Enter/Space/click) on an interactive element.
    Activate {
        /// Target node ID.
        node_id: FyreNodeId,
    },
    /// Value change emitted by an interactive control (input, toggle, slider, selection).
    EditControl {
        /// Target node ID.
        node_id: FyreNodeId,
        /// Updated control value.
        state: FyreControlState,
    },
    /// Application-defined custom event with key/value payload.
    CustomEvent {
        /// Target node ID.
        node_id: FyreNodeId,
        /// Event name.
        name: String,
        /// Event payload attributes.
        payload: BTreeMap<String, String>,
    },
    /// Keyboard focus changed to `node_id` (or cleared when `None`).
    FocusChanged {
        /// Newly focused node ID, if any.
        node_id: Option<FyreNodeId>,
    },
    /// Vertical scroll offset change on a scrollable container.
    Scroll {
        /// Scroll container node ID.
        node_id: FyreNodeId,
        /// New vertical scroll offset in rows/lines.
        offset_y: i32,
    },
    /// Raw keyboard key press delivered to the focused node or document.
    KeyPress {
        /// Currently focused node ID, if any.
        node_id: Option<FyreNodeId>,
        /// Key identifier (e.g., `"Enter"`, `"Esc"`, `"Tab"`, `"q"`, `"Ctrl+c"`).
        key: String,
    },
}

/// Kind of modal dialog requested by a Fyre host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FyreDialogKind {
    /// Single-button informational alert.
    Alert(String),
    /// Two-button confirmation dialog.
    Confirm(String),
    /// Text-entry prompt with optional initial default value.
    Prompt {
        /// Prompt message shown to the user.
        message: String,
        /// Default text prefilled in the prompt input.
        default_text: String,
    },
}

/// Modal dialog request awaiting a [`FyreDialogResponse`] from the UI layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreDialogRequest {
    /// Unique dialog request identifier.
    pub id: u64,
    /// Tab that requested this dialog.
    pub tab_id: FyreTabId,
    /// Dialog variant and prompt text.
    pub kind: FyreDialogKind,
}

/// User response resolving a [`FyreDialogRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FyreDialogResponse {
    /// User accepted the dialog (carrying entered text for `Prompt`).
    Accepted(Option<String>),
    /// User cancelled or dismissed the dialog.
    Dismissed,
}

/// Navigation lifecycle event emitted by a Fyre host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FyreNavigationEvent {
    /// Navigation to `url` has begun.
    Started {
        /// Target tab identifier.
        tab_id: FyreTabId,
        /// Requested URL or route path.
        url: String,
    },
    /// Navigation completed and committed to session history.
    Committed {
        /// Target tab identifier.
        tab_id: FyreTabId,
        /// Committed URL or route path.
        url: String,
        /// Optional document `<title>` from `<head>`.
        title: Option<String>,
        /// Zero-based active entry index in the tab's history stack.
        entry_index: usize,
        /// Whether navigating backward is available.
        can_go_back: bool,
        /// Whether navigating forward is available.
        can_go_forward: bool,
    },
    /// Navigation failed due to offline state, HTTP error, or parse failure.
    Failed {
        /// Target tab identifier.
        tab_id: FyreTabId,
        /// Failed URL or route path.
        url: String,
        /// Optional HTTP status code (e.g., `404`, `503`).
        status_code: Option<u16>,
        /// Human-readable error message.
        message: String,
    },
}

/// Connection and reachability state for a tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FyreConnectionState {
    /// Currently establishing a connection or loading a document.
    Connecting,
    /// Live document loaded and connected.
    Connected,
    /// Disconnected / offline state.
    Disconnected {
        /// Optional human-readable disconnect reason.
        reason: Option<String>,
    },
    /// Server or navigation error state.
    Error {
        /// Optional HTTP status code.
        status_code: Option<u16>,
        /// Error description.
        message: String,
        /// Failed URL, if known.
        failed_url: Option<String>,
    },
}

/// VML 2.0 §5 lifecycle template kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FyreLifecycleTemplateKind {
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
    /// Lifecycle state this template handles.
    pub kind: FyreLifecycleTemplateKind,
    /// Presentation mode (`Automatic`, `Overlay`, or `Replace`).
    pub presentation: FyreLifecyclePresentation,
    /// Parsed VML subtree to render when active.
    pub root: FyreSubtreeNode,
}

/// Resolution tier in the VML 2.0 §5 4-tier lifecycle template cascade.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FyreLifecycleTemplateTier {
    /// Tier 1 (highest): `<template>` declared in the currently active document's `<head>`.
    LiveHead,
    /// Tier 2: `<template>` persisted from a previously loaded document's `<head>`.
    PersistedHead,
    /// Tier 3: Application-bundled override supplied by the host application.
    AppBundled,
    /// Tier 4 (lowest): Built-in Ratatui fallback template.
    BuiltIn,
}

/// VML 2.0 §5 4-tier lifecycle template store:
/// `Live <head>` > `Persisted <head>` > `App-Bundled` > `Built-in`.
#[derive(Debug, Clone)]
pub struct FyreLifecycleTemplateStore {
    live_head: BTreeMap<FyreLifecycleTemplateKind, FyreLifecycleTemplate>,
    persisted_head: BTreeMap<FyreLifecycleTemplateKind, FyreLifecycleTemplate>,
    app_bundled: BTreeMap<FyreLifecycleTemplateKind, FyreLifecycleTemplate>,
    built_in: BTreeMap<FyreLifecycleTemplateKind, FyreLifecycleTemplate>,
}

impl Default for FyreLifecycleTemplateStore {
    fn default() -> Self {
        Self::new()
    }
}

impl FyreLifecycleTemplateStore {
    /// Creates a new lifecycle template store pre-populated with Tier 4 built-in Ratatui fallbacks.
    #[must_use]
    pub fn new() -> Self {
        let mut built_in = BTreeMap::new();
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
            live_head: BTreeMap::new(),
            persisted_head: BTreeMap::new(),
            app_bundled: BTreeMap::new(),
            built_in,
        }
    }

    /// Replaces the Tier 1 live `<head>` templates for the active document.
    /// When `persist` is `true`, each provided template is also saved into Tier 2 (`PersistedHead`).
    pub fn set_live_templates(&mut self, templates: Vec<FyreLifecycleTemplate>, persist: bool) {
        self.live_head.clear();
        for template in templates {
            if persist {
                self.persisted_head.insert(template.kind, template.clone());
            }
            self.live_head.insert(template.kind, template);
        }
    }

    /// Clears Tier 1 live `<head>` templates (leaving Tier 2 persisted templates intact).
    pub fn clear_live_templates(&mut self) {
        self.live_head.clear();
    }

    /// Sets or replaces a single Tier 2 persisted `<head>` template.
    pub fn set_persisted_template(&mut self, template: FyreLifecycleTemplate) {
        self.persisted_head.insert(template.kind, template);
    }

    /// Clears all Tier 2 persisted `<head>` templates.
    pub fn clear_persisted_templates(&mut self) {
        self.persisted_head.clear();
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
        if let Some(t) = self.persisted_head.get(&kind) {
            return Some((t, FyreLifecycleTemplateTier::PersistedHead));
        }
        if let Some(t) = self.app_bundled.get(&kind) {
            return Some((t, FyreLifecycleTemplateTier::AppBundled));
        }
        self.built_in
            .get(&kind)
            .map(|t| (t, FyreLifecycleTemplateTier::BuiltIn))
    }

    /// Resolves only the winning [`FyreLifecycleTemplate`] for `kind`.
    #[must_use]
    pub fn resolve_template(
        &self,
        kind: FyreLifecycleTemplateKind,
    ) -> Option<&FyreLifecycleTemplate> {
        self.resolve(kind).map(|(t, _)| t)
    }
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

    FyreLifecycleTemplate {
        kind,
        presentation,
        root: block,
    }
}
