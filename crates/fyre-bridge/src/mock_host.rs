//! Synchronous, channel-based [`FyreHost`] trait and [`LocalVmlMockHost`] for Ratatui's event loop.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};

use crate::profile::FyreClientProfile;
use crate::types::{
    FyreConnectionState, FyreControlState, FyreDiagnostic, FyreDialogKind, FyreDialogRequest,
    FyreDialogResponse, FyreInputEvent, FyreInteractionStates, FyreLifecyclePresentation,
    FyreLifecycleTemplate, FyreLifecycleTemplateKind, FyreLifecycleTemplateStore,
    FyreLifecycleTemplateTier, FyreNavigationEvent, FyreNodeId, FyreNodeKind, FyreSubtreeNode,
    FyreTabId, RenderCommit, RenderOp,
};
use crate::vml_parser::{LocalVmlParser, infer_interaction_states, parse_bool_attr};
use crate::vss::{
    FyreDialectCapabilities, LocalVssEngine, VssCompiledStylesheetSet, VssLoadedStylesheet,
    VssStylesheetSource,
};
use crate::{VML_MEDIA_TYPE, VSS_MEDIA_TYPE};

/// Unified host event delivered over [`FyreHost::subscribe_events`] for Ratatui event loops.
#[derive(Debug, Clone, PartialEq)]
pub enum FyreHostEvent {
    /// An atomic DOM/style commit was produced for a tab.
    Commit(RenderCommit),
    /// A navigation lifecycle event occurred.
    Navigation(FyreNavigationEvent),
    /// A modal dialog was requested by the host.
    DialogRequested(FyreDialogRequest),
    /// A tab's connection state transitioned.
    ConnectionChanged {
        /// Target tab ID.
        tab_id: FyreTabId,
        /// Updated connection state.
        state: FyreConnectionState,
    },
    /// A lifecycle template became active (overlay or replace) or cleared (`None`).
    LifecycleTemplateChanged {
        /// Target tab ID.
        tab_id: FyreTabId,
        /// Active lifecycle template and tier, if any.
        active: Option<(FyreLifecycleTemplate, FyreLifecycleTemplateTier)>,
    },
}

/// Response returned by a registered route handler in [`LocalVmlMockHost`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FyreRouteResponse {
    /// Successful VML document or fragment response (HTTP 200).
    Ok {
        /// MIME content type (defaults to `text/ratatui+vml`).
        content_type: String,
        /// VML document or fragment body.
        body: String,
    },
    /// HTTP 404 Not Found.
    NotFound {
        /// Optional human-readable error message.
        message: String,
    },
    /// HTTP 503 Service Unavailable.
    ServiceUnavailable {
        /// Human-readable error message.
        message: String,
    },
    /// Arbitrary HTTP error status.
    HttpError {
        /// HTTP status code (e.g., `500`, `502`, `503`).
        status_code: u16,
        /// Human-readable error message.
        message: String,
    },
}

impl FyreRouteResponse {
    /// Constructs a `200 OK` `text/ratatui+vml` response.
    #[must_use]
    pub fn vml(body: impl Into<String>) -> Self {
        Self::Ok {
            content_type: VML_MEDIA_TYPE.to_owned(),
            body: body.into(),
        }
    }

    /// Constructs a `404 Not Found` response.
    #[must_use]
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound {
            message: message.into(),
        }
    }

    /// Constructs a `503 Service Unavailable` response.
    #[must_use]
    pub fn service_unavailable(message: impl Into<String>) -> Self {
        Self::ServiceUnavailable {
            message: message.into(),
        }
    }
}

/// Synchronous, channel-friendly Fyre engine host contract designed for Ratatui's event loop.
pub trait FyreHost {
    /// Creates a new browser tab and optionally navigates immediately to `initial_url`.
    fn create_tab(&mut self, initial_url: Option<&str>) -> FyreTabId;

    /// Closes a tab and releases its DOM, history, and compiled stylesheet state.
    fn close_tab(&mut self, tab_id: FyreTabId);

    /// Navigates `tab_id` to `url`.
    fn navigate(&mut self, tab_id: FyreTabId, url: &str);

    /// Navigates backward in `tab_id`'s history stack. Returns `true` if navigation occurred.
    fn go_back(&mut self, tab_id: FyreTabId) -> bool;

    /// Navigates forward in `tab_id`'s history stack. Returns `true` if navigation occurred.
    fn go_forward(&mut self, tab_id: FyreTabId) -> bool;

    /// Reloads the current URL of `tab_id`.
    fn reload(&mut self, tab_id: FyreTabId);

    /// Pops `tab_id`'s history stack back to its root entry (`index 0`). Returns `true` if popped.
    fn pop_to_root(&mut self, tab_id: FyreTabId) -> bool;

    /// Dispatches a user input event into `tab_id`.
    fn dispatch_input(&mut self, tab_id: FyreTabId, event: FyreInputEvent);

    /// Resolves a pending modal dialog request with `response`. Returns `true` if found.
    fn respond_dialog(&mut self, request_id: u64, response: FyreDialogResponse) -> bool;

    /// Synchronizes the terminal client profile (e.g., on resize or dark/light toggle),
    /// re-evaluating `@media` VSS rules across all open tabs.
    fn sync_client_profile(&mut self, profile: FyreClientProfile);

    /// Returns the currently active [`FyreClientProfile`].
    fn client_profile(&self) -> &FyreClientProfile;

    /// Returns an immutable clone of the current live DOM tree for `tab_id`.
    fn node_snapshot(&self, tab_id: FyreTabId) -> Option<FyreSubtreeNode>;

    /// Returns the current [`FyreConnectionState`] for `tab_id`.
    fn connection_state(&self, tab_id: FyreTabId) -> Option<FyreConnectionState>;

    /// Returns all currently pending modal dialog requests.
    fn pending_dialogs(&self) -> Vec<FyreDialogRequest>;

    /// Returns a reference to the VML §5 4-tier lifecycle template store.
    fn lifecycle_templates(&self) -> &FyreLifecycleTemplateStore;

    /// Subscribes to atomic [`RenderCommit`]s emitted across all tabs.
    fn subscribe_commits(&mut self) -> Receiver<RenderCommit>;

    /// Subscribes to all [`FyreHostEvent`]s emitted across all tabs.
    fn subscribe_events(&mut self) -> Receiver<FyreHostEvent>;
}

type RouteHandler = Arc<dyn Fn(&FyreClientProfile) -> FyreRouteResponse + Send + Sync>;
type InputCallback = Box<dyn FnMut(&mut LocalVmlMockHost, FyreTabId, &FyreInputEvent) + Send>;
type DialogCallback = Box<dyn FnMut(&mut LocalVmlMockHost, u64, &FyreDialogResponse) + Send>;

#[derive(Debug, Clone)]
struct RegisteredStylesheet {
    content_type: String,
    body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistoryMode {
    Push,
    ReplaceCurrent,
    Traverse(usize),
    PopToRoot,
}

struct TabState {
    revision: u64,
    next_node_id: u64,
    root: Option<FyreSubtreeNode>,
    staged_nodes: BTreeMap<FyreNodeId, FyreSubtreeNode>,
    compiled_styles: VssCompiledStylesheetSet,
    resolved_styles: BTreeMap<FyreNodeId, Vec<String>>,
    history: Vec<String>,
    history_index: Option<usize>,
    last_requested_url: Option<String>,
    connection_state: FyreConnectionState,
    active_lifecycle: Option<(FyreLifecycleTemplate, FyreLifecycleTemplateTier)>,
    last_commit: Option<RenderCommit>,
}

impl TabState {
    fn new() -> Self {
        Self {
            revision: 0,
            next_node_id: 1,
            root: None,
            staged_nodes: BTreeMap::new(),
            compiled_styles: VssCompiledStylesheetSet::default(),
            resolved_styles: BTreeMap::new(),
            history: Vec::new(),
            history_index: None,
            last_requested_url: None,
            connection_state: FyreConnectionState::Connecting,
            active_lifecycle: None,
            last_commit: None,
        }
    }

    fn current_url(&self) -> Option<&str> {
        self.history_index
            .and_then(|idx| self.history.get(idx))
            .map(String::as_str)
            .or(self.last_requested_url.as_deref())
    }

    fn can_go_back(&self) -> bool {
        self.history_index.is_some_and(|idx| idx > 0)
    }

    fn can_go_forward(&self) -> bool {
        self.history_index
            .is_some_and(|idx| idx + 1 < self.history.len())
    }
}

/// Full local VML 2.0 + VSS 1.0 mock host supporting route handlers, stylesheets, PWA offline
/// caching, simulated HTTP faults, 4-tier lifecycle templates, per-tab history, dialogs, and
/// atomic `emit_ops` with automatic incremental VSS cascade re-evaluation.
pub struct LocalVmlMockHost {
    profile: FyreClientProfile,
    capabilities: FyreDialectCapabilities,
    lifecycle_store: FyreLifecycleTemplateStore,
    next_tab_id: u64,
    next_dialog_id: u64,
    tabs: BTreeMap<FyreTabId, TabState>,
    routes: BTreeMap<String, RouteHandler>,
    stylesheets: BTreeMap<String, RegisteredStylesheet>,
    cached_routes: BTreeMap<String, String>,
    cached_stylesheets: BTreeMap<String, RegisteredStylesheet>,
    simulated_offline: bool,
    simulated_route_status: BTreeMap<String, u16>,
    global_simulated_status: Option<u16>,
    pending_dialogs: BTreeMap<u64, FyreDialogRequest>,
    commit_subscribers: Vec<Sender<RenderCommit>>,
    event_subscribers: Vec<Sender<FyreHostEvent>>,
    input_callbacks: Vec<InputCallback>,
    dialog_callbacks: Vec<DialogCallback>,
}

impl Default for LocalVmlMockHost {
    fn default() -> Self {
        Self::new(FyreClientProfile::default())
    }
}

impl LocalVmlMockHost {
    /// Creates a new [`LocalVmlMockHost`] initialized with `profile`.
    #[must_use]
    pub fn new(profile: FyreClientProfile) -> Self {
        Self {
            profile,
            capabilities: FyreDialectCapabilities::ratatui_default(),
            lifecycle_store: FyreLifecycleTemplateStore::new(),
            next_tab_id: 1,
            next_dialog_id: 1,
            tabs: BTreeMap::new(),
            routes: BTreeMap::new(),
            stylesheets: BTreeMap::new(),
            cached_routes: BTreeMap::new(),
            cached_stylesheets: BTreeMap::new(),
            simulated_offline: false,
            simulated_route_status: BTreeMap::new(),
            global_simulated_status: None,
            pending_dialogs: BTreeMap::new(),
            commit_subscribers: Vec::new(),
            event_subscribers: Vec::new(),
            input_callbacks: Vec::new(),
            dialog_callbacks: Vec::new(),
        }
    }

    /// Registers a dynamic route handler receiving the current [`FyreClientProfile`].
    pub fn register_route<F>(&mut self, path: impl Into<String>, handler: F)
    where
        F: Fn(&FyreClientProfile) -> FyreRouteResponse + Send + Sync + 'static,
    {
        self.routes.insert(path.into(), Arc::new(handler));
    }

    /// Registers a static `text/ratatui+vml` route returning `vml`.
    pub fn register_static_route(&mut self, path: impl Into<String>, vml: impl Into<String>) {
        let body = vml.into();
        self.register_route(path, move |_| FyreRouteResponse::vml(body.clone()));
    }

    /// Registers a stylesheet served at `path` with the given `content_type` and VSS `body`.
    pub fn register_stylesheet(
        &mut self,
        path: impl Into<String>,
        content_type: impl Into<String>,
        body: impl Into<String>,
    ) {
        self.stylesheets.insert(
            path.into(),
            RegisteredStylesheet {
                content_type: content_type.into(),
                body: body.into(),
            },
        );
    }

    /// Enables or disables offline mode simulation.
    pub fn set_simulated_offline(&mut self, offline: bool) {
        self.simulated_offline = offline;
    }

    /// Returns `true` if offline mode simulation is currently active.
    #[must_use]
    pub const fn is_simulated_offline(&self) -> bool {
        self.simulated_offline
    }

    /// Simulates a specific HTTP status error (e.g., `Some(503)` or `Some(404)`) on `path`.
    pub fn set_simulated_status(&mut self, path: impl Into<String>, status_code: Option<u16>) {
        let key = path.into();
        if let Some(code) = status_code {
            self.simulated_route_status.insert(key, code);
        } else {
            self.simulated_route_status.remove(&key);
        }
    }

    /// Simulates a global HTTP status error (e.g., `Some(503)`) across all routes.
    pub fn set_global_simulated_status(&mut self, status_code: Option<u16>) {
        self.global_simulated_status = status_code;
    }

    /// Explicitly populates the PWA offline cache for `path` with `vml`.
    pub fn mark_cached_route(&mut self, path: impl Into<String>, vml: impl Into<String>) {
        self.cached_routes.insert(path.into(), vml.into());
    }

    /// Returns `true` if `path` is currently present in the PWA offline cache.
    #[must_use]
    pub fn is_route_cached(&self, path: &str) -> bool {
        self.cached_routes.contains_key(path)
    }

    /// Clears all cached PWA routes and cached stylesheets.
    pub fn clear_cache(&mut self) {
        self.cached_routes.clear();
        self.cached_stylesheets.clear();
    }

    /// Registers a Tier 3 application-bundled lifecycle template.
    pub fn set_app_bundled_template(&mut self, template: FyreLifecycleTemplate) {
        self.lifecycle_store.set_app_bundled_template(template);
    }

    /// Updates the [`FyreDialectCapabilities`] used for `@supports (...)` queries and re-resolves
    /// styles across all open tabs.
    pub fn set_dialect_capabilities(&mut self, capabilities: FyreDialectCapabilities) {
        self.capabilities = capabilities;
        let tab_ids: Vec<FyreTabId> = self.tabs.keys().copied().collect();
        for tab_id in tab_ids {
            self.re_resolve_tab_styles(tab_id);
        }
    }

    /// Registers a callback invoked whenever an input event is dispatched to the host.
    pub fn on_input<F>(&mut self, callback: F)
    where
        F: FnMut(&mut Self, FyreTabId, &FyreInputEvent) + Send + 'static,
    {
        self.input_callbacks.push(Box::new(callback));
    }

    /// Registers a callback invoked whenever a modal dialog request receives a response.
    pub fn on_dialog_response<F>(&mut self, callback: F)
    where
        F: FnMut(&mut Self, u64, &FyreDialogResponse) + Send + 'static,
    {
        self.dialog_callbacks.push(Box::new(callback));
    }

    /// Requests a modal dialog for `tab_id`, stores it in pending dialogs, and notifies event
    /// subscribers.
    pub fn request_dialog(&mut self, tab_id: FyreTabId, kind: FyreDialogKind) -> FyreDialogRequest {
        let id = self.next_dialog_id;
        self.next_dialog_id = self.next_dialog_id.saturating_add(1);
        let req = FyreDialogRequest { id, tab_id, kind };
        self.pending_dialogs.insert(id, req.clone());
        self.broadcast_event(FyreHostEvent::DialogRequested(req.clone()));
        req
    }

    /// Allocates the next fresh [`FyreNodeId`] for `tab_id`.
    #[must_use]
    pub fn allocate_node_id(&mut self, tab_id: FyreTabId) -> Option<FyreNodeId> {
        let tab = self.tabs.get_mut(&tab_id)?;
        let id = FyreNodeId(tab.next_node_id);
        tab.next_node_id = tab.next_node_id.saturating_add(1);
        Some(id)
    }

    /// Applies `ops` atomically to `tab_id`'s live DOM, automatically re-running `LocalVssEngine`
    /// incrementally whenever DOM structure or attributes change, and emits a single atomic
    /// [`RenderCommit`] to all subscribers.
    pub fn emit_ops(&mut self, tab_id: FyreTabId, ops: Vec<RenderOp>) -> Option<RenderCommit> {
        let profile = self.profile.clone();
        let capabilities = self.capabilities.clone();
        let commit = {
            let tab = self.tabs.get_mut(&tab_id)?;
            let mut needs_vss_recompute = false;
            let mut emitted_ops = Vec::with_capacity(ops.len());

            for op in ops {
                match &op {
                    RenderOp::ReplaceRoot { root } => {
                        let max_id = root.max_node_id().0;
                        if max_id >= tab.next_node_id {
                            tab.next_node_id = max_id.saturating_add(1);
                        }
                        tab.staged_nodes.clear();
                        tab.root = Some(root.clone());
                        tab.resolved_styles.clear();
                        needs_vss_recompute = true;
                        emitted_ops.push(op);
                    }
                    RenderOp::CreateNode { node } => {
                        let max_id = node.max_node_id().0;
                        if max_id >= tab.next_node_id {
                            tab.next_node_id = max_id.saturating_add(1);
                        }
                        tab.staged_nodes.insert(node.id, node.clone());
                        emitted_ops.push(op);
                    }
                    RenderOp::InsertChild {
                        parent_id,
                        child_id,
                        index,
                    } => {
                        let child_opt = tab.staged_nodes.remove(child_id).or_else(|| {
                            tab.root
                                .as_mut()
                                .and_then(|r| remove_child_recursive(r, *child_id))
                        });
                        if let (Some(root), Some(child)) = (tab.root.as_mut(), child_opt)
                            && let Some(parent) = root.find_by_id_mut(*parent_id)
                        {
                            let clamped = (*index).min(parent.children.len());
                            parent.children.insert(clamped, child);
                            needs_vss_recompute = true;
                        }
                        emitted_ops.push(op);
                    }
                    RenderOp::RemoveNode { node_id } => {
                        tab.staged_nodes.remove(node_id);
                        if let Some(root) = tab.root.as_mut() {
                            if root.id == *node_id {
                                tab.root = None;
                                needs_vss_recompute = true;
                            } else if remove_child_recursive(root, *node_id).is_some() {
                                needs_vss_recompute = true;
                            }
                        }
                        emitted_ops.push(op);
                    }
                    RenderOp::SetAttribute {
                        node_id,
                        name,
                        value,
                    } => {
                        if let Some(node) = tab
                            .root
                            .as_mut()
                            .and_then(|r| r.find_by_id_mut(*node_id))
                            .or_else(|| tab.staged_nodes.get_mut(node_id))
                        {
                            node.attributes.insert(name.clone(), value.clone());
                            if name == "style" {
                                node.inline_style = Some(value.clone());
                            }
                            sync_node_state_from_attrs(node);
                            needs_vss_recompute = true;
                        }
                        emitted_ops.push(op);
                    }
                    RenderOp::RemoveAttribute { node_id, name } => {
                        if let Some(node) = tab
                            .root
                            .as_mut()
                            .and_then(|r| r.find_by_id_mut(*node_id))
                            .or_else(|| tab.staged_nodes.get_mut(node_id))
                        {
                            node.attributes.remove(name);
                            if name == "style" {
                                node.inline_style = None;
                            }
                            sync_node_state_from_attrs(node);
                            needs_vss_recompute = true;
                        }
                        emitted_ops.push(op);
                    }
                    RenderOp::SetText { node_id, text } => {
                        if let Some(node) = tab
                            .root
                            .as_mut()
                            .and_then(|r| r.find_by_id_mut(*node_id))
                            .or_else(|| tab.staged_nodes.get_mut(node_id))
                        {
                            node.text.clone_from(text);
                        }
                        emitted_ops.push(op);
                    }
                    RenderOp::SetInternedStyles { .. } => {
                        emitted_ops.push(op);
                    }
                    RenderOp::ClearStyles { node_id } => {
                        if let Some(node) = tab.root.as_mut().and_then(|r| r.find_by_id_mut(*node_id))
                        {
                            node.resolved_styles.clear();
                        }
                        tab.resolved_styles.remove(node_id);
                        emitted_ops.push(op);
                    }
                }
            }

            let mut style_table = Vec::new();
            let mut diagnostics = Vec::new();

            if needs_vss_recompute
                && let Some(root) = tab.root.as_mut()
            {
                let resolution = LocalVssEngine::resolve(
                    root,
                    &tab.compiled_styles,
                    &profile,
                    &capabilities,
                );
                diagnostics.extend(resolution.diagnostics.clone());
                let diff = LocalVssEngine::apply_and_diff(
                    root,
                    &tab.resolved_styles,
                    &resolution,
                );
                tab.resolved_styles = resolution.resolved_by_node;

                // If we emitted ReplaceRoot in this commit, refresh its snapshot so subscribers
                // applying ReplaceRoot directly also observe the newly resolved styles!
                for emitted in &mut emitted_ops {
                    if let RenderOp::ReplaceRoot { root: r } = emitted {
                        *r = root.clone();
                    }
                }

                style_table = diff.style_table;
                emitted_ops.extend(diff.ops);
            }

            tab.revision = tab.revision.saturating_add(1);
            let commit = RenderCommit {
                tab_id,
                revision: tab.revision,
                ops: emitted_ops,
                style_table,
                diagnostics,
            };
            tab.last_commit = Some(commit.clone());
            commit
        };

        self.broadcast_commit(commit.clone());
        Some(commit)
    }

    /// Returns the URL history stack for `tab_id`.
    #[must_use]
    pub fn history(&self, tab_id: FyreTabId) -> Option<&[String]> {
        self.tabs.get(&tab_id).map(|t| t.history.as_slice())
    }

    /// Returns the current URL of `tab_id`, if any.
    #[must_use]
    pub fn current_url(&self, tab_id: FyreTabId) -> Option<&str> {
        self.tabs.get(&tab_id).and_then(TabState::current_url)
    }

    /// Returns `true` if `tab_id` can navigate backward.
    #[must_use]
    pub fn can_go_back(&self, tab_id: FyreTabId) -> bool {
        self.tabs.get(&tab_id).is_some_and(TabState::can_go_back)
    }

    /// Returns `true` if `tab_id` can navigate forward.
    #[must_use]
    pub fn can_go_forward(&self, tab_id: FyreTabId) -> bool {
        self.tabs.get(&tab_id).is_some_and(TabState::can_go_forward)
    }

    /// Returns the most recent [`RenderCommit`] produced for `tab_id`.
    #[must_use]
    pub fn last_commit(&self, tab_id: FyreTabId) -> Option<&RenderCommit> {
        self.tabs.get(&tab_id).and_then(|t| t.last_commit.as_ref())
    }

    /// Returns the currently active lifecycle template and tier for `tab_id`, if any.
    #[must_use]
    pub fn active_lifecycle_template(
        &self,
        tab_id: FyreTabId,
    ) -> Option<(&FyreLifecycleTemplate, FyreLifecycleTemplateTier)> {
        self.tabs
            .get(&tab_id)
            .and_then(|t| t.active_lifecycle.as_ref())
            .map(|(tpl, tier)| (tpl, *tier))
    }

    fn navigate_internal(&mut self, tab_id: FyreTabId, url: &str, mode: HistoryMode) {
        if !self.tabs.contains_key(&tab_id) {
            return;
        }

        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            tab.last_requested_url = Some(url.to_owned());
            tab.connection_state = FyreConnectionState::Connecting;
        }
        self.broadcast_event(FyreHostEvent::Navigation(FyreNavigationEvent::Started {
            tab_id,
            url: url.to_owned(),
        }));
        self.broadcast_event(FyreHostEvent::ConnectionChanged {
            tab_id,
            state: FyreConnectionState::Connecting,
        });

        // 1. Offline mode handling: check PWA cache first.
        if self.simulated_offline {
            if let Some(cached_vml) = self.cached_routes.get(url).cloned() {
                let offline_state = FyreConnectionState::Disconnected {
                    reason: Some("Offline (serving cached route)".to_owned()),
                };
                self.commit_vml_document(tab_id, url, &cached_vml, mode, offline_state, true);
                return;
            }
            let message = "The Internet connection appears to be offline.".to_owned();
            let state = FyreConnectionState::Disconnected {
                reason: Some(message.clone()),
            };
            self.handle_navigation_failure(
                tab_id,
                url,
                None,
                message,
                state,
                FyreLifecycleTemplateKind::Disconnected,
            );
            return;
        }

        // 2. Check simulated HTTP error injection (route-specific then global).
        if let Some(status) = self
            .simulated_route_status
            .get(url)
            .copied()
            .or(self.global_simulated_status)
        {
            let (kind, msg) = match status {
                404 => (
                    FyreLifecycleTemplateKind::NotFound,
                    format!("Simulated HTTP 404 Not Found for '{url}'."),
                ),
                503 => (
                    FyreLifecycleTemplateKind::Error,
                    format!("Simulated HTTP 503 Service Unavailable for '{url}'."),
                ),
                other => (
                    FyreLifecycleTemplateKind::Error,
                    format!("Simulated HTTP {other} error for '{url}'."),
                ),
            };
            let state = FyreConnectionState::Error {
                status_code: Some(status),
                message: msg.clone(),
                failed_url: Some(url.to_owned()),
            };
            self.handle_navigation_failure(tab_id, url, Some(status), msg, state, kind);
            return;
        }

        // 3. Dispatch registered route handler.
        let response = if let Some(handler) = self.routes.get(url).cloned() {
            handler(&self.profile)
        } else {
            FyreRouteResponse::not_found(format!("Route '{url}' not found."))
        };

        match response {
            FyreRouteResponse::Ok { body, .. } => {
                // Automatic cache-on-fetch for PWA offline resilience.
                self.cached_routes.insert(url.to_owned(), body.clone());
                self.commit_vml_document(
                    tab_id,
                    url,
                    &body,
                    mode,
                    FyreConnectionState::Connected,
                    false,
                );
            }
            FyreRouteResponse::NotFound { message } => {
                let state = FyreConnectionState::Error {
                    status_code: Some(404),
                    message: message.clone(),
                    failed_url: Some(url.to_owned()),
                };
                self.handle_navigation_failure(
                    tab_id,
                    url,
                    Some(404),
                    message,
                    state,
                    FyreLifecycleTemplateKind::NotFound,
                );
            }
            FyreRouteResponse::ServiceUnavailable { message } => {
                let state = FyreConnectionState::Error {
                    status_code: Some(503),
                    message: message.clone(),
                    failed_url: Some(url.to_owned()),
                };
                self.handle_navigation_failure(
                    tab_id,
                    url,
                    Some(503),
                    message,
                    state,
                    FyreLifecycleTemplateKind::Error,
                );
            }
            FyreRouteResponse::HttpError {
                status_code,
                message,
            } => {
                let kind = if status_code == 404 {
                    FyreLifecycleTemplateKind::NotFound
                } else {
                    FyreLifecycleTemplateKind::Error
                };
                let state = FyreConnectionState::Error {
                    status_code: Some(status_code),
                    message: message.clone(),
                    failed_url: Some(url.to_owned()),
                };
                self.handle_navigation_failure(
                    tab_id,
                    url,
                    Some(status_code),
                    message,
                    state,
                    kind,
                );
            }
        }
    }

    fn commit_vml_document(
        &mut self,
        tab_id: FyreTabId,
        url: &str,
        vml: &str,
        mode: HistoryMode,
        connection_state: FyreConnectionState,
        from_cache: bool,
    ) {
        let parsed = match LocalVmlParser::parse(vml) {
            Ok(doc) => doc,
            Err(err) => {
                let msg = format!("Failed to parse VML for '{url}': {err}");
                let state = FyreConnectionState::Error {
                    status_code: None,
                    message: msg.clone(),
                    failed_url: Some(url.to_owned()),
                };
                self.handle_navigation_failure(
                    tab_id,
                    url,
                    None,
                    msg,
                    state,
                    FyreLifecycleTemplateKind::Error,
                );
                return;
            }
        };

        // Update Tier 1 live <head> templates and persist them into Tier 2.
        self.lifecycle_store
            .set_live_templates(parsed.head.lifecycle_templates.clone(), true);

        // Assemble stylesheets in document order (<link rel="stylesheet"> + inline <style>).
        let mut sources = Vec::new();
        let mut diagnostics = parsed.diagnostics;

        for link in &parsed.head.stylesheet_links {
            let sheet_opt = if from_cache {
                self.cached_stylesheets
                    .get(&link.href)
                    .or_else(|| self.stylesheets.get(&link.href))
                    .cloned()
            } else {
                let found = self.stylesheets.get(&link.href).cloned();
                if let Some(ref sheet) = found {
                    self.cached_stylesheets
                        .insert(link.href.clone(), sheet.clone());
                }
                found
            };

            if let Some(sheet) = sheet_opt {
                let css = wrap_with_media(link.media.as_deref(), &sheet.body);
                let ct = if !sheet.content_type.is_empty() {
                    Some(sheet.content_type)
                } else {
                    link.content_type.clone()
                };
                sources.push(VssStylesheetSource {
                    css,
                    url: Some(link.href.clone()),
                    content_type: ct,
                });
            } else {
                diagnostics.push(FyreDiagnostic::warning(
                    "host.stylesheet-not-found",
                    format!("Stylesheet '{}' referenced by '{url}' was not found.", link.href),
                ));
            }
        }

        for inline in &parsed.head.inline_styles {
            let css = wrap_with_media(inline.media.as_deref(), &inline.css);
            sources.push(VssStylesheetSource {
                css,
                url: None,
                content_type: inline.content_type.clone(),
            });
        }

        let stylesheet_map = if from_cache {
            let mut merged = self.stylesheets.clone();
            merged.extend(self.cached_stylesheets.clone());
            merged
        } else {
            self.stylesheets.clone()
        };

        let loader = |target_url: &str| -> Option<VssLoadedStylesheet> {
            stylesheet_map.get(target_url).map(|s| VssLoadedStylesheet {
                css: s.body.clone(),
                content_type: if s.content_type.is_empty() {
                    Some(VSS_MEDIA_TYPE.to_owned())
                } else {
                    Some(s.content_type.clone())
                },
            })
        };

        let compiled = LocalVssEngine::compile(&sources, &self.profile.dialect, Some(&loader));
        diagnostics.extend(compiled.diagnostics.clone());

        let mut root = parsed.root;
        let resolution =
            LocalVssEngine::resolve(&root, &compiled, &self.profile, &self.capabilities);
        diagnostics.extend(resolution.diagnostics.clone());

        let empty_prev = BTreeMap::new();
        let diff = LocalVssEngine::apply_and_diff(&mut root, &empty_prev, &resolution);

        let (commit, nav_event, cleared_lifecycle) = {
            let Some(tab) = self.tabs.get_mut(&tab_id) else {
                return;
            };
            let had_lifecycle = tab.active_lifecycle.take().is_some();

            // Update history stack.
            match mode {
                HistoryMode::Push => {
                    if let Some(idx) = tab.history_index {
                        tab.history.truncate(idx + 1);
                    }
                    tab.history.push(url.to_owned());
                    tab.history_index = Some(tab.history.len() - 1);
                }
                HistoryMode::ReplaceCurrent => {
                    if let Some(idx) = tab.history_index {
                        if let Some(slot) = tab.history.get_mut(idx) {
                            *slot = url.to_owned();
                        }
                    } else {
                        tab.history.push(url.to_owned());
                        tab.history_index = Some(0);
                    }
                }
                HistoryMode::Traverse(target_idx) => {
                    if target_idx < tab.history.len() {
                        tab.history_index = Some(target_idx);
                    }
                }
                HistoryMode::PopToRoot => {
                    if !tab.history.is_empty() {
                        tab.history.truncate(1);
                        tab.history_index = Some(0);
                    }
                }
            }

            tab.next_node_id = parsed.next_node_id.0.max(root.max_node_id().0 + 1);
            tab.staged_nodes.clear();
            tab.root = Some(root.clone());
            tab.compiled_styles = compiled;
            tab.resolved_styles = resolution.resolved_by_node;
            tab.connection_state = connection_state.clone();
            tab.revision = tab.revision.saturating_add(1);

            let mut ops = Vec::with_capacity(1 + diff.ops.len());
            ops.push(RenderOp::ReplaceRoot { root });
            ops.extend(diff.ops);

            let commit = RenderCommit {
                tab_id,
                revision: tab.revision,
                ops,
                style_table: diff.style_table,
                diagnostics,
            };
            tab.last_commit = Some(commit.clone());

            let entry_index = tab.history_index.unwrap_or(0);
            let nav_event = FyreNavigationEvent::Committed {
                tab_id,
                url: url.to_owned(),
                title: parsed.head.title,
                entry_index,
                can_go_back: tab.can_go_back(),
                can_go_forward: tab.can_go_forward(),
            };
            (commit, nav_event, had_lifecycle)
        };

        if cleared_lifecycle {
            self.broadcast_event(FyreHostEvent::LifecycleTemplateChanged {
                tab_id,
                active: None,
            });
        }
        self.broadcast_commit(commit);
        self.broadcast_event(FyreHostEvent::ConnectionChanged {
            tab_id,
            state: connection_state,
        });
        self.broadcast_event(FyreHostEvent::Navigation(nav_event));
    }

    fn handle_navigation_failure(
        &mut self,
        tab_id: FyreTabId,
        url: &str,
        status_code: Option<u16>,
        message: String,
        connection_state: FyreConnectionState,
        template_kind: FyreLifecycleTemplateKind,
    ) {
        let resolved_tpl = self
            .lifecycle_store
            .resolve(template_kind)
            .map(|(tpl, tier)| (tpl.clone(), tier));

        let maybe_commit = {
            let Some(tab) = self.tabs.get_mut(&tab_id) else {
                return;
            };
            tab.connection_state = connection_state.clone();
            tab.active_lifecycle.clone_from(&resolved_tpl);

            let should_replace = match resolved_tpl.as_ref().map(|(t, _)| t.presentation) {
                Some(FyreLifecyclePresentation::Replace) => true,
                Some(FyreLifecyclePresentation::Automatic) => tab.root.is_none(),
                Some(FyreLifecyclePresentation::Overlay) | None => false,
            };

            if should_replace {
                if let Some((ref tpl, _)) = resolved_tpl {
                    let mut next_id = 1u64;
                    let mut tpl_root = tpl.root.clone_with_fresh_ids(&mut next_id);
                    let resolution = LocalVssEngine::resolve(
                        &tpl_root,
                        &tab.compiled_styles,
                        &self.profile,
                        &self.capabilities,
                    );
                    let empty_prev = BTreeMap::new();
                    let diff = LocalVssEngine::apply_and_diff(&mut tpl_root, &empty_prev, &resolution);

                    tab.next_node_id = next_id;
                    tab.staged_nodes.clear();
                    tab.root = Some(tpl_root.clone());
                    tab.resolved_styles = resolution.resolved_by_node;
                    tab.revision = tab.revision.saturating_add(1);

                    let mut ops = Vec::with_capacity(1 + diff.ops.len());
                    ops.push(RenderOp::ReplaceRoot { root: tpl_root });
                    ops.extend(diff.ops);

                    let commit = RenderCommit {
                        tab_id,
                        revision: tab.revision,
                        ops,
                        style_table: diff.style_table,
                        diagnostics: resolution.diagnostics,
                    };
                    tab.last_commit = Some(commit.clone());
                    Some(commit)
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some(commit) = maybe_commit {
            self.broadcast_commit(commit);
        }
        self.broadcast_event(FyreHostEvent::ConnectionChanged {
            tab_id,
            state: connection_state,
        });
        self.broadcast_event(FyreHostEvent::LifecycleTemplateChanged {
            tab_id,
            active: resolved_tpl,
        });
        self.broadcast_event(FyreHostEvent::Navigation(FyreNavigationEvent::Failed {
            tab_id,
            url: url.to_owned(),
            status_code,
            message,
        }));
    }

    fn re_resolve_tab_styles(&mut self, tab_id: FyreTabId) {
        let profile = self.profile.clone();
        let capabilities = self.capabilities.clone();
        let commit_opt = {
            let Some(tab) = self.tabs.get_mut(&tab_id) else {
                return;
            };
            let Some(root) = tab.root.as_mut() else {
                return;
            };
            let resolution =
                LocalVssEngine::resolve(root, &tab.compiled_styles, &profile, &capabilities);
            let diff = LocalVssEngine::apply_and_diff(root, &tab.resolved_styles, &resolution);
            tab.resolved_styles = resolution.resolved_by_node;

            if diff.is_empty() {
                None
            } else {
                tab.revision = tab.revision.saturating_add(1);
                let commit = RenderCommit {
                    tab_id,
                    revision: tab.revision,
                    ops: diff.ops,
                    style_table: diff.style_table,
                    diagnostics: resolution.diagnostics,
                };
                tab.last_commit = Some(commit.clone());
                Some(commit)
            }
        };

        if let Some(commit) = commit_opt {
            self.broadcast_commit(commit);
        }
    }

    fn broadcast_commit(&mut self, commit: RenderCommit) {
        self.commit_subscribers
            .retain(|tx| tx.send(commit.clone()).is_ok());
        self.broadcast_event(FyreHostEvent::Commit(commit));
    }

    fn broadcast_event(&mut self, event: FyreHostEvent) {
        self.event_subscribers
            .retain(|tx| tx.send(event.clone()).is_ok());
    }
}

impl FyreHost for LocalVmlMockHost {
    fn create_tab(&mut self, initial_url: Option<&str>) -> FyreTabId {
        let tab_id = FyreTabId(self.next_tab_id);
        self.next_tab_id = self.next_tab_id.saturating_add(1);
        self.tabs.insert(tab_id, TabState::new());
        if let Some(url) = initial_url {
            self.navigate(tab_id, url);
        }
        tab_id
    }

    fn close_tab(&mut self, tab_id: FyreTabId) {
        self.tabs.remove(&tab_id);
        self.pending_dialogs.retain(|_, req| req.tab_id != tab_id);
    }

    fn navigate(&mut self, tab_id: FyreTabId, url: &str) {
        self.navigate_internal(tab_id, url, HistoryMode::Push);
    }

    fn go_back(&mut self, tab_id: FyreTabId) -> bool {
        let target = self.tabs.get(&tab_id).and_then(|tab| {
            let idx = tab.history_index?;
            if idx == 0 {
                return None;
            }
            let prev_idx = idx - 1;
            tab.history.get(prev_idx).cloned().map(|u| (prev_idx, u))
        });
        let Some((prev_idx, url)) = target else {
            return false;
        };
        self.navigate_internal(tab_id, &url, HistoryMode::Traverse(prev_idx));
        true
    }

    fn go_forward(&mut self, tab_id: FyreTabId) -> bool {
        let target = self.tabs.get(&tab_id).and_then(|tab| {
            let idx = tab.history_index?;
            let next_idx = idx + 1;
            tab.history.get(next_idx).cloned().map(|u| (next_idx, u))
        });
        let Some((next_idx, url)) = target else {
            return false;
        };
        self.navigate_internal(tab_id, &url, HistoryMode::Traverse(next_idx));
        true
    }

    fn reload(&mut self, tab_id: FyreTabId) {
        let Some(url) = self
            .tabs
            .get(&tab_id)
            .and_then(TabState::current_url)
            .map(str::to_owned)
        else {
            return;
        };
        self.navigate_internal(tab_id, &url, HistoryMode::ReplaceCurrent);
    }

    fn pop_to_root(&mut self, tab_id: FyreTabId) -> bool {
        let root_url = self.tabs.get(&tab_id).and_then(|tab| {
            let idx = tab.history_index?;
            if idx == 0 && tab.history.len() <= 1 {
                return None;
            }
            tab.history.first().cloned()
        });
        let Some(url) = root_url else {
            return false;
        };
        self.navigate_internal(tab_id, &url, HistoryMode::PopToRoot);
        true
    }

    fn dispatch_input(&mut self, tab_id: FyreTabId, event: FyreInputEvent) {
        // Apply built-in focus & control state updates so :focus / :checked VSS rules stay live.
        match &event {
            FyreInputEvent::FocusChanged { node_id } => {
                let changed = self
                    .tabs
                    .get_mut(&tab_id)
                    .and_then(|tab| tab.root.as_mut())
                    .is_some_and(|root| set_focus_recursive(root, *node_id));
                if changed {
                    self.re_resolve_tab_styles(tab_id);
                }
            }
            FyreInputEvent::EditControl { node_id, state } => {
                let mut mutated = false;
                if let Some(tab) = self.tabs.get_mut(&tab_id)
                    && let Some(node) = tab.root.as_mut().and_then(|r| r.find_by_id_mut(*node_id))
                {
                    node.control_state = Some(state.clone());
                    match state {
                        FyreControlState::Text(text) => {
                            node.attributes.insert("value".to_owned(), text.clone());
                        }
                        FyreControlState::Bool(checked) => {
                            node.attributes.insert(
                                "checked".to_owned(),
                                if *checked { "true" } else { "false" }.to_owned(),
                            );
                            node.interaction_states
                                .set(FyreInteractionStates::CHECKED, *checked);
                        }
                        FyreControlState::Number(n) => {
                            node.attributes.insert("value".to_owned(), n.to_string());
                        }
                        FyreControlState::Selection(sel) => {
                            node.attributes.insert("selected".to_owned(), sel.clone());
                        }
                    }
                    mutated = true;
                }
                if mutated {
                    self.re_resolve_tab_styles(tab_id);
                }
            }
            _ => {}
        }

        // Temporarily extract callbacks so handlers receive `&mut Self` cleanly without RefCell.
        let mut callbacks = std::mem::take(&mut self.input_callbacks);
        for cb in &mut callbacks {
            cb(self, tab_id, &event);
        }
        let newly_registered = std::mem::take(&mut self.input_callbacks);
        callbacks.extend(newly_registered);
        self.input_callbacks = callbacks;
    }

    fn respond_dialog(&mut self, request_id: u64, response: FyreDialogResponse) -> bool {
        if self.pending_dialogs.remove(&request_id).is_none() {
            return false;
        }
        let mut callbacks = std::mem::take(&mut self.dialog_callbacks);
        for cb in &mut callbacks {
            cb(self, request_id, &response);
        }
        let newly_registered = std::mem::take(&mut self.dialog_callbacks);
        callbacks.extend(newly_registered);
        self.dialog_callbacks = callbacks;
        true
    }

    fn sync_client_profile(&mut self, profile: FyreClientProfile) {
        self.profile = profile;
        let tab_ids: Vec<FyreTabId> = self.tabs.keys().copied().collect();
        for tab_id in tab_ids {
            self.re_resolve_tab_styles(tab_id);
        }
    }

    fn client_profile(&self) -> &FyreClientProfile {
        &self.profile
    }

    fn node_snapshot(&self, tab_id: FyreTabId) -> Option<FyreSubtreeNode> {
        self.tabs.get(&tab_id).and_then(|t| t.root.clone())
    }

    fn connection_state(&self, tab_id: FyreTabId) -> Option<FyreConnectionState> {
        self.tabs.get(&tab_id).map(|t| t.connection_state.clone())
    }

    fn pending_dialogs(&self) -> Vec<FyreDialogRequest> {
        self.pending_dialogs.values().cloned().collect()
    }

    fn lifecycle_templates(&self) -> &FyreLifecycleTemplateStore {
        &self.lifecycle_store
    }

    fn subscribe_commits(&mut self) -> Receiver<RenderCommit> {
        let (tx, rx) = mpsc::channel();
        self.commit_subscribers.push(tx);
        rx
    }

    fn subscribe_events(&mut self) -> Receiver<FyreHostEvent> {
        let (tx, rx) = mpsc::channel();
        self.event_subscribers.push(tx);
        rx
    }
}

fn wrap_with_media(media: Option<&str>, css: &str) -> String {
    match media.map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) => format!("@media {m} {{\n{css}\n}}"),
        None => css.to_owned(),
    }
}

fn remove_child_recursive(parent: &mut FyreSubtreeNode, target: FyreNodeId) -> Option<FyreSubtreeNode> {
    if let Some(pos) = parent.children.iter().position(|c| c.id == target) {
        return Some(parent.children.remove(pos));
    }
    for child in &mut parent.children {
        if let Some(removed) = remove_child_recursive(child, target) {
            return Some(removed);
        }
    }
    None
}

fn sync_node_state_from_attrs(node: &mut FyreSubtreeNode) {
    if node.kind != FyreNodeKind::Element {
        return;
    }
    let inferred = infer_interaction_states(&node.attributes, node.control_state.as_ref());
    // Preserve runtime FOCUS if `focused` attribute wasn't explicitly set to false.
    let had_focus = node.interaction_states.contains(FyreInteractionStates::FOCUS);
    node.interaction_states = inferred;
    if had_focus && !node.attributes.contains_key("focused") {
        node.interaction_states.insert(FyreInteractionStates::FOCUS);
    }
    if let Some(checked_attr) = node.attributes.get("checked") {
        let val = parse_bool_attr(checked_attr);
        node.interaction_states
            .set(FyreInteractionStates::CHECKED, val);
        if matches!(node.control_state, Some(FyreControlState::Bool(_))) {
            node.control_state = Some(FyreControlState::Bool(val));
        }
    }
}

fn set_focus_recursive(node: &mut FyreSubtreeNode, target: Option<FyreNodeId>) -> bool {
    let mut changed = false;
    let should_focus = target == Some(node.id);
    let was_focused = node.interaction_states.contains(FyreInteractionStates::FOCUS);
    if should_focus != was_focused {
        node.interaction_states
            .set(FyreInteractionStates::FOCUS, should_focus);
        changed = true;
    }
    for child in &mut node.children {
        if set_focus_recursive(child, target) {
            changed = true;
        }
    }
    changed
}
