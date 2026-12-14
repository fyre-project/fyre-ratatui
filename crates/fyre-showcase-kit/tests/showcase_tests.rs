//! End-to-end tests for all 16 routes, responsive wide/narrow layouts, interactive events,
//! navigation stack, PWA offline lifecycle overlays, fault isolation, 200-op benchmark,
//! clickable syntax-highlighted Source Inspector with OSC-52 Copy, hover, and bracketed paste.

use crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use fyre_bridge::{
    FyreClientProfile, FyreColorScheme, FyreConnectionState, FyreControlState, FyreHost,
};
use fyre_showcase_kit::{
    InspectorTab, ShellFocus, ShowcaseApp, ShowcaseController, ShowcaseRoute, TargetPreset,
};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn all_16_routes_render_cleanly_at_wide_and_narrow_with_zero_diagnostics() {
    assert_eq!(ShowcaseRoute::ALL.len(), 16);
    let mut app = ShowcaseApp::new(ShowcaseController::new(TargetPreset::Desktop.to_profile()));

    for route in ShowcaseRoute::ALL {
        app.controller.select_route(route);

        // Wide 120x36 (28-col sidebar present)
        let wide = app.render_dump(120, 36, false);
        assert!(
            wide.contains("◆▲▴ fyre · ratatui"),
            "route {} missing wide sidebar",
            route.path()
        );
        assert!(
            wide.contains(route.path()),
            "route {} missing path in wide header",
            route.path()
        );
        let diags = app.controller.session().store.all_diagnostics();
        assert!(
            diags.is_empty(),
            "route {} emitted unexpected diagnostics: {diags:?}",
            route.path()
        );

        // Narrow 64x22 (sidebar collapsed into compact top route strip)
        app.controller.resize(64, 22);
        let narrow = app.render_dump(64, 22, false);
        assert!(
            !narrow.contains("01 Counter & Diffs"),
            "route {} should collapse left sidebar at 64 cols",
            route.path()
        );
        assert!(
            narrow.contains(&format!("FYRE [{:02}/16]", route.index() + 1)),
            "route {} missing compact top route strip at 64 cols:\n{narrow}",
            route.path()
        );
        app.controller.resize(120, 36);
    }
}

#[test]
fn counter_route_applies_live_atomic_set_text_diffs() {
    let mut app = ShowcaseApp::new(ShowcaseController::with_route(
        TargetPreset::Desktop.to_profile(),
        ShowcaseRoute::Counter,
    ));
    let before = app.render_dump(120, 36, false);
    assert!(before.contains("Count: 42"));

    assert!(app.controller.activate_element_by_id("btn-inc-1"));
    assert!(app.controller.activate_element_by_id("btn-inc-10"));
    assert!(app.controller.activate_element_by_id("btn-dec-1"));
    let after = app.render_dump(120, 36, false);
    assert!(after.contains("Count: 52"));
    assert!(after.contains("Ops: 3"));
    assert!(app.controller.session().store.all_diagnostics().is_empty());

    assert!(app.controller.activate_element_by_id("btn-reset"));
    let reset = app.render_dump(120, 36, false);
    assert!(reset.contains("Count: 0"));
}

#[test]
fn terminal_native_presets_update_accept_header_and_ascii_mono_fallback() {
    let mut app = ShowcaseApp::new(ShowcaseController::with_route(
        TargetPreset::Desktop.to_profile(),
        ShowcaseRoute::TerminalNative,
    ));
    let desk = app.render_dump(120, 36, false);
    assert!(desk.contains("text/ratatui+vml"));
    assert!(desk.contains("target=terminal"));
    assert!(desk.contains("color-depth=truecolor"));

    assert!(app.controller.activate_element_by_id("preset-ssh"));
    let ssh = app.render_dump(120, 36, false);
    assert!(ssh.contains("target=terminal"));
    assert!(ssh.contains("color-depth=256"));

    assert!(app.controller.activate_element_by_id("preset-mono"));
    let mono = app.render_dump(120, 36, false);
    assert!(mono.contains("color-depth=mono"));
    assert!(mono.contains("+---"), "mono preset should use ASCII borders");
    assert!(
        mono.contains("* fyre · ratatui"),
        "mono preset should degrade sidebar emblem cleanly"
    );

    assert!(app.controller.activate_element_by_id("preset-light"));
    assert_eq!(
        app.controller.session().client_profile.color_scheme,
        FyreColorScheme::Light
    );
}

#[test]
fn vss_route_live_toggles_update_classes_theme_and_inline_reset() {
    let mut app = ShowcaseApp::new(ShowcaseController::with_route(
        TargetPreset::Desktop.to_profile(),
        ShowcaseRoute::Vss,
    ));
    let initial = app.render_dump(120, 36, false);
    assert!(initial.contains("Compact: OFF"));
    assert!(initial.contains("Highlight: OFF"));
    assert!(app.controller.session().store.all_diagnostics().is_empty());

    assert!(app.controller.activate_element_by_id("vss-toggle-compact"));
    assert!(app.controller.activate_element_by_id("vss-toggle-highlight"));
    assert!(app.controller.activate_element_by_id("vss-toggle-reset"));

    let card = app
        .controller
        .session()
        .store
        .find_by_attr_id("vss-live-card")
        .unwrap();
    assert!(card.has_class("compact"));
    assert!(card.has_class("highlighted"));

    let updated = app.render_dump(120, 36, false);
    assert!(updated.contains("Compact: ON"));
    assert!(updated.contains("Highlight: ON"));
    assert!(updated.contains("Reset;: ON"));
    assert!(updated.contains("Inline `reset;` wiped stylesheet rules"));

    // Toggle dark <-> light theme live
    assert!(app.controller.activate_element_by_id("vss-toggle-theme"));
    assert_eq!(
        app.controller.session().client_profile.color_scheme,
        FyreColorScheme::Light
    );
    let light_dump = app.render_dump(120, 36, false);
    assert!(light_dump.contains("Theme: light"));
    assert!(app.controller.session().store.all_diagnostics().is_empty());
}

#[test]
fn controls_forms_collections_charts_and_animations_interact_cleanly() {
    let mut app = ShowcaseApp::new(ShowcaseController::with_route(
        TargetPreset::Desktop.to_profile(),
        ShowcaseRoute::Controls,
    ));
    let _ = app.render_dump(120, 36, false);

    // Controls: buttons + prompt dialog
    assert!(app.controller.activate_element_by_id("ctrl-btn-primary"));
    assert!(app.controller.activate_element_by_id("ctrl-dlg-prompt"));
    assert!(app.controller.session().active_dialog.is_some());
    let dlg_screen = app.render_dump(120, 36, false);
    assert!(dlg_screen.contains("Enter custom cluster tag:"));
    app.controller.handle_key(key(KeyCode::Char('!')));
    app.controller.handle_key(key(KeyCode::Enter));
    assert!(app.controller.session().active_dialog.is_none());
    let after_dlg = app.render_dump(120, 36, false);
    assert!(after_dlg.contains("ratatui-0.30!"));

    // Forms: unidirectional EditControl TextInput + Checkbox + Stepper + Reset
    app.controller.select_route(ShowcaseRoute::Forms);
    let _ = app.render_dump(120, 36, false);
    assert!(app.controller.edit_control_by_id(
        "form-username",
        FyreControlState::text("grace.hopper"),
    ));
    assert!(app.controller.activate_element_by_id("form-subscribe"));
    assert!(app.controller.activate_element_by_id("form-replicas"));
    let form_out = app.render_dump(120, 36, false);
    assert!(form_out.contains("grace.hopper"));
    assert!(form_out.contains("Opted out"));
    assert!(form_out.contains("4 nodes"));

    assert!(app.controller.activate_element_by_id("form-btn-reset"));
    let reset_out = app.render_dump(120, 36, false);
    assert!(reset_out.contains("ada.lovelace"));

    // Collections: Tabs + List + Table
    app.controller.select_route(ShowcaseRoute::Collections);
    let _ = app.render_dump(120, 36, false);
    assert!(app.controller.activate_element_by_id("tab-protocol"));
    let col_out = app.render_dump(120, 36, false);
    assert!(col_out.contains("Negotiates Accept: text/ratatui+vml"));

    // Charts: step + pulse
    app.controller.select_route(ShowcaseRoute::Charts);
    let _ = app.render_dump(120, 36, false);
    assert!(app.controller.activate_element_by_id("chart-step"));
    let chart_out = app.render_dump(120, 36, false);
    assert!(chart_out.contains("CPU Cluster 78%"));

    // Animations: tick + step
    app.controller.select_route(ShowcaseRoute::Animations);
    app.controller.tick();
    assert!(app.controller.activate_element_by_id("anim-step"));
    let anim_out = app.render_dump(120, 36, false);
    assert!(anim_out.contains("Live Tick #"));
}

#[test]
fn navigation_history_stack_and_clear_modal_work_end_to_end() {
    let mut app = ShowcaseApp::new(ShowcaseController::with_route(
        TargetPreset::Desktop.to_profile(),
        ShowcaseRoute::Navigation,
    ));
    let root = app.render_dump(120, 36, false);
    assert!(root.contains("Stack Level 1"));

    assert!(app.controller.activate_element_by_id("nav-push-1"));
    assert_eq!(app.controller.session().current_url, "/navigation/detail-1");
    let d1 = app.render_dump(120, 36, false);
    assert!(d1.contains("Detail #1"));

    assert!(app.controller.activate_element_by_id("nav-push-2"));
    assert_eq!(app.controller.session().current_url, "/navigation/detail-2");
    let d2 = app.render_dump(120, 36, false);
    assert!(d2.contains("Detail #2"));

    assert!(app.controller.activate_element_by_id("nav-go-back"));
    assert_eq!(app.controller.session().current_url, "/navigation/detail-1");

    assert!(app.controller.activate_element_by_id("nav-pop-root"));
    assert_eq!(app.controller.session().current_url, "/navigation");

    // Modal overlay open & close
    assert!(app.controller.activate_element_by_id("nav-open-modal"));
    let modal = app.render_dump(120, 36, false);
    assert!(modal.contains("Ratatui Clear Modal Popup"));
    assert!(app.controller.activate_element_by_id("nav-close-modal"));
    let closed = app.render_dump(120, 36, false);
    assert!(!closed.contains("Ratatui Clear Modal Popup"));
}

#[test]
fn lifecycle_route_exercises_offline_cache_hit_miss_and_http_503() {
    let mut app = ShowcaseApp::new(ShowcaseController::with_route(
        TargetPreset::Desktop.to_profile(),
        ShowcaseRoute::Lifecycle,
    ));
    let _ = app.render_dump(120, 36, false);

    // Offline cache HIT
    assert!(app.controller.activate_element_by_id("life-cache-hit"));
    let hit = app.render_dump(120, 36, false);
    assert!(hit.contains("PWA Offline Cache HIT"));
    assert!(matches!(
        app.controller.session().connection_state,
        FyreConnectionState::Disconnected { .. }
    ));

    // Back online & visit /lifecycle, then Offline cache MISS -> Disconnected template overlay!
    assert!(app.controller.activate_element_by_id("life-online"));
    let _ = app.render_dump(120, 36, false);
    assert!(app.controller.activate_element_by_id("life-cache-miss"));
    let miss = app.render_dump(120, 36, false);
    assert!(miss.contains("Lifecycle Overlay"));
    assert!(miss.contains("Offline — Route Not In PWA Cache"));
    assert!(miss.contains("/lifecycle/uncached"));

    // HTTP 503 -> Error template overlay with statusCode 503!
    assert!(app.controller.activate_element_by_id("life-http-503"));
    let err = app.render_dump(120, 36, false);
    assert!(err.contains("Service Error (HTTP 503)"));
    assert!(err.contains("Retry Route"));
}

#[test]
fn resiliency_fault_isolation_and_benchmark_200_op_burst_and_inspector() {
    let mut app = ShowcaseApp::new(ShowcaseController::with_route(
        TargetPreset::Desktop.to_profile(),
        ShowcaseRoute::Resiliency,
    ));
    let _ = app.render_dump(120, 36, false);
    assert!(app.controller.session().store.all_diagnostics().is_empty());

    assert!(app.controller.activate_element_by_id("res-fault-all"));
    let faulted = app.render_dump(120, 36, false);
    assert!(faulted.contains("[? <HoloWidget>"));
    assert!(faulted.contains("[? <text>"));
    assert!(faulted.contains("Page stays 100% interactive with zero panics."));
    let diags = app.controller.session().store.all_diagnostics();
    assert!(diags.len() >= 3, "expected >=3 diagnostics, got: {diags:?}");

    assert!(app.controller.activate_element_by_id("res-fault-clean"));
    let _ = app.render_dump(120, 36, false);
    assert!(app.controller.session().store.all_diagnostics().is_empty());

    // Benchmark 200-op live RenderCommit burst
    app.controller.select_route(ShowcaseRoute::Benchmark);
    let _ = app.render_dump(120, 36, false);
    let rev_before = app.controller.session().store.revision();
    assert!(app.controller.activate_element_by_id("bench-run-200"));
    let rev_after = app.controller.session().store.revision();
    assert!(
        rev_after >= rev_before + 200,
        "expected >=200 atomic commits, got {} -> {}",
        rev_before,
        rev_after
    );
    let bench_out = app.render_dump(120, 36, false);
    assert!(bench_out.contains("Ops: 200"));
    assert!(bench_out.contains("p50:"));
    assert!(bench_out.contains("p95:"));
    assert!(bench_out.contains("Op #200 committed"));

    // Source Inspector overlay (`i` key -> Tab -> Tab -> Esc)
    app.controller.handle_key(key(KeyCode::Char('i')));
    assert!(app.controller.inspector_open);
    assert_eq!(app.controller.inspector_tab, InspectorTab::Vml);
    let insp_vml = app.render_dump(120, 36, false);
    assert!(insp_vml.contains("Source Inspector"));
    assert!(insp_vml.contains("<!doctype ratatui+vml>"));

    app.controller.handle_key(key(KeyCode::Tab));
    assert_eq!(app.controller.inspector_tab, InspectorTab::RatatuiVss);
    let insp_vss = app.render_dump(120, 36, false);
    assert!(insp_vss.contains("@import url(\"/styles/tokens.vss\")"));

    app.controller.handle_key(key(KeyCode::Tab));
    assert_eq!(app.controller.inspector_tab, InspectorTab::TokensVss);
    let insp_tok = app.render_dump(120, 36, false);
    assert!(insp_tok.contains("--accent: #38bdf8;"));

    app.controller.handle_key(key(KeyCode::Esc));
    assert!(!app.controller.inspector_open);

    // Silence unused imports if any future refactor trims them
    let _ = (FyreClientProfile::default(), app.controller.engine.host().client_profile());
}

fn click(col: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn media_and_indicators_routes_interact_and_announce_aria_live() {
    let mut app = ShowcaseApp::new(ShowcaseController::with_route(
        TargetPreset::Desktop.to_profile(),
        ShowcaseRoute::Media,
    ));
    let initial = app.render_dump(120, 36, false);
    assert!(initial.contains('▀'));
    assert!(initial.contains("✦ sparkles"));
    assert!(app.controller.session().store.all_diagnostics().is_empty());

    assert!(app.controller.activate_element_by_id("media-sample-broken"));
    let fallback = app.render_dump(120, 36, false);
    assert!(fallback.contains("[IMG: Remote artwork unavailable"));
    assert!(app.controller.session().store.all_diagnostics().is_empty());

    // Switch to /indicators
    app.controller.select_route(ShowcaseRoute::Indicators);
    let ind0 = app.render_dump(120, 36, false);
    assert!(ind0.contains("72%"));
    assert!(ind0.contains("ARIA: System health nominal (72%)"));
    assert!(app.controller.session().store.all_diagnostics().is_empty());

    assert!(app.controller.activate_element_by_id("ind-inc"));
    assert!(app.controller.activate_element_by_id("ind-cycle-status"));
    let ind1 = app.render_dump(120, 36, false);
    assert!(ind1.contains("82%"));
    assert!(ind1.contains("Degraded Latency"));
    assert!(ind1.contains("ARIA: Cluster status changed to DEGRADED"));
}

#[test]
fn clickable_inspector_tabs_osc52_copy_header_pills_compact_arrows_scroll_cue_hover_and_paste() {
    let mut app = ShowcaseApp::new(ShowcaseController::with_route(
        TargetPreset::Desktop.to_profile(),
        ShowcaseRoute::Counter,
    ));
    let _ = app.render_dump(120, 36, false);

    // 1. Click header [i] pill -> opens Source Inspector
    let insp_rect = app.controller.header_inspector_hit.expect("header [i] hit rect");
    app.controller.handle_mouse(click(insp_rect.x, insp_rect.y));
    assert!(app.controller.inspector_open);
    let insp_frame = app.render_dump(120, 36, false);
    assert!(insp_frame.contains("[Copy]"));

    // 2. Click Inspector tab [2] ratatui.vss & [3] tokens.vss
    let vss_rect = app
        .controller
        .inspector_tab_hits
        .iter()
        .find(|(_, t)| *t == InspectorTab::RatatuiVss)
        .map(|(r, _)| *r)
        .expect("ratatui.vss tab hit rect");
    app.controller.handle_mouse(click(vss_rect.x, vss_rect.y));
    assert_eq!(app.controller.inspector_tab, InspectorTab::RatatuiVss);
    let _ = app.render_dump(120, 36, false);

    // 3. Click OSC-52 [Copy] button -> emits OSC-52 escape sequence and displays [Copied!]
    let copy_rect = app.controller.inspector_copy_hit.expect("inspector [Copy] hit rect");
    app.controller.handle_mouse(click(copy_rect.x, copy_rect.y));
    assert!(app.controller.last_clipboard_osc52.as_deref().is_some_and(|s| s.starts_with("\x1b]52;c;")));
    let copied_frame = app.render_dump(120, 36, false);
    assert!(copied_frame.contains("[Copied!]"));

    // 4. Click [×] close button -> closes Inspector
    let close_rect = app.controller.inspector_close_hit.expect("inspector close hit rect");
    app.controller.handle_mouse(click(close_rect.x, close_rect.y));
    assert!(!app.controller.inspector_open);
    let _ = app.render_dump(120, 36, false);

    // 5. Click header Target Preset pill -> cycles Desktop -> Narrow
    let preset_rect = app.controller.header_preset_hit.expect("header preset pill hit rect");
    app.controller.handle_mouse(click(preset_rect.x, preset_rect.y));
    assert_eq!(
        app.controller.state.lock().unwrap().active_preset,
        TargetPreset::Narrow
    );

    // 6. Narrow 64x22: click compact `>` and `<` route arrows
    app.controller.apply_target_preset(TargetPreset::Desktop);
    app.controller.resize(64, 22);
    let _ = app.render_dump(64, 22, false);
    let next_rect = app.controller.compact_next_hit.expect("compact > arrow rect");
    app.controller.handle_mouse(click(next_rect.x, next_rect.y));
    assert_eq!(app.controller.current_route, ShowcaseRoute::TerminalNative);

    let _ = app.render_dump(64, 22, false);
    let prev_rect = app.controller.compact_prev_hit.expect("compact < arrow rect");
    app.controller.handle_mouse(click(prev_rect.x, prev_rect.y));
    assert_eq!(app.controller.current_route, ShowcaseRoute::Counter);

    // 7. Scroll cue on tall page (/charts at 64x18) is clickable and scrolls down
    app.controller.select_route(ShowcaseRoute::Charts);
    let tall = app.render_dump(64, 18, false);
    assert!(tall.contains("more lines"));
    let cue_rect = app.controller.scroll_cue_hit.expect("bottom scroll cue rect");
    assert_eq!(app.controller.session().scroll_offset, 0);
    app.controller.handle_mouse(click(cue_rect.x, cue_rect.y));
    assert!(app.controller.session().scroll_offset > 0);

    // 8. Live hover tracking via MouseEventKind::Moved + bracketed paste into /forms TextInput
    app.controller.resize(120, 36);
    app.controller.select_route(ShowcaseRoute::Forms);
    let _ = app.render_dump(120, 36, false);
    let user_id = app
        .controller
        .session()
        .store
        .find_by_attr_id("form-username")
        .unwrap()
        .id;
    let user_rect = app
        .controller
        .render_ctx
        .hit_rects
        .iter()
        .find(|(_, id)| *id == user_id)
        .map(|(r, _)| *r)
        .expect("form-username hit rect");
    app.controller.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: user_rect.x,
        row: user_rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.controller.session().hovered_node, Some(user_id));

    app.controller.session_mut().focused_node = Some(user_id);
    app.controller.handle_paste(".fyre");
    let after_paste = app.render_dump(120, 36, false);
    assert!(after_paste.contains("ada.lovelace.fyre"));
}

// ============================================================================
// Interactive Audit Regression Tests (P0/P1/P2 Fixes)
// ============================================================================

#[test]
fn resiliency_live_diagnostics_stream_populates_immediately_on_fault_click() {
    let mut app = ShowcaseApp::new(ShowcaseController::with_route(
        TargetPreset::Desktop.to_profile(),
        ShowcaseRoute::Resiliency,
    ));
    let clean = app.render_dump(120, 36, false);
    assert!(clean.contains("Live Diagnostics: 0"));
    assert!(clean.contains("No active diagnostics."));

    // Click the "All Faults" button via real mouse hit-testing!
    let all_id = app
        .controller
        .session()
        .store
        .find_by_attr_id("res-fault-all")
        .unwrap()
        .id;
    let all_rect = app
        .controller
        .render_ctx
        .hit_rects
        .iter()
        .find(|(_, id)| *id == all_id)
        .map(|(r, _)| *r)
        .expect("res-fault-all hit rect");
    app.controller.handle_mouse(click(all_rect.x, all_rect.y));

    let faulted = app.render_dump(120, 36, false);
    assert!(
        !faulted.contains("No active diagnostics."),
        "Live Diagnostics Stream must NOT stay empty after fault click:\n{faulted}"
    );
    assert!(
        faulted.contains("FYRE-TAG-001"),
        "expected FYRE-TAG-001 in Live Diagnostics Stream:\n{faulted}"
    );
    assert!(
        faulted.contains("FYRE-TAG-002"),
        "expected FYRE-TAG-002 in Live Diagnostics Stream:\n{faulted}"
    );
    assert!(
        faulted.contains("FYRE-MOD-001"),
        "expected FYRE-MOD-001 in Live Diagnostics Stream:\n{faulted}"
    );
    assert!(!faulted.contains("Live Diagnostics: 0"));

    // Click Clean -> clears stream cleanly!
    assert!(app.controller.activate_element_by_id("res-fault-clean"));
    let recovered = app.render_dump(120, 36, false);
    assert!(recovered.contains("Live Diagnostics: 0"));
    assert!(recovered.contains("No active diagnostics."));
}

#[test]
fn stepper_minus_decrements_and_plus_increments_on_mouse_click() {
    let mut app = ShowcaseApp::new(ShowcaseController::with_route(
        TargetPreset::Desktop.to_profile(),
        ShowcaseRoute::Forms,
    ));
    let initial = app.render_dump(120, 36, false);
    assert!(initial.contains("3 nodes"));

    let rep_id = app
        .controller
        .session()
        .store
        .find_by_attr_id("form-replicas")
        .unwrap()
        .id;
    let dec_rect = app
        .controller
        .render_ctx
        .stepper_hits
        .iter()
        .find(|(_, id, delta)| *id == rep_id && *delta == -1)
        .map(|(r, _, _)| *r)
        .expect("stepper [-] hit rect");
    let inc_rect = app
        .controller
        .render_ctx
        .stepper_hits
        .iter()
        .find(|(_, id, delta)| *id == rep_id && *delta == 1)
        .map(|(r, _, _)| *r)
        .expect("stepper [+] hit rect");

    // Clicking [-] MUST decrement 3 -> 2 (NOT increment!)
    app.controller.handle_mouse(click(dec_rect.x, dec_rect.y));
    let after_dec = app.render_dump(120, 36, false);
    assert!(after_dec.contains("2 nodes"), "clicking [-] must decrement to 2:\n{after_dec}");

    // Clicking [+] increments 2 -> 3
    app.controller.handle_mouse(click(inc_rect.x, inc_rect.y));
    let after_inc = app.render_dump(120, 36, false);
    assert!(after_inc.contains("3 nodes"), "clicking [+] must increment to 3:\n{after_inc}");
}

#[test]
fn text_input_cursor_keys_never_kick_to_sidebar_and_textarea_select_work() {
    let mut app = ShowcaseApp::new(ShowcaseController::with_route(
        TargetPreset::Desktop.to_profile(),
        ShowcaseRoute::Forms,
    ));
    let _ = app.render_dump(120, 36, false);
    let user_id = app
        .controller
        .session()
        .store
        .find_by_attr_id("form-username")
        .unwrap()
        .id;
    app.controller.focus_area = ShellFocus::Content;
    app.controller.session_mut().focused_node = Some(user_id);

    // Move Left twice inside "ada.lovelace" -> cursor at index 10 (before "ce")
    app.controller.handle_key(key(KeyCode::Left));
    app.controller.handle_key(key(KeyCode::Left));
    assert_eq!(
        app.controller.focus_area,
        ShellFocus::Content,
        "Left arrow inside focused TextInput MUST NOT kick focus to Sidebar!"
    );

    // Type 'X' at cursor -> "ada.lovelaXce"
    app.controller.handle_key(key(KeyCode::Char('X')));
    let after_insert = app.render_dump(120, 36, false);
    assert!(after_insert.contains("ada.lovelaXce"), "got:\n{after_insert}");

    // Home + Delete removes leading 'a' -> "da.lovelaXce"
    app.controller.handle_key(key(KeyCode::Home));
    app.controller.handle_key(key(KeyCode::Delete));
    let after_del = app.render_dump(120, 36, false);
    assert!(after_del.contains("da.lovelaXce"), "got:\n{after_del}");

    // End + '!' appends at end -> "da.lovelaXce!"
    app.controller.handle_key(key(KeyCode::End));
    app.controller.handle_key(key(KeyCode::Char('!')));
    let after_end = app.render_dump(120, 36, false);
    assert!(after_end.contains("da.lovelaXce!"), "got:\n{after_end}");

    // Also test generic <TextArea> (Enter inserts newline), <Select> cycling, and generic <Stepper>
    app.controller.engine.host_mut().register_static_route(
        "/custom-inputs",
        r#"<VStack gap="1">
          <TextArea id="ta-notes" label="Notes" value="hi" />
          <Select id="sel-env" label="Env" selected="dev">
            <Option value="dev">Development</Option>
            <Option value="prod">Production</Option>
          </Select>
          <Stepper id="generic-step" label="Workers" value="5" min="1" max="10" step="2" />
        </VStack>"#,
    );
    app.controller
        .engine
        .navigate(app.controller.tab_id, "/custom-inputs");
    let _ = app.render_dump(100, 24, false);

    let ta_id = app.controller.session().store.find_by_attr_id("ta-notes").unwrap().id;
    app.controller.session_mut().focused_node = Some(ta_id);
    app.controller.handle_key(key(KeyCode::Enter));
    app.controller.handle_key(key(KeyCode::Char('2')));
    let ta_val = app
        .controller
        .session()
        .store
        .node(ta_id)
        .unwrap()
        .control_state
        .as_ref()
        .and_then(FyreControlState::as_text)
        .unwrap_or("");
    assert_eq!(ta_val, "hi\n2", "TextArea Enter must insert newline");

    let sel_id = app.controller.session().store.find_by_attr_id("sel-env").unwrap().id;
    app.controller.session_mut().focused_node = Some(sel_id);
    app.controller.handle_key(key(KeyCode::Enter));
    let sel_out = app.render_dump(100, 24, false);
    assert!(sel_out.contains("Production"), "Select Enter must advance option:\n{sel_out}");

    // Generic Stepper (NOT hardcoded form-replicas!) responds to Left/Right with step=2
    let step_id = app.controller.session().store.find_by_attr_id("generic-step").unwrap().id;
    app.controller.session_mut().focused_node = Some(step_id);
    app.controller.handle_key(key(KeyCode::Left));
    let step_val = app
        .controller
        .session()
        .store
        .node(step_id)
        .unwrap()
        .control_state
        .as_ref()
        .and_then(FyreControlState::as_number);
    assert_eq!(step_val, Some(3.0), "generic Stepper must decrement by step=2 (5 -> 3)");
}

#[test]
fn modal_blocks_background_clicks_and_lifecycle_retry_is_keyboard_reachable() {
    let mut app = ShowcaseApp::new(ShowcaseController::with_route(
        TargetPreset::Desktop.to_profile(),
        ShowcaseRoute::Navigation,
    ));
    let _ = app.render_dump(120, 36, false);

    // Record screen coords of background `nav-push-1` button before opening modal
    let push_id = app.controller.session().store.find_by_attr_id("nav-push-1").unwrap().id;
    let push_rect = app
        .controller
        .render_ctx
        .hit_rects
        .iter()
        .find(|(_, id)| *id == push_id)
        .map(|(r, _)| *r)
        .expect("nav-push-1 hit rect");

    // Open modal -> background button is blocked from hits and focus!
    assert!(app.controller.activate_element_by_id("nav-open-modal"));
    let _ = app.render_dump(120, 36, false);
    assert!(app.controller.render_ctx.modal_active);
    assert!(!app.controller.render_ctx.focus_order.contains(&push_id));
    app.controller.handle_mouse(click(push_rect.x, push_rect.y));
    assert_eq!(
        app.controller.session().current_url,
        "/navigation",
        "clicking behind open Modal must NOT trigger background Push Detail button!"
    );

    // Tab + Enter activates nav-close-modal cleanly
    app.controller.handle_key(key(KeyCode::Tab));
    app.controller.handle_key(key(KeyCode::Enter));
    assert!(!app.controller.state.lock().unwrap().nav_modal_open);

    // Lifecycle Overlay Retry/Go Back buttons are reachable via keyboard Tab + Enter!
    app.controller.select_route(ShowcaseRoute::Lifecycle);
    let _ = app.render_dump(120, 36, false);
    assert!(app.controller.activate_element_by_id("life-http-503"));
    let overlay_frame = app.render_dump(120, 36, false);
    assert!(overlay_frame.contains("Service Error (HTTP 503)"));
    assert!(
        !app.controller.render_ctx.focus_order.is_empty(),
        "Lifecycle Overlay Retry/Go Back buttons must be in focus_order!"
    );
    let retry_node = app
        .controller
        .render_ctx
        .lifecycle_focus_actions
        .iter()
        .find(|(_, act)| act == "retry")
        .map(|(id, _)| *id)
        .expect("Retry button in lifecycle_focus_actions");
    let back_node = app
        .controller
        .render_ctx
        .lifecycle_focus_actions
        .iter()
        .find(|(_, act)| act == "back")
        .map(|(id, _)| *id)
        .expect("Go Back button in lifecycle_focus_actions");
    assert!(app.controller.render_ctx.focus_order.contains(&retry_node));
    assert!(app.controller.render_ctx.focus_order.contains(&back_node));

    // Focus Go Back via keyboard Tab and press Enter -> dismisses overlay & navigates back to /navigation!
    app.controller.focus_area = ShellFocus::Content;
    app.controller.session_mut().focused_node = Some(retry_node);
    app.controller.handle_key(key(KeyCode::Tab));
    assert_eq!(app.controller.session().focused_node, Some(back_node));
    app.controller.handle_key(key(KeyCode::Enter));
    assert_eq!(app.controller.session().current_url, "/navigation");
    assert_eq!(app.controller.current_route, ShowcaseRoute::Navigation);
    assert!(app.controller.session().active_lifecycle.is_none());
}

#[test]
fn animations_counter_vss_benchmark_controls_collections_and_nav_sync_update_live() {
    let mut app = ShowcaseApp::new(ShowcaseController::with_route(
        TargetPreset::Desktop.to_profile(),
        ShowcaseRoute::Counter,
    ));
    let _ = app.render_dump(120, 36, false);

    // 1. /counter updates #counter-log on every click
    assert!(app.controller.activate_element_by_id("btn-inc-1"));
    let cnt = app.render_dump(120, 36, false);
    assert!(cnt.contains("Op #1: +1 → count=43"), "counter log must update live:\n{cnt}");

    // 2. /navigation Go Back syncs controller.current_route back to /counter!
    app.controller.select_route(ShowcaseRoute::Navigation);
    let _ = app.render_dump(120, 36, false);
    assert_eq!(app.controller.current_route, ShowcaseRoute::Navigation);
    assert!(app.controller.activate_element_by_id("nav-go-back"));
    assert_eq!(
        app.controller.current_route,
        ShowcaseRoute::Counter,
        "nav-go-back must sync controller.current_route!"
    );

    // 3. /animations live tick advances "Live Tick #N" and progress race smoothly!
    app.controller.select_route(ShowcaseRoute::Animations);
    let anim0 = app.render_dump(120, 36, false);
    assert!(anim0.contains("Live Tick #0"));
    for _ in 0..6 {
        app.controller.tick();
    }
    let anim6 = app.render_dump(120, 36, false);
    assert!(anim6.contains("Live Tick #6"), "Live Tick must advance on tick():\n{anim6}");
    assert_ne!(anim0, anim6, "Animations progress race must advance during playback");

    // 4. /vss updates Classes: text live
    app.controller.select_route(ShowcaseRoute::Vss);
    let _ = app.render_dump(120, 36, false);
    assert!(app.controller.activate_element_by_id("vss-toggle-compact"));
    let vss_out = app.render_dump(120, 36, false);
    assert!(vss_out.contains("Classes: card compact"), "VSS Classes text must update live:\n{vss_out}");

    // 5. /benchmark updates RUNS: badge live
    app.controller.select_route(ShowcaseRoute::Benchmark);
    let _ = app.render_dump(120, 36, false);
    assert!(app.controller.activate_element_by_id("bench-run-200"));
    let bench_out = app.render_dump(120, 36, false);
    assert!(bench_out.contains("RUNS: 1"), "Benchmark RUNS badge must update live:\n{bench_out}");

    // 6. /controls preserves focus (no reload!) & wires Canvas Marker to /charts
    app.controller.select_route(ShowcaseRoute::Controls);
    let _ = app.render_dump(120, 36, false);
    let toggle_id = app.controller.session().store.find_by_attr_id("ctrl-toggle-sync").unwrap().id;
    app.controller.session_mut().focused_node = Some(toggle_id);
    assert!(app.controller.activate_element_by_id("ctrl-toggle-sync"));
    assert_eq!(
        app.controller.session().focused_node,
        Some(toggle_id),
        "toggling /controls checkbox/switch must preserve focus without reloading route!"
    );
    let radio_id = app.controller.session().store.find_by_attr_id("ctrl-radio-halfblock").unwrap().id;
    app.controller.session_mut().focused_node = Some(radio_id);
    assert!(app.controller.activate_element_by_id("ctrl-radio-halfblock"));
    assert_eq!(app.controller.session().focused_node, Some(radio_id));
    let ctrl_out = app.render_dump(120, 36, false);
    assert!(ctrl_out.contains("marker=halfblock"), "got:\n{ctrl_out}");
    app.controller.select_route(ShowcaseRoute::Charts);
    let charts_out = app.render_dump(120, 36, false);
    assert!(charts_out.contains("Marker: halfblock"), "Canvas Marker radio must drive /charts:\n{charts_out}");

    // 7. /collections preserves focus (no reload!) & has updated 16 Routes / 16 Screens copy
    app.controller.select_route(ShowcaseRoute::Collections);
    let col0 = app.render_dump(120, 36, false);
    assert!(col0.contains("16 Routes") && col0.contains("16 Screens"));
    assert!(!col0.contains("14 Routes") && !col0.contains("14 Screens"));
    let tab_id = app.controller.session().store.find_by_attr_id("tab-metrics").unwrap().id;
    app.controller.session_mut().focused_node = Some(tab_id);
    assert!(app.controller.activate_element_by_id("tab-metrics"));
    assert_eq!(
        app.controller.session().focused_node,
        Some(tab_id),
        "switching /collections tab must preserve focus without reloading route!"
    );
}

#[test]
fn narrow_source_inspector_no_overlap_haptics_flash_and_tiny_terminal_safety() {
    let mut app = ShowcaseApp::new(ShowcaseController::with_route(
        TargetPreset::Desktop.to_profile(),
        ShowcaseRoute::Counter,
    ));

    // 1. Narrow Source Inspector (< 69 cols) has zero overlap between tabs and [Copy]/[×]
    app.controller.inspector_open = true;
    let _ = app.render_dump(56, 20, false);
    let copy_rect = app.controller.inspector_copy_hit.expect("copy hit rect");
    let close_rect = app.controller.inspector_close_hit.expect("close hit rect");
    for &(tab_rect, _) in &app.controller.inspector_tab_hits {
        let overlaps_copy = tab_rect.y == copy_rect.y
            && tab_rect.x < copy_rect.x + copy_rect.width
            && copy_rect.x < tab_rect.x + tab_rect.width;
        let overlaps_close = tab_rect.y == close_rect.y
            && tab_rect.x < close_rect.x + close_rect.width
            && close_rect.x < tab_rect.x + tab_rect.width;
        assert!(!overlaps_copy, "tab {tab_rect:?} overlaps copy {copy_rect:?}");
        assert!(!overlaps_close, "tab {tab_rect:?} overlaps close {close_rect:?}");
    }
    app.controller.inspector_open = false;

    // 2. BellHapticsCapability triggers visual [BELL] flash in status bar
    app.controller
        .engine
        .invoke_capability("fyre.haptics", "trigger", r#"{"style":"medium"}"#)
        .expect("haptics trigger");
    app.controller.tick();
    let flashed = app.render_dump(120, 36, false);
    assert!(flashed.contains("[BELL]"), "expected visual haptics flash in footer:\n{flashed}");

    // 3. Interactive TuiFilePickerModal renders and handles Esc cleanly in ShowcaseApp
    app.controller
        .engine
        .invoke_capability("fyre.filePicker", "pick", "{}")
        .expect("open file picker");
    let picker_frame = app.render_dump(100, 28, false);
    assert!(picker_frame.contains("File Picker:"), "got:\n{picker_frame}");
    app.controller.handle_key(key(KeyCode::Esc));
    assert!(!app.controller.engine.capabilities().has_open_file_picker());

    // 4. Tiny terminals (24x7 and 38x10) never panic even with overlays open
    app.controller.select_route(ShowcaseRoute::Navigation);
    assert!(app.controller.activate_element_by_id("nav-open-modal"));
    let _ = app.render_dump(24, 7, false);
    let _ = app.render_dump(38, 10, false);
    app.controller.inspector_open = true;
    let _ = app.render_dump(24, 7, false);
    let _ = app.render_dump(38, 10, false);
}
