//! End-to-end tests for all 14 routes, responsive wide/narrow layouts, interactive events,
//! navigation stack, PWA offline lifecycle overlays, fault isolation, and 200-op benchmark.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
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
fn all_14_routes_render_cleanly_at_wide_and_narrow_with_zero_diagnostics() {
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
            narrow.contains(&format!("FYRE [{:02}/14]", route.index() + 1)),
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
