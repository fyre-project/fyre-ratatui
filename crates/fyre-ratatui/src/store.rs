//! O(1) reactive DOM store applying atomic [`RenderCommit`] operations for Ratatui rendering.

use std::collections::{BTreeMap, HashMap};

use fyre_bridge::{
    FyreControlState, FyreDiagnostic, FyreInteractionStates, FyreNodeId, FyreNodeKind,
    FyreSubtreeNode, RenderCommit, RenderOp, vml_parser,
};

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
    /// Active interaction/pseudo-class states (`:focus`, `:disabled`, `:checked`, etc.).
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
        self.attr("class")
            .into_iter()
            .flat_map(str::split_whitespace)
    }

    /// Returns `true` if the `class` attribute contains the exact case-sensitive token `cls`.
    #[must_use]
    pub fn has_class(&self, cls: &str) -> bool {
        self.classes().any(|c| c == cls)
    }

    /// Returns `true` if this node is disabled via interaction state or `disabled` attribute.
    #[must_use]
    pub fn is_disabled(&self) -> bool {
        self.interaction_states
            .contains(FyreInteractionStates::DISABLED)
            || self
                .attr("disabled")
                .is_some_and(vml_parser::parse_bool_attr)
    }
}

/// Flat O(1) DOM node store updated exclusively through atomic [`RenderCommit`] batches.
#[derive(Debug, Clone, Default)]
pub struct FyreStore {
    root: Option<FyreNodeId>,
    nodes: HashMap<FyreNodeId, StoredNode>,
    style_table: Vec<String>,
    revision: u64,
    diagnostics: Vec<FyreDiagnostic>,
    render_diagnostics: Vec<FyreDiagnostic>,
}

impl FyreStore {
    /// Creates an empty [`FyreStore`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies an atomic [`RenderCommit`] to this store.
    pub fn apply_commit(&mut self, commit: &RenderCommit) {
        self.revision = commit.revision;
        if !commit.style_table.is_empty() {
            self.style_table.clone_from(&commit.style_table);
        }
        self.diagnostics.clone_from(&commit.diagnostics);

        for op in &commit.ops {
            match op {
                RenderOp::ReplaceRoot { root } => {
                    self.nodes.clear();
                    self.insert_subtree(root, None);
                    self.root = Some(root.id);
                }
                RenderOp::CreateNode { node } => {
                    self.insert_subtree(node, None);
                }
                RenderOp::InsertChild {
                    parent_id,
                    child_id,
                    index,
                } => {
                    self.insert_child(*parent_id, *child_id, *index);
                }
                RenderOp::RemoveNode { node_id } => {
                    self.remove_subtree(*node_id);
                }
                RenderOp::SetAttribute {
                    node_id,
                    name,
                    value,
                } => {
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
                RenderOp::SetInternedStyles {
                    node_id,
                    style_indices,
                } => {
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

    /// Replaces the entire store contents directly from a [`FyreSubtreeNode`] snapshot.
    pub fn load_subtree(&mut self, root: &FyreSubtreeNode) {
        self.nodes.clear();
        self.insert_subtree(root, None);
        self.root = Some(root.id);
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
                // Element received a direct SetText override (e.g., atomic benchmark row update).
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
        let child_ids: Vec<FyreNodeId> = subtree.children.iter().map(|c| c.id).collect();
        let stored = StoredNode {
            id: subtree.id,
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
        self.nodes.insert(subtree.id, stored);

        for child in &subtree.children {
            self.insert_subtree(child, Some(subtree.id));
        }
    }

    fn insert_child(&mut self, parent_id: FyreNodeId, child_id: FyreNodeId, index: usize) {
        if !self.nodes.contains_key(&parent_id) || !self.nodes.contains_key(&child_id) {
            return;
        }
        // Detach child from any previous parent first.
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
    let inferred = vml_parser::infer_interaction_states(&node.attributes, node.control_state.as_ref());
    node.interaction_states = inferred;
    if had_focus && !node.attributes.contains_key("focused") {
        node.interaction_states.insert(FyreInteractionStates::FOCUS);
    }
    if let Some(checked_attr) = node.attributes.get("checked") {
        let checked = vml_parser::parse_bool_attr(checked_attr);
        node.interaction_states
            .set(FyreInteractionStates::CHECKED, checked);
        if matches!(node.control_state, Some(FyreControlState::Bool(_))) {
            node.control_state = Some(FyreControlState::Bool(checked));
        }
    }
    if let Some(val) = node.attributes.get("value") {
        match node.control_state {
            Some(FyreControlState::Text(_)) => {
                node.control_state = Some(FyreControlState::Text(val.clone()));
            }
            Some(FyreControlState::Number(_)) => {
                if let Ok(n) = val.parse::<f64>() {
                    node.control_state = Some(FyreControlState::Number(n));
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
