//! Hardened transactional O(1) reactive DOM store backed by [`fyre_bridge::NodeStore`],
//! enforcing `SPEC.md` §4.4 commit sequencing (`u64::MAX -> 1` wraparound, zero-sequence
//! rejection, duplicate suppression, gap detection), atomic batch rollback, ancestor cycle &
//! live-ID collision rejection, WAI-ARIA parsing, strict unidirectional control state, and
//! memory-pressure shrinking.

use std::collections::{BTreeMap, HashMap};

use fyre_bridge::{
    CommitDelta, CommitOutcome, FyreControlState, FyreDiagnostic, FyreInteractionStates, FyreNode,
    FyreNodeId, FyreNodeKind, FyreScrollAnchor, FyreSubtreeNode, JsonValue, NodeStore,
    RenderCommit, ScrollCommand, vml_parser,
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

/// Pending scroll command issued via [`fyre_bridge::RenderOp::ScrollTo`] or
/// [`fyre_bridge::RenderOp::ScrollIntoView`].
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
    /// Case-preserved XML attributes (strictly server-owned — NEVER mutated locally by controls).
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
    /// Latest server-acknowledged `edit_revision` for unidirectional control reconciliation.
    pub acknowledged_edit_revision: u64,
}

impl StoredNode {
    fn from_fyre_node(src: &FyreNode) -> Self {
        let mut node = Self {
            id: src.id,
            kind: src.kind,
            tag: src.tag.clone(),
            text: src.text.clone(),
            attributes: src.attributes.clone(),
            children: src.child_ids.clone(),
            parent: src.parent_id,
            inline_style: src.inline_style.clone(),
            resolved_styles: src.resolved_styles.clone(),
            control_state: src.control_state.clone(),
            interaction_states: src.interaction_states,
            acknowledged_edit_revision: src.acknowledged_edit_revision,
        };
        if let Some(FyreControlState::Checked(b)) = node.control_state {
            node.interaction_states.set(FyreInteractionStates::CHECKED, b);
        }
        node
    }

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
}

/// Flat O(1) DOM node store backed by [`fyre_bridge::NodeStore`] and updated exclusively through
/// atomic, sequence-validated [`RenderCommit`] batches.
#[derive(Debug, Clone, Default)]
pub struct FyreStore {
    inner: NodeStore,
    root: Option<FyreNodeId>,
    nodes: HashMap<FyreNodeId, StoredNode>,
    style_table: Vec<String>,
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

    /// Explicitly seeds `last_applied_sequence` (e.g., for `u64::MAX -> 1` wraparound tests
    /// or snapshot hydration).
    pub fn set_last_applied_sequence(&mut self, seq: u64) {
        self.inner.set_last_applied_sequence(seq);
    }

    /// Returns the last accepted non-zero commit sequence (`0` before first commit).
    #[must_use]
    pub const fn last_applied_sequence(&self) -> u64 {
        self.inner.last_applied_sequence()
    }

    /// Applies an atomic [`RenderCommit`] with strict sequence validation (`0` rejected,
    /// `u64::MAX -> 1` wraparound accepted, duplicates ignored, gaps rejected without mutation)
    /// and full atomic batch rollback on any failing op (live-ID collision, cycle, etc.).
    pub fn apply_commit(&mut self, commit: &RenderCommit) -> CommitOutcome {
        let outcome = self.inner.apply_commit(commit);
        self.reconcile_outcome(commit, outcome)
    }

    /// Applies a host resync snapshot commit (`ResetDocument`) with any non-zero sequence,
    /// recovering from a prior sequence gap (`needs_resync == true`).
    pub fn apply_resync_commit(&mut self, commit: &RenderCommit) -> CommitOutcome {
        let outcome = self.inner.apply_resync_commit(commit);
        self.reconcile_outcome(commit, outcome)
    }

    fn reconcile_outcome(&mut self, commit: &RenderCommit, outcome: CommitOutcome) -> CommitOutcome {
        match &outcome {
            CommitOutcome::Applied(delta) => {
                self.diagnostics.clone_from(&commit.diagnostics);
                self.diagnostics.extend(delta.diagnostics.iter().cloned());
                self.needs_resync = false;
                if !commit.style_table.is_empty() {
                    self.style_table.clone_from(&commit.style_table);
                }
                self.sync_from_delta(delta);
            }
            CommitOutcome::IgnoredDuplicate { .. } => {
                // Idempotent no-op: do not touch tree, diagnostics, or last_applied_sequence.
            }
            CommitOutcome::Rejected { needs_resync, diagnostic, .. } => {
                self.needs_resync = *needs_resync;
                self.diagnostics.push(diagnostic.clone());
            }
        }
        outcome
    }

    fn sync_from_delta(&mut self, delta: &CommitDelta) {
        self.root = self.inner.root_id();
        if delta.document_reset {
            self.nodes.clear();
            self.pending_scrolls.clear();
            for &id in &delta.inserted_ids {
                if let Some(n) = self.inner.get(id) {
                    self.nodes.insert(id, StoredNode::from_fyre_node(n));
                }
            }
        } else {
            for &id in &delta.removed_ids {
                self.nodes.remove(&id);
            }
            for &id in &delta.inserted_ids {
                if let Some(n) = self.inner.get(id) {
                    let parent_id = n.parent_id;
                    self.nodes.insert(id, StoredNode::from_fyre_node(n));
                    if let Some(pid) = parent_id
                        && let Some(p) = self.inner.get(pid)
                    {
                        self.nodes.insert(pid, StoredNode::from_fyre_node(p));
                    }
                }
            }
        }

        // Refresh mutated nodes (and any parents whose children shrunk on RemoveNode).
        for &id in &delta.mutated_ids {
            if let Some(n) = self.inner.get(id) {
                let mut stored = StoredNode::from_fyre_node(n);
                // Keep locally active focus/hover flags synchronized when attribute mutations arrive.
                if let Some(prev) = self.nodes.get(&id) {
                    let had_focus = prev.interaction_states.contains(FyreInteractionStates::FOCUS);
                    let had_hover = prev.interaction_states.contains(FyreInteractionStates::HOVER);
                    let inferred = vml_parser::infer_interaction_states(
                        &stored.attributes,
                        stored.control_state.as_ref(),
                    );
                    stored.interaction_states.insert(inferred);
                    if had_focus && !stored.attributes.contains_key("focused") {
                        stored.interaction_states.insert(FyreInteractionStates::FOCUS);
                    }
                    if had_hover && !stored.attributes.contains_key("hover") {
                        stored.interaction_states.insert(FyreInteractionStates::HOVER);
                    }
                }
                self.nodes.insert(id, stored);
            }
        }

        // Ensure parents of removed nodes have up-to-date `children` slices.
        if !delta.removed_ids.is_empty() && !delta.document_reset {
            for (id, node) in &mut self.nodes {
                if let Some(src) = self.inner.get(*id)
                    && node.children != src.child_ids
                {
                    node.children.clone_from(&src.child_ids);
                }
            }
        }

        if let Some(new_focus) = delta.focus_changed {
            for n in self.nodes.values_mut() {
                n.interaction_states.remove(FyreInteractionStates::FOCUS);
            }
            if let Some(target_id) = new_focus
                && let Some(target) = self.nodes.get_mut(&target_id)
            {
                target.interaction_states.insert(FyreInteractionStates::FOCUS);
            }
            self.focused_node_from_commit = Some(new_focus);
        }

        for cmd in &delta.scroll_commands {
            match *cmd {
                ScrollCommand::ScrollTo { node_id, x, y, animated } => {
                    self.pending_scrolls.push(FyrePendingScroll::ScrollTo {
                        node_id,
                        x,
                        y,
                        animated,
                    });
                }
                ScrollCommand::ScrollIntoView { node_id, anchor, animated } => {
                    self.pending_scrolls.push(FyrePendingScroll::ScrollIntoView {
                        node_id,
                        anchor,
                        animated,
                    });
                }
            }
        }
    }

    /// Consumes and returns whether a commit sequence gap or rollback triggered a resync request.
    pub fn take_needs_resync(&mut self) -> bool {
        let v = self.needs_resync;
        self.needs_resync = false;
        v
    }

    /// Returns whether a sequence gap/rollback triggered a resync request on the latest commit.
    #[must_use]
    pub const fn needs_resync(&self) -> bool {
        self.needs_resync
    }

    /// Consumes a programmatic focus change emitted by [`fyre_bridge::RenderOp::SetFocus`], if any.
    pub fn take_commit_focus(&mut self) -> Option<Option<FyreNodeId>> {
        self.focused_node_from_commit.take()
    }

    /// Drains pending [`fyre_bridge::RenderOp::ScrollTo`] / `ScrollIntoView` commands.
    pub fn drain_pending_scrolls(&mut self) -> Vec<FyrePendingScroll> {
        std::mem::take(&mut self.pending_scrolls)
    }

    /// Shrinks internal hash map & buffer capacity when memory pressure occurs.
    pub fn shrink_if_needed(&mut self) {
        self.inner.shrink_if_needed();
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

    /// Serializes the current DOM tree iteratively to compact JSON for DevTools (`DOM.getDocument`).
    /// Safe at 2,000+ tree nesting depth (zero recursion).
    #[must_use]
    pub fn to_dom_json(&self) -> String {
        let Some(root_id) = self.root else {
            return "{\"root\":null}".to_owned();
        };
        let mut root_map = BTreeMap::new();
        #[allow(clippy::cast_precision_loss)]
        root_map.insert("revision".to_owned(), JsonValue::Number(self.revision() as f64));
        #[allow(clippy::cast_precision_loss)]
        root_map.insert("nodeCount".to_owned(), JsonValue::Number(self.nodes.len() as f64));
        root_map.insert("root".to_owned(), self.node_to_json_iterative(root_id));
        JsonValue::Object(root_map).to_json_string()
    }

    fn node_to_json_iterative(&self, root_id: FyreNodeId) -> JsonValue {
        enum Task {
            Visit(FyreNodeId, usize),
            Build(FyreNodeId, usize),
        }
        const MAX_JSON_DEPTH: usize = 256;
        let mut stack = vec![Task::Visit(root_id, 0)];
        let mut built: Vec<JsonValue> = Vec::new();

        while let Some(task) = stack.pop() {
            match task {
                Task::Visit(id, depth) => {
                    let Some(node) = self.nodes.get(&id) else {
                        built.push(JsonValue::Null);
                        continue;
                    };
                    if depth >= MAX_JSON_DEPTH {
                        built.push(JsonValue::Null);
                        continue;
                    }
                    stack.push(Task::Build(id, node.children.len()));
                    for &cid in node.children.iter().rev() {
                        stack.push(Task::Visit(cid, depth + 1));
                    }
                }
                Task::Build(id, child_count) => {
                    let kids = built.split_off(built.len().saturating_sub(child_count));
                    let Some(node) = self.nodes.get(&id) else {
                        built.push(JsonValue::Null);
                        continue;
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
                    if !kids.is_empty() {
                        m.insert("children".to_owned(), JsonValue::Array(kids));
                    }
                    built.push(JsonValue::Object(m));
                }
            }
        }
        built.pop().unwrap_or(JsonValue::Null)
    }

    /// Replaces the entire store contents directly from a [`FyreSubtreeNode`] snapshot.
    pub fn load_subtree(&mut self, root: &FyreSubtreeNode) {
        self.load_subtree_with_id_offset(root, 0);
    }

    /// Replaces the store contents iteratively from `root`, offsetting every node ID by `id_offset`
    /// so overlay templates (e.g. VML §5 lifecycle overlays) never collide with main DOM node IDs.
    pub fn load_subtree_with_id_offset(&mut self, root: &FyreSubtreeNode, id_offset: u64) {
        self.nodes.clear();
        let mut stack: Vec<(&FyreSubtreeNode, Option<FyreNodeId>)> = vec![(root, None)];
        while let Some((subtree, parent)) = stack.pop() {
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
                acknowledged_edit_revision: 0,
            };
            self.nodes.insert(mapped_id, stored);
            for child in subtree.children.iter().rev() {
                stack.push((child, Some(mapped_id)));
            }
        }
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

    /// Returns the latest committed sequence / revision number.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.inner.last_applied_sequence()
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

    /// O(direct-children) non-recursive text summary for geometry snapshot sync (eliminates O(N²)
    /// subtree walks on large documents).
    #[must_use]
    pub fn direct_text_summary(&self, node_id: FyreNodeId) -> Option<String> {
        let node = self.nodes.get(&node_id)?;
        if !node.text.is_empty() {
            let t = node.text.trim();
            if !t.is_empty() {
                return Some(t.to_owned());
            }
        }
        let mut out = String::new();
        for &cid in node.children.iter().take(64) {
            if let Some(child) = self.nodes.get(&cid)
                && child.kind == FyreNodeKind::Text
            {
                out.push_str(&child.text);
                if out.len() >= 512 {
                    break;
                }
            }
        }
        let trimmed = out.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
        node.attr("label")
            .or_else(|| node.attr("aria-label"))
            .or_else(|| node.attr("alt"))
            .or_else(|| node.attr("value"))
            .map(str::to_owned)
    }
}
