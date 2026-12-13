//! Reactive Fyre tab session and engine orchestrating [`FyreHost`] channels, navigation state,
//! 4-tier VML §5 lifecycle templates, dialogs, and live client profile sync.

use std::collections::BTreeMap;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use fyre_bridge::{
    FYRE_DIALECT, FyreClientProfile, FyreConnectionState, FyreDialectCapabilities, FyreDialogKind,
    FyreDialogRequest, FyreDialogResponse, FyreHost, FyreHostEvent, FyreInputEvent,
    FyreLifecycleTemplate, FyreLifecycleTemplateStore, FyreLifecycleTemplateTier,
    FyreNavigationEvent, FyreNodeId, FyreTabId, LocalVmlMockHost,
};

use crate::store::FyreStore;
use crate::style::probe_modifier_signature;

/// Builds the full [`FyreDialectCapabilities`] manifest advertising every Ratatui 0.30.2 widget,
/// VSS modifier, and terminal feature supported by `fyre-ratatui`.
#[must_use]
pub fn dialect_capabilities() -> FyreDialectCapabilities {
    let mut caps = FyreDialectCapabilities::empty(FYRE_DIALECT);

    for tag in [
        "vml",
        "head",
        "body",
        // Layouts
        "VStack",
        "Column",
        "HStack",
        "Row",
        "ZStack",
        "Overlay",
        "Grid",
        "Spacer",
        "Divider",
        "Rule",
        "ScrollView",
        "Center",
        "Block",
        "Card",
        "Panel",
        // Typography
        "Text",
        "Paragraph",
        "Span",
        "Line",
        "Markdown",
        "Badge",
        "Tag",
        "Code",
        "Heading",
        "Label",
        // Interactive controls
        "Button",
        "TextInput",
        "Input",
        "TextField",
        "SearchBar",
        "Checkbox",
        "Toggle",
        "Switch",
        "RadioGroup",
        "RadioItem",
        "Slider",
        "Stepper",
        "Tabs",
        "Tab",
        "Link",
        // Data visualization & motion
        "List",
        "ListItem",
        "Table",
        "Cell",
        "Gauge",
        "LineGauge",
        "Sparkline",
        "BarChart",
        "Bar",
        "Canvas",
        "CanvasLine",
        "CanvasRect",
        "CanvasCircle",
        "CanvasWave",
        "CanvasOrbit",
        "Spinner",
        "PhaseAnimator",
        "AnimatedCounter",
        // Overlays
        "Modal",
        "Popup",
        "Clear",
    ] {
        caps = caps.with_element(tag);
    }

    for modifier in [
        "fg",
        "bg",
        "bold",
        "italic",
        "underlined",
        "underline",
        "dim",
        "reversed",
        "reverse",
        "crossed_out",
        "strikethrough",
        "slow_blink",
        "rapid_blink",
        "hidden",
        "border",
        "borders",
        "border_type",
        "border_fg",
        "border_bg",
        "border_style",
        "title",
        "title_alignment",
        "padding",
        "width",
        "height",
        "min_width",
        "max_width",
        "min_height",
        "max_height",
        "flex",
        "align",
        "alignment",
        "gap",
        "focus_fg",
        "focus_bg",
        "focus_border",
        "highlight_fg",
        "highlight_bg",
        "highlight_style",
        "highlight_symbol",
        "gauge_fg",
        "gauge_bg",
        "gauge_style",
        "wrap",
        "reset",
    ] {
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
        "sparkline",
        "barchart",
        "gauge",
        "line-gauge",
        "canvas",
        "braille",
        "table",
        "list",
        "tabs",
        "markdown",
        "animations",
    ] {
        caps = caps.with_feature(feature);
    }

    caps.with_signature_probe(probe_modifier_signature)
}

/// Live client-side state for a single Fyre tab, holding its O(1) [`FyreStore`], navigation
/// history metadata, connection state, modal dialog state, lifecycle templates, and scroll/focus.
#[derive(Debug, Clone)]
pub struct FyreTabSession {
    /// Tab identifier assigned by the host.
    pub tab_id: FyreTabId,
    /// O(1) reactive DOM store updated from [`fyre_bridge::RenderCommit`]s.
    pub store: FyreStore,
    /// Current committed or requested URL/route path.
    pub current_url: String,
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
    /// Synchronized 4-tier VML §5 lifecycle template store.
    pub lifecycle_store: FyreLifecycleTemplateStore,
    /// Active terminal capability profile (used for color depth, Unicode fallback, reduced motion).
    pub client_profile: FyreClientProfile,
    /// Currently focused interactive DOM node ID, if any.
    pub focused_node: Option<FyreNodeId>,
    /// Vertical viewport scroll offset in rows.
    pub scroll_offset: u16,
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
}

impl FyreTabSession {
    /// Creates a new [`FyreTabSession`] with the given tab ID and initial client profile.
    #[must_use]
    pub fn new(tab_id: FyreTabId, profile: FyreClientProfile) -> Self {
        Self {
            tab_id,
            store: FyreStore::new(),
            current_url: String::new(),
            title: None,
            history_depth: 0,
            entry_index: 0,
            can_go_back: false,
            can_go_forward: false,
            connection_state: FyreConnectionState::Connecting,
            active_dialog: None,
            dialog_prompt_buffer: String::new(),
            dialog_selected_confirm: true,
            active_lifecycle: None,
            lifecycle_store: FyreLifecycleTemplateStore::new(),
            client_profile: profile,
            focused_node: None,
            scroll_offset: 0,
            tick: 0,
            last_commit_us: 0,
            last_error_message: None,
            last_status_code: None,
            last_failed_url: None,
        }
    }

    /// Applies a single [`FyreHostEvent`] targeting this session.
    pub fn apply_host_event(&mut self, event: FyreHostEvent) {
        match event {
            FyreHostEvent::Commit(commit) if commit.tab_id == self.tab_id => {
                let start = Instant::now();
                self.store.apply_commit(&commit);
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
                    can_go_back,
                    can_go_forward,
                } if tab_id == self.tab_id => {
                    self.current_url = url;
                    self.title = title;
                    self.entry_index = entry_index;
                    self.history_depth = entry_index.saturating_add(1);
                    self.can_go_back = can_go_back;
                    self.can_go_forward = can_go_forward;
                    self.last_error_message = None;
                    self.last_status_code = None;
                    self.last_failed_url = None;
                }
                FyreNavigationEvent::Failed {
                    tab_id,
                    url,
                    status_code,
                    message,
                } if tab_id == self.tab_id => {
                    self.last_failed_url = Some(url);
                    self.last_status_code = status_code;
                    self.last_error_message = Some(message);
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
                    FyreConnectionState::Disconnected { reason } => reason.clone(),
                    FyreConnectionState::Error { message, .. } => Some(message.clone()),
                    FyreConnectionState::Connecting => Some("Connecting...".to_owned()),
                    FyreConnectionState::Connected => Some("Connected".to_owned()),
                }),
            "statusCode" | "status_code" | "status" => self
                .last_status_code
                .map(|c| c.to_string())
                .or_else(|| match &self.connection_state {
                    FyreConnectionState::Error {
                        status_code: Some(c),
                        ..
                    } => Some(c.to_string()),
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

    /// Adjusts `scroll_offset` clamped within `0..=max_scroll`.
    pub fn scroll_by(&mut self, delta: i32, max_scroll: u16) {
        let cur = i32::from(self.scroll_offset);
        let next = (cur + delta).clamp(0, i32::from(max_scroll));
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        {
            self.scroll_offset = next as u16;
        }
    }

    /// Advances the animation frame tick counter.
    pub fn advance_tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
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
/// and maintaining live [`FyreTabSession`] state per tab.
pub struct FyreEngine<H: FyreHost = LocalVmlMockHost> {
    host: H,
    event_rx: Receiver<FyreHostEvent>,
    sessions: BTreeMap<FyreTabId, FyreTabSession>,
    active_tab: Option<FyreTabId>,
}

impl FyreEngine<LocalVmlMockHost> {
    /// Creates a [`FyreEngine`] wrapping a [`LocalVmlMockHost`], automatically advertising
    /// [`dialect_capabilities()`] on the host for `@supports (...)` VSS queries.
    #[must_use]
    pub fn with_local_host(mut host: LocalVmlMockHost) -> Self {
        host.set_dialect_capabilities(dialect_capabilities());
        Self::new(host)
    }
}

impl<H: FyreHost> FyreEngine<H> {
    /// Wraps any [`FyreHost`] implementation and subscribes to its unified event channel.
    #[must_use]
    pub fn new(mut host: H) -> Self {
        let event_rx = host.subscribe_events();
        Self {
            host,
            event_rx,
            sessions: BTreeMap::new(),
            active_tab: None,
        }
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

    /// Navigates `tab_id` to `url`, resetting scroll and focus, then polls all host events.
    pub fn navigate(&mut self, tab_id: FyreTabId, url: &str) {
        if let Some(session) = self.sessions.get_mut(&tab_id) {
            session.scroll_offset = 0;
            session.focused_node = None;
        }
        self.host.navigate(tab_id, url);
        self.poll_events();
    }

    /// Navigates backward in `tab_id`'s history stack.
    pub fn go_back(&mut self, tab_id: FyreTabId) -> bool {
        let moved = self.host.go_back(tab_id);
        if moved && let Some(session) = self.sessions.get_mut(&tab_id) {
            session.scroll_offset = 0;
            session.focused_node = None;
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
            session.scroll_offset = 0;
            session.focused_node = None;
        }
        self.poll_events();
        popped
    }

    /// Executes a local VML §5 lifecycle template action (`"retry"`, `"reload"`, `"back"`).
    pub fn trigger_lifecycle_action(&mut self, tab_id: FyreTabId, action: &str) -> bool {
        match action.trim().to_ascii_lowercase().as_str() {
            "retry" | "reload" => {
                self.reload(tab_id);
                true
            }
            "back" | "go-back" => self.go_back(tab_id),
            "pop-to-root" | "root" => self.pop_to_root(tab_id),
            _ => false,
        }
    }

    /// Dispatches a user input event into `tab_id`, handling built-in `<Link href="...">` and
    /// lifecycle `action="retry|reload|back"` controls automatically, then polls host events.
    pub fn dispatch_input(&mut self, tab_id: FyreTabId, event: FyreInputEvent) {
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
                    return Some(LocalActivation::Navigate(href.to_owned()));
                }
                None
            });

            if let Some(act) = local_nav {
                match act {
                    LocalActivation::Lifecycle(action) => {
                        self.trigger_lifecycle_action(tab_id, &action);
                        return;
                    }
                    LocalActivation::Navigate(href) => {
                        self.navigate(tab_id, &href);
                        return;
                    }
                }
            }
        }

        if let FyreInputEvent::FocusChanged { node_id } = &event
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
            if session
                .active_dialog
                .as_ref()
                .is_some_and(|d| d.id == request_id)
            {
                session.active_dialog = None;
                session.dialog_prompt_buffer.clear();
            }
        }
        let handled = self.host.respond_dialog(request_id, response);
        self.poll_events();
        handled
    }

    /// Synchronizes an updated [`FyreClientProfile`] to the host and all open tab sessions,
    /// triggering live `@media` VSS re-evaluation.
    pub fn sync_client_profile(&mut self, profile: FyreClientProfile) {
        for session in self.sessions.values_mut() {
            session.client_profile = profile.clone();
        }
        self.host.sync_client_profile(profile);
        self.poll_events();
    }

    /// Polls all queued [`FyreHostEvent`]s from the host channel without blocking.
    /// Returns the number of events processed.
    pub fn poll_events(&mut self) -> usize {
        let mut processed = 0usize;
        while let Ok(event) = self.event_rx.try_recv() {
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
            };

            if let Some(session) = self.sessions.get_mut(&tab_id) {
                session.apply_host_event(event);
            }
            processed += 1;
        }

        if processed > 0 {
            let store_snapshot = self.host.lifecycle_templates().clone();
            for session in self.sessions.values_mut() {
                session.lifecycle_store = store_snapshot.clone();
            }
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
    Navigate(String),
}
