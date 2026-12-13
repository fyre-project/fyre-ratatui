//! Stateful showcase controller wiring all 16 routes, reactive host callbacks, keyboard/mouse/paste
//! routing, clickable source inspector state with OSC-52 copy, live hover tracking, and the
//! 200-op live RenderCommit benchmark.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use fyre_bridge::{
    FyreClientProfile, FyreColorScheme, FyreControlState, FyreDialogKind, FyreDialogResponse,
    FyreHost, FyreInputEvent, FyreNodeId, FyreRouteResponse, FyreTabId, LocalVmlMockHost,
    RenderOp, VSS_MEDIA_TYPE, write_json_string,
};
use fyre_ratatui::{FyreEngine, FyreTabSession, RenderContext, rect_contains};
use ratatui::layout::Rect;

use crate::fixtures::{
    ResiliencyFault, ShowcaseState, build_animations_vml, build_benchmark_vml, build_charts_vml,
    build_collections_vml, build_controls_vml, build_counter_vml, build_forms_vml,
    build_indicators_vml, build_layout_vml, build_lifecycle_cached_vml, build_lifecycle_vml,
    build_media_vml, build_navigation_vml, build_resiliency_vml, build_terminal_native_vml,
    build_typography_vml, build_vss_vml,
};
use crate::routes::{ShowcaseRoute, TargetPreset};
use crate::vss_fixtures::{RATATUI_VSS, TOKENS_VSS};

/// Active tab inside the `i`-key Source Inspector modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InspectorTab {
    /// Current route's raw VML 2.0 (`text/ratatui+vml`) source.
    #[default]
    Vml,
    /// Primary component stylesheet (`/styles/ratatui.vss`).
    RatatuiVss,
    /// Imported design tokens stylesheet (`/styles/tokens.vss`).
    TokensVss,
}

impl InspectorTab {
    /// Cycles to the next inspector source tab.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Vml => Self::RatatuiVss,
            Self::RatatuiVss => Self::TokensVss,
            Self::TokensVss => Self::Vml,
        }
    }

    /// Cycles to the previous inspector source tab.
    #[must_use]
    pub const fn prev(self) -> Self {
        match self {
            Self::Vml => Self::TokensVss,
            Self::RatatuiVss => Self::Vml,
            Self::TokensVss => Self::RatatuiVss,
        }
    }
}

/// Which region of the showcase shell currently owns arrow/Enter navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShellFocus {
    /// Navigation sidebar / top route bar.
    Sidebar,
    /// Active VML page canvas.
    #[default]
    Content,
}

/// Complete controller for the 16-screen Fyre Ratatui interactive showcase.
pub struct ShowcaseController {
    /// Underlying Fyre engine wrapping the local VML/VSS mock host.
    pub engine: FyreEngine<LocalVmlMockHost>,
    /// Active browser tab managed by the showcase.
    pub tab_id: FyreTabId,
    /// Currently selected showcase route.
    pub current_route: ShowcaseRoute,
    /// Shared reactive showcase state.
    pub state: Arc<Mutex<ShowcaseState>>,
    /// Whether the Source Inspector overlay (`i` key) is open.
    pub inspector_open: bool,
    /// Selected tab in the Source Inspector.
    pub inspector_tab: InspectorTab,
    /// Vertical scroll offset inside the Source Inspector.
    pub inspector_scroll: u16,
    /// Remaining ticks to display `[Copied!]` feedback after an OSC-52 clipboard copy.
    pub inspector_copied_ticks: u8,
    /// Most recent OSC-52 escape sequence produced by the `[Copy]` button (for terminal stdout / tests).
    pub last_clipboard_osc52: Option<String>,
    /// Active shell focus region (`Sidebar` vs `Content`).
    pub focus_area: ShellFocus,
    /// Latest frame's [`RenderContext`] for hit-testing and focus order.
    pub render_ctx: RenderContext,
    /// Latest frame's sidebar item hit rectangles (`(rect, route)`).
    pub sidebar_hits: Vec<(Rect, ShowcaseRoute)>,
    /// Clickable header `[i]` Source Inspector toggle pill rect.
    pub header_inspector_hit: Option<Rect>,
    /// Clickable header Target Preset pill rect.
    pub header_preset_hit: Option<Rect>,
    /// Clickable compact `<` previous-route arrow rect.
    pub compact_prev_hit: Option<Rect>,
    /// Clickable compact `>` next-route arrow rect.
    pub compact_next_hit: Option<Rect>,
    /// Clickable bottom `"↓ N more lines"` scroll cue rect.
    pub scroll_cue_hit: Option<Rect>,
    /// Clickable Source Inspector tab pills (`[1] VML`, `[2] ratatui.vss`, `[3] tokens.vss`).
    pub inspector_tab_hits: Vec<(Rect, InspectorTab)>,
    /// Clickable Source Inspector OSC-52 `[Copy]` button rect.
    pub inspector_copy_hit: Option<Rect>,
    /// Clickable Source Inspector `[×]` close button rect.
    pub inspector_close_hit: Option<Rect>,
    /// Latest frame's main content viewport rect (for wheel scrolling).
    pub content_area: Rect,
    /// Latest non-fatal diagnostics mirrored for the `/resiliency` diagnostics readout.
    latest_diags: Arc<Mutex<Vec<String>>>,
    /// Monotonic animation tick snapshot shared with `/animations` route handler.
    anim_tick: Arc<Mutex<u64>>,
    /// Navigation depth snapshot shared with `/navigation` route handlers.
    nav_depth: Arc<Mutex<(usize, bool)>>,
}

impl ShowcaseController {
    /// Creates a new [`ShowcaseController`] initialized with `profile` and loaded on `/counter`.
    #[must_use]
    pub fn new(profile: FyreClientProfile) -> Self {
        Self::with_route(profile, ShowcaseRoute::Counter)
    }

    /// Creates a new [`ShowcaseController`] starting directly on `initial_route`.
    #[must_use]
    pub fn with_route(profile: FyreClientProfile, initial_route: ShowcaseRoute) -> Self {
        let state = Arc::new(Mutex::new(ShowcaseState::default()));
        let latest_diags = Arc::new(Mutex::new(Vec::<String>::new()));
        let anim_tick = Arc::new(Mutex::new(0u64));
        let nav_depth = Arc::new(Mutex::new((1usize, false)));

        let mut host = LocalVmlMockHost::new(profile);
        host.register_stylesheet("/styles/tokens.vss", VSS_MEDIA_TYPE, TOKENS_VSS);
        host.register_stylesheet("/styles/ratatui.vss", VSS_MEDIA_TYPE, RATATUI_VSS);

        register_all_routes(&mut host, &state, &latest_diags, &anim_tick, &nav_depth);

        // Pre-populate PWA offline cache with `/lifecycle/cached`.
        host.mark_cached_route("/lifecycle/cached", build_lifecycle_cached_vml());

        // Wire live dialog response callback for `/controls` and `/navigation`.
        let dlg_state = Arc::clone(&state);
        host.on_dialog_response(move |host_ref, _req_id, resp| {
            let summary = match resp {
                FyreDialogResponse::Accepted(Some(text)) => {
                    format!("Accepted prompt input: \"{text}\"")
                }
                FyreDialogResponse::Accepted(None) => "Accepted / Confirmed (OK)".to_owned(),
                FyreDialogResponse::Dismissed => "Dismissed / Cancelled".to_owned(),
            };
            if let Ok(mut st) = dlg_state.lock() {
                st.controls_last_dialog = summary.clone();
                st.nav_last_dialog = summary;
            }
            let _ = host_ref;
        });

        let mut engine = FyreEngine::with_local_host(host);
        let tab_id = engine.create_tab(Some(initial_route.path()));

        let ctrl = Self {
            engine,
            tab_id,
            current_route: initial_route,
            state,
            inspector_open: false,
            inspector_tab: InspectorTab::Vml,
            inspector_scroll: 0,
            inspector_copied_ticks: 0,
            last_clipboard_osc52: None,
            focus_area: ShellFocus::Content,
            render_ctx: RenderContext::default(),
            sidebar_hits: Vec::new(),
            header_inspector_hit: None,
            header_preset_hit: None,
            compact_prev_hit: None,
            compact_next_hit: None,
            scroll_cue_hit: None,
            inspector_tab_hits: Vec::new(),
            inspector_copy_hit: None,
            inspector_close_hit: None,
            content_area: Rect::default(),
            latest_diags,
            anim_tick,
            nav_depth,
        };
        ctrl.sync_nav_depth_snapshot();
        ctrl
    }

    /// Returns a reference to the active [`FyreTabSession`].
    #[must_use]
    pub fn session(&self) -> &FyreTabSession {
        self.engine
            .session(self.tab_id)
            .expect("showcase tab always exists")
    }

    /// Returns a mutable reference to the active [`FyreTabSession`].
    pub fn session_mut(&mut self) -> &mut FyreTabSession {
        self.engine
            .session_mut(self.tab_id)
            .expect("showcase tab always exists")
    }

    /// Navigates to one of the 14 showcase routes cleanly (clearing transient faults).
    pub fn select_route(&mut self, route: ShowcaseRoute) {
        self.current_route = route;
        self.inspector_scroll = 0;
        self.engine.host_mut().set_simulated_offline(false);
        self.engine
            .host_mut()
            .set_simulated_status("/lifecycle/status-503", None);
        if route == ShowcaseRoute::Navigation
            && let Ok(mut st) = self.state.lock()
        {
            st.nav_modal_open = false;
        }
        self.engine.navigate(self.tab_id, route.path());
        self.sync_nav_depth_snapshot();
    }

    /// Applies one of the 5 terminal negotiation presets and re-evaluates `@media` VSS rules.
    pub fn apply_target_preset(&mut self, preset: TargetPreset) {
        if let Ok(mut st) = self.state.lock() {
            st.active_preset = preset;
        }
        let profile = preset.to_profile();
        self.engine.sync_client_profile(profile);
        if matches!(
            self.current_route,
            ShowcaseRoute::TerminalNative
                | ShowcaseRoute::Vss
                | ShowcaseRoute::Layout
                | ShowcaseRoute::Media
        ) {
            self.engine.reload(self.tab_id);
        }
    }

    /// Updates viewport dimensions in [`FyreClientProfile`] on terminal resize.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.engine.handle_resize(cols, rows);
    }

    /// Advances animation state on each timer tick (~60ms).
    pub fn tick(&mut self) {
        self.inspector_copied_ticks = self.inspector_copied_ticks.saturating_sub(1);
        let running = self
            .state
            .lock()
            .map(|st| st.anim_running)
            .unwrap_or(true);
        if running {
            self.session_mut().advance_tick();
            let t = self.session().tick;
            if let Ok(mut guard) = self.anim_tick.lock() {
                *guard = t;
            }
        }
    }

    /// Syncs render-time diagnostics and WAI-ARIA live announcements into the session store.
    pub fn commit_render_diagnostics(&mut self) {
        let diags = self.render_ctx.diagnostics.clone();
        let live_msg = self.render_ctx.aria_live_announcements.last().cloned();
        let session = self.session_mut();
        session.store.set_render_diagnostics(diags);
        session.aria_live_announcement = live_msg;
        let all = self.session().store.all_diagnostics();
        let summaries: Vec<String> = all
            .iter()
            .map(|d| format!("[{}] {}", d.code, d.message))
            .collect();
        if let Ok(mut guard) = self.latest_diags.lock() {
            *guard = summaries;
        }
    }

    /// Copies the currently displayed Source Inspector text via the built-in OSC-52 clipboard capability.
    pub fn copy_inspector_source(&mut self) -> Result<String, String> {
        let (_label, source) = self.inspector_source();
        let mut payload = String::from("{\"text\":");
        write_json_string(&mut payload, &source);
        payload.push('}');
        let res = self.engine.invoke_capability("clipboard", "write", &payload)?;
        self.inspector_copied_ticks = 20;
        if let Ok(fyre_bridge::JsonValue::Object(map)) = fyre_bridge::JsonValue::parse(&res)
            && let Some(fyre_bridge::JsonValue::String(osc)) = map.get("sequence")
        {
            self.last_clipboard_osc52 = Some(osc.clone());
        }
        Ok(res)
    }

    /// Handles a bracketed-paste terminal event (`Event::Paste`), dispatching `FyreInputEvent::Ime`
    /// and appending pasted text to any focused `TextInput` or active Prompt dialog.
    pub fn handle_paste(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let clean: String = text.chars().filter(|&c| c != '\r' && c != '\n').collect();
        if clean.is_empty() {
            return;
        }
        if let Some(dialog) = self.session().active_dialog.clone()
            && matches!(dialog.kind, FyreDialogKind::Prompt { .. })
        {
            self.session_mut().dialog_prompt_buffer.push_str(&clean);
            return;
        }
        let target_node = self
            .session()
            .focused_node
            .or_else(|| self.session().store.root_id())
            .unwrap_or(FyreNodeId(0));
        self.engine
            .dispatch_paste_ime(self.tab_id, target_node, &clean);
        if let Some(focused_id) = self.session().focused_node
            && self.is_text_input(focused_id)
            && let Some((attr_id, mut current)) = self.session().store.node(focused_id).map(|n| {
                let val = n
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_text)
                    .map(str::to_owned)
                    .unwrap_or_else(|| n.attr("value").unwrap_or("").to_owned());
                (n.id_attr().unwrap_or("").to_owned(), val)
            })
        {
            current.push_str(&clean);
            self.apply_control_edit(focused_id, &attr_id, FyreControlState::Text(current));
        }
    }

    /// Returns the raw VML 2.0 source for the currently active route (used by Source Inspector).
    #[must_use]
    pub fn current_vml_source(&self) -> String {
        let st = self.state.lock().map(|g| g.clone()).unwrap_or_default();
        let profile = self.engine.host().client_profile().clone();
        let url = self.session().current_url.as_str();
        let diags = self.latest_diags.lock().map(|g| g.clone()).unwrap_or_default();
        let tick = self.session().tick;
        let (depth, can_back) = self.nav_depth.lock().map(|g| *g).unwrap_or((1, false));

        match self.current_route {
            ShowcaseRoute::Counter => build_counter_vml(&st),
            ShowcaseRoute::TerminalNative => build_terminal_native_vml(&st, &profile),
            ShowcaseRoute::Vss => build_vss_vml(&st, &profile),
            ShowcaseRoute::Typography => build_typography_vml(),
            ShowcaseRoute::Controls => build_controls_vml(&st),
            ShowcaseRoute::Forms => build_forms_vml(&st),
            ShowcaseRoute::Layout => build_layout_vml(&profile),
            ShowcaseRoute::Collections => build_collections_vml(&st),
            ShowcaseRoute::Charts => build_charts_vml(&st),
            ShowcaseRoute::Animations => build_animations_vml(&st, tick),
            ShowcaseRoute::Navigation => build_navigation_vml(&st, url, depth, can_back),
            ShowcaseRoute::Lifecycle => {
                if url == "/lifecycle/cached" {
                    build_lifecycle_cached_vml()
                } else {
                    build_lifecycle_vml(&st, self.engine.host().is_simulated_offline(), 1)
                }
            }
            ShowcaseRoute::Resiliency => build_resiliency_vml(&st, diags.len(), &diags),
            ShowcaseRoute::Benchmark => build_benchmark_vml(&st),
            ShowcaseRoute::Media => build_media_vml(&st, &profile),
            ShowcaseRoute::Indicators => build_indicators_vml(&st),
        }
    }

    /// Returns the source text currently selected in the Source Inspector overlay.
    #[must_use]
    pub fn inspector_source(&self) -> (&'static str, String) {
        match self.inspector_tab {
            InspectorTab::Vml => ("VML (text/ratatui+vml)", self.current_vml_source()),
            InspectorTab::RatatuiVss => ("/styles/ratatui.vss", RATATUI_VSS.to_owned()),
            InspectorTab::TokensVss => ("/styles/tokens.vss", TOKENS_VSS.to_owned()),
        }
    }

    /// Activates an element on the current page by its XML `id` attribute. Returns `true` if found.
    pub fn activate_element_by_id(&mut self, attr_id: &str) -> bool {
        let Some(node_id) = self
            .session()
            .store
            .find_by_attr_id(attr_id)
            .map(|n| n.id)
        else {
            return false;
        };
        self.activate_node(node_id);
        true
    }

    /// Edits a form control on the current page by its XML `id` attribute. Returns `true` if found.
    pub fn edit_control_by_id(&mut self, attr_id: &str, new_state: FyreControlState) -> bool {
        let Some(node_id) = self
            .session()
            .store
            .find_by_attr_id(attr_id)
            .map(|n| n.id)
        else {
            return false;
        };
        self.apply_control_edit(node_id, attr_id, new_state);
        true
    }

    /// Handles a crossterm keyboard event. Returns `true` if the application should exit.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        // Ctrl+C always exits immediately.
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return true;
        }

        // 1. Active native modal dialog takes priority over everything.
        if let Some(dialog) = self.session().active_dialog.clone() {
            self.handle_dialog_key(&dialog, key);
            return false;
        }

        // 2. Source Inspector overlay handling.
        if self.inspector_open {
            match key.code {
                KeyCode::Esc | KeyCode::Char('i' | 'q') => {
                    self.inspector_open = false;
                }
                KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                    self.inspector_tab = self.inspector_tab.next();
                    self.inspector_scroll = 0;
                }
                KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                    self.inspector_tab = self.inspector_tab.prev();
                    self.inspector_scroll = 0;
                }
                KeyCode::Char('1') => {
                    self.inspector_tab = InspectorTab::Vml;
                    self.inspector_scroll = 0;
                }
                KeyCode::Char('2') => {
                    self.inspector_tab = InspectorTab::RatatuiVss;
                    self.inspector_scroll = 0;
                }
                KeyCode::Char('3') => {
                    self.inspector_tab = InspectorTab::TokensVss;
                    self.inspector_scroll = 0;
                }
                KeyCode::Char('c') => {
                    let _ = self.copy_inspector_source();
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.inspector_scroll = self.inspector_scroll.saturating_add(1);
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.inspector_scroll = self.inspector_scroll.saturating_sub(1);
                }
                KeyCode::PageDown => {
                    self.inspector_scroll = self.inspector_scroll.saturating_add(10);
                }
                KeyCode::PageUp => {
                    self.inspector_scroll = self.inspector_scroll.saturating_sub(10);
                }
                _ => {}
            }
            return false;
        }

        // 3. If a TextInput is focused in Content area, allow direct typing!
        if self.focus_area == ShellFocus::Content
            && let Some(focused_id) = self.session().focused_node
            && self.is_text_input(focused_id)
        {
            match key.code {
                KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.type_char_into_input(focused_id, ch);
                    return false;
                }
                KeyCode::Backspace => {
                    self.backspace_input(focused_id);
                    return false;
                }
                KeyCode::Esc => {
                    self.session_mut().focused_node = None;
                    return false;
                }
                _ => {}
            }
        }

        // 4. Global shell shortcuts.
        match key.code {
            KeyCode::Char('q') => return true,
            KeyCode::Char('i') => {
                self.inspector_open = true;
                self.inspector_scroll = 0;
                return false;
            }
            KeyCode::Char('r') => {
                self.engine.reload(self.tab_id);
                return false;
            }
            KeyCode::Char('[') => {
                self.select_route(self.current_route.prev());
                return false;
            }
            KeyCode::Char(']') => {
                self.select_route(self.current_route.next());
                return false;
            }
            KeyCode::Tab => {
                self.handle_tab_forward();
                return false;
            }
            KeyCode::BackTab => {
                self.handle_tab_backward();
                return false;
            }
            KeyCode::Left => {
                if self.focus_area == ShellFocus::Content
                    && let Some(fid) = self.session().focused_node
                    && self.adjust_numeric_control(fid, -1)
                {
                    return false;
                }
                self.focus_area = ShellFocus::Sidebar;
                return false;
            }
            KeyCode::Right => {
                if self.focus_area == ShellFocus::Content
                    && let Some(fid) = self.session().focused_node
                    && self.adjust_numeric_control(fid, 1)
                {
                    return false;
                }
                self.focus_area = ShellFocus::Content;
                let order = self.render_ctx.focus_order.clone();
                if let Some(fid) = self.session_mut().ensure_valid_focus(&order) {
                    self.engine
                        .dispatch_input(self.tab_id, FyreInputEvent::FocusChanged { node_id: Some(fid) });
                }
                return false;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if self.focus_area == ShellFocus::Sidebar {
                    self.select_route(self.current_route.prev());
                } else {
                    let max_s = self.render_ctx.max_scroll;
                    self.session_mut().scroll_by(-2, max_s);
                }
                return false;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.focus_area == ShellFocus::Sidebar {
                    self.select_route(self.current_route.next());
                } else {
                    let max_s = self.render_ctx.max_scroll;
                    self.session_mut().scroll_by(2, max_s);
                }
                return false;
            }
            KeyCode::PageUp => {
                let max_s = self.render_ctx.max_scroll;
                self.session_mut().scroll_by(-8, max_s);
                return false;
            }
            KeyCode::PageDown => {
                let max_s = self.render_ctx.max_scroll;
                self.session_mut().scroll_by(8, max_s);
                return false;
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                if self.focus_area == ShellFocus::Sidebar {
                    self.focus_area = ShellFocus::Content;
                    let order = self.render_ctx.focus_order.clone();
                    if let Some(fid) = self.session_mut().ensure_valid_focus(&order) {
                        self.engine.dispatch_input(
                            self.tab_id,
                            FyreInputEvent::FocusChanged { node_id: Some(fid) },
                        );
                    }
                } else if let Some(fid) = self.session().focused_node {
                    self.activate_node(fid);
                } else if let Some(first) = self.render_ctx.focus_order.first().copied() {
                    self.session_mut().focused_node = Some(first);
                    self.activate_node(first);
                }
                return false;
            }
            KeyCode::Esc => {
                if self.current_route == ShowcaseRoute::Navigation
                    && self.state.lock().is_ok_and(|s| s.nav_modal_open)
                {
                    if let Ok(mut st) = self.state.lock() {
                        st.nav_modal_open = false;
                    }
                    self.engine.reload(self.tab_id);
                } else {
                    self.focus_area = ShellFocus::Sidebar;
                }
                return false;
            }
            _ => {}
        }

        false
    }

    /// Handles a crossterm mouse click or scroll wheel event.
    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        let col = mouse.column;
        let row = mouse.row;

        match mouse.kind {
            MouseEventKind::Moved => {
                if !self.inspector_open && self.session().active_dialog.is_none() {
                    let hovered = self.render_ctx.hit_test(col, row);
                    self.engine.update_hover(self.tab_id, hovered);
                }
            }
            MouseEventKind::ScrollDown => {
                if self.inspector_open {
                    self.inspector_scroll = self.inspector_scroll.saturating_add(3);
                } else if rect_contains(self.content_area, col, row) {
                    let max_s = self.render_ctx.max_scroll;
                    self.session_mut().scroll_by(3, max_s);
                }
            }
            MouseEventKind::ScrollUp => {
                if self.inspector_open {
                    self.inspector_scroll = self.inspector_scroll.saturating_sub(3);
                } else if rect_contains(self.content_area, col, row) {
                    let max_s = self.render_ctx.max_scroll;
                    self.session_mut().scroll_by(-3, max_s);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // 1. Dialog overlay button clicks
                if let Some(dialog) = self.session().active_dialog.clone() {
                    if self
                        .render_ctx
                        .dialog_ok_rect
                        .is_some_and(|r| rect_contains(r, col, row))
                    {
                        self.confirm_active_dialog(&dialog);
                        return;
                    }
                    if self
                        .render_ctx
                        .dialog_cancel_rect
                        .is_some_and(|r| rect_contains(r, col, row))
                    {
                        self.engine
                            .respond_dialog(dialog.id, FyreDialogResponse::Dismissed);
                        self.engine.reload(self.tab_id);
                        return;
                    }
                    return;
                }

                // 2. Source Inspector modal clicks (tabs, OSC-52 Copy, close button, header [i])
                if self.inspector_open {
                    if self
                        .inspector_close_hit
                        .is_some_and(|r| rect_contains(r, col, row))
                        || self
                            .header_inspector_hit
                            .is_some_and(|r| rect_contains(r, col, row))
                    {
                        self.inspector_open = false;
                        return;
                    }
                    if self
                        .inspector_copy_hit
                        .is_some_and(|r| rect_contains(r, col, row))
                    {
                        let _ = self.copy_inspector_source();
                        return;
                    }
                    for &(rect, tab) in &self.inspector_tab_hits {
                        if rect_contains(rect, col, row) {
                            self.inspector_tab = tab;
                            self.inspector_scroll = 0;
                            return;
                        }
                    }
                    return;
                }

                // 3. Header shell buttons ([i] Source toggle + Target Preset pill)
                if self
                    .header_inspector_hit
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.inspector_open = true;
                    self.inspector_scroll = 0;
                    return;
                }
                if self
                    .header_preset_hit
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    let next_preset = self
                        .state
                        .lock()
                        .map(|s| s.active_preset.next())
                        .unwrap_or(TargetPreset::Desktop);
                    self.apply_target_preset(next_preset);
                    return;
                }

                // 4. Compact top route strip `<` / `>` arrows
                if self
                    .compact_prev_hit
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.select_route(self.current_route.prev());
                    return;
                }
                if self
                    .compact_next_hit
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    self.select_route(self.current_route.next());
                    return;
                }

                // 5. Bottom `"↓ N more lines"` scroll cue
                if self
                    .scroll_cue_hit
                    .is_some_and(|r| rect_contains(r, col, row))
                {
                    let max_s = self.render_ctx.max_scroll;
                    self.session_mut().scroll_by(8, max_s);
                    return;
                }

                // 6. Lifecycle overlay local action button clicks
                if let Some(action) = self
                    .render_ctx
                    .hit_test_lifecycle_action(col, row)
                    .map(str::to_owned)
                {
                    self.engine.trigger_lifecycle_action(self.tab_id, &action);
                    return;
                }

                // 7. Sidebar / compact top route strip clicks
                for &(rect, route) in &self.sidebar_hits {
                    if rect_contains(rect, col, row) {
                        self.select_route(route);
                        self.focus_area = ShellFocus::Sidebar;
                        return;
                    }
                }

                // 8. Interactive VML content widget clicks
                if let Some(node_id) = self.render_ctx.hit_test(col, row) {
                    self.focus_area = ShellFocus::Content;
                    self.session_mut().focused_node = Some(node_id);
                    self.engine.dispatch_input(
                        self.tab_id,
                        FyreInputEvent::FocusChanged {
                            node_id: Some(node_id),
                        },
                    );
                    self.activate_node(node_id);
                }
            }
            _ => {}
        }
    }

    fn handle_tab_forward(&mut self) {
        let order = self.render_ctx.focus_order.clone();
        if self.focus_area == ShellFocus::Sidebar {
            if !order.is_empty() {
                self.focus_area = ShellFocus::Content;
                let next = order[0];
                self.session_mut().focused_node = Some(next);
                self.engine.dispatch_input(
                    self.tab_id,
                    FyreInputEvent::FocusChanged {
                        node_id: Some(next),
                    },
                );
            }
            return;
        }
        if order.is_empty() {
            self.focus_area = ShellFocus::Sidebar;
            return;
        }
        if let Some(next) = self.session_mut().focus_next(&order) {
            self.engine.dispatch_input(
                self.tab_id,
                FyreInputEvent::FocusChanged {
                    node_id: Some(next),
                },
            );
        }
    }

    fn handle_tab_backward(&mut self) {
        let order = self.render_ctx.focus_order.clone();
        if self.focus_area == ShellFocus::Sidebar {
            if let Some(&last) = order.last() {
                self.focus_area = ShellFocus::Content;
                self.session_mut().focused_node = Some(last);
                self.engine.dispatch_input(
                    self.tab_id,
                    FyreInputEvent::FocusChanged {
                        node_id: Some(last),
                    },
                );
            }
            return;
        }
        if let Some(prev) = self.session_mut().focus_prev(&order) {
            self.engine.dispatch_input(
                self.tab_id,
                FyreInputEvent::FocusChanged {
                    node_id: Some(prev),
                },
            );
        }
    }

    fn handle_dialog_key(&mut self, dialog: &fyre_bridge::FyreDialogRequest, key: KeyEvent) {
        let is_prompt = matches!(dialog.kind, FyreDialogKind::Prompt { .. });
        let has_cancel = !matches!(dialog.kind, FyreDialogKind::Alert(_));

        match key.code {
            KeyCode::Esc => {
                self.engine
                    .respond_dialog(dialog.id, FyreDialogResponse::Dismissed);
                self.engine.reload(self.tab_id);
            }
            KeyCode::Tab | KeyCode::Left | KeyCode::Right if has_cancel => {
                let s = self.session_mut();
                s.dialog_selected_confirm = !s.dialog_selected_confirm;
            }
            KeyCode::Backspace if is_prompt => {
                self.session_mut().dialog_prompt_buffer.pop();
            }
            KeyCode::Char(ch) if is_prompt => {
                self.session_mut().dialog_prompt_buffer.push(ch);
            }
            KeyCode::Enter => {
                if !has_cancel || self.session().dialog_selected_confirm {
                    self.confirm_active_dialog(dialog);
                } else {
                    self.engine
                        .respond_dialog(dialog.id, FyreDialogResponse::Dismissed);
                    self.engine.reload(self.tab_id);
                }
            }
            _ => {}
        }
    }

    fn confirm_active_dialog(&mut self, dialog: &fyre_bridge::FyreDialogRequest) {
        let response = match dialog.kind {
            FyreDialogKind::Prompt { .. } => {
                let text = self.session().dialog_prompt_buffer.clone();
                FyreDialogResponse::Accepted(Some(text))
            }
            FyreDialogKind::Alert(_) | FyreDialogKind::Confirm(_) => {
                FyreDialogResponse::Accepted(None)
            }
        };
        self.engine.respond_dialog(dialog.id, response);
        self.engine.reload(self.tab_id);
    }

    fn is_text_input(&self, node_id: FyreNodeId) -> bool {
        self.session().store.node(node_id).is_some_and(|n| {
            matches!(
                n.tag.as_str(),
                "TextInput" | "Input" | "TextField" | "SearchBar"
            )
        })
    }

    fn type_char_into_input(&mut self, node_id: FyreNodeId, ch: char) {
        let Some((attr_id, mut current)) = self.session().store.node(node_id).map(|n| {
            let val = match &n.control_state {
                Some(FyreControlState::Text(s)) => s.clone(),
                _ => n.attr("value").unwrap_or("").to_owned(),
            };
            (n.id_attr().unwrap_or("").to_owned(), val)
        }) else {
            return;
        };
        current.push(ch);
        self.apply_control_edit(node_id, &attr_id, FyreControlState::Text(current));
    }

    fn backspace_input(&mut self, node_id: FyreNodeId) {
        let Some((attr_id, mut current)) = self.session().store.node(node_id).map(|n| {
            let val = match &n.control_state {
                Some(FyreControlState::Text(s)) => s.clone(),
                _ => n.attr("value").unwrap_or("").to_owned(),
            };
            (n.id_attr().unwrap_or("").to_owned(), val)
        }) else {
            return;
        };
        current.pop();
        self.apply_control_edit(node_id, &attr_id, FyreControlState::Text(current));
    }

    fn adjust_numeric_control(&mut self, node_id: FyreNodeId, delta: i64) -> bool {
        let Some((tag, attr_id)) = self
            .session()
            .store
            .node(node_id)
            .map(|n| (n.tag.clone(), n.id_attr().unwrap_or("").to_owned()))
        else {
            return false;
        };
        if !matches!(tag.as_str(), "Stepper" | "Slider") {
            return false;
        }
        if attr_id == "form-replicas" {
            let next = if let Ok(mut st) = self.state.lock() {
                st.form_replicas = (st.form_replicas + delta).clamp(1, 32);
                st.form_replicas
            } else {
                1
            };
            #[allow(clippy::cast_precision_loss)]
            self.apply_control_edit(node_id, &attr_id, FyreControlState::Number(next as f64));
            return true;
        }
        false
    }

    fn apply_control_edit(&mut self, node_id: FyreNodeId, attr_id: &str, state: FyreControlState) {
        if let Ok(mut st) = self.state.lock() {
            match (attr_id, &state) {
                ("form-username", FyreControlState::Text(v)) => st.form_username.clone_from(v),
                ("form-password", FyreControlState::Text(v)) => st.form_password.clone_from(v),
                ("form-subscribe", FyreControlState::Bool(b)) => st.form_subscribe = *b,
                ("form-replicas", FyreControlState::Number(n)) => {
                    #[allow(clippy::cast_possible_truncation)]
                    {
                        st.form_replicas = n.round() as i64;
                    }
                }
                ("ctrl-toggle-sync", FyreControlState::Bool(b)) => st.controls_dark_sync = *b,
                ("ctrl-check-notify", FyreControlState::Bool(b)) => st.controls_notifications = *b,
                _ => {}
            }
        }

        // Dispatch live EditControl so host updates DOM + :checked rules immediately.
        self.engine.dispatch_input(
            self.tab_id,
            FyreInputEvent::EditControl {
                node_id,
                state: state.clone(),
            },
        );

        // Sync live echo labels atomically when editing `/forms`.
        if self.current_route == ShowcaseRoute::Forms {
            let st = self.state.lock().map(|g| g.clone()).unwrap_or_default();
            let mut ops = Vec::new();
            if let Some(n) = self.session().store.find_by_attr_id("form-echo-user") {
                let disp = if st.form_username.is_empty() {
                    "(empty)"
                } else {
                    st.form_username.as_str()
                };
                ops.push(RenderOp::SetText {
                    node_id: n.id,
                    text: format!("Username: {disp}"),
                });
            }
            if let Some(n) = self.session().store.find_by_attr_id("form-echo-pass") {
                ops.push(RenderOp::SetText {
                    node_id: n.id,
                    text: format!("Secret Length: {} chars", st.form_password.chars().count()),
                });
            }
            if let Some(n) = self.session().store.find_by_attr_id("form-echo-sub") {
                ops.push(RenderOp::SetText {
                    node_id: n.id,
                    text: format!(
                        "Release Notes: {}",
                        if st.form_subscribe {
                            "Subscribed"
                        } else {
                            "Opted out"
                        }
                    ),
                });
            }
            if let Some(n) = self.session().store.find_by_attr_id("form-echo-rep") {
                ops.push(RenderOp::SetText {
                    node_id: n.id,
                    text: format!("Replicas: {} nodes", st.form_replicas),
                });
            }
            if let Some(n) = self.session().store.find_by_attr_id("form-replicas") {
                ops.push(RenderOp::SetAttribute {
                    node_id: n.id,
                    name: "value".to_owned(),
                    value: st.form_replicas.to_string(),
                });
            }
            if !ops.is_empty() {
                self.engine.host_mut().emit_ops(self.tab_id, ops);
                self.engine.poll_events();
            }
        }
    }

    fn activate_node(&mut self, node_id: FyreNodeId) {
        let Some((attr_id, tag, action_attr)) = self.session().store.node(node_id).map(|n| {
            (
                n.id_attr().unwrap_or("").to_owned(),
                n.tag.clone(),
                n.attr("action").map(str::to_owned),
            )
        }) else {
            return;
        };

        // Built-in local lifecycle action button.
        if let Some(action) = action_attr {
            self.engine.trigger_lifecycle_action(self.tab_id, &action);
            return;
        }

        // Dispatch standard Activate event to host first.
        self.engine
            .dispatch_input(self.tab_id, FyreInputEvent::Activate { node_id });

        // Route-specific live interactions:
        match attr_id.as_str() {
            // 01 Counter — pure atomic RenderOp::SetText diffs!
            "btn-inc-1" => self.mutate_counter(1, "+1"),
            "btn-dec-1" => self.mutate_counter(-1, "-1"),
            "btn-inc-10" => self.mutate_counter(10, "+10"),
            "btn-reset" => self.reset_counter(),

            // 02 Terminal Native presets
            "preset-desktop" => self.apply_target_preset(TargetPreset::Desktop),
            "preset-narrow" => self.apply_target_preset(TargetPreset::Narrow),
            "preset-ssh" => self.apply_target_preset(TargetPreset::Ssh),
            "preset-mono" => self.apply_target_preset(TargetPreset::Mono),
            "preset-light" => self.apply_target_preset(TargetPreset::Light),

            // 03 VSS 1.0 live incremental toggles
            "vss-toggle-compact" => self.toggle_vss_flag("compact"),
            "vss-toggle-highlight" => self.toggle_vss_flag("highlight"),
            "vss-toggle-theme" => {
                let mut profile = self.engine.host().client_profile().clone();
                profile.color_scheme = match profile.color_scheme {
                    FyreColorScheme::Dark => FyreColorScheme::Light,
                    FyreColorScheme::Light => FyreColorScheme::Dark,
                };
                self.engine.sync_client_profile(profile);
                self.engine.reload(self.tab_id);
            }
            "vss-toggle-reset" => self.toggle_vss_flag("reset"),

            // 05 Controls & Dialogs
            "ctrl-btn-primary" | "ctrl-btn-secondary" | "ctrl-btn-tonal" | "ctrl-btn-outlined"
            | "ctrl-btn-danger" | "ctrl-btn-ghost" => {
                let clicks = if let Ok(mut st) = self.state.lock() {
                    st.controls_clicks += 1;
                    st.controls_clicks
                } else {
                    0
                };
                if let Some(target_id) = self
                    .session()
                    .store
                    .find_by_attr_id("ctrl-click-count")
                    .map(|n| n.id)
                {
                    self.engine.host_mut().emit_ops(
                        self.tab_id,
                        vec![RenderOp::SetText {
                            node_id: target_id,
                            text: format!("Total button activations: {clicks}"),
                        }],
                    );
                    self.engine.poll_events();
                }
            }
            "ctrl-toggle-sync" => {
                let next = self
                    .state
                    .lock()
                    .map(|s| !s.controls_dark_sync)
                    .unwrap_or(true);
                self.apply_control_edit(node_id, "ctrl-toggle-sync", FyreControlState::Bool(next));
                self.engine.reload(self.tab_id);
            }
            "ctrl-check-notify" => {
                let next = self
                    .state
                    .lock()
                    .map(|s| !s.controls_notifications)
                    .unwrap_or(true);
                self.apply_control_edit(node_id, "ctrl-check-notify", FyreControlState::Bool(next));
                self.engine.reload(self.tab_id);
            }
            "ctrl-radio-braille" => {
                if let Ok(mut st) = self.state.lock() {
                    st.controls_radio = "braille".to_owned();
                }
                self.engine.reload(self.tab_id);
            }
            "ctrl-radio-halfblock" => {
                if let Ok(mut st) = self.state.lock() {
                    st.controls_radio = "halfblock".to_owned();
                }
                self.engine.reload(self.tab_id);
            }
            "ctrl-radio-dot" => {
                if let Ok(mut st) = self.state.lock() {
                    st.controls_radio = "dot".to_owned();
                }
                self.engine.reload(self.tab_id);
            }
            "ctrl-dlg-alert" => {
                self.engine.host_mut().request_dialog(
                    self.tab_id,
                    FyreDialogKind::Alert(
                        "Fyre native Ratatui Alert dialog rendered with Clear overlay.".to_owned(),
                    ),
                );
                self.engine.poll_events();
            }
            "ctrl-dlg-confirm" => {
                self.engine.host_mut().request_dialog(
                    self.tab_id,
                    FyreDialogKind::Confirm("Deploy VML 2.0 release to terminal fleet?".to_owned()),
                );
                self.engine.poll_events();
            }
            "ctrl-dlg-prompt" => {
                self.engine.host_mut().request_dialog(
                    self.tab_id,
                    FyreDialogKind::Prompt {
                        message: "Enter custom cluster tag:".to_owned(),
                        default_text: "ratatui-0.30".to_owned(),
                    },
                );
                self.engine.poll_events();
            }

            // 06 Forms
            "form-subscribe" => {
                let next = self
                    .state
                    .lock()
                    .map(|s| !s.form_subscribe)
                    .unwrap_or(true);
                self.apply_control_edit(node_id, "form-subscribe", FyreControlState::Bool(next));
            }
            "form-replicas" => {
                let _ = self.adjust_numeric_control(node_id, 1);
            }
            "form-btn-reset" => {
                if let Ok(mut st) = self.state.lock() {
                    st.form_username = "ada.lovelace".to_owned();
                    st.form_password = "fyre-secret".to_owned();
                    st.form_subscribe = true;
                    st.form_replicas = 3;
                }
                self.engine.reload(self.tab_id);
            }

            // 08 Collections
            "tab-overview" | "tab-metrics" | "tab-protocol" => {
                let val = attr_id.trim_start_matches("tab-").to_owned();
                if let Ok(mut st) = self.state.lock() {
                    st.collections_active_tab = val;
                }
                self.engine.reload(self.tab_id);
            }
            "list-item-0" | "list-item-1" | "list-item-2" | "list-item-3" => {
                if let Ok(idx) = attr_id.trim_start_matches("list-item-").parse::<usize>()
                    && let Ok(mut st) = self.state.lock()
                {
                    st.collections_list_selected = idx;
                }
                self.engine.reload(self.tab_id);
            }
            "tbl-row-0" | "tbl-row-1" | "tbl-row-2" | "tbl-row-3" => {
                if let Ok(idx) = attr_id.trim_start_matches("tbl-row-").parse::<usize>()
                    && let Ok(mut st) = self.state.lock()
                {
                    st.collections_table_selected = idx;
                }
                self.engine.reload(self.tab_id);
            }

            // 09 Charts & Canvas
            "chart-step" => {
                if let Ok(mut st) = self.state.lock() {
                    st.chart_cpu = if st.chart_cpu >= 0.95 {
                        0.15
                    } else {
                        (st.chart_cpu + 0.10).min(1.0)
                    };
                    st.chart_mem = if st.chart_mem >= 0.95 {
                        0.20
                    } else {
                        (st.chart_mem + 0.08).min(1.0)
                    };
                    st.chart_wave_phase += 0.65;
                }
                self.engine.reload(self.tab_id);
            }
            "chart-randomize" => {
                if let Ok(mut st) = self.state.lock() {
                    let seed = self.session().tick.wrapping_add(st.chart_spark.len() as u64);
                    let mut x = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    for v in &mut st.chart_spark {
                        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1442695040888963407);
                        *v = 10 + ((x >> 33) % 85);
                    }
                    for (_, v) in &mut st.chart_bars {
                        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                        *v = 6 + ((x >> 33) % 48);
                    }
                    st.chart_wave_phase += 1.1;
                }
                self.engine.reload(self.tab_id);
            }
            "chart-reset" => {
                if let Ok(mut st) = self.state.lock() {
                    let def = ShowcaseState::default();
                    st.chart_cpu = def.chart_cpu;
                    st.chart_mem = def.chart_mem;
                    st.chart_spark = def.chart_spark;
                    st.chart_bars = def.chart_bars;
                    st.chart_wave_phase = def.chart_wave_phase;
                }
                self.engine.reload(self.tab_id);
            }

            // 10 Animations
            "anim-toggle" => {
                if let Ok(mut st) = self.state.lock() {
                    st.anim_running = !st.anim_running;
                }
                self.engine.reload(self.tab_id);
            }
            "anim-step" => {
                if let Ok(mut st) = self.state.lock() {
                    st.anim_step_offset = st.anim_step_offset.saturating_add(5);
                }
                for _ in 0..5 {
                    self.session_mut().advance_tick();
                }
                let t = self.session().tick;
                if let Ok(mut guard) = self.anim_tick.lock() {
                    *guard = t;
                }
                self.engine.reload(self.tab_id);
            }
            "anim-reset" => {
                if let Ok(mut st) = self.state.lock() {
                    st.anim_step_offset = 0;
                    st.anim_running = true;
                }
                self.session_mut().tick = 0;
                if let Ok(mut guard) = self.anim_tick.lock() {
                    *guard = 0;
                }
                self.engine.reload(self.tab_id);
            }

            // 11 Navigation & Modals
            "nav-push-1" => {
                if let Ok(mut st) = self.state.lock() {
                    st.nav_modal_open = false;
                }
                self.navigate_subroute("/navigation/detail-1");
            }
            "nav-push-2" => {
                if let Ok(mut st) = self.state.lock() {
                    st.nav_modal_open = false;
                }
                self.navigate_subroute("/navigation/detail-2");
            }
            "nav-go-back" => {
                self.engine.go_back(self.tab_id);
                self.sync_nav_depth_snapshot();
                self.engine.reload(self.tab_id);
            }
            "nav-pop-root" => {
                self.engine.pop_to_root(self.tab_id);
                self.sync_nav_depth_snapshot();
                self.engine.reload(self.tab_id);
            }
            "nav-open-modal" => {
                if let Ok(mut st) = self.state.lock() {
                    st.nav_modal_open = true;
                }
                self.engine.reload(self.tab_id);
            }
            "nav-close-modal" => {
                if let Ok(mut st) = self.state.lock() {
                    st.nav_modal_open = false;
                }
                self.engine.reload(self.tab_id);
            }
            "nav-open-dialog" => {
                self.engine.host_mut().request_dialog(
                    self.tab_id,
                    FyreDialogKind::Confirm("Confirm popping navigation stack?".to_owned()),
                );
                self.engine.poll_events();
            }

            // 12 Lifecycle & Offline PWA Cache
            "life-online" | "life-back-home" => {
                self.engine.host_mut().set_simulated_offline(false);
                self.engine
                    .host_mut()
                    .set_simulated_status("/lifecycle/status-503", None);
                if let Ok(mut st) = self.state.lock() {
                    st.lifecycle_status_note = "Online — connected cleanly.".to_owned();
                }
                self.engine.navigate(self.tab_id, "/lifecycle");
            }
            "life-cache-hit" => {
                self.engine.host_mut().set_simulated_offline(true);
                self.engine
                    .host_mut()
                    .mark_cached_route("/lifecycle/cached", build_lifecycle_cached_vml());
                if let Ok(mut st) = self.state.lock() {
                    st.lifecycle_status_note = "Offline — served /lifecycle/cached from PWA cache.".to_owned();
                }
                self.engine.navigate(self.tab_id, "/lifecycle/cached");
            }
            "life-cache-miss" => {
                self.engine.host_mut().set_simulated_offline(true);
                if let Ok(mut st) = self.state.lock() {
                    st.lifecycle_status_note = "Offline — uncached route triggered Disconnected overlay.".to_owned();
                }
                self.engine.navigate(self.tab_id, "/lifecycle/uncached");
            }
            "life-http-503" => {
                self.engine.host_mut().set_simulated_offline(false);
                self.engine
                    .host_mut()
                    .set_simulated_status("/lifecycle/status-503", Some(503));
                if let Ok(mut st) = self.state.lock() {
                    st.lifecycle_status_note = "Simulated HTTP 503 Service Unavailable.".to_owned();
                }
                self.engine.navigate(self.tab_id, "/lifecycle/status-503");
            }

            // 13 Resiliency Lab
            "res-fault-clean" => self.set_resiliency_fault(ResiliencyFault::None),
            "res-fault-unknown" => self.set_resiliency_fault(ResiliencyFault::UnknownTag),
            "res-fault-casing" => self.set_resiliency_fault(ResiliencyFault::CasingTypo),
            "res-fault-mod" => self.set_resiliency_fault(ResiliencyFault::InvalidModifier),
            "res-fault-all" => self.set_resiliency_fault(ResiliencyFault::All),

            // 14 200-Op Benchmark
            "bench-run-200" => self.run_200_op_benchmark(),
            "bench-reset" => {
                if let Ok(mut st) = self.state.lock() {
                    let def = ShowcaseState::default();
                    st.bench_runs = 0;
                    st.bench_ops = 0;
                    st.bench_total_us = 0;
                    st.bench_p50_us = 0;
                    st.bench_p95_us = 0;
                    st.bench_max_us = 0;
                    st.bench_rows = def.bench_rows;
                }
                self.engine.reload(self.tab_id);
            }

            // 15 Media & Icons
            "media-sample-ember"
            | "media-sample-spectrum"
            | "media-sample-topology"
            | "media-sample-checker"
            | "media-sample-broken" => {
                let sample = attr_id.trim_start_matches("media-sample-").to_owned();
                if let Ok(mut st) = self.state.lock() {
                    st.media_sample = sample;
                }
                self.engine.reload(self.tab_id);
            }

            // 16 Indicators
            "ind-inc" => {
                if let Ok(mut st) = self.state.lock() {
                    st.ind_progress = (st.ind_progress + 0.10).min(1.0);
                    st.ind_aria_note = format!("Rollout progress increased to {:.0}%", st.ind_progress * 100.0);
                }
                self.engine.reload(self.tab_id);
            }
            "ind-dec" => {
                if let Ok(mut st) = self.state.lock() {
                    st.ind_progress = (st.ind_progress - 0.10).max(0.0);
                    st.ind_aria_note = format!("Rollout progress decreased to {:.0}%", st.ind_progress * 100.0);
                }
                self.engine.reload(self.tab_id);
            }
            "ind-toggle-indet" => {
                if let Ok(mut st) = self.state.lock() {
                    st.ind_indeterminate = !st.ind_indeterminate;
                    st.ind_aria_note = if st.ind_indeterminate {
                        "Progress switched to indeterminate activity mode".to_owned()
                    } else {
                        format!("Progress determinate at {:.0}%", st.ind_progress * 100.0)
                    };
                }
                self.engine.reload(self.tab_id);
            }
            "ind-cycle-status" => {
                if let Ok(mut st) = self.state.lock() {
                    st.ind_status = match st.ind_status.as_str() {
                        "online" => "degraded",
                        "degraded" => "syncing",
                        "syncing" => "offline",
                        "offline" => "error",
                        _ => "online",
                    }
                    .to_owned();
                    st.ind_aria_note = format!("Cluster status changed to {}", st.ind_status.to_ascii_uppercase());
                }
                self.engine.reload(self.tab_id);
            }
            "ind-reset" => {
                if let Ok(mut st) = self.state.lock() {
                    let def = ShowcaseState::default();
                    st.ind_progress = def.ind_progress;
                    st.ind_indeterminate = def.ind_indeterminate;
                    st.ind_status = def.ind_status;
                    st.ind_aria_note = def.ind_aria_note;
                }
                self.engine.reload(self.tab_id);
            }
            _ => {
                let _ = tag;
            }
        }
    }

    fn mutate_counter(&mut self, delta: i64, label: &str) {
        let start = Instant::now();
        let (count, ops_count) = if let Ok(mut st) = self.state.lock() {
            st.counter += delta;
            st.counter_ops += 1;
            let c = st.counter;
            let o = st.counter_ops;
            st.counter_history
                .push(format!("Op #{o}: {label} → count={c}"));
            (c, o)
        } else {
            return;
        };

        let mut ops = Vec::new();
        if let Some(n) = self.session().store.find_by_attr_id("counter-value") {
            ops.push(RenderOp::SetText {
                node_id: n.id,
                text: format!("Count: {count}"),
            });
        }
        if !ops.is_empty() {
            self.engine.host_mut().emit_ops(self.tab_id, ops);
            self.engine.poll_events();
        }
        #[allow(clippy::cast_possible_truncation)]
        let elapsed_us = start.elapsed().as_micros().max(1) as u64;
        if let Ok(mut st) = self.state.lock() {
            st.counter_last_us = elapsed_us;
        }
        if let Some(target_id) = self
            .session()
            .store
            .find_by_attr_id("counter-telemetry")
            .map(|n| n.id)
        {
            #[allow(clippy::cast_precision_loss)]
            let ms = elapsed_us as f64 / 1000.0;
            self.engine.host_mut().emit_ops(
                self.tab_id,
                vec![RenderOp::SetText {
                    node_id: target_id,
                    text: format!("Ops: {ops_count} · Last Commit: {elapsed_us} µs ({ms:.3} ms)"),
                }],
            );
            self.engine.poll_events();
        }
    }

    fn reset_counter(&mut self) {
        if let Ok(mut st) = self.state.lock() {
            st.counter = 0;
            st.counter_ops += 1;
            let o = st.counter_ops;
            st.counter_history.push(format!("Op #{o}: Reset → count=0"));
        }
        self.engine.reload(self.tab_id);
    }

    fn toggle_vss_flag(&mut self, which: &str) {
        let (compact, highlight, inline_reset) = if let Ok(mut st) = self.state.lock() {
            match which {
                "compact" => st.vss_compact = !st.vss_compact,
                "highlight" => st.vss_highlight = !st.vss_highlight,
                "reset" => st.vss_inline_reset = !st.vss_inline_reset,
                _ => {}
            }
            (st.vss_compact, st.vss_highlight, st.vss_inline_reset)
        } else {
            return;
        };

        let mut classes = vec!["card"];
        if compact {
            classes.push("compact");
        }
        if highlight {
            classes.push("highlighted");
        }
        let class_str = classes.join(" ");

        let mut ops = Vec::new();
        if let Some(card) = self.session().store.find_by_attr_id("vss-live-card") {
            ops.push(RenderOp::SetAttribute {
                node_id: card.id,
                name: "class".to_owned(),
                value: class_str,
            });
        }
        if let Some(txt) = self.session().store.find_by_attr_id("vss-reset-text") {
            ops.push(RenderOp::SetAttribute {
                node_id: txt.id,
                name: "style".to_owned(),
                value: if inline_reset {
                    "reset; fg(#4ade80); bold()".to_owned()
                } else {
                    "fg(#f87171); italic()".to_owned()
                },
            });
            ops.push(RenderOp::SetText {
                node_id: txt.id,
                text: if inline_reset {
                    "Inline `reset;` wiped stylesheet rules -> clean emerald bold!".to_owned()
                } else {
                    "Normal cascade active (toggle Inline reset; to wipe inherited styles)."
                        .to_owned()
                },
            });
        }
        if let Some(btn) = self.session().store.find_by_attr_id("vss-toggle-compact") {
            ops.push(RenderOp::SetText {
                node_id: btn.id,
                text: format!("Compact: {}", if compact { "ON" } else { "OFF" }),
            });
        }
        if let Some(btn) = self.session().store.find_by_attr_id("vss-toggle-highlight") {
            ops.push(RenderOp::SetText {
                node_id: btn.id,
                text: format!("Highlight: {}", if highlight { "ON" } else { "OFF" }),
            });
        }
        if let Some(btn) = self.session().store.find_by_attr_id("vss-toggle-reset") {
            ops.push(RenderOp::SetText {
                node_id: btn.id,
                text: format!("Reset;: {}", if inline_reset { "ON" } else { "OFF" }),
            });
        }

        if !ops.is_empty() {
            self.engine.host_mut().emit_ops(self.tab_id, ops);
            self.engine.poll_events();
        }
    }

    fn navigate_subroute(&mut self, path: &str) {
        self.engine.navigate(self.tab_id, path);
        self.sync_nav_depth_snapshot();
        // Refresh rendered depth text cleanly without altering history stack.
        self.engine.reload(self.tab_id);
    }

    fn sync_nav_depth_snapshot(&self) {
        let s = self.session();
        if let Ok(mut guard) = self.nav_depth.lock() {
            *guard = (s.history_depth.max(1), s.can_go_back);
        }
    }

    fn set_resiliency_fault(&mut self, fault: ResiliencyFault) {
        if let Ok(mut st) = self.state.lock() {
            st.resiliency_fault = fault;
        }
        if let Ok(mut guard) = self.latest_diags.lock() {
            guard.clear();
        }
        self.engine.reload(self.tab_id);
    }

    /// Executes 200 live atomic `RenderOp::SetText` commits across 20 DOM rows, measuring real
    /// per-op latency (`p50`, `p95`, `max`, total) and updating the live DOM summary.
    pub fn run_200_op_benchmark(&mut self) {
        let mut row_ids = Vec::with_capacity(20);
        for i in 0..20 {
            let attr = format!("bench-row-{i}");
            if let Some(n) = self.session().store.find_by_attr_id(&attr) {
                row_ids.push(n.id);
            }
        }
        if row_ids.is_empty() {
            return;
        }

        let run_num = self.state.lock().map(|s| s.bench_runs + 1).unwrap_or(1);
        let mut samples_us = Vec::with_capacity(200);
        let total_start = Instant::now();
        let mut latest_row_texts = vec![String::new(); row_ids.len()];

        for op_idx in 0..200usize {
            let row_i = op_idx % row_ids.len();
            let text = format!(
                "Row #{:02} · Run #{run_num} · Op #{:03} committed",
                row_i + 1,
                op_idx + 1
            );
            let op_start = Instant::now();
            self.engine.host_mut().emit_ops(
                self.tab_id,
                vec![RenderOp::SetText {
                    node_id: row_ids[row_i],
                    text: text.clone(),
                }],
            );
            self.engine.poll_events();
            #[allow(clippy::cast_possible_truncation)]
            let us = op_start.elapsed().as_micros() as u64;
            samples_us.push(us);
            latest_row_texts[row_i] = text;
        }

        #[allow(clippy::cast_possible_truncation)]
        let total_us = total_start.elapsed().as_micros().max(1) as u64;
        samples_us.sort_unstable();
        let p50 = samples_us[samples_us.len() / 2];
        let p95 = samples_us[(samples_us.len() * 95) / 100];
        let max_us = *samples_us.last().unwrap_or(&0);

        if let Ok(mut st) = self.state.lock() {
            st.bench_runs = run_num;
            st.bench_ops = 200;
            st.bench_total_us = total_us;
            st.bench_p50_us = p50;
            st.bench_p95_us = p95;
            st.bench_max_us = max_us;
            st.bench_rows = latest_row_texts;
        }

        if let Some(summary_id) = self
            .session()
            .store
            .find_by_attr_id("bench-summary")
            .map(|n| n.id)
        {
            #[allow(clippy::cast_precision_loss)]
            let ops_sec = 200.0 / (total_us as f64 / 1_000_000.0);
            self.engine.host_mut().emit_ops(
                self.tab_id,
                vec![RenderOp::SetText {
                    node_id: summary_id,
                    text: format!(
                        "Ops: 200 · Total: {total_us} µs · p50: {p50} µs · p95: {p95} µs · Max: {max_us} µs · {ops_sec:.0} ops/s"
                    ),
                }],
            );
            self.engine.poll_events();
        }
    }
}

fn register_all_routes(
    host: &mut LocalVmlMockHost,
    state: &Arc<Mutex<ShowcaseState>>,
    latest_diags: &Arc<Mutex<Vec<String>>>,
    anim_tick: &Arc<Mutex<u64>>,
    nav_depth: &Arc<Mutex<(usize, bool)>>,
) {
    // 01 Counter
    {
        let st = Arc::clone(state);
        host.register_route("/counter", move |_| {
            let guard = st.lock().map(|g| g.clone()).unwrap_or_default();
            FyreRouteResponse::vml(build_counter_vml(&guard))
        });
    }
    // 02 Terminal Native Negotiation
    {
        let st = Arc::clone(state);
        host.register_route("/terminal-native", move |profile| {
            let guard = st.lock().map(|g| g.clone()).unwrap_or_default();
            FyreRouteResponse::vml(build_terminal_native_vml(&guard, profile))
        });
    }
    // 03 VSS 1.0
    {
        let st = Arc::clone(state);
        host.register_route("/vss", move |profile| {
            let guard = st.lock().map(|g| g.clone()).unwrap_or_default();
            FyreRouteResponse::vml(build_vss_vml(&guard, profile))
        });
    }
    // 04 Typography
    host.register_route("/typography", |_| FyreRouteResponse::vml(build_typography_vml()));
    // 05 Controls
    {
        let st = Arc::clone(state);
        host.register_route("/controls", move |_| {
            let guard = st.lock().map(|g| g.clone()).unwrap_or_default();
            FyreRouteResponse::vml(build_controls_vml(&guard))
        });
    }
    // 06 Forms
    {
        let st = Arc::clone(state);
        host.register_route("/forms", move |_| {
            let guard = st.lock().map(|g| g.clone()).unwrap_or_default();
            FyreRouteResponse::vml(build_forms_vml(&guard))
        });
    }
    // 07 Layout
    host.register_route("/layout", |profile| {
        FyreRouteResponse::vml(build_layout_vml(profile))
    });
    // 08 Collections
    {
        let st = Arc::clone(state);
        host.register_route("/collections", move |_| {
            let guard = st.lock().map(|g| g.clone()).unwrap_or_default();
            FyreRouteResponse::vml(build_collections_vml(&guard))
        });
    }
    // 09 Charts
    {
        let st = Arc::clone(state);
        host.register_route("/charts", move |_| {
            let guard = st.lock().map(|g| g.clone()).unwrap_or_default();
            FyreRouteResponse::vml(build_charts_vml(&guard))
        });
    }
    // 10 Animations
    {
        let st = Arc::clone(state);
        let tick = Arc::clone(anim_tick);
        host.register_route("/animations", move |_| {
            let guard = st.lock().map(|g| g.clone()).unwrap_or_default();
            let t = tick.lock().map(|g| *g).unwrap_or(0);
            FyreRouteResponse::vml(build_animations_vml(&guard, t))
        });
    }
    // 11 Navigation + subroutes
    for subpath in ["/navigation", "/navigation/detail-1", "/navigation/detail-2"] {
        let st = Arc::clone(state);
        let depth = Arc::clone(nav_depth);
        let sub = subpath.to_owned();
        host.register_route(subpath, move |_| {
            let guard = st.lock().map(|g| g.clone()).unwrap_or_default();
            let (d, back) = depth.lock().map(|g| *g).unwrap_or((1, false));
            FyreRouteResponse::vml(build_navigation_vml(&guard, &sub, d, back))
        });
    }
    // 12 Lifecycle + cached/status routes
    {
        let st = Arc::clone(state);
        host.register_route("/lifecycle", move |_| {
            let guard = st.lock().map(|g| g.clone()).unwrap_or_default();
            FyreRouteResponse::vml(build_lifecycle_vml(&guard, false, 1))
        });
    }
    host.register_route("/lifecycle/cached", |_| {
        FyreRouteResponse::vml(build_lifecycle_cached_vml())
    });
    host.register_route("/lifecycle/status-503", |_| {
        FyreRouteResponse::service_unavailable("Upstream VML shard temporarily unavailable (503).")
    });
    // 13 Resiliency
    {
        let st = Arc::clone(state);
        let diags = Arc::clone(latest_diags);
        host.register_route("/resiliency", move |_| {
            let guard = st.lock().map(|g| g.clone()).unwrap_or_default();
            let d = diags.lock().map(|g| g.clone()).unwrap_or_default();
            FyreRouteResponse::vml(build_resiliency_vml(&guard, d.len(), &d))
        });
    }
    // 14 Benchmark
    {
        let st = Arc::clone(state);
        host.register_route("/benchmark", move |_| {
            let guard = st.lock().map(|g| g.clone()).unwrap_or_default();
            FyreRouteResponse::vml(build_benchmark_vml(&guard))
        });
    }
    // 15 Media & Icons
    {
        let st = Arc::clone(state);
        host.register_route("/media", move |profile| {
            let guard = st.lock().map(|g| g.clone()).unwrap_or_default();
            FyreRouteResponse::vml(build_media_vml(&guard, profile))
        });
    }
    // 16 Indicators
    {
        let st = Arc::clone(state);
        host.register_route("/indicators", move |_| {
            let guard = st.lock().map(|g| g.clone()).unwrap_or_default();
            FyreRouteResponse::vml(build_indicators_vml(&guard))
        });
    }
}
