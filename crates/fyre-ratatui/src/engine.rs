//! Reactive Fyre tab session and engine orchestrating [`FyreHost`] channels, boot-time
//! `DialectManifest` emission, 7 canonical `fyre.*` capabilities, custom element/function/modifier
//! registries, 16-entry LRU frozen back-stack snapshots, navigation presentations (`Sheet` vs
//! `FullScreenCover`), deep links, 64 KiB restorable state, reachability monitoring,
//! physical TRBL `FyreCssEnv`, binary `FyreFontFacePayload`, memory pressure handling,
//! strict unidirectional input flow, and debug-only DevTools.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use fyre_bridge::{
    DraftReconcileAction, FyreClientProfile, FyreConnectionState, FyreConsoleMessage,
    FyreControlState, FyreCssEnv, FyreDiagnostic, FyreDiagnosticLog, FyreDialectCapabilities,
    FyreDialectManifest, FyreDialogKind, FyreDialogRequest, FyreDialogResponse,
    FyreFontFacePayload, FyreHost, FyreHostEvent, FyreImePhase, FyreInputEvent,
    FyreInteractionStates, FyreLifecycleTemplate, FyreLifecycleTemplateStore,
    FyreLifecycleTemplateTier, FyreMemoryPressureLevel, FyreNavigationEvent, FyreNavigationKind,
    FyreNodeId, FyrePresentationHint, FyreReachabilityState, FyreSubtreeNode, FyreTabId,
    FyreTextDraftState, FyreUserPreferences, FyreViewportMetrics, GeometrySnapshot,
    LocalVmlMockHost, MAX_HISTORY_DELTA, RenderOp, UrlContext, diag_codes, next_commit_sequence,
    sanitize_url,
};
#[cfg(all(debug_assertions, not(doctest)))]
use fyre_bridge::{FyreDevToolsInfo, FyreDevToolsOptions};

use crate::FYRE_DIALECT;
use crate::capabilities::{FyreCapability, FyreCapabilityRegistry};
#[cfg(all(debug_assertions, not(doctest)))]
use crate::devtools::FyreDevToolsServer;
use crate::media::FyreImageCache;
use crate::registry::{FyreElementDescriptor, FyreElementRegistry, builtin_element_specs};
use crate::runtime::{
    FyreDeepLinkRouter, FyreReachabilityMonitor, FyreRestorableSessionState, RestorableTabState,
    profile_cols, profile_rows,
};
use crate::store::{FyrePendingScroll, FyreStore};
use crate::style::{
    BUILTIN_MODIFIERS, ModifierRegistry, RatatuiResolvedStyle, probe_modifier_signature,
};

/// Maximum frozen back-stack snapshots cached per tab (LRU evicted beyond 16 entries).
pub const MAX_FROZEN_SNAPSHOTS: usize = 16;

/// Frozen back-stack snapshot retained in a 16-entry LRU cache per tab.
#[derive(Debug, Clone)]
pub struct FrozenBackSnapshot {
    pub entry_index: usize,
    pub url: String,
    pub store: FyreStore,
    pub scroll_offset: u32,
    pub focused_node: Option<FyreNodeId>,
}

/// Builds the full [`FyreDialectCapabilities`] manifest advertising every Ratatui 0.30.2 widget,
/// VSS modifier, and terminal feature supported by `fyre-ratatui` with strict 1:1 parity against
/// [`builtin_element_specs`] and [`BUILTIN_MODIFIERS`].
#[must_use]
pub fn dialect_capabilities() -> FyreDialectCapabilities {
    let mut caps = FyreDialectCapabilities::empty(FYRE_DIALECT);

    // 1:1 Manifest Truth: every non-envelope element comes directly from `builtin_element_specs()`.
    for spec in builtin_element_specs() {
        caps = caps.with_element(spec.tag_name);
    }

    // 1:1 Modifier Truth: every supported modifier comes directly from `BUILTIN_MODIFIERS`.
    for &modifier in BUILTIN_MODIFIERS {
        caps = caps.with_modifier(modifier);
    }

    for feature in [
        "ratatui",
        "borders",
        "rounded-borders",
        "double-borders",
        "thick-borders",
        "quadrant-borders",
        "truecolor",
        "ansi256",
        "unicode",
        "mouse",
        "scroll",
        "lazy-vstack",
        "sparkline",
        "barchart",
        "gauge",
        "line-gauge",
        "progress",
        "canvas",
        "braille",
        "table",
        "list",
        "tabs",
        "markdown",
        "animations",
        "async-image",
        "half-block",
        "icons",
        "aria",
    ] {
        caps = caps.with_feature(feature);
    }

    caps.with_signature_probe(probe_modifier_signature)
}

/// Live client-side state for a single Fyre tab, holding its transactional [`FyreStore`],
/// navigation history metadata, 16-entry LRU frozen back-stack snapshots, distinct `Sheet` vs
/// `FullScreenCover` presentations, connection state, modal dialog state, lifecycle templates,
/// physical TRBL [`FyreCssEnv`], received binary [`FyreFontFacePayload`]s, thread-safe
/// [`GeometrySnapshot`], WAI-ARIA announcements, unidirectional [`FyreTextDraftState`]s, and
/// scroll/focus/hover state.
#[derive(Debug, Clone)]
pub struct FyreTabSession {
    /// Tab identifier assigned by the host.
    pub tab_id: FyreTabId,
    /// Transactional O(1) reactive DOM store updated from [`fyre_bridge::RenderCommit`]s.
    pub store: FyreStore,
    /// Current committed or requested URL/route path.
    pub current_url: String,
    /// Most recently committed URL/route path (never overwritten by a failed `Started` event).
    pub last_committed_url: Option<String>,
    /// Ordered history URLs observed on this tab.
    pub history_urls: Vec<String>,
    /// Optional document `<title>` from `<head>`.
    pub title: Option<String>,
    /// Current navigation stack depth (`entry_index + 1`, or `0` before first commit).
    pub history_depth: usize,
    /// Zero-based active entry index in the tab's history stack.
    pub entry_index: usize,
    /// Whether backward navigation is available.
    pub can_go_back: bool,
    /// Whether forward navigation is available.
    pub can_go_forward: bool,
    /// Presentation hint of the latest committed navigation (`Sheet`, `FullScreenCover`, etc.).
    pub presentation_hint: FyrePresentationHint,
    /// Navigation kind of the latest committed navigation (`Committed`, `SameDocumentReplace`, etc.).
    pub navigation_kind: FyreNavigationKind,
    /// Active floating sheet presentation subtree (distinct from [`Self::active_fullscreen_cover`]).
    pub active_sheet: Option<FyreSubtreeNode>,
    /// Active full-screen cover presentation subtree (clears & covers entire viewport).
    pub active_fullscreen_cover: Option<FyreSubtreeNode>,
    /// 16-entry LRU cache of frozen back-stack snapshots.
    frozen_snapshots: VecDeque<FrozenBackSnapshot>,
    /// Active frozen back-stack snapshot being previewed (suppresses interactive events when `Some`).
    pub active_frozen_snapshot: Option<FrozenBackSnapshot>,
    /// Current connection/reachability state.
    pub connection_state: FyreConnectionState,
    /// Currently open native modal dialog request, if any.
    pub active_dialog: Option<FyreDialogRequest>,
    /// Editable text buffer for an active [`FyreDialogKind::Prompt`].
    pub dialog_prompt_buffer: String,
    /// Which dialog button is focused (`true` = OK/Submit, `false` = Cancel).
    pub dialog_selected_confirm: bool,
    /// Currently active VML §5 lifecycle template and winning tier, if any.
    pub active_lifecycle: Option<(FyreLifecycleTemplate, FyreLifecycleTemplateTier)>,
    /// Synchronized 4-tier origin-keyed VML §5 lifecycle template store.
    pub lifecycle_store: FyreLifecycleTemplateStore,
    /// Active terminal capability profile (color depth, Unicode fallback, reduced motion).
    pub client_profile: FyreClientProfile,
    /// Physical TRBL safe-area & keyboard CSS environment (`SPEC.md` §3.4).
    pub css_env: FyreCssEnv,
    /// Binary `@font-face` / `<FontFace>` payloads received from the host (raw `font_bytes` preserved).
    pub font_faces: Vec<FyreFontFacePayload>,
    /// Currently focused interactive DOM node ID, if any.
    pub focused_node: Option<FyreNodeId>,
    /// Currently hovered DOM node ID (`MouseEventKind::Moved`), if any.
    pub hovered_node: Option<FyreNodeId>,
    /// Vertical viewport scroll offset in rows (unbounded `u32`, zero 512-row ceiling).
    pub scroll_offset: u32,
    /// Monotonic animation frame tick counter.
    pub tick: u64,
    /// Last commit application latency in microseconds.
    pub last_commit_us: u64,
    /// Latest navigation error message (exposed to `<Text context="errorMessage">`).
    pub last_error_message: Option<String>,
    /// Latest failed HTTP status code (exposed to `<Text context="statusCode">`).
    pub last_status_code: Option<u16>,
    /// Latest failed URL (exposed to `<Text context="failedURL">`).
    pub last_failed_url: Option<String>,
    /// Thread-safe Zig `crane-mock` geometry table synced on every render.
    pub geometry: Arc<GeometrySnapshot>,
    /// Node currently highlighted by TUI `NodeHighlightOverlay` (e.g., via DevTools in Debug builds).
    pub highlighted_node: Option<FyreNodeId>,
    /// Latest WAI-ARIA `aria-live` announcement for the status bar.
    pub aria_live_announcement: Option<String>,
    /// Smoothed numeric values for gauges/progress/sliders across ticks (honoring `reduced_motion`).
    pub smoothed_numbers: HashMap<FyreNodeId, f64>,
    /// Console messages received via `CRANE_EVENT_CONSOLE`.
    pub console_messages: Vec<FyreConsoleMessage>,
    /// Deduplicated diagnostic log (1024-key FIFO ring + optional stderr sink).
    pub diagnostic_log: FyreDiagnosticLog,
    /// Shared custom widget & native function registry.
    pub element_registry: FyreElementRegistry,
    /// Shared custom modifier registry & 512-entry LRU style cache.
    pub modifier_registry: ModifierRegistry,
    /// Shared bounded LRU image cache for `<AsyncImage>`.
    pub image_cache: FyreImageCache,
    /// Shared native terminal capability registry (for interactive modals like `TuiFilePickerModal`).
    pub capabilities: FyreCapabilityRegistry,
    /// Per-node character cursor indices for focused `<TextInput>`/`<TextArea>`/`<SearchBar>` controls.
    pub text_cursors: HashMap<FyreNodeId, usize>,
    /// Per-node unidirectional text drafts reconciled via `acknowledged_edit_revision` (`SPEC.md` §4.4.5).
    pub text_drafts: HashMap<FyreNodeId, FyreTextDraftState>,
    /// Monotonic non-zero `edit_revision` generator for `FyreInputEvent::EditControl`.
    next_edit_revision: u64,
}

impl FyreTabSession {
    /// Creates a new [`FyreTabSession`] with the given tab ID and initial client profile.
    #[must_use]
    pub fn new(tab_id: FyreTabId, profile: FyreClientProfile) -> Self {
        let geometry = Arc::new(GeometrySnapshot::new());
        geometry.update_viewport(FyreViewportMetrics {
            width: f64::from(profile_cols(&profile)),
            height: f64::from(profile_rows(&profile)),
            scale_factor: 1.0,
            refresh_rate_hz: 60.0,
        });
        Self {
            tab_id,
            store: FyreStore::new(),
            current_url: String::new(),
            last_committed_url: None,
            history_urls: Vec::new(),
            title: None,
            history_depth: 0,
            entry_index: 0,
            can_go_back: false,
            can_go_forward: false,
            presentation_hint: FyrePresentationHint::None,
            navigation_kind: FyreNavigationKind::Committed,
            active_sheet: None,
            active_fullscreen_cover: None,
            frozen_snapshots: VecDeque::with_capacity(MAX_FROZEN_SNAPSHOTS),
            active_frozen_snapshot: None,
            connection_state: FyreConnectionState::Launch,
            active_dialog: None,
            dialog_prompt_buffer: String::new(),
            dialog_selected_confirm: true,
            active_lifecycle: None,
            lifecycle_store: FyreLifecycleTemplateStore::new(),
            client_profile: profile,
            css_env: FyreCssEnv::default(),
            font_faces: Vec::new(),
            focused_node: None,
            hovered_node: None,
            scroll_offset: 0,
            tick: 0,
            last_commit_us: 0,
            last_error_message: None,
            last_status_code: None,
            last_failed_url: None,
            geometry,
            highlighted_node: None,
            aria_live_announcement: None,
            smoothed_numbers: HashMap::new(),
            console_messages: Vec::new(),
            diagnostic_log: FyreDiagnosticLog::new(),
            element_registry: FyreElementRegistry::new(),
            modifier_registry: ModifierRegistry::new(),
            image_cache: FyreImageCache::new(),
            capabilities: FyreCapabilityRegistry::new(),
            text_cursors: HashMap::new(),
            text_drafts: HashMap::new(),
            next_edit_revision: 0,
        }
    }

    /// Allocates the next strictly monotonic non-zero `edit_revision` (`1..=u64::MAX`, wrapping to `1`).
    pub fn next_edit_revision(&mut self) -> u64 {
        self.next_edit_revision = next_commit_sequence(self.next_edit_revision);
        self.next_edit_revision
    }

    /// Returns the active unidirectional text value for `node_id` (preferring an active local draft,
    /// then server `control_state`, then `value` attribute).
    #[must_use]
    pub fn active_text_value(&self, node_id: FyreNodeId) -> Option<String> {
        if let Some(draft) = self.text_drafts.get(&node_id) {
            return Some(draft.draft_text.clone());
        }
        let node = self.store.node(node_id)?;
        node.control_state
            .as_ref()
            .and_then(FyreControlState::as_text)
            .map(str::to_owned)
            .or_else(|| node.attr("value").map(str::to_owned))
    }

    /// Returns the character cursor position for `node_id` clamped to `0..=char_len`
    /// (defaults to `char_len` when untracked).
    #[must_use]
    pub fn text_cursor_for(&self, node_id: FyreNodeId, char_len: usize) -> usize {
        if let Some(&pos) = self.text_cursors.get(&node_id) {
            return pos.min(char_len);
        }
        if let Some(node) = self.store.node(node_id)
            && let Some(FyreControlState::Text { selection_end: Some(end), .. }) =
                node.control_state
            && end >= 0
        {
            #[allow(clippy::cast_sign_loss)]
            return (end as usize).min(char_len);
        }
        char_len
    }

    /// Updates the character cursor position for `node_id`.
    pub fn set_text_cursor(&mut self, node_id: FyreNodeId, pos: usize) {
        self.text_cursors.insert(node_id, pos);
    }

    /// Returns `true` when this session is currently displaying a frozen back-stack snapshot
    /// (in which case interactive user inputs are suppressed).
    #[must_use]
    pub const fn is_frozen_snapshot(&self) -> bool {
        self.active_frozen_snapshot.is_some()
    }

    /// Returns the DOM store that should be rendered (frozen snapshot if active, else live store).
    #[must_use]
    pub fn render_store(&self) -> &FyreStore {
        self.active_frozen_snapshot
            .as_ref()
            .map_or(&self.store, |snap| &snap.store)
    }

    /// Captures the current live store into the 16-entry LRU frozen back-stack snapshot cache.
    pub fn save_frozen_snapshot(&mut self) {
        if self.store.root_id().is_none() || self.current_url.is_empty() {
            return;
        }
        let snap = FrozenBackSnapshot {
            entry_index: self.entry_index,
            url: self.current_url.clone(),
            store: self.store.clone(),
            scroll_offset: self.scroll_offset,
            focused_node: self.focused_node,
        };
        self.frozen_snapshots
            .retain(|s| !(s.entry_index == snap.entry_index && s.url == snap.url));
        while self.frozen_snapshots.len() >= MAX_FROZEN_SNAPSHOTS {
            self.frozen_snapshots.pop_front();
        }
        self.frozen_snapshots.push_back(snap);
    }

    /// Returns the number of cached frozen back-stack snapshots (at most 16).
    #[must_use]
    pub fn frozen_snapshot_count(&self) -> usize {
        self.frozen_snapshots.len()
    }

    /// Activates a cached frozen back-stack snapshot for `entry_index` (suppressing input events).
    pub fn activate_frozen_snapshot(&mut self, entry_index: usize) -> bool {
        if let Some(pos) = self
            .frozen_snapshots
            .iter()
            .rposition(|s| s.entry_index == entry_index)
            && let Some(snap) = self.frozen_snapshots.remove(pos)
        {
            self.frozen_snapshots.push_back(snap.clone());
            self.active_frozen_snapshot = Some(snap);
            return true;
        }
        false
    }

    /// Exits frozen snapshot preview mode, restoring normal interactive input handling.
    pub fn clear_active_frozen_snapshot(&mut self) {
        self.active_frozen_snapshot = None;
    }

    /// Evicts cached frozen snapshots (invoked on memory pressure).
    pub fn clear_frozen_snapshots(&mut self) {
        self.frozen_snapshots.clear();
        self.active_frozen_snapshot = None;
    }

    /// Steps tick-based numeric smoothing for `node_id` toward `target`.
    /// When `client_profile.reduced_motion == true`, snaps instantaneously to `target`.
    pub fn step_smoothed_value(&mut self, node_id: FyreNodeId, target: f64) -> f64 {
        if !target.is_finite() {
            return 0.0;
        }
        if self.client_profile.reduced_motion {
            self.smoothed_numbers.insert(node_id, target);
            return target;
        }
        let current = self.smoothed_numbers.get(&node_id).copied().unwrap_or(target);
        let delta = target - current;
        let next = if delta.abs() < 0.005 { target } else { current + delta * 0.35 };
        self.smoothed_numbers.insert(node_id, next);
        next
    }

    /// Returns the currently smoothed numeric value for `node_id`, or `fallback` if untracked.
    #[must_use]
    pub fn smoothed_value(&self, node_id: FyreNodeId, fallback: f64) -> f64 {
        if self.client_profile.reduced_motion {
            return fallback;
        }
        self.smoothed_numbers.get(&node_id).copied().unwrap_or(fallback)
    }

    /// Advances smoothing for all numeric controls currently in the store.
    pub fn advance_numeric_transitions(&mut self) {
        let targets: Vec<(FyreNodeId, f64)> = self
            .store
            .nodes()
            .values()
            .filter_map(|n| {
                let target = n
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_number)
                    .or_else(|| {
                        matches!(n.tag.as_str(), "Gauge" | "LineGauge" | "ProgressBar" | "ProgressView")
                            .then(|| {
                                n.attr("ratio")
                                    .or_else(|| n.attr("value"))
                                    .and_then(|s| s.parse::<f64>().ok())
                                    .filter(|v| v.is_finite())
                            })
                            .flatten()
                    })?;
                Some((n.id, target))
            })
            .collect();
        for (nid, target) in targets {
            let _ = self.step_smoothed_value(nid, target);
        }
    }

    /// Applies a single [`FyreHostEvent`] targeting this session.
    pub fn apply_host_event(&mut self, event: FyreHostEvent) {
        match event {
            FyreHostEvent::Commit(commit) if commit.tab_id == self.tab_id => {
                let start = Instant::now();
                self.active_frozen_snapshot = None;
                let has_reset = commit
                    .ops
                    .iter()
                    .any(|op| matches!(op, RenderOp::ReplaceRoot { .. }));
                let outcome = if self.store.needs_resync() && has_reset {
                    self.store.apply_resync_commit(&commit)
                } else {
                    self.store.apply_commit(&commit)
                };
                self.diagnostic_log.record_all(self.store.diagnostics().iter().cloned());

                if outcome.is_applied() {
                    if has_reset {
                        self.text_drafts.clear();
                        self.text_cursors.clear();
                    }
                    // Reconcile any incoming `SetControlState` against active local text drafts
                    // using `acknowledged_edit_revision` (strict unidirectional flow — §4.4.5).
                    for op in &commit.ops {
                        if let RenderOp::SetControlState {
                            node_id,
                            state,
                            acknowledged_edit_revision,
                        } = op
                            && let Some(draft) = self.text_drafts.get_mut(node_id)
                        {
                            let action =
                                draft.reconcile_server_state(state, *acknowledged_edit_revision);
                            if action == DraftReconcileAction::ApplyAuthoritative
                                && let FyreControlState::Text {
                                    value,
                                    selection_end: Some(end),
                                    ..
                                } = state
                                && *end >= 0
                            {
                                #[allow(clippy::cast_sign_loss)]
                                let pos = (*end as usize).min(value.chars().count());
                                self.text_cursors.insert(*node_id, pos);
                            }
                        }
                    }

                    if let Some(new_focus) = self.store.take_commit_focus() {
                        self.focused_node = new_focus;
                    }
                    for scroll in self.store.drain_pending_scrolls() {
                        match scroll {
                            FyrePendingScroll::ScrollTo { y, .. } if y.is_finite() => {
                                #[allow(
                                    clippy::cast_possible_truncation,
                                    clippy::cast_sign_loss
                                )]
                                let target_y = y.max(0.0).min(f64::from(u32::MAX)) as u32;
                                self.scroll_offset = target_y;
                            }
                            FyrePendingScroll::ScrollIntoView { node_id, .. } => {
                                if let Some(rect) = self.geometry.layout_box(node_id)
                                    && rect.y.is_finite()
                                {
                                    #[allow(
                                        clippy::cast_possible_truncation,
                                        clippy::cast_sign_loss
                                    )]
                                    let target_y =
                                        rect.y.max(0.0).min(f64::from(u32::MAX)) as u32;
                                    self.scroll_offset = target_y;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                #[allow(clippy::cast_possible_truncation)]
                let elapsed = start.elapsed().as_micros() as u64;
                self.last_commit_us = elapsed;
            }
            FyreHostEvent::Navigation(nav) => match nav {
                FyreNavigationEvent::Started { tab_id, url } if tab_id == self.tab_id => {
                    self.current_url = url;
                }
                FyreNavigationEvent::Committed {
                    tab_id,
                    url,
                    title,
                    entry_index,
                    entry_key: _,
                    can_go_back,
                    can_go_forward,
                    presentation_hint,
                    navigation_kind,
                } if tab_id == self.tab_id => {
                    self.active_frozen_snapshot = None;
                    self.current_url.clone_from(&url);
                    self.last_committed_url = Some(url.clone());
                    self.title = title;
                    self.entry_index = entry_index;
                    self.history_depth = entry_index.saturating_add(1);
                    self.can_go_back = can_go_back;
                    self.can_go_forward = can_go_forward;
                    self.presentation_hint = presentation_hint;
                    self.navigation_kind = navigation_kind;

                    if navigation_kind == FyreNavigationKind::SameDocumentReplace {
                        if let Some(slot) = self.history_urls.get_mut(entry_index) {
                            *slot = url;
                        } else {
                            self.history_urls.push(url);
                        }
                    } else if entry_index < self.history_urls.len() {
                        self.history_urls[entry_index] = url;
                        if !can_go_forward {
                            self.history_urls.truncate(entry_index + 1);
                        }
                    } else {
                        self.history_urls.push(url);
                    }

                    if presentation_hint == FyrePresentationHint::PopToRoot {
                        self.active_sheet = None;
                        self.active_fullscreen_cover = None;
                        self.history_urls.truncate(1);
                    }

                    self.last_error_message = None;
                    self.last_status_code = None;
                    self.last_failed_url = None;
                    self.active_lifecycle = None;
                    self.connection_state = FyreConnectionState::Connected;
                }
                FyreNavigationEvent::Failed {
                    tab_id,
                    url,
                    status_code,
                    message,
                    is_offline,
                } if tab_id == self.tab_id => {
                    self.last_failed_url = Some(url.clone());
                    self.last_status_code = status_code;
                    self.last_error_message = Some(message.clone());
                    self.connection_state = if is_offline {
                        FyreConnectionState::Disconnected {
                            reason: Some(message),
                        }
                    } else {
                        FyreConnectionState::Error {
                            status_code,
                            message,
                            failed_url: (!url.is_empty()).then_some(url),
                        }
                    };
                }
                _ => {}
            },
            FyreHostEvent::DialogRequested(req) if req.tab_id == self.tab_id => {
                self.dialog_prompt_buffer = match &req.kind {
                    FyreDialogKind::Prompt { default_text, .. } => default_text.clone(),
                    FyreDialogKind::Alert(_) | FyreDialogKind::Confirm(_) => String::new(),
                };
                self.dialog_selected_confirm = true;
                self.active_dialog = Some(req);
            }
            FyreHostEvent::ConnectionChanged { tab_id, state } if tab_id == self.tab_id => {
                if let FyreConnectionState::Error {
                    status_code,
                    ref message,
                    ref failed_url,
                } = state
                {
                    self.last_status_code = status_code;
                    self.last_error_message = Some(message.clone());
                    if failed_url.is_some() {
                        self.last_failed_url.clone_from(failed_url);
                    }
                } else if let FyreConnectionState::Disconnected { reason: Some(ref r) } = state {
                    self.last_error_message = Some(r.clone());
                }
                self.connection_state = state;
            }
            FyreHostEvent::LifecycleTemplateChanged { tab_id, active } if tab_id == self.tab_id => {
                self.active_lifecycle = active;
            }
            FyreHostEvent::FontFace { tab_id, font }
                if tab_id == self.tab_id || tab_id == FyreTabId(0) =>
            {
                self.font_faces.retain(|f| f.node_id != font.node_id);
                self.font_faces.push(font);
            }
            FyreHostEvent::Console(msg) => {
                self.diagnostic_log.record(msg.to_diagnostic());
                self.console_messages.push(msg);
            }
            FyreHostEvent::Diagnostic { tab_id, diagnostic }
                if tab_id.is_none() || tab_id == Some(self.tab_id) =>
            {
                self.diagnostic_log.record(diagnostic.clone());
                self.store.push_diagnostic(diagnostic);
            }
            _ => {}
        }
    }

    /// Resolves a dynamic lifecycle context variable for `<Text context="...">`.
    #[must_use]
    pub fn context_value(&self, key: &str) -> Option<String> {
        match key.trim() {
            "errorMessage" | "error_message" | "message" => self
                .last_error_message
                .clone()
                .or_else(|| match &self.connection_state {
                    FyreConnectionState::Launch => Some("Launching...".to_owned()),
                    FyreConnectionState::Disconnected { reason } => reason.clone(),
                    FyreConnectionState::Error { message, .. } => Some(message.clone()),
                    FyreConnectionState::Connecting => Some("Connecting...".to_owned()),
                    FyreConnectionState::Connected => Some("Connected".to_owned()),
                }),
            "statusCode" | "status_code" | "status" => self
                .last_status_code
                .map(|c| c.to_string())
                .or_else(|| match &self.connection_state {
                    FyreConnectionState::Launch => Some("LAUNCH".to_owned()),
                    FyreConnectionState::Error { status_code: Some(c), .. } => {
                        Some(c.to_string())
                    }
                    FyreConnectionState::Disconnected { .. } => Some("OFFLINE".to_owned()),
                    _ => Some("200".to_owned()),
                }),
            "failedURL" | "failedUrl" | "failed_url" | "url" => self
                .last_failed_url
                .clone()
                .or_else(|| (!self.current_url.is_empty()).then(|| self.current_url.clone())),
            "currentURL" | "currentUrl" => Some(self.current_url.clone()),
            _ => None,
        }
    }

    /// Moves focus forward through `focus_order` (wrapping around) and returns the newly focused ID.
    pub fn focus_next(&mut self, focus_order: &[FyreNodeId]) -> Option<FyreNodeId> {
        if focus_order.is_empty() {
            self.focused_node = None;
            return None;
        }
        let next = match self
            .focused_node
            .and_then(|cur| focus_order.iter().position(|&id| id == cur))
        {
            Some(idx) => focus_order[(idx + 1) % focus_order.len()],
            None => focus_order[0],
        };
        self.focused_node = Some(next);
        Some(next)
    }

    /// Moves focus backward through `focus_order` (wrapping around) and returns the newly focused ID.
    pub fn focus_prev(&mut self, focus_order: &[FyreNodeId]) -> Option<FyreNodeId> {
        if focus_order.is_empty() {
            self.focused_node = None;
            return None;
        }
        let prev = match self
            .focused_node
            .and_then(|cur| focus_order.iter().position(|&id| id == cur))
        {
            Some(idx) => focus_order[(idx + focus_order.len() - 1) % focus_order.len()],
            None => *focus_order.last().expect("non-empty"),
        };
        self.focused_node = Some(prev);
        Some(prev)
    }

    /// Ensures `focused_node` points to a valid node in `focus_order` (or clears if empty).
    pub fn ensure_valid_focus(&mut self, focus_order: &[FyreNodeId]) -> Option<FyreNodeId> {
        if let Some(cur) = self.focused_node
            && focus_order.contains(&cur)
        {
            return Some(cur);
        }
        self.focused_node = focus_order.first().copied();
        self.focused_node
    }

    /// Adjusts `scroll_offset` safely clamped within `0..=max_scroll` (zero overflow on `i32::MIN`).
    pub fn scroll_by(&mut self, delta: i32, max_scroll: u32) {
        let cur = i64::from(self.scroll_offset);
        let next = cur.saturating_add(i64::from(delta)).clamp(0, i64::from(max_scroll));
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        {
            self.scroll_offset = next as u32;
        }
    }

    /// Advances the animation frame tick counter and steps tick-based numeric smoothing.
    pub fn advance_tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        self.advance_numeric_transitions();
    }

    /// Returns the last commit duration in milliseconds.
    #[must_use]
    pub fn last_commit_ms(&self) -> f64 {
        #[allow(clippy::cast_precision_loss)]
        {
            self.last_commit_us as f64 / 1000.0
        }
    }
}

/// High-level native Ratatui Fyre engine wrapping a [`FyreHost`], polling host channel events,
/// emitting 1:1 `DialectManifest` at boot, wiring all 7 canonical `fyre.*` capabilities,
/// custom widgets/functions/modifiers, physical TRBL `FyreCssEnv`, binary `FyreFontFacePayload`,
/// strict unidirectional `EditControl`/`CustomEvent` dispatch, and debug-only hardened DevTools.
pub struct FyreEngine<H: FyreHost = LocalVmlMockHost> {
    host: H,
    event_rx: Receiver<FyreHostEvent>,
    sessions: BTreeMap<FyreTabId, FyreTabSession>,
    active_tab: Option<FyreTabId>,
    capabilities: FyreCapabilityRegistry,
    element_registry: FyreElementRegistry,
    modifier_registry: ModifierRegistry,
    image_cache: FyreImageCache,
    deep_link_router: FyreDeepLinkRouter,
    reachability: FyreReachabilityMonitor,
    #[cfg(all(debug_assertions, not(doctest)))]
    devtools: Option<FyreDevToolsServer>,
    #[cfg(all(debug_assertions, not(doctest)))]
    devtools_highlight_version: u64,
    diagnostic_log: FyreDiagnosticLog,
}

impl FyreEngine<LocalVmlMockHost> {
    /// Creates a [`FyreEngine`] wrapping a [`LocalVmlMockHost`], automatically advertising
    /// [`dialect_capabilities()`], wiring all 7 canonical `fyre.*` capabilities & hooks, and
    /// emitting the boot-time 1:1 `DialectManifest`.
    #[must_use]
    pub fn with_local_host(mut host: LocalVmlMockHost) -> Self {
        if host.client_profile().dialect == "fyre" {
            let mut profile = host.client_profile().clone();
            profile.dialect = FYRE_DIALECT.to_owned();
            host.set_client_profile(profile);
        }
        host.set_dialect_capabilities(dialect_capabilities());
        Self::new(host)
    }
}

impl<H: FyreHost> FyreEngine<H> {
    /// Wraps any [`FyreHost`] implementation, installs capability & native-function hooks,
    /// registers all 7 canonical `fyre.*` capabilities, and emits the boot-time `DialectManifest`.
    #[must_use]
    pub fn new(mut host: H) -> Self {
        // Enable Tier 2 origin-keyed lifecycle disk cache by default unless explicitly configured.
        {
            let lifecycle_store = host.lifecycle_templates_mut();
            if lifecycle_store.cache_dir().is_none() {
                lifecycle_store.set_cache_dir(Some(FyreLifecycleTemplateStore::default_cache_dir()));
            }
        }

        let event_rx = host.subscribe_events();
        let capabilities = FyreCapabilityRegistry::with_tui_defaults();
        let element_registry = FyreElementRegistry::new();
        let modifier_registry = ModifierRegistry::new();
        let image_cache = FyreImageCache::new();

        // Register all 7 canonical `fyre.*` capability IDs and bind host invocation hooks.
        for cap_id in capabilities.capability_ids() {
            host.register_capability_id(&cap_id);
        }
        let cap_reg_hook = capabilities.clone();
        host.set_capability_hook(Some(Arc::new(move |cap_id, method, payload| {
            cap_reg_hook.invoke(cap_id, method, payload)
        })));

        let elem_reg_hook = element_registry.clone();
        host.set_native_function_hook(Some(Arc::new(move |tab_id, node_id, fn_name, arg_json| {
            elem_reg_hook.invoke_function(tab_id, node_id, fn_name, arg_json)
        })));

        let mut engine = Self {
            host,
            event_rx,
            sessions: BTreeMap::new(),
            active_tab: None,
            capabilities,
            element_registry,
            modifier_registry,
            image_cache,
            deep_link_router: FyreDeepLinkRouter::new(),
            reachability: FyreReachabilityMonitor::new(),
            #[cfg(all(debug_assertions, not(doctest)))]
            devtools: None,
            #[cfg(all(debug_assertions, not(doctest)))]
            devtools_highlight_version: 0,
            diagnostic_log: FyreDiagnosticLog::new(),
        };
        engine.emit_dialect_manifest();
        engine
    }

    /// Builds the current [`FyreDialectManifest`] from registered elements, modifiers,
    /// native functions, and canonical `fyre.*` capabilities.
    #[must_use]
    pub fn build_dialect_manifest(&self) -> FyreDialectManifest {
        let mut mods: Vec<String> = BUILTIN_MODIFIERS.iter().copied().map(str::to_owned).collect();
        mods.extend(self.modifier_registry.custom_modifier_names());
        mods.sort();
        mods.dedup();
        self.element_registry
            .build_dialect_manifest(mods, self.capabilities.capability_ids())
    }

    /// Pushes the current [`FyreDialectManifest`] to the host and updates DevTools if active.
    pub fn emit_dialect_manifest(&mut self) -> bool {
        let manifest = self.build_dialect_manifest();
        let ok = self.host.register_dialect_manifest(&manifest).is_ok();
        #[cfg(all(debug_assertions, not(doctest)))]
        if let Some(ref dt) = self.devtools
            && let Some(json) = LocalVmlMockHost::dialect_manifest_to_json(&manifest)
        {
            dt.set_manifest_json(json);
        }
        ok
    }

    /// Registers a [`FyreCapability`] on this engine and host, re-emitting `DialectManifest`.
    pub fn register_capability(&mut self, capability: Arc<dyn FyreCapability>) -> String {
        let id = self.capabilities.register(capability);
        self.host.register_capability_id(&id);
        let _ = self.emit_dialect_manifest();
        id
    }

    /// Unregisters a capability by exact ID on this engine and host, re-emitting `DialectManifest`.
    pub fn unregister_capability(&mut self, capability_id: &str) -> bool {
        let removed = self.capabilities.unregister(capability_id);
        self.host.unregister_capability_id(capability_id);
        let _ = self.emit_dialect_manifest();
        removed
    }

    /// Invokes a registered capability strictly by its canonical `fyre.*` ID through the host bridge.
    pub fn invoke_capability(
        &self,
        capability_id: &str,
        method: &str,
        payload_json: &str,
    ) -> Result<String, String> {
        let resp = self
            .host
            .invoke_capability(capability_id, method, payload_json)?;
        // `crane-mock` capability trampolines serialize hook `Err(...)` as `{"error":...}` JSON
        // with `CRANE_MOCK_OK`; surface top-level capability errors as `Err` to callers.
        if let Ok(fyre_bridge::JsonValue::Object(map)) = fyre_bridge::JsonValue::parse(&resp)
            && map.contains_key("error")
        {
            return Err(resp);
        }
        Ok(resp)
    }

    /// Registers a custom widget renderer and refreshes the host `DialectManifest`.
    pub fn register_widget<F>(
        &mut self,
        tag: impl Into<String>,
        descriptor: FyreElementDescriptor,
        render_fn: F,
    ) where
        F: Fn(
                &crate::store::StoredNode,
                &FyreStore,
                ratatui::layout::Rect,
                &mut ratatui::buffer::Buffer,
                &RatatuiResolvedStyle,
            ) + Send
            + Sync
            + 'static,
    {
        self.element_registry.register_widget(tag, descriptor, render_fn);
        let _ = self.emit_dialect_manifest();
    }

    /// Registers a fallible/potentially panicking custom widget renderer isolated with
    /// `catch_unwind` -> `FYRE-VIEW-001` and refreshes the host `DialectManifest`.
    pub fn register_throwing_widget<F>(
        &mut self,
        tag: impl Into<String>,
        descriptor: FyreElementDescriptor,
        render_fn: F,
    ) where
        F: Fn(
                &crate::store::StoredNode,
                &FyreStore,
                ratatui::layout::Rect,
                &mut ratatui::buffer::Buffer,
                &RatatuiResolvedStyle,
            ) -> Result<(), String>
            + Send
            + Sync
            + 'static,
    {
        self.element_registry
            .register_throwing_widget(tag, descriptor, render_fn);
        let _ = self.emit_dialect_manifest();
    }

    /// Registers a native function callable from JS/host and refreshes `DialectManifest`.
    pub fn register_function<F>(&mut self, name: impl Into<String>, handler: F)
    where
        F: Fn(FyreTabId, FyreNodeId, &str) -> Result<String, String> + Send + Sync + 'static,
    {
        self.element_registry.register_function(name, handler);
        let _ = self.emit_dialect_manifest();
    }

    /// Invokes a registered native function via the host hook bridge.
    pub fn invoke_function(
        &self,
        tab_id: FyreTabId,
        node_id: FyreNodeId,
        fn_name: &str,
        arg_json: &str,
    ) -> Result<String, String> {
        self.host
            .invoke_native_function(tab_id, node_id, fn_name, arg_json)
    }

    /// Registers a custom VSS modifier (bumping the 512-entry LRU cache generation) and refreshes `DialectManifest`.
    pub fn register_modifier<F>(&mut self, name: impl Into<String>, handler: F)
    where
        F: Fn(&str, &mut RatatuiResolvedStyle) -> Result<(), String> + Send + Sync + 'static,
    {
        self.modifier_registry.register_modifier(name, handler);
        let _ = self.emit_dialect_manifest();
    }

    /// Returns a reference to the capability registry.
    #[must_use]
    pub const fn capabilities(&self) -> &FyreCapabilityRegistry {
        &self.capabilities
    }

    /// Returns a reference to the custom element & function registry.
    #[must_use]
    pub const fn element_registry(&self) -> &FyreElementRegistry {
        &self.element_registry
    }

    /// Returns a reference to the custom modifier registry & LRU style cache.
    #[must_use]
    pub const fn modifier_registry(&self) -> &ModifierRegistry {
        &self.modifier_registry
    }

    /// Returns a reference to the bounded LRU image cache.
    #[must_use]
    pub const fn image_cache(&self) -> &FyreImageCache {
        &self.image_cache
    }

    /// Returns a reference to the deep-link URL router.
    #[must_use]
    pub const fn deep_link_router(&self) -> &FyreDeepLinkRouter {
        &self.deep_link_router
    }

    /// Returns a mutable reference to the deep-link URL router.
    pub fn deep_link_router_mut(&mut self) -> &mut FyreDeepLinkRouter {
        &mut self.deep_link_router
    }

    /// Returns a reference to the network reachability monitor.
    #[must_use]
    pub const fn reachability(&self) -> &FyreReachabilityMonitor {
        &self.reachability
    }

    /// Returns a mutable reference to the network reachability monitor.
    pub fn reachability_mut(&mut self) -> &mut FyreReachabilityMonitor {
        &mut self.reachability
    }

    /// Returns a reference to the deduplicated engine diagnostic log.
    #[must_use]
    pub const fn diagnostic_log(&self) -> &FyreDiagnosticLog {
        &self.diagnostic_log
    }

    /// Returns a mutable reference to the deduplicated engine diagnostic log.
    pub fn diagnostic_log_mut(&mut self) -> &mut FyreDiagnosticLog {
        &mut self.diagnostic_log
    }

    /// Returns a reference to the underlying [`FyreHost`].
    #[must_use]
    pub const fn host(&self) -> &H {
        &self.host
    }

    /// Returns a mutable reference to the underlying [`FyreHost`].
    pub fn host_mut(&mut self) -> &mut H {
        &mut self.host
    }

    /// Creates a new tab, optionally navigates to `initial_url`, and polls resulting commits/events.
    pub fn create_tab(&mut self, initial_url: Option<&str>) -> FyreTabId {
        let profile = self.host.client_profile().clone();
        let tab_id = self.host.create_tab(initial_url);
        let mut session = FyreTabSession::new(tab_id, profile);
        session.lifecycle_store = self.host.lifecycle_templates().clone();
        session.element_registry = self.element_registry.clone();
        session.modifier_registry = self.modifier_registry.clone();
        session.image_cache = self.image_cache.clone();
        session.capabilities = self.capabilities.clone();
        self.sessions.insert(tab_id, session);
        if self.active_tab.is_none() {
            self.active_tab = Some(tab_id);
        }
        self.poll_events();
        tab_id
    }

    /// Closes a tab and removes its [`FyreTabSession`].
    pub fn close_tab(&mut self, tab_id: FyreTabId) {
        self.host.close_tab(tab_id);
        self.sessions.remove(&tab_id);
        if self.active_tab == Some(tab_id) {
            self.active_tab = self.sessions.keys().next().copied();
        }
        self.poll_events();
    }

    /// Navigates `tab_id` to `url`, saving a frozen back-stack snapshot first, then polls events.
    pub fn navigate(&mut self, tab_id: FyreTabId, url: &str) {
        if let Some(session) = self.sessions.get_mut(&tab_id) {
            session.save_frozen_snapshot();
            session.active_sheet = None;
            session.active_fullscreen_cover = None;
            session.scroll_offset = 0;
            session.focused_node = None;
            session.hovered_node = None;
        }
        self.host.navigate(tab_id, url);
        self.poll_events();
    }

    /// Replaces the current document in-place (`FyrePresentationHint::Replace`) without growing history depth.
    pub fn same_document_replace(&mut self, tab_id: FyreTabId, url: &str, vml: &str) -> bool {
        let ok = self
            .host
            .load_vml_with_hint(tab_id, url, vml, FyrePresentationHint::Replace);
        self.poll_events();
        ok
    }

    /// Sets physical TRBL safe-area & keyboard insets (`FyreCssEnv`) on `tab_id` and forwards to host.
    pub fn set_css_env(&mut self, tab_id: FyreTabId, env: FyreCssEnv) {
        if let Some(session) = self.sessions.get_mut(&tab_id) {
            session.css_env = env;
        }
        self.host.set_css_env(tab_id, env);
    }

    /// Presents VML content as a distinct floating `Sheet` overlay over `tab_id`.
    pub fn present_sheet(&mut self, tab_id: FyreTabId, url: &str, vml: &str) -> bool {
        if let Ok(parsed) = fyre_bridge::LocalVmlParser::parse(vml)
            && let Some(session) = self.sessions.get_mut(&tab_id)
        {
            session.active_fullscreen_cover = None;
            session.active_sheet = Some(parsed.root);
            session.presentation_hint = FyrePresentationHint::Sheet;
            let _ = url;
            return true;
        }
        false
    }

    /// Presents VML content as a distinct `FullScreenCover` clearing the entire viewport.
    pub fn present_full_screen_cover(&mut self, tab_id: FyreTabId, url: &str, vml: &str) -> bool {
        if let Ok(parsed) = fyre_bridge::LocalVmlParser::parse(vml)
            && let Some(session) = self.sessions.get_mut(&tab_id)
        {
            session.active_sheet = None;
            session.active_fullscreen_cover = Some(parsed.root);
            session.presentation_hint = FyrePresentationHint::FullScreenCover;
            let _ = url;
            return true;
        }
        false
    }

    /// Dismisses any active `Sheet` or `FullScreenCover` presentation on `tab_id`, optionally
    /// emitting a unidirectional `"dismiss"` [`FyreInputEvent::CustomEvent`] upward.
    pub fn dismiss_presentation(&mut self, tab_id: FyreTabId) {
        let dismissed_root = self.sessions.get_mut(&tab_id).and_then(|session| {
            let root_id = session
                .active_sheet
                .as_ref()
                .or(session.active_fullscreen_cover.as_ref())
                .map(|r| r.id);
            session.active_sheet = None;
            session.active_fullscreen_cover = None;
            session.presentation_hint = FyrePresentationHint::None;
            root_id
        });
        if let Some(node_id) = dismissed_root {
            self.host.dispatch_input(
                tab_id,
                FyreInputEvent::CustomEvent {
                    node_id,
                    name: "dismiss".to_owned(),
                    detail_json: None,
                },
            );
            self.poll_events();
        }
    }

    /// Navigates backward in `tab_id`'s history stack.
    pub fn go_back(&mut self, tab_id: FyreTabId) -> bool {
        let moved = self.host.go_back(tab_id);
        if moved && let Some(session) = self.sessions.get_mut(&tab_id) {
            session.scroll_offset = 0;
            session.focused_node = None;
            session.hovered_node = None;
        }
        self.poll_events();
        moved
    }

    /// Navigates forward in `tab_id`'s history stack.
    pub fn go_forward(&mut self, tab_id: FyreTabId) -> bool {
        let moved = self.host.go_forward(tab_id);
        if moved && let Some(session) = self.sessions.get_mut(&tab_id) {
            session.scroll_offset = 0;
            session.focused_node = None;
            session.hovered_node = None;
        }
        self.poll_events();
        moved
    }

    /// Traverses `tab_id`'s session history by `delta` entries (`crane_mock_host_go_history`),
    /// safely clamped to `[-MAX_HISTORY_DELTA, MAX_HISTORY_DELTA]` so `i32::MIN`/`isize::MIN`
    /// never overflow.
    pub fn go_history(&mut self, tab_id: FyreTabId, delta: isize) -> bool {
        let clamped = delta.clamp(-MAX_HISTORY_DELTA, MAX_HISTORY_DELTA);
        let moved = self.host.go_history(tab_id, clamped);
        if moved && let Some(session) = self.sessions.get_mut(&tab_id) {
            session.scroll_offset = 0;
            session.focused_node = None;
            session.hovered_node = None;
        }
        self.poll_events();
        moved
    }

    /// Reloads the current URL in `tab_id`.
    pub fn reload(&mut self, tab_id: FyreTabId) {
        self.host.reload(tab_id);
        self.poll_events();
    }

    /// Pops `tab_id`'s history stack back to its root entry.
    pub fn pop_to_root(&mut self, tab_id: FyreTabId) -> bool {
        let popped = self.host.pop_to_root(tab_id);
        if popped && let Some(session) = self.sessions.get_mut(&tab_id) {
            session.active_sheet = None;
            session.active_fullscreen_cover = None;
            session.scroll_offset = 0;
            session.focused_node = None;
            session.hovered_node = None;
        }
        self.poll_events();
        popped
    }

    /// Flushes persistent storage on the host and Tier 2 lifecycle templates on disk.
    pub fn flush_storage(&mut self) {
        self.host.flush_storage();
    }

    /// Handles system or terminal memory pressure: forwards to host, shrinks every tab store,
    /// and evicts caches based on severity.
    pub fn handle_memory_pressure(&mut self, level: FyreMemoryPressureLevel) {
        self.host.notify_memory_pressure(level);
        for session in self.sessions.values_mut() {
            session.store.shrink_if_needed();
            if matches!(level, FyreMemoryPressureLevel::Warning | FyreMemoryPressureLevel::Critical)
            {
                session.clear_frozen_snapshots();
            }
            if level == FyreMemoryPressureLevel::Critical {
                session.smoothed_numbers.clear();
                session.console_messages.clear();
            }
        }
        if matches!(level, FyreMemoryPressureLevel::Warning | FyreMemoryPressureLevel::Critical) {
            self.image_cache.clear();
        }
        if level == FyreMemoryPressureLevel::Critical {
            self.modifier_registry.invalidate_cache();
        }
    }

    /// Updates user preferences (`color_scheme`, `reduced_motion`, `high_contrast`) and re-evaluates
    /// `@media` stylesheets across all open tabs.
    pub fn set_preferences(&mut self, prefs: FyreUserPreferences) {
        for session in self.sessions.values_mut() {
            session.client_profile.color_scheme = prefs.color_scheme;
            session.client_profile.reduced_motion = prefs.reduced_motion;
        }
        self.host.set_preferences(prefs);
        self.poll_events();
    }

    /// Updates terminal viewport dimensions across all open tabs (`SIGWINCH` / `Event::Resize`),
    /// syncing `client_profile`, `GeometrySnapshot`, and reactive VSS `@media` rules.
    pub fn handle_resize(&mut self, cols: u16, rows: u16) {
        let mut profile = self.host.client_profile().clone();
        if profile_cols(&profile) == cols && profile_rows(&profile) == rows {
            return;
        }
        profile.cols = Some(cols.max(1));
        profile.rows = Some(rows.max(1));
        profile.width = u32::from(cols.max(1));
        profile.height = u32::from(rows.max(1));
        let vp = FyreViewportMetrics {
            width: f64::from(cols.max(1)),
            height: f64::from(rows.max(1)),
            scale_factor: 1.0,
            refresh_rate_hz: 60.0,
        };
        for session in self.sessions.values_mut() {
            session.geometry.update_viewport(vp);
        }
        self.sync_client_profile(profile);
    }

    /// Polls live terminal dimensions (e.g., after `SIGWINCH`) and runs [`Self::handle_resize`]
    /// if the terminal size changed. Returns `true` if a resize occurred.
    pub fn poll_terminal_resize(&mut self) -> bool {
        if let Ok((cols, rows)) = crossterm::terminal::size() {
            let cur = self.host.client_profile();
            if profile_cols(cur) != cols || profile_rows(cur) != rows {
                self.handle_resize(cols, rows);
                return true;
            }
        }
        false
    }

    /// Resolves and opens an external deep-link URI on `tab_id`, emitting `FYRE-NAV-003` on failure.
    pub fn open_deep_link(
        &mut self,
        tab_id: FyreTabId,
        raw_url: &str,
    ) -> Result<String, FyreDiagnostic> {
        match self.deep_link_router.resolve(raw_url) {
            Ok(matched) => {
                self.navigate(tab_id, &matched.route);
                Ok(matched.route)
            }
            Err(diag) => {
                self.diagnostic_log.record(diag.clone());
                if let Some(session) = self.sessions.get_mut(&tab_id) {
                    session.diagnostic_log.record(diag.clone());
                    session.store.push_diagnostic(diag.clone());
                }
                Err(diag)
            }
        }
    }

    /// Captures all open tabs and custom app state into a bounded ≤64 KiB JSON snapshot.
    #[must_use]
    pub fn capture_restorable_state(
        &self,
        custom_state: BTreeMap<String, String>,
    ) -> FyreRestorableSessionState {
        let tabs = self
            .sessions
            .values()
            .map(|s| {
                let focused_attr_id = s
                    .focused_node
                    .and_then(|nid| s.store.node(nid))
                    .and_then(|n| n.id_attr().map(str::to_owned));
                let history = if s.history_urls.is_empty() && !s.current_url.is_empty() {
                    vec![s.current_url.clone()]
                } else {
                    s.history_urls.clone()
                };
                RestorableTabState {
                    tab_id: s.tab_id.0,
                    current_url: s.current_url.clone(),
                    history,
                    entry_index: s.entry_index,
                    scroll_offset: s.scroll_offset,
                    focused_attr_id,
                }
            })
            .collect();
        FyreRestorableSessionState {
            schema_version: crate::runtime::RESTORABLE_STATE_SCHEMA_VERSION,
            active_tab_id: self.active_tab.map(|t| t.0),
            tabs,
            custom_state,
        }
    }

    /// Restores open tabs, URLs, scroll offsets, and focused element IDs from a bounded snapshot.
    pub fn restore_session_state(&mut self, state: &FyreRestorableSessionState) -> Vec<FyreTabId> {
        let mut created = Vec::new();
        let mut active_mapped: Option<FyreTabId> = None;
        for tab_state in &state.tabs {
            let initial =
                (!tab_state.current_url.is_empty()).then_some(tab_state.current_url.as_str());
            let new_id = self.create_tab(initial);
            if let Some(session) = self.sessions.get_mut(&new_id) {
                session.scroll_offset = tab_state.scroll_offset;
                if let Some(ref attr_id) = tab_state.focused_attr_id
                    && let Some(node) = session.store.find_by_attr_id(attr_id)
                {
                    session.focused_node = Some(node.id);
                }
            }
            if state.active_tab_id == Some(tab_state.tab_id) {
                active_mapped = Some(new_id);
            }
            created.push(new_id);
        }
        if let Some(active) = active_mapped {
            self.active_tab = Some(active);
        }
        created
    }

    /// Polls [`FyreReachabilityMonitor`], updates the host, and auto-reloads open tabs when
    /// transitioning from offline -> online with `auto_reload_on_reconnect == true`.
    pub fn poll_reachability(&mut self) -> (FyreReachabilityState, bool) {
        let (state, changed, reconnected) = self.reachability.poll();
        if changed {
            self.host.set_network_reachability(state.clone());
        }
        let reloaded = reconnected && self.reachability.auto_reload_on_reconnect();
        if reloaded {
            let tab_ids: Vec<FyreTabId> = self.sessions.keys().copied().collect();
            for tid in tab_ids {
                self.reload(tid);
            }
        }
        (state, reloaded)
    }

    /// Starts the debug-only hardened loopback HTTP/JSON-RPC/MCP [`FyreDevToolsServer`] backed by
    /// `crane_mock_host_start_devtools`. Completely stripped from Release binaries.
    #[cfg(all(debug_assertions, not(doctest)))]
    pub fn start_devtools(
        &mut self,
        options: &FyreDevToolsOptions,
    ) -> Result<FyreDevToolsInfo, FyreDiagnostic> {
        let manifest = self.build_dialect_manifest();
        let manifest_json = LocalVmlMockHost::dialect_manifest_to_json(&manifest)
            .unwrap_or_else(|| "{}".to_owned());
        // Validate loopback binding and start hardened server BEFORE advertising to host.
        let host_info = self.host.start_devtools(options).map_err(|msg| {
            let diag = FyreDiagnostic::error(diag_codes::DEVTOOLS_ERROR, msg);
            self.diagnostic_log.record(diag.clone());
            diag
        })?;
        let server = match FyreDevToolsServer::start(options, host_info, manifest_json) {
            Ok(srv) => srv,
            Err(diag) => {
                self.host.stop_devtools();
                self.diagnostic_log.record(diag.clone());
                return Err(diag);
            }
        };
        let info = server.info().clone();
        self.devtools_highlight_version = 0;
        self.devtools = Some(server);
        self.sync_devtools_snapshot();
        Ok(info)
    }

    /// Stops [`FyreDevToolsServer`] and calls `crane_mock_host_stop_devtools` (Debug only).
    #[cfg(all(debug_assertions, not(doctest)))]
    pub fn stop_devtools(&mut self) {
        if let Some(mut srv) = self.devtools.take() {
            srv.stop();
        }
        self.host.stop_devtools();
    }

    /// Returns active [`FyreDevToolsServer`] handle, if running (Debug only).
    #[cfg(all(debug_assertions, not(doctest)))]
    #[must_use]
    pub fn devtools_server(&self) -> Option<&FyreDevToolsServer> {
        self.devtools.as_ref()
    }

    /// Syncs the active session's DOM, diagnostics, and geometry into [`FyreDevToolsServer`]
    /// and pulls any remotely requested `NodeHighlightOverlay` target back into the session (Debug only).
    #[cfg(all(debug_assertions, not(doctest)))]
    pub fn sync_devtools_snapshot(&mut self) {
        let Some(ref server) = self.devtools else {
            return;
        };
        let highlight_update = server.highlight_update_since(self.devtools_highlight_version);
        if let Some(active_id) = self.active_tab
            && let Some(session) = self.sessions.get_mut(&active_id)
        {
            if let Some((ver, highlight)) = highlight_update {
                self.devtools_highlight_version = ver;
                session.highlighted_node = highlight;
            }
            server.update_snapshot(
                session.store.to_dom_json(),
                session.store.all_diagnostics(),
                Some(Arc::clone(&session.geometry)),
            );
        }
    }

    /// Executes a local VML §5 lifecycle template action (`"retry"`, `"reload"`, `"back"`).
    pub fn trigger_lifecycle_action(&mut self, tab_id: FyreTabId, action: &str) -> bool {
        match action.trim().to_ascii_lowercase().as_str() {
            "retry" | "reload" => {
                self.reload(tab_id);
                true
            }
            "back" | "go-back" => {
                if self.go_back(tab_id) {
                    true
                } else if let Some(session) = self.sessions.get_mut(&tab_id) {
                    session.active_lifecycle = None;
                    true
                } else {
                    false
                }
            }
            "pop-to-root" | "root" => self.pop_to_root(tab_id),
            _ => false,
        }
    }

    /// Dispatches a strictly unidirectional `FyreInputEvent::EditControl` (`tag = 1`) with an
    /// automatically allocated monotonic `edit_revision`, updating local [`FyreTextDraftState`]
    /// for text controls while NEVER mutating DOM attributes locally (`SPEC.md` §4.4.5).
    pub fn dispatch_edit_control(
        &mut self,
        tab_id: FyreTabId,
        node_id: FyreNodeId,
        state: FyreControlState,
    ) -> u64 {
        let edit_revision = if let Some(session) = self.sessions.get_mut(&tab_id) {
            if session.is_frozen_snapshot() {
                let diag = FyreDiagnostic::info(
                    diag_codes::EVT_SUPPRESSED,
                    "Suppressed control edit while viewing a frozen back-stack snapshot.",
                )
                .with_node(node_id);
                session.diagnostic_log.record(diag.clone());
                self.diagnostic_log.record(diag);
                return 0;
            }
            if let FyreControlState::Text { ref value, selection_start, selection_end } = state {
                let draft = session.text_drafts.entry(node_id).or_default();
                let rev = draft.record_local_edit(value.clone(), selection_start, selection_end);
                session.next_edit_revision = session.next_edit_revision.max(rev);
                rev
            } else {
                session.next_edit_revision()
            }
        } else {
            1
        };

        self.dispatch_input(
            tab_id,
            FyreInputEvent::EditControl { node_id, state, edit_revision },
        );
        edit_revision
    }

    /// Updates live pointer hover state (`MouseEventKind::Moved`), toggling `:hover` and
    /// dispatching `FyreInputEvent::Hover` leave/enter pairs.
    pub fn update_hover(&mut self, tab_id: FyreTabId, new_hovered: Option<FyreNodeId>) {
        let prev = self.sessions.get(&tab_id).and_then(|s| s.hovered_node);
        if prev == new_hovered {
            return;
        }
        if self.sessions.get(&tab_id).is_some_and(FyreTabSession::is_frozen_snapshot) {
            return;
        }
        if let Some(old_id) = prev {
            if let Some(session) = self.sessions.get_mut(&tab_id)
                && let Some(node) = session.store.node_mut(old_id)
            {
                node.interaction_states.remove(FyreInteractionStates::HOVER);
            }
            self.host.dispatch_input(
                tab_id,
                FyreInputEvent::Hover { node_id: old_id, is_hovering: false },
            );
        }
        if let Some(session) = self.sessions.get_mut(&tab_id) {
            session.hovered_node = new_hovered;
            if let Some(nid) = new_hovered
                && let Some(node) = session.store.node_mut(nid)
            {
                node.interaction_states.insert(FyreInteractionStates::HOVER);
            }
        }
        if let Some(nid) = new_hovered {
            self.host.dispatch_input(
                tab_id,
                FyreInputEvent::Hover { node_id: nid, is_hovering: true },
            );
        }
        self.poll_events();
    }

    /// Delivers bracketed-paste / IME composition text (`Start` -> `Update` -> `End`) to `node_id`.
    pub fn dispatch_paste_ime(&mut self, tab_id: FyreTabId, node_id: FyreNodeId, text: &str) {
        if self.sessions.get(&tab_id).is_some_and(FyreTabSession::is_frozen_snapshot) {
            return;
        }
        for phase in [FyreImePhase::Start, FyreImePhase::Update, FyreImePhase::End] {
            self.host.dispatch_input(
                tab_id,
                FyreInputEvent::Ime {
                    node_id,
                    phase,
                    text: if phase == FyreImePhase::Start {
                        String::new()
                    } else {
                        text.to_owned()
                    },
                },
            );
        }
        self.poll_events();
    }

    /// Dispatches a strictly unidirectional user input event (`tags 0..=6`) into `tab_id`,
    /// suppressing inputs while viewing a frozen snapshot, validating `<Link href>` via
    /// [`fyre_bridge::sanitize_url`], and handling lifecycle actions cleanly.
    pub fn dispatch_input(&mut self, tab_id: FyreTabId, event: FyreInputEvent) {
        if let Some(session) = self.sessions.get_mut(&tab_id)
            && session.is_frozen_snapshot()
        {
            let diag = FyreDiagnostic::info(
                diag_codes::EVT_SUPPRESSED,
                "Suppressed interactive input event while viewing a frozen back-stack snapshot.",
            );
            session.diagnostic_log.record(diag.clone());
            self.diagnostic_log.record(diag);
            return;
        }

        if let FyreInputEvent::Activate { node_id } = &event {
            let local_nav = self.sessions.get(&tab_id).and_then(|session| {
                let node = session.store.node(*node_id)?;
                if let Some(action) = node.attr("action") {
                    let lower = action.trim().to_ascii_lowercase();
                    if matches!(lower.as_str(), "retry" | "reload" | "back" | "go-back") {
                        return Some(LocalActivation::Lifecycle(lower));
                    }
                }
                if node.tag == "Link"
                    && let Some(href) = node.attr("href")
                {
                    return Some(LocalActivation::Navigate(href.to_owned(), *node_id));
                }
                None
            });

            if let Some(act) = local_nav {
                match act {
                    LocalActivation::Lifecycle(action) => {
                        self.trigger_lifecycle_action(tab_id, &action);
                        return;
                    }
                    LocalActivation::Navigate(href, nid) => {
                        match sanitize_url(&href, UrlContext::Link) {
                            Ok(safe_href) => {
                                self.navigate(tab_id, &safe_href);
                            }
                            Err(err) => {
                                let diag = err.to_diagnostic(&href).with_node(nid);
                                self.diagnostic_log.record(diag.clone());
                                if let Some(session) = self.sessions.get_mut(&tab_id) {
                                    session.diagnostic_log.record(diag.clone());
                                    session.store.push_diagnostic(diag);
                                }
                            }
                        }
                        return;
                    }
                }
            }
        }

        if let FyreInputEvent::Focus { node_id } = &event
            && let Some(session) = self.sessions.get_mut(&tab_id)
        {
            session.focused_node = *node_id;
        }

        self.host.dispatch_input(tab_id, event);
        self.poll_events();
    }

    /// Responds to a pending modal dialog and clears `active_dialog` on the owning tab session.
    pub fn respond_dialog(&mut self, request_id: u64, response: FyreDialogResponse) -> bool {
        for session in self.sessions.values_mut() {
            if session.active_dialog.as_ref().is_some_and(|d| d.id == request_id) {
                session.active_dialog = None;
                session.dialog_prompt_buffer.clear();
            }
        }
        let handled = self.host.respond_dialog(request_id, response);
        self.poll_events();
        handled
    }

    /// Synchronizes an updated [`FyreClientProfile`] to the host and all open tab sessions,
    /// triggering reactive VSS `@media` re-evaluation across every open tab.
    pub fn sync_client_profile(&mut self, profile: FyreClientProfile) {
        let vp = FyreViewportMetrics {
            width: f64::from(profile_cols(&profile)),
            height: f64::from(profile_rows(&profile)),
            scale_factor: 1.0,
            refresh_rate_hz: 60.0,
        };
        for session in self.sessions.values_mut() {
            session.client_profile = profile.clone();
            session.geometry.update_viewport(vp);
        }
        self.host.set_client_profile(profile);
        self.poll_events();
    }

    /// Polls all queued [`FyreHostEvent`]s from the host channel without blocking.
    /// Automatically requests a resync (`host.request_resync`) on any commit sequence gap or
    /// atomic batch rollback (`FYRE-BRIDGE-001`).
    pub fn poll_events(&mut self) -> usize {
        let mut processed = 0usize;
        let mut saw_lifecycle_or_nav = false;
        let mut resync_tabs: Vec<FyreTabId> = Vec::new();
        while let Ok(event) = self.event_rx.try_recv() {
            match &event {
                FyreHostEvent::Console(msg) => {
                    self.diagnostic_log.record(msg.to_diagnostic());
                    if let Some(active) = self.active_tab
                        && let Some(session) = self.sessions.get_mut(&active)
                    {
                        session.apply_host_event(event);
                    }
                }
                FyreHostEvent::Diagnostic { tab_id, diagnostic } => {
                    self.diagnostic_log.record(diagnostic.clone());
                    let target = (*tab_id).or(self.active_tab);
                    if let Some(tid) = target
                        && let Some(session) = self.sessions.get_mut(&tid)
                    {
                        session.apply_host_event(event);
                    }
                }
                FyreHostEvent::FontFace { tab_id, .. } => {
                    let target = if *tab_id == FyreTabId(0) {
                        self.active_tab
                    } else {
                        Some(*tab_id)
                    };
                    if let Some(tid) = target
                        && let Some(session) = self.sessions.get_mut(&tid)
                    {
                        session.apply_host_event(event);
                    }
                }
                _ => {
                    if matches!(
                        event,
                        FyreHostEvent::Navigation(_) | FyreHostEvent::LifecycleTemplateChanged { .. }
                    ) {
                        saw_lifecycle_or_nav = true;
                    }
                    let tab_id = match &event {
                        FyreHostEvent::Commit(c) => c.tab_id,
                        FyreHostEvent::Navigation(
                            FyreNavigationEvent::Started { tab_id, .. }
                            | FyreNavigationEvent::Committed { tab_id, .. }
                            | FyreNavigationEvent::Failed { tab_id, .. },
                        )
                        | FyreHostEvent::ConnectionChanged { tab_id, .. }
                        | FyreHostEvent::LifecycleTemplateChanged { tab_id, .. } => *tab_id,
                        FyreHostEvent::DialogRequested(req) => req.tab_id,
                        FyreHostEvent::Console(_)
                        | FyreHostEvent::Diagnostic { .. }
                        | FyreHostEvent::FontFace { .. } => unreachable!(),
                    };

                    if let Some(session) = self.sessions.get_mut(&tab_id) {
                        session.apply_host_event(event);
                        if session.store.take_needs_resync() && !resync_tabs.contains(&tab_id) {
                            resync_tabs.push(tab_id);
                        }
                    }
                }
            }
            processed += 1;
        }

        // Only clone lifecycle templates when navigation or lifecycle events actually arrived
        // (avoids per-poll deep cloning on every Commit/Input/Hover event).
        if saw_lifecycle_or_nav {
            let store_snapshot = self.host.lifecycle_templates().clone();
            for session in self.sessions.values_mut() {
                session.lifecycle_store = store_snapshot.clone();
                // For relative path-only routes sharing the exact same canonical origin (e.g.
                // `"/base"` -> `"/fail503"` both on `"local"`), promote BuiltIn fallback to the
                // current document's same-origin LiveHead/PersistedHead template without ever
                // leaking across distinct `scheme://host:port` origins.
                if let Some((ref tpl, FyreLifecycleTemplateTier::BuiltIn)) =
                    session.active_lifecycle
                {
                    let failed_url = session.last_failed_url.as_deref().unwrap_or("");
                    if let Some(ref committed_url) = session.last_committed_url {
                        let same_origin = FyreLifecycleTemplateStore::origin_from_url(failed_url)
                            == FyreLifecycleTemplateStore::origin_from_url(committed_url);
                        if same_origin
                            && !committed_url.is_empty()
                            && let Some((resolved, tier)) = session
                                .lifecycle_store
                                .resolve_for_origin(committed_url, tpl.kind)
                            && tier != FyreLifecycleTemplateTier::BuiltIn
                        {
                            session.active_lifecycle = Some((resolved.clone(), tier));
                        }
                    }
                }
            }
        }

        for (&tid, session) in &mut self.sessions {
            if session.store.take_needs_resync() && !resync_tabs.contains(&tid) {
                resync_tabs.push(tid);
            }
        }

        if !resync_tabs.is_empty() {
            for tid in resync_tabs {
                self.host.request_resync(tid);
            }
            while let Ok(event) = self.event_rx.try_recv() {
                if let FyreHostEvent::Commit(ref c) = event
                    && let Some(session) = self.sessions.get_mut(&c.tab_id)
                {
                    session.apply_host_event(event);
                    processed += 1;
                }
            }
        }
        #[cfg(all(debug_assertions, not(doctest)))]
        if !self.sessions.is_empty() && self.devtools.is_some() {
            self.sync_devtools_snapshot();
        }
        processed
    }

    /// Returns a reference to the [`FyreTabSession`] for `tab_id`.
    #[must_use]
    pub fn session(&self, tab_id: FyreTabId) -> Option<&FyreTabSession> {
        self.sessions.get(&tab_id)
    }

    /// Returns a mutable reference to the [`FyreTabSession`] for `tab_id`.
    pub fn session_mut(&mut self, tab_id: FyreTabId) -> Option<&mut FyreTabSession> {
        self.sessions.get_mut(&tab_id)
    }

    /// Returns the currently active tab ID, if any.
    #[must_use]
    pub const fn active_tab(&self) -> Option<FyreTabId> {
        self.active_tab
    }

    /// Sets the active tab ID.
    pub fn set_active_tab(&mut self, tab_id: FyreTabId) {
        if self.sessions.contains_key(&tab_id) {
            self.active_tab = Some(tab_id);
        }
    }

    /// Returns a reference to the active [`FyreTabSession`].
    #[must_use]
    pub fn active_session(&self) -> Option<&FyreTabSession> {
        self.active_tab.and_then(|id| self.sessions.get(&id))
    }

    /// Returns a mutable reference to the active [`FyreTabSession`].
    pub fn active_session_mut(&mut self) -> Option<&mut FyreTabSession> {
        self.active_tab.and_then(|id| self.sessions.get_mut(&id))
    }
}

enum LocalActivation {
    Lifecycle(String),
    Navigate(String, FyreNodeId),
}
