//! O(1) reactive DOM store applying all 13 atomic [`RenderOp`] mutations, sequence-gap
//! validation (`FYRE-BRIDGE-001`), WAI-ARIA attribute parsing, optimistic `$binding` updates,
//! and memory-pressure shrinking.

use std::collections::{BTreeMap, HashMap};

use fyre_bridge::{
    FyreControlState, FyreDiagnostic, FyreInteractionStates, FyreNodeId, FyreNodeKind,
    FyreScrollAnchor, FyreSubtreeNode, JsonValue, RenderCommit, RenderOp, diag_codes, vml_parser,
};

/// Parsed WAI-ARIA metadata for a [`StoredNode`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FyreAriaAttributes {
    pub role: Option<String>,
    pub label: Option<String>,
    pub hidden: bool,
    pub disabled: bool,
    pub live: Option<String>,
    pub checked: Option<bool>,
    pub expanded: Option<bool>,
    pub selected: Option<bool>,
    pub value_min: Option<f64>,
    pub value_max: Option<f64>,
    pub value_now: Option<f64>,
    pub value_text: Option<String>,
}

/// Pending scroll command issued via [`RenderOp::ScrollTo`] or [`RenderOp::ScrollIntoView`].
#[derive(Debug, Clone, PartialEq)]
pub enum FyrePendingScroll {
    ScrollTo { node_id: FyreNodeId, x: f64, y: f64, animated: bool },
    ScrollIntoView { node_id: FyreNodeId, anchor: FyreScrollAnchor, animated: bool },
}

/// Indexed DOM node stored inside [`FyreStore`] with O(1) lookup by [`FyreNodeId`].
#[derive(Debug, Clone, PartialEq)]
pub struct StoredNode {
    /// Unique identifier for this node within its tab.
    pub id: FyreNodeId,
    /// Structural node kind (`Element`, `Text`, or `Fragment`).
    pub kind: FyreNodeKind,
    /// Exact case-preserved VML element tag name (empty for `Text`/`Fragment`).
    pub tag: String,
    /// Text content (for `Text` nodes, or direct text override on elements).
    pub text: String,
    /// Case-preserved XML attributes.
    pub attributes: BTreeMap<String, String>,
    /// Ordered child node IDs.
    pub children: Vec<FyreNodeId>,
    /// Parent node ID (`None` for the root or detached nodes).
    pub parent: Option<FyreNodeId>,
    /// Raw inline `style="..."` attribute value if present.
    pub inline_style: Option<String>,
    /// Resolved, cascade-ordered VSS modifier statements.
    pub resolved_styles: Vec<String>,
    /// Live interactive control state, if applicable.
    pub control_state: Option<FyreControlState>,
    /// Active interaction/pseudo-class states (`:focus`, `:disabled`, `:checked`, `:hover`, etc.).
    pub interaction_states: FyreInteractionStates,
}

impl StoredNode {
    /// Returns the value of attribute `name`, if present.
    #[must_use]
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attributes.get(name).map(String::as_str)
    }

    /// Returns the `id` XML attribute value, if present.
    #[must_use]
    pub fn id_attr(&self) -> Option<&str> {
        self.attr("id")
    }

    /// Iterates over whitespace-separated class tokens in the `class` attribute.
    pub fn classes(&self) -> impl Iterator<Item = &str> {
        self.attr("class").into_iter().flat_map(str::split_whitespace)
    }

    /// Returns `true` if the `class` attribute contains the exact case-sensitive token `cls`.
    #[must_use]
    pub fn has_class(&self, cls: &str) -> bool {
        self.classes().any(|c| c == cls)
    }

    /// Parses WAI-ARIA attributes (`role`, `aria-label`, `aria-hidden`, `aria-disabled`,
    /// `aria-live`, `aria-checked`, `aria-expanded`, `aria-selected`, `aria-valuemin/max/now/valuetext`).
    #[must_use]
    pub fn aria_attributes(&self) -> FyreAriaAttributes {
        let opt_bool = |k: &str| self.attr(k).map(vml_parser::parse_bool_attr);
        let opt_f64 = |k: &str| {
            self.attr(k)
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|v| v.is_finite())
        };
        FyreAriaAttributes {
            role: self.attr("role").map(str::to_owned),
            label: self.attr("aria-label").map(str::to_owned),
            hidden: opt_bool("aria-hidden").unwrap_or(false),
            disabled: opt_bool("aria-disabled").unwrap_or(false),
            live: self.attr("aria-live").map(|s| s.trim().to_ascii_lowercase()),
            checked: opt_bool("aria-checked"),
            expanded: opt_bool("aria-expanded"),
            selected: opt_bool("aria-selected"),
            value_min: opt_f64("aria-valuemin"),
            value_max: opt_f64("aria-valuemax"),
            value_now: opt_f64("aria-valuenow"),
            value_text: self.attr("aria-valuetext").map(str::to_owned),
        }
    }

    /// Returns `true` if this node is disabled via interaction state, `disabled`, or `aria-disabled`.
    #[must_use]
    pub fn is_disabled(&self) -> bool {
        self.interaction_states.contains(FyreInteractionStates::DISABLED)
            || self.attr("disabled").is_some_and(vml_parser::parse_bool_attr)
            || self.attr("aria-disabled").is_some_and(vml_parser::parse_bool_attr)
    }

    /// Returns `true` if this node has `aria-hidden="true"`.
    #[must_use]
    pub fn is_aria_hidden(&self) -> bool {
        self.attr("aria-hidden").is_some_and(vml_parser::parse_bool_attr)
    }

    /// Returns the declared `$binding` / `bind-*` attribute value (e.g., `$value`, `bind-value`).
    #[must_use]
    pub fn binding_attr(&self, base_name: &str) -> Option<&str> {
        let dollar_key = format!("${base_name}");
        let bind_key = format!("bind-{base_name}");
        self.attr(&dollar_key)
            .or_else(|| self.attr(&bind_key))
            .or_else(|| self.attr(base_name).filter(|v| v.starts_with('$')))
    }
}

/// Flat O(1) DOM node store updated exclusively through atomic [`RenderCommit`] batches.
#[derive(Debug, Clone, Default)]
pub struct FyreStore {
    root: Option<FyreNodeId>,
    nodes: HashMap<FyreNodeId, StoredNode>,
    style_table: Vec<String>,
    revision: u64,
    last_sequence: Option<u64>,
    needs_resync: bool,
    focused_node_from_commit: Option<Option<FyreNodeId>>,
    pending_scrolls: Vec<FyrePendingScroll>,
    diagnostics: Vec<FyreDiagnostic>,
    render_diagnostics: Vec<FyreDiagnostic>,
}

impl FyreStore {
    /// Creates an empty [`FyreStore`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies an atomic [`RenderCommit`] to this store, validating sequence continuity
    /// (`FYRE-BRIDGE-001` on gaps/wraps) and executing all 13 [`RenderOp`]s.
    pub fn apply_commit(&mut self, commit: &RenderCommit) {
        let is_reset = commit
            .ops
            .iter()
            .any(|op| matches!(op, RenderOp::ReplaceRoot { .. }));

        self.diagnostics.clone_from(&commit.diagnostics);

        // Sequence-gap / wrap detection (`FYRE-BRIDGE-001` -> `request_resync`).
        if let Some(prev) = self.last_sequence
            && !is_reset
            && commit.revision != prev.wrapping_add(1)
        {
            self.needs_resync = true;
            self.diagnostics.push(FyreDiagnostic::warning(
                diag_codes::BRIDGE_SEQUENCE_GAP,
                format!(
                    "RenderCommit sequence gap/wrap detected on {}: expected {}, got {} (requesting resync).",
                    commit.tab_id,
                    prev.wrapping_add(1),
                    commit.revision
                ),
            ));
        } else if is_reset {
            self.needs_resync = false;
        }

        self.last_sequence = Some(commit.revision);
        self.revision = commit.revision;
        if !commit.style_table.is_empty() {
            self.style_table.clone_from(&commit.style_table);
        }

        for op in &commit.ops {
            match op {
                RenderOp::ReplaceRoot { root } => {
                    self.nodes.clear();
                    self.pending_scrolls.clear();
                    self.insert_subtree(root, None);
                    self.root = Some(root.id);
                }
                RenderOp::CreateNode { node } => {
                    self.insert_subtree(node, None);
                }
                RenderOp::InsertChild { parent_id, child_id, index } => {
                    self.insert_child(*parent_id, *child_id, *index);
                }
                RenderOp::RemoveNode { node_id } => {
                    self.remove_subtree(*node_id);
                }
                RenderOp::SetAttribute { node_id, name, value } => {
                    if let Some(node) = self.nodes.get_mut(node_id) {
                        node.attributes.insert(name.clone(), value.clone());
                        if name == "style" {
                            node.inline_style = Some(value.clone());
                        }
                        sync_stored_node_state(node);
                    }
                }
                RenderOp::RemoveAttribute { node_id, name } => {
                    if let Some(node) = self.nodes.get_mut(node_id) {
                        node.attributes.remove(name);
                        if name == "style" {
                            node.inline_style = None;
                        }
                        sync_stored_node_state(node);
                    }
                }
                RenderOp::SetText { node_id, text } => {
                    if let Some(node) = self.nodes.get_mut(node_id) {
                        node.text.clone_from(text);
                    }
                }
                RenderOp::SetControlState { node_id, state } => {
                    if let Some(node) = self.nodes.get_mut(node_id) {
                        node.control_state = Some(state.clone());
                        match state {
                            FyreControlState::Bool(b) => {
                                node.interaction_states.set(FyreInteractionStates::CHECKED, *b);
                            }
                            FyreControlState::Text(s)
                            | FyreControlState::TextWithSelection { value: s, .. } => {
                                node.attributes.insert("value".to_owned(), s.clone());
                            }
                            FyreControlState::Number(n)
                            | FyreControlState::NumberWithBounds { value: n, .. } => {
                                node.attributes.insert("value".to_owned(), n.to_string());
                            }
                            FyreControlState::Selection(sel) => {
                                node.attributes.insert("selected".to_owned(), sel.clone());
                            }
                        }
                    }
                }
                RenderOp::SetFocus { node_id } => {
                    for n in self.nodes.values_mut() {
                        n.interaction_states.remove(FyreInteractionStates::FOCUS);
                    }
                    if let Some(target_id) = node_id
                        && let Some(target) = self.nodes.get_mut(target_id)
                    {
                        target.interaction_states.insert(FyreInteractionStates::FOCUS);
                    }
                    self.focused_node_from_commit = Some(*node_id);
                }
                RenderOp::SetInteractionStates { node_id, states } => {
                    if let Some(node) = self.nodes.get_mut(node_id) {
                        node.interaction_states = *states;
                    }
                }
                RenderOp::ScrollTo { node_id, x, y, animated } => {
                    self.pending_scrolls.push(FyrePendingScroll::ScrollTo {
                        node_id: *node_id,
                        x: *x,
                        y: *y,
                        animated: *animated,
                    });
                }
                RenderOp::ScrollIntoView { node_id, anchor, animated } => {
                    self.pending_scrolls.push(FyrePendingScroll::ScrollIntoView {
                        node_id: *node_id,
                        anchor: *anchor,
                        animated: *animated,
                    });
                }
                RenderOp::SetInternedStyles { node_id, style_indices } => {
                    if let Some(node) = self.nodes.get_mut(node_id) {
                        node.resolved_styles = commit
                            .resolve_styles(style_indices)
                            .into_iter()
                            .map(str::to_owned)
                            .collect();
                    }
                }
                RenderOp::ClearStyles { node_id } => {
                    if let Some(node) = self.nodes.get_mut(node_id) {
                        node.resolved_styles.clear();
                    }
                }
            }
        }
    }

    /// Consumes and returns whether a commit sequence gap triggered a resync request.
    pub fn take_needs_resync(&mut self) -> bool {
        let v = self.needs_resync;
        self.needs_resync = false;
        v
    }

    /// Returns whether a sequence gap/wrap was detected on the latest commit.
    #[must_use]
    pub const fn needs_resync(&self) -> bool {
        self.needs_resync
    }

    /// Consumes a programmatic focus change emitted by [`RenderOp::SetFocus`], if any.
    pub fn take_commit_focus(&mut self) -> Option<Option<FyreNodeId>> {
        self.focused_node_from_commit.take()
    }

    /// Drains pending [`RenderOp::ScrollTo`] / [`RenderOp::ScrollIntoView`] commands.
    pub fn drain_pending_scrolls(&mut self) -> Vec<FyrePendingScroll> {
        std::mem::take(&mut self.pending_scrolls)
    }

    /// Applies an optimistic local `$binding` attribute mutation before the host round-trip.
    pub fn apply_local_attribute_mutation(
        &mut self,
        node_id: FyreNodeId,
        name: &str,
        value: Option<&str>,
    ) -> bool {
        let Some(node) = self.nodes.get_mut(&node_id) else {
            return false;
        };
        let canonical = name
            .strip_prefix('$')
            .or_else(|| name.strip_prefix("bind-"))
            .unwrap_or(name);
        if let Some(v) = value {
            node.attributes.insert(canonical.to_owned(), v.to_owned());
            if canonical == "style" {
                node.inline_style = Some(v.to_owned());
            }
        } else {
            node.attributes.remove(canonical);
            if canonical == "style" {
                node.inline_style = None;
            }
        }
        sync_stored_node_state(node);
        true
    }

    /// Shrinks internal hash map & buffer capacity when memory pressure occurs.
    pub fn shrink_if_needed(&mut self) {
        if self.nodes.capacity() > self.nodes.len().saturating_mul(2).saturating_add(16) {
            self.nodes.shrink_to_fit();
        }
        if self.style_table.capacity() > self.style_table.len().saturating_mul(2).saturating_add(16)
        {
            self.style_table.shrink_to_fit();
        }
        if self.pending_scrolls.capacity() > 16 && self.pending_scrolls.is_empty() {
            self.pending_scrolls.shrink_to_fit();
        }
    }

    /// Serializes the current DOM tree to compact JSON for DevTools (`DOM.getDocument`).
    #[must_use]
    pub fn to_dom_json(&self) -> String {
        let Some(root_id) = self.root else {
            return "{\"root\":null}".to_owned();
        };
        let mut root_map = BTreeMap::new();
        #[allow(clippy::cast_precision_loss)]
        root_map.insert("revision".to_owned(), JsonValue::Number(self.revision as f64));
        #[allow(clippy::cast_precision_loss)]
        root_map.insert("nodeCount".to_owned(), JsonValue::Number(self.nodes.len() as f64));
        root_map.insert("root".to_owned(), self.node_to_json(root_id, 0));
        JsonValue::Object(root_map).to_json_string()
    }

    fn node_to_json(&self, id: FyreNodeId, depth: usize) -> JsonValue {
        if depth > 128 {
            return JsonValue::Null;
        }
        let Some(node) = self.nodes.get(&id) else {
            return JsonValue::Null;
        };
        let mut m = BTreeMap::new();
        #[allow(clippy::cast_precision_loss)]
        m.insert("id".to_owned(), JsonValue::Number(node.id.0 as f64));
        m.insert("tag".to_owned(), JsonValue::String(node.tag.clone()));
        if !node.text.is_empty() {
            m.insert("text".to_owned(), JsonValue::String(node.text.clone()));
        }
        if !node.attributes.is_empty() {
            let attrs = node
                .attributes
                .iter()
                .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
                .collect();
            m.insert("attributes".to_owned(), JsonValue::Object(attrs));
        }
        if !node.children.is_empty() {
            let kids = node
                .children
                .iter()
                .map(|&cid| self.node_to_json(cid, depth + 1))
                .collect();
            m.insert("children".to_owned(), JsonValue::Array(kids));
        }
        JsonValue::Object(m)
    }

    /// Replaces the entire store contents directly from a [`FyreSubtreeNode`] snapshot.
    pub fn load_subtree(&mut self, root: &FyreSubtreeNode) {
        self.load_subtree_with_id_offset(root, 0);
    }

    /// Replaces the store contents from `root`, offsetting every node ID by `id_offset` so
    /// overlay templates (e.g. VML §5 lifecycle overlays) never collide with main DOM node IDs.
    pub fn load_subtree_with_id_offset(&mut self, root: &FyreSubtreeNode, id_offset: u64) {
        self.nodes.clear();
        self.insert_subtree_offset(root, None, id_offset);
        self.root = Some(FyreNodeId(root.id.0.wrapping_add(id_offset)));
    }

    /// Returns the root node ID, if a document is loaded.
    #[must_use]
    pub const fn root_id(&self) -> Option<FyreNodeId> {
        self.root
    }

    /// Returns a reference to the root [`StoredNode`], if present.
    #[must_use]
    pub fn root_node(&self) -> Option<&StoredNode> {
        self.root.and_then(|id| self.nodes.get(&id))
    }

    /// O(1) node lookup by [`FyreNodeId`].
    #[must_use]
    pub fn node(&self, id: FyreNodeId) -> Option<&StoredNode> {
        self.nodes.get(&id)
    }

    /// O(1) mutable node lookup by [`FyreNodeId`].
    pub fn node_mut(&mut self, id: FyreNodeId) -> Option<&mut StoredNode> {
        self.nodes.get_mut(&id)
    }

    /// Returns a reference to the full O(1) node map.
    #[must_use]
    pub const fn nodes(&self) -> &HashMap<FyreNodeId, StoredNode> {
        &self.nodes
    }

    /// Returns the current number of stored nodes.
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Returns the latest committed revision number.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Returns the most recently received interned style table.
    #[must_use]
    pub fn style_table(&self) -> &[String] {
        &self.style_table
    }

    /// Returns commit-level diagnostics (VML parse, VSS cascade, host warnings).
    #[must_use]
    pub fn diagnostics(&self) -> &[FyreDiagnostic] {
        &self.diagnostics
    }

    /// Appends a diagnostic directly to commit/runtime diagnostics (e.g., `FYRE-EVT-001`).
    pub fn push_diagnostic(&mut self, diag: FyreDiagnostic) {
        self.diagnostics.push(diag);
    }

    /// Returns renderer-level non-fatal diagnostics (unknown tags, invalid modifiers).
    #[must_use]
    pub fn render_diagnostics(&self) -> &[FyreDiagnostic] {
        &self.render_diagnostics
    }

    /// Replaces the renderer-level diagnostics collected during the latest frame pass.
    pub fn set_render_diagnostics(&mut self, diagnostics: Vec<FyreDiagnostic>) {
        self.render_diagnostics = diagnostics;
    }

    /// Returns combined commit and render diagnostics.
    #[must_use]
    pub fn all_diagnostics(&self) -> Vec<FyreDiagnostic> {
        let mut all = Vec::with_capacity(self.diagnostics.len() + self.render_diagnostics.len());
        all.extend(self.diagnostics.iter().cloned());
        all.extend(self.render_diagnostics.iter().cloned());
        all
    }

    /// Finds the first element node matching XML attribute `id == attr_id` in tree order.
    #[must_use]
    pub fn find_by_attr_id(&self, attr_id: &str) -> Option<&StoredNode> {
        let root_id = self.root?;
        let mut stack = vec![root_id];
        while let Some(id) = stack.pop() {
            let Some(node) = self.nodes.get(&id) else {
                continue;
            };
            if node.kind == FyreNodeKind::Element && node.id_attr() == Some(attr_id) {
                return Some(node);
            }
            for &child_id in node.children.iter().rev() {
                stack.push(child_id);
            }
        }
        None
    }

    /// Collects concatenated descendant text content for `node_id` in document order.
    #[must_use]
    pub fn text_content(&self, node_id: FyreNodeId) -> String {
        let mut out = String::new();
        let mut stack = vec![node_id];
        while let Some(id) = stack.pop() {
            let Some(node) = self.nodes.get(&id) else {
                continue;
            };
            if node.kind == FyreNodeKind::Text {
                out.push_str(&node.text);
            } else if !node.text.is_empty() {
                out.push_str(&node.text);
                continue;
            }
            for &child_id in node.children.iter().rev() {
                stack.push(child_id);
            }
        }
        out
    }

    fn insert_subtree(&mut self, subtree: &FyreSubtreeNode, parent: Option<FyreNodeId>) {
        self.insert_subtree_offset(subtree, parent, 0);
    }

    fn insert_subtree_offset(
        &mut self,
        subtree: &FyreSubtreeNode,
        parent: Option<FyreNodeId>,
        id_offset: u64,
    ) {
        let mapped_id = FyreNodeId(subtree.id.0.wrapping_add(id_offset));
        let child_ids: Vec<FyreNodeId> = subtree
            .children
            .iter()
            .map(|c| FyreNodeId(c.id.0.wrapping_add(id_offset)))
            .collect();
        let stored = StoredNode {
            id: mapped_id,
            kind: subtree.kind,
            tag: subtree.tag.clone(),
            text: subtree.text.clone(),
            attributes: subtree.attributes.clone(),
            children: child_ids,
            parent,
            inline_style: subtree.inline_style.clone(),
            resolved_styles: subtree.resolved_styles.clone(),
            control_state: subtree.control_state.clone(),
            interaction_states: subtree.interaction_states,
        };
        self.nodes.insert(mapped_id, stored);

        for child in &subtree.children {
            self.insert_subtree_offset(child, Some(mapped_id), id_offset);
        }
    }

    fn insert_child(&mut self, parent_id: FyreNodeId, child_id: FyreNodeId, index: usize) {
        if !self.nodes.contains_key(&parent_id) || !self.nodes.contains_key(&child_id) {
            return;
        }
        if let Some(old_parent_id) = self.nodes.get(&child_id).and_then(|n| n.parent)
            && let Some(old_parent) = self.nodes.get_mut(&old_parent_id)
        {
            old_parent.children.retain(|&id| id != child_id);
        }
        if let Some(child) = self.nodes.get_mut(&child_id) {
            child.parent = Some(parent_id);
        }
        if let Some(parent) = self.nodes.get_mut(&parent_id) {
            parent.children.retain(|&id| id != child_id);
            let clamped = index.min(parent.children.len());
            parent.children.insert(clamped, child_id);
        }
    }

    fn remove_subtree(&mut self, node_id: FyreNodeId) {
        if self.root == Some(node_id) {
            self.root = None;
        }
        if let Some(parent_id) = self.nodes.get(&node_id).and_then(|n| n.parent)
            && let Some(parent) = self.nodes.get_mut(&parent_id)
        {
            parent.children.retain(|&id| id != node_id);
        }
        let mut stack = vec![node_id];
        while let Some(id) = stack.pop() {
            if let Some(removed) = self.nodes.remove(&id) {
                for child_id in removed.children {
                    stack.push(child_id);
                }
            }
        }
    }
}

fn sync_stored_node_state(node: &mut StoredNode) {
    if node.kind != FyreNodeKind::Element {
        return;
    }
    let had_focus = node.interaction_states.contains(FyreInteractionStates::FOCUS);
    let had_hover = node.interaction_states.contains(FyreInteractionStates::HOVER);
    let inferred = vml_parser::infer_interaction_states(&node.attributes, node.control_state.as_ref());
    node.interaction_states = inferred;
    if had_focus && !node.attributes.contains_key("focused") {
        node.interaction_states.insert(FyreInteractionStates::FOCUS);
    }
    if had_hover && !node.attributes.contains_key("hover") {
        node.interaction_states.insert(FyreInteractionStates::HOVER);
    }
    if let Some(checked_attr) = node.attributes.get("checked") {
        let checked = vml_parser::parse_bool_attr(checked_attr);
        node.interaction_states.set(FyreInteractionStates::CHECKED, checked);
        if matches!(node.control_state, Some(FyreControlState::Bool(_))) {
            node.control_state = Some(FyreControlState::Bool(checked));
        }
    }
    if let Some(val) = node.attributes.get("value") {
        match node.control_state {
            Some(FyreControlState::Text(_)) => {
                node.control_state = Some(FyreControlState::Text(val.clone()));
            }
            Some(FyreControlState::TextWithSelection { selection_start, selection_end, .. }) => {
                node.control_state = Some(FyreControlState::TextWithSelection {
                    value: val.clone(),
                    selection_start,
                    selection_end,
                });
            }
            Some(FyreControlState::Number(_)) => {
                if let Ok(n) = val.parse::<f64>()
                    && n.is_finite()
                {
                    node.control_state = Some(FyreControlState::Number(n));
                }
            }
            Some(FyreControlState::NumberWithBounds { min, max, step, .. }) => {
                if let Ok(n) = val.parse::<f64>()
                    && n.is_finite()
                {
                    node.control_state = Some(FyreControlState::NumberWithBounds {
                        value: n,
                        min,
                        max,
                        step,
                    });
                }
            }
            _ => {}
        }
    }
    if let Some(sel) = node.attributes.get("selected")
        && matches!(node.control_state, Some(FyreControlState::Selection(_)))
    {
        node.control_state = Some(FyreControlState::Selection(sel.clone()));
    }
}
