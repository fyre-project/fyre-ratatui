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
    InspectorTab, ShowcaseApp, ShowcaseController, ShowcaseRoute, TargetPreset,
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
    assert!(desk.contains("target=desktop"));

    assert!(app.controller.activate_element_by_id("preset-ssh"));
    let ssh = app.render_dump(120, 36, false);
    assert!(ssh.contains("target=ssh"));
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

    // Forms: two-way TextInput + Checkbox + Stepper + Reset
    app.controller.select_route(ShowcaseRoute::Forms);
    let _ = app.render_dump(120, 36, false);
    assert!(app.controller.edit_control_by_id(
        "form-username",
        FyreControlState::Text("grace.hopper".to_owned()),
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
