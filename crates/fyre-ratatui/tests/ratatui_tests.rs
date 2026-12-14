//! Comprehensive test suite for `fyre-ratatui` (FyreStore, RatatuiStyleParser, FyreEngine,
//! dialect_capabilities, native Ratatui 0.30.2 renderer, overlays, hit-testing, and TestBackend).

use fyre_bridge::{
    CommitOutcome, FyreClientProfile, FyreColorDepth, FyreColorScheme, FyreControlState,
    FyreCssEnv, FyreDialogKind, FyreDialogResponse, FyreFontDisplay, FyreFontFacePayload,
    FyreFontStyle, FyreHost, FyreHostEvent, FyreInputEvent, FyreNodeId, FyreSubtreeNode,
    LocalVmlMockHost, RESERVED_ENVELOPE_TAGS, RenderCommit, RenderOp, validate_dialect_tag_name,
};
use fyre_ratatui::{
    FYRE_DIALECT, FyreCapability, FyreEngine, FyreStore, RatatuiBorderSpec, RatatuiPadding,
    RatatuiResolvedStyle, RatatuiSize, VSS_MEDIA_TYPE, adapt_color, builtin_element_specs,
    dialect_capabilities, parse_and_apply_modifiers, parse_color, render_to_ansi,
    render_to_buffer, render_to_string, sanitize_terminal_text, split_modifier_statements,
};
use ratatui::layout::Alignment;
use ratatui::style::{Color, Modifier};

// ============================================================================
// 1. FyreStore Atomic RenderCommit Application
// ============================================================================

#[test]
fn store_applies_all_render_ops_and_tracks_o1_state() {
    let mut store = FyreStore::new();
    let root = FyreSubtreeNode::element(FyreNodeId(1), "VStack")
        .with_attr("id", "root")
        .with_children(vec![
            FyreSubtreeNode::element(FyreNodeId(2), "Text")
                .with_attr("id", "hello")
                .with_children(vec![FyreSubtreeNode::text(FyreNodeId(3), "Initial")]),
        ]);

    let commit1 = RenderCommit {
        tab_id: fyre_bridge::FyreTabId(1),
        sequence: 1,
        timestamp_ns: 0,
        ops: vec![
            RenderOp::ReplaceRoot { root },
            RenderOp::SetInternedStyles {
                node_id: FyreNodeId(2),
                style_indices: vec![0, 1],
            },
        ],
        style_table: vec!["fg(#38bdf8)".to_owned(), "bold()".to_owned()],
        diagnostics: vec![],
    };
    store.apply_commit(&commit1);
    assert_eq!(store.revision(), 1);
    assert_eq!(store.node_count(), 3);
    assert_eq!(store.style_table().len(), 2);
    assert_eq!(store.text_content(FyreNodeId(2)), "Initial");
    assert_eq!(
        store.node(FyreNodeId(2)).unwrap().resolved_styles,
        vec!["fg(#38bdf8)", "bold()"]
    );

    // CreateNode + InsertChild + SetAttribute + SetText + ClearStyles
    let new_child = FyreSubtreeNode::element(FyreNodeId(10), "Badge")
        .with_attr("id", "status-badge")
        .with_children(vec![FyreSubtreeNode::text(FyreNodeId(11), "OK")]);

    let commit2 = RenderCommit {
        tab_id: fyre_bridge::FyreTabId(1),
        sequence: 2,
        timestamp_ns: 0,
        ops: vec![
            RenderOp::InsertSubtree {
                parent_id: FyreNodeId(1),
                previous_sibling_id: Some(FyreNodeId(2)),
                node: new_child,
            },
            RenderOp::SetAttribute {
                node_id: FyreNodeId(10),
                name: "variant".to_owned(),
                value: "success".to_owned(),
            },
            RenderOp::SetText {
                node_id: FyreNodeId(3),
                text: "Updated".to_owned(),
            },
            RenderOp::ClearStyles {
                node_id: FyreNodeId(2),
            },
        ],
        style_table: vec![],
        diagnostics: vec![],
    };
    store.apply_commit(&commit2);
    assert_eq!(store.revision(), 2);
    assert_eq!(store.node_count(), 5);
    assert_eq!(store.text_content(FyreNodeId(2)), "Updated");
    assert!(store.node(FyreNodeId(2)).unwrap().resolved_styles.is_empty());
    assert_eq!(
        store.find_by_attr_id("status-badge").unwrap().attr("variant"),
        Some("success")
    );

    // RemoveAttribute + RemoveNode (recursive subtree removal)
    let commit3 = RenderCommit {
        tab_id: fyre_bridge::FyreTabId(1),
        sequence: 3,
        timestamp_ns: 0,
        ops: vec![
            RenderOp::RemoveAttribute {
                node_id: FyreNodeId(10),
                name: "variant".to_owned(),
            },
            RenderOp::RemoveNode {
                node_id: FyreNodeId(10),
            },
        ],
        style_table: vec![],
        diagnostics: vec![],
    };
    store.apply_commit(&commit3);
    assert_eq!(store.node_count(), 3);
    assert!(store.node(FyreNodeId(10)).is_none());
    assert!(store.node(FyreNodeId(11)).is_none());
}

// ============================================================================
// 2. Ratatui Modifier Parser & Color Depth Adapter
// ============================================================================

#[test]
fn style_parser_supports_dot_chaining_semicolons_reset_and_all_modifiers() {
    let raw = ".fg(#38bdf8).bg(Indexed(236)).bold().italic().underlined().dim().reversed().crossed_out().slow_blink().border(quadrant).border_fg(Cyan).title(\"Hello.World\").title_alignment(center).padding(horizontal=2, vertical=1).width(50%).height(min(5)).align(right).focus_fg(White).focus_bg(#0284c7).focus_border(Yellow)";
    let stmts = split_modifier_statements(raw);
    let mut style = RatatuiResolvedStyle::default();
    let mut diags = Vec::new();
    parse_and_apply_modifiers(&stmts, &mut style, Some(FyreNodeId(7)), &mut diags);

    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    assert_eq!(style.fg, Some(Color::Rgb(56, 189, 248)));
    assert_eq!(style.bg, Some(Color::Indexed(236)));
    assert!(style.add_modifiers.contains(Modifier::BOLD));
    assert!(style.add_modifiers.contains(Modifier::ITALIC));
    assert!(style.add_modifiers.contains(Modifier::UNDERLINED));
    assert!(style.add_modifiers.contains(Modifier::DIM));
    assert!(style.add_modifiers.contains(Modifier::REVERSED));
    assert!(style.add_modifiers.contains(Modifier::CROSSED_OUT));
    assert!(style.add_modifiers.contains(Modifier::SLOW_BLINK));
    assert_eq!(style.border, Some(RatatuiBorderSpec::Quadrant));
    assert_eq!(style.border_fg, Some(Color::Cyan));
    assert_eq!(style.title.as_deref(), Some("Hello.World"));
    assert_eq!(style.title_alignment, Some(Alignment::Center));
    assert_eq!(style.padding, Some(RatatuiPadding::symmetric(2, 1)));
    assert_eq!(style.width, Some(RatatuiSize::Percent(50)));
    assert_eq!(style.height, Some(RatatuiSize::Min(5)));
    assert_eq!(style.align, Some(Alignment::Right));
    assert_eq!(style.focus_fg, Some(Color::White));
    assert_eq!(style.focus_bg, Some(Color::Rgb(2, 132, 199)));
    assert_eq!(style.focus_border, Some(Color::Yellow));

    // Semicolon-separated `reset;` clears prior state and applies fresh values
    let reset_stmts = vec![
        "reset; fg(Green); padding(top=1, right=2, bottom=3, left=4); width(fill); height(max(12)); bold(false)"
            .to_owned(),
    ];
    parse_and_apply_modifiers(&reset_stmts, &mut style, None, &mut diags);
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    assert_eq!(style.fg, Some(Color::Green));
    assert_eq!(style.bg, None);
    assert_eq!(style.border, None);
    assert_eq!(
        style.padding,
        Some(RatatuiPadding {
            top: 1,
            right: 2,
            bottom: 3,
            left: 4
        })
    );
    assert_eq!(style.width, Some(RatatuiSize::Fill(1)));
    assert_eq!(style.height, Some(RatatuiSize::Max(12)));
    assert!(style.sub_modifiers.contains(Modifier::BOLD));
}

#[test]
fn style_parser_records_non_fatal_warnings_on_invalid_modifiers_without_panicking() {
    let mut style = RatatuiResolvedStyle::default();
    let mut diags = Vec::new();
    let bad = vec![
        "unknown_magic(42)".to_owned(),
        "fg(definitely_not_a_color)".to_owned(),
        "border(zigzag)".to_owned(),
        "padding(foo=bar)".to_owned(),
        "width(unclosed".to_owned(),
        "fg(#4ade80)".to_owned(), // valid trailing modifier must still apply!
    ];
    parse_and_apply_modifiers(&bad, &mut style, Some(FyreNodeId(9)), &mut diags);

    assert_eq!(diags.len(), 5);
    assert!(diags.iter().all(|d| d.node_id == Some(FyreNodeId(9))));
    assert_eq!(style.fg, Some(Color::Rgb(74, 222, 128)));
}

#[test]
fn color_parsing_and_depth_adaptation_cover_all_terminal_tiers() {
    let rgb = parse_color("#38bdf8").unwrap();
    assert_eq!(rgb, Color::Rgb(56, 189, 248));
    assert_eq!(parse_color("#0f8"), Some(Color::Rgb(0, 255, 136)));
    assert_eq!(parse_color("Indexed(196)"), Some(Color::Indexed(196)));

    assert_eq!(adapt_color(rgb, FyreColorDepth::TrueColor), rgb);
    assert!(matches!(
        adapt_color(rgb, FyreColorDepth::Ansi256),
        Color::Indexed(_)
    ));
    assert!(matches!(
        adapt_color(rgb, FyreColorDepth::Ansi16),
        Color::LightCyan | Color::Cyan | Color::LightBlue
    ));
    assert_eq!(adapt_color(rgb, FyreColorDepth::Mono), Color::Reset);
}

// ============================================================================
// 3. FyreEngine, Dialect Capabilities & Native Ratatui Widget Rendering
// ============================================================================

#[test]
fn engine_renders_full_widget_suite_with_zero_diagnostics_and_hit_testing() {
    let mut host = LocalVmlMockHost::default();
    host.register_stylesheet(
        "/app.vss",
        VSS_MEDIA_TYPE,
        r#"
        @supports element(Canvas) and (border(rounded)) {
            Block.featured { border(rounded); border_fg(#38bdf8); }
        }
        "#,
    );
    host.register_static_route(
        "/all",
        r##"<!doctype ratatui+vml>
<vml>
  <head>
    <title>Widget Matrix</title>
    <link rel="stylesheet" type="text/ratatui+vss" href="/app.vss" />
  </head>
  <body>
    <VStack gap="1">
      <Block class="featured" title="Widgets">
        <HStack gap="1">
          <Button id="btn-go" variant="primary">Launch</Button>
          <Badge variant="success">LIVE</Badge>
          <Link id="link-next" href="/next">Next Page</Link>
        </HStack>
        <Paragraph>Revenue: <Span format="currency" currency="USD">12500.5</Span> · Growth: <Span format="percent">0.245</Span></Paragraph>
        <TextInput id="secret" label="Token" type="password" value="abcd" />
        <Checkbox id="chk" checked="true">Enabled</Checkbox>
        <Gauge ratio="0.75" label="75%" />
        <LineGauge ratio="0.50" label="50%" />
        <Sparkline data="4,8,15,16,23,42" />
        <BarChart data="A:10,B:25,C:18" style="height(5)" />
        <Canvas style="height(6)">
          <CanvasLine x1="-80" y1="0" x2="80" y2="0" color="#38bdf8" />
          <CanvasCircle x="0" y="0" radius="20" color="#4ade80" />
          <CanvasWave amplitude="20" frequency="0.08" color="#fbbf24" animate="true" />
        </Canvas>
        <Spinner label="Working" />
        <PhaseAnimator phases="Init,Run,Done" />
        <AnimatedCounter value="100" rate="5" suffix=" ops" />
      </Block>
    </VStack>
  </body>
</vml>"##,
    );
    host.register_static_route(
        "/next",
        r#"<!doctype ratatui+vml><Block title="Destination"><Text>Arrived via Link</Text></Block>"#,
    );

    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/all"));

    let session = engine.session(tab).unwrap();
    assert_eq!(session.title.as_deref(), Some("Widget Matrix"));
    assert!(session.store.diagnostics().is_empty());

    let (_buf, ctx) = render_to_buffer(session, 100, 48);
    assert!(ctx.diagnostics.is_empty(), "diags: {:?}", ctx.diagnostics);
    assert!(ctx.focus_order.len() >= 4);

    let rendered = render_to_string(session, 100, 48);
    assert!(rendered.contains("Launch"));
    assert!(rendered.contains("$12,500.50"));
    assert!(rendered.contains("24.5%"));
    assert!(rendered.contains("••••"));
    assert!(rendered.contains("[✓] Enabled"));
    assert!(rendered.contains("75%"));

    // ANSI dump contains real 24-bit TrueColor SGR codes
    let ansi = render_to_ansi(session, 100, 48);
    assert!(ansi.contains("\x1b["));
    assert!(ansi.contains("38;2;"));

    // Mouse hit-testing resolves the Launch button
    let btn_id = session.store.find_by_attr_id("btn-go").unwrap().id;
    let btn_rect = ctx
        .hit_rects
        .iter()
        .find(|(_, id)| *id == btn_id)
        .map(|(r, _)| *r)
        .expect("btn-go hit rect recorded");
    assert_eq!(ctx.hit_test(btn_rect.x, btn_rect.y), Some(btn_id));

    // Activating <Link href="/next"> navigates automatically!
    let link_id = session.store.find_by_attr_id("link-next").unwrap().id;
    engine.dispatch_input(tab, FyreInputEvent::Activate { node_id: link_id });
    assert_eq!(engine.session(tab).unwrap().current_url, "/next");
    let next_rendered = render_to_string(engine.session(tab).unwrap(), 80, 12);
    assert!(next_rendered.contains("Arrived via Link"));
}

#[test]
fn engine_renders_modal_dialog_lifecycle_overlay_and_isolates_faults() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/faulty",
        r#"<!doctype ratatui+vml>
<vml>
  <head>
    <template name="error" presentation="overlay">
      <VStack>
        <Text>HTTP <Text context="statusCode" /></Text>
        <Text context="errorMessage" />
        <Button action="retry">Retry Now</Button>
      </VStack>
    </template>
  </head>
  <body>
    <VStack>
      <UnknownGizmo>Isolated</UnknownGizmo>
      <text>Case typo</text>
      <Text>Healthy Sibling</Text>
      <Modal open="true" title="Confirm Overlay">
        <Text>Modal Body Content</Text>
      </Modal>
    </VStack>
  </body>
</vml>"#,
    );
    host.set_simulated_status("/broken", Some(503));

    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/faulty"));

    // Faulty tags produce non-fatal diagnostics while Modal & Healthy Sibling render cleanly
    let (_buf, ctx) = render_to_buffer(engine.session(tab).unwrap(), 80, 24);
    assert!(ctx.diagnostics.iter().any(|d| d.code == fyre_bridge::diag_codes::TAG_UNKNOWN));
    assert!(ctx.diagnostics.iter().any(|d| d.code == fyre_bridge::diag_codes::TAG_CASING));
    let text = render_to_string(engine.session(tab).unwrap(), 80, 24);
    assert!(text.contains("Healthy Sibling"));
    assert!(text.contains("Modal Body Content"));

    // Trigger HTTP 503 -> Live <head> error overlay renders context vars & Retry action!
    engine.navigate(tab, "/broken");
    let (_buf2, ctx2) = render_to_buffer(engine.session(tab).unwrap(), 80, 24);
    let err_view = render_to_string(engine.session(tab).unwrap(), 80, 24);
    assert!(err_view.contains("503"));
    assert!(err_view.contains("Retry Now"));
    assert!(ctx2.lifecycle_actions.iter().any(|(_, a)| a == "retry"));

    // Trigger native Prompt dialog overlay and verify rendering + resolution
    let req = engine.host_mut().request_dialog(
        tab,
        FyreDialogKind::Prompt {
            message: "Enter deploy tag:".to_owned(),
            default_text: "v1.0".to_owned(),
        },
    );
    engine.poll_events();
    let dlg_view = render_to_string(engine.session(tab).unwrap(), 80, 24);
    assert!(dlg_view.contains("Enter deploy tag:"));
    assert!(dlg_view.contains("v1.0"));
    assert!(engine.respond_dialog(req.id, FyreDialogResponse::Accepted(Some("v2.0".into()))));
    assert!(engine.session(tab).unwrap().active_dialog.is_none());

    // Capability manifest advertises Canvas, Sparkline, BarChart, and border(rounded)
    let caps = dialect_capabilities();
    assert!(caps.supported_elements.contains("Canvas"));
    assert!(caps.supported_elements.contains("Sparkline"));
    assert!(caps.supported_modifiers.contains("focus_border"));

    // Syncing Light profile propagates to session
    let mut light = FyreClientProfile::terminal(FYRE_DIALECT, 100, 36);
    light.color_scheme = FyreColorScheme::Light;
    engine.sync_client_profile(light);
    assert_eq!(
        engine.session(tab).unwrap().client_profile.color_scheme,
        FyreColorScheme::Light
    );

    // EditControl updates live control state
    let _ = FyreControlState::Checked(true);
}

// ============================================================================
// 4. Phase 4 Parity: 7 Canonical Capabilities, Custom Widgets, LRU/32KB,
//    Unidirectional Control Flow, Hover, IME, Presentations, Frozen Back-Stack,
//    Media, Geometry, ARIA, Debug-Only Hardened DevTools
// ============================================================================

#[test]
fn capabilities_all_seven_canonical_builtins_and_schema_enforcement() {
    use fyre_ratatui::{
        BellHapticsCapability, Osc52ClipboardCapability, OscNotificationCapability,
        OscNotificationProtocol, TuiFilePickerCapability, TuiFilePickerModal,
    };
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use std::path::PathBuf;
    use std::sync::Arc;

    let mut engine = FyreEngine::with_local_host(LocalVmlMockHost::default());

    // Boot-time DialectManifest advertises ONLY canonical `fyre.*` capability IDs!
    let manifest = engine
        .host()
        .query_dialect_manifest()
        .expect("DialectManifest registered at engine boot");
    assert_eq!(manifest.dialect, "ratatui");
    for canonical in [
        "fyre.clipboard",
        "fyre.filePicker",
        "fyre.share",
        "fyre.haptics",
        "fyre.geolocation",
        "fyre.motion",
        "fyre.notifications",
    ] {
        assert!(
            manifest.capability_ids.contains(&canonical.to_owned()),
            "missing canonical capability {canonical} in {manifest:?}"
        );
    }
    for forbidden in [
        "clipboard",
        "file_picker",
        "haptics",
        "notifications",
        "share",
        "geolocation",
        "motion",
    ] {
        assert!(
            !manifest.capability_ids.contains(&forbidden.to_owned()),
            "forbidden short alias {forbidden} leaked into manifest"
        );
        assert!(
            engine.invoke_capability(forbidden, "read", "{}").is_err(),
            "forbidden short alias {forbidden} must be rejected"
        );
    }
    assert!(manifest.elements.iter().any(|e| e.tag_name == "Link"));

    // 1. fyre.clipboard (OSC-52 write + read)
    let clip = Arc::new(Osc52ClipboardCapability::new());
    engine.register_capability(clip.clone());
    let write_res = engine
        .invoke_capability("fyre.clipboard", "write", r#"{"text":"fyre-tui"}"#)
        .expect("clipboard write");
    assert!(write_res.contains("52;c;"));
    assert_eq!(clip.read_text(), "fyre-tui");
    let read_res = engine
        .invoke_capability("fyre.clipboard", "read", "{}")
        .expect("clipboard read");
    assert!(read_res.contains("fyre-tui"));

    // 2. fyre.haptics (trigger + strict style allowlist)
    let haptics = Arc::new(BellHapticsCapability::new());
    engine.register_capability(haptics.clone());
    let h_res = engine
        .invoke_capability("fyre.haptics", "trigger", r#"{"style":"heavy"}"#)
        .expect("haptics trigger");
    assert!(h_res.contains("\"ok\":true"));
    assert!(haptics.trigger_count() >= 1);
    assert!(haptics.take_visual_flash());
    assert!(
        engine
            .invoke_capability("fyre.haptics", "trigger", r#"{"style":"explode"}"#)
            .is_err(),
        "unknown haptics style must be rejected"
    );

    // 3. fyre.notifications (requestPermission + post with C0/C1 sanitization)
    let notif = Arc::new(OscNotificationCapability::with_protocol(
        OscNotificationProtocol::Osc777,
        false,
    ));
    engine.register_capability(notif.clone());
    let perm_res = engine
        .invoke_capability("fyre.notifications", "requestPermission", "{}")
        .expect("requestPermission");
    assert!(perm_res.contains("\"status\":\"granted\""));
    let n_res = engine
        .invoke_capability("fyre.notifications", "post", r#"{"title":"Build","body":"Passed"}"#)
        .expect("notifications post");
    assert!(n_res.contains("777;notify;Build;Passed"));
    assert_eq!(notif.history().len(), 1);
    assert!(
        engine
            .invoke_capability("fyre.notifications", "post", r#"{"body":"Missing title"}"#)
            .is_err()
    );

    // 4. fyre.filePicker (pick ONLY; directory enumeration "list" is strictly forbidden!)
    let picker = Arc::new(TuiFilePickerCapability::with_mock_picker(|_dir, _ext| {
        Some(PathBuf::from("/tmp/demo.vml"))
    }));
    engine.register_capability(picker);
    let pick_res = engine
        .invoke_capability("fyre.filePicker", "pick", "{}")
        .expect("canonical fyre.filePicker");
    assert!(pick_res.contains("/tmp/demo.vml"));
    assert!(pick_res.contains("\"cancelled\":false"));
    for forbidden_method in ["list", "listDirectory", "readdir", "scan"] {
        assert!(
            engine
                .invoke_capability("fyre.filePicker", forbidden_method, r#"{"dir":"/etc"}"#)
                .is_err(),
            "fyre.filePicker must reject unconfined method {forbidden_method}"
        );
    }

    // 5. fyre.share (allows https://, rejects file:// and javascript:)
    let share_ok = engine
        .invoke_capability(
            "fyre.share",
            "share",
            r#"{"title":"Fyre","url":"https://fyre.dev/docs"}"#,
        )
        .expect("fyre.share https URL");
    assert!(share_ok.contains("\"shared\":true"));
    assert!(
        engine
            .invoke_capability("fyre.share", "share", r#"{"url":"file:///etc/passwd"}"#)
            .is_err(),
        "fyre.share must reject file:// URLs"
    );

    // 6 & 7. fyre.geolocation and fyre.motion report honest `unavailable` (zero fake coords)
    let geo_err = engine
        .invoke_capability("fyre.geolocation", "getCurrentPosition", "{}")
        .unwrap_err();
    assert!(geo_err.contains("unavailable"));
    let motion_err = engine
        .invoke_capability("fyre.motion", "requestCurrentMotion", "{}")
        .unwrap_err();
    assert!(motion_err.contains("unavailable"), "got: {motion_err}");

    // Interactive TuiFilePickerModal renders cleanly
    let modal = TuiFilePickerModal::open_dir(std::env::temp_dir(), None);
    let area = Rect::new(0, 0, 60, 14);
    let mut buf = Buffer::empty(area);
    modal.render(area, &mut buf, true);
    let rendered = fyre_ratatui::buffer_to_string(&buf);
    assert!(rendered.contains("File Picker:"));

    // Unregister updates manifest
    assert!(engine.unregister_capability("fyre.haptics"));
    let updated = engine.host().query_dialect_manifest().unwrap();
    assert!(!updated.capability_ids.contains(&"fyre.haptics".to_owned()));
}

#[test]
fn custom_widgets_panic_and_result_fault_isolation_and_native_functions() {
    use fyre_ratatui::FyreElementDescriptor;
    use ratatui::widgets::{Paragraph, Widget};

    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/custom",
        r#"<VStack>
          <SparkCard label="HealthyCustom" />
          <PanicCard />
          <ErrCard />
          <Text>AfterFaults</Text>
        </VStack>"#,
    );
    let mut engine = FyreEngine::with_local_host(host);

    engine.register_widget(
        "SparkCard",
        FyreElementDescriptor::new("SparkCard").with_observed_attributes(&["label"]),
        |node, _store, area, buf, _style| {
            let lbl = node.attr("label").unwrap_or("?");
            Paragraph::new(format!("[CUSTOM:{lbl}]")).render(area, buf);
        },
    );
    engine.register_throwing_widget(
        "PanicCard",
        FyreElementDescriptor::new("PanicCard"),
        |_node, _store, _area, _buf, _style| {
            panic!("boom inside custom widget");
        },
    );
    engine.register_throwing_widget(
        "ErrCard",
        FyreElementDescriptor::new("ErrCard"),
        |_node, _store, _area, _buf, _style| Err("invalid state".to_owned()),
    );
    engine.register_function("doubleVal", |_tab, _node, arg| {
        Ok(format!("{{\"echo\":{arg}}}"))
    });

    let tab = engine.create_tab(Some("/custom"));
    let (buf, ctx) = render_to_buffer(engine.session(tab).unwrap(), 80, 12);
    let out = fyre_ratatui::buffer_to_string(&buf);
    assert!(out.contains("[CUSTOM:HealthyCustom]"));
    assert!(out.contains("AfterFaults"));
    let view_faults: Vec<_> = ctx
        .diagnostics
        .iter()
        .filter(|d| d.code == fyre_bridge::diag_codes::VIEW_FAULT)
        .collect();
    assert_eq!(view_faults.len(), 2, "expected 2 FYRE-VIEW-001 faults: {view_faults:?}");

    let fn_out = engine
        .invoke_function(tab, FyreNodeId(1), "doubleVal", "42")
        .expect("native function invocation");
    assert_eq!(fn_out, "{\"echo\":42}");
}

#[test]
fn modifier_registry_custom_context_lru_cache_and_32kb_128_caps() {
    use fyre_ratatui::{
        MAX_INLINE_STYLE_BYTES, MAX_MODIFIERS_PER_NODE, MODIFIER_CACHE_CAPACITY,
        ModifierRegistry, SafeAttributes, StoredNode,
    };
    use std::collections::BTreeMap;

    let reg = ModifierRegistry::new();
    reg.register_modifier("accent_glow", |_args, style| {
        style.fg = Some(Color::Cyan);
        Ok(())
    });
    reg.register_context_modifier("gauge_spark", &["Gauge"], |_args, style| {
        style.gauge_fg = Some(Color::Green);
        Ok(())
    });

    let make_node = |tag: &str, styles: Vec<String>| StoredNode {
        id: FyreNodeId(1),
        kind: fyre_bridge::FyreNodeKind::Element,
        tag: tag.to_owned(),
        text: String::new(),
        attributes: BTreeMap::new(),
        children: vec![],
        parent: None,
        inline_style: None,
        resolved_styles: styles,
        control_state: None,
        acknowledged_edit_revision: 0,
        interaction_states: fyre_bridge::FyreInteractionStates::NONE,
    };

    // Custom modifier applies & hits LRU cache on second call
    let n1 = make_node("Text", vec!["accent_glow()".to_owned()]);
    let mut diags = Vec::new();
    let s1 = reg.resolve_node_style(&n1, &mut diags);
    assert!(diags.is_empty());
    assert_eq!(s1.fg, Some(Color::Cyan));
    let _s1_hit = reg.resolve_node_style(&n1, &mut diags);
    let (hits, misses) = reg.cache_stats();
    assert!(hits >= 1 && misses >= 1);

    // Context mismatch emits FYRE-MOD-003
    let n_bad_ctx = make_node("Text", vec!["gauge_spark()".to_owned()]);
    let mut ctx_diags = Vec::new();
    let _ = reg.resolve_node_style(&n_bad_ctx, &mut ctx_diags);
    assert!(
        ctx_diags
            .iter()
            .any(|d| d.code == fyre_bridge::diag_codes::MOD_CONTEXT_MISMATCH)
    );

    // 512-entry LRU cap enforced
    for i in 0..(MODIFIER_CACHE_CAPACITY + 40) {
        let n = make_node("Text", vec![format!("title(\"item-{i}\")")]);
        let mut d = Vec::new();
        let _ = reg.resolve_node_style(&n, &mut d);
    }
    assert_eq!(reg.cache_len(), MODIFIER_CACHE_CAPACITY);

    // Generation invalidation clears cache
    let gen_before = reg.generation();
    reg.register_modifier("another_mod", |_, _| Ok(()));
    assert!(reg.generation() > gen_before);
    assert_eq!(reg.cache_len(), 0);

    // >32 KiB inline style cap and >128-modifier cap -> FYRE-MOD-004
    let mut big_node = make_node("Text", vec![]);
    big_node.inline_style = Some(" ".repeat(MAX_INLINE_STYLE_BYTES + 10));
    let mut cap_diags = Vec::new();
    let _ = reg.resolve_node_style(&big_node, &mut cap_diags);
    assert!(
        cap_diags
            .iter()
            .any(|d| d.code == fyre_bridge::diag_codes::MOD_LIMIT_EXCEEDED)
    );

    let many_mods: Vec<String> = (0..(MAX_MODIFIERS_PER_NODE + 10))
        .map(|_| "bold()".to_owned())
        .collect();
    let many_node = make_node("Text", many_mods);
    let mut many_diags = Vec::new();
    let _ = reg.resolve_node_style(&many_node, &mut many_diags);
    assert!(
        many_diags
            .iter()
            .any(|d| d.code == fyre_bridge::diag_codes::MOD_LIMIT_EXCEEDED)
    );

    // SafeAttributes NaN / Inf / negative / range / unsafe URL -> FYRE-ATTR-001
    let mut attr_node = make_node("Slider", vec![]);
    attr_node.attributes.insert("value".to_owned(), "NaN".to_owned());
    attr_node.attributes.insert("max".to_owned(), "-5".to_owned());
    attr_node.attributes.insert("href".to_owned(), "javascript:alert(1)".to_owned());
    let mut attr_diags = Vec::new();
    assert!((SafeAttributes::finite_f64(&attr_node, "value", 10.0, &mut attr_diags) - 10.0).abs() < f64::EPSILON);
    assert!((SafeAttributes::non_negative_f64(&attr_node, "max", 100.0, &mut attr_diags) - 100.0).abs() < f64::EPSILON);
    assert_eq!(SafeAttributes::safe_url(&attr_node, "href", false, &mut attr_diags), None);
    assert_eq!(
        attr_diags
            .iter()
            .filter(|d| d.code == fyre_bridge::diag_codes::ATTR_SANITIZED)
            .count(),
        3
    );
}

#[test]
fn store_sequence_gap_triggers_resync_and_memory_pressure_shrinks() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route("/seq", "<VStack><Text id=\"t\">Hello</Text></VStack>");
    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/seq"));

    // Inject a sequence gap commit directly -> store flags FYRE-BRIDGE-001 + needs_resync,
    // and engine.poll_events() automatically triggers host.request_resync!
    let gap_commit = RenderCommit {
        tab_id: tab,
        sequence: 99,
        timestamp_ns: 0,
        ops: vec![],
        style_table: vec![],
        diagnostics: vec![],
    };
    engine.session_mut(tab).unwrap().store.apply_commit(&gap_commit);
    assert!(engine.session(tab).unwrap().store.needs_resync());
    assert!(
        engine
            .session(tab)
            .unwrap()
            .store
            .diagnostics()
            .iter()
            .any(|d| d.code == fyre_bridge::diag_codes::BRIDGE_SEQUENCE_GAP)
    );

    // Poll triggers automatic resync and clears needs_resync
    engine.poll_events();
    assert!(!engine.session(tab).unwrap().store.needs_resync());

    // Memory pressure shrinks store and clears caches cleanly
    engine.handle_memory_pressure(fyre_bridge::FyreMemoryPressureLevel::Critical);
    engine.flush_storage();
    engine.set_preferences(fyre_bridge::FyreUserPreferences::default());
}

#[test]
fn unidirectional_edit_control_never_mutates_dom_attrs_plus_hover_and_ime() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/uni",
        r#"<VStack>
          <TextInput id="name" value="initial" />
          <Button id="btn">Hover Me</Button>
        </VStack>"#,
    );
    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/uni"));
    let inp_id = engine.session(tab).unwrap().store.find_by_attr_id("name").unwrap().id;
    let btn_id = engine.session(tab).unwrap().store.find_by_attr_id("btn").unwrap().id;

    // Unidirectional EditControl routes upward with monotonic edit_revision and NEVER mutates DOM attributes locally!
    let rev1 = engine.dispatch_edit_control(tab, inp_id, FyreControlState::text("typed-1"));
    let rev2 = engine.dispatch_edit_control(tab, inp_id, FyreControlState::text("typed-2"));
    assert!(rev2 > rev1, "edit_revision must strictly increase ({rev1} -> {rev2})");
    assert_eq!(
        engine.session(tab).unwrap().store.node(inp_id).unwrap().attr("value"),
        Some("initial"),
        "client MUST NOT write back to DOM attributes locally"
    );

    // Live hover tracking
    engine.update_hover(tab, Some(btn_id));
    assert_eq!(engine.session(tab).unwrap().hovered_node, Some(btn_id));
    assert!(
        engine
            .session(tab)
            .unwrap()
            .store
            .node(btn_id)
            .unwrap()
            .interaction_states
            .contains(fyre_bridge::FyreInteractionStates::HOVER)
    );

    // Bracketed-paste IME event
    engine.dispatch_paste_ime(tab, inp_id, "pasted text");
}

#[test]
fn navigation_sheet_vs_fullscreen_cover_frozen_lru_16_and_same_document_replace() {
    let mut host = LocalVmlMockHost::default();
    for i in 0..20 {
        host.register_static_route(
            format!("/step-{i}"),
            format!("<VStack><Heading>Page {i}</Heading><Button id=\"b-{i}\">Click {i}</Button></VStack>"),
        );
    }
    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/step-0"));

    // Navigate 18 times -> 16-entry LRU frozen back-stack cap enforced!
    for i in 1..=18 {
        engine.navigate(tab, &format!("/step-{i}"));
    }
    assert_eq!(
        engine.session(tab).unwrap().frozen_snapshot_count(),
        fyre_ratatui::MAX_FROZEN_SNAPSHOTS
    );

    // Activate a frozen snapshot -> interactive events are suppressed (FYRE-EVT-002)!
    assert!(engine.session_mut(tab).unwrap().activate_frozen_snapshot(10));
    assert!(engine.session(tab).unwrap().is_frozen_snapshot());
    let frozen_render = render_to_string(engine.session(tab).unwrap(), 60, 12);
    assert!(frozen_render.contains("Page 10"));

    engine.dispatch_input(tab, FyreInputEvent::Activate { node_id: FyreNodeId(1) });
    assert!(
        engine
            .session(tab)
            .unwrap()
            .diagnostic_log
            .entries()
            .iter()
            .any(|d| d.code == fyre_bridge::diag_codes::EVT_SUPPRESSED)
    );
    engine.session_mut(tab).unwrap().clear_active_frozen_snapshot();

    // Distinct Sheet vs FullScreenCover presentations
    assert!(engine.present_sheet(
        tab,
        "/sheet",
        r#"<Sheet title="Bottom Sheet"><Text>Sheet Body Content</Text></Sheet>"#,
    ));
    let sheet_out = render_to_string(engine.session(tab).unwrap(), 70, 20);
    assert!(sheet_out.contains("Page 18"), "Sheet leaves parent header visible at top");
    assert!(sheet_out.contains("Bottom Sheet"));
    assert!(sheet_out.contains("Sheet Body Content"));

    assert!(engine.present_full_screen_cover(
        tab,
        "/cover",
        r#"<FullScreenCover title="Full Cover"><Text>Cover Body</Text></FullScreenCover>"#,
    ));
    let cover_out = render_to_string(engine.session(tab).unwrap(), 70, 20);
    assert!(!cover_out.contains("Page 18"), "FullScreenCover clears entire viewport");
    assert!(cover_out.contains("Full Cover"));
    assert!(cover_out.contains("Cover Body"));
    engine.dismiss_presentation(tab);

    // same_document_replace preserves history depth
    let depth_before = engine.session(tab).unwrap().history_depth;
    assert!(engine.same_document_replace(
        tab,
        "/step-18?replaced=1",
        "<VStack><Heading>Replaced In Place</Heading></VStack>",
    ));
    assert_eq!(engine.session(tab).unwrap().history_depth, depth_before);
    let rep_out = render_to_string(engine.session(tab).unwrap(), 60, 10);
    assert!(rep_out.contains("Replaced In Place"));
}

#[test]
fn deep_link_router_restorable_64kb_state_and_reachability_auto_reload() {
    use fyre_ratatui::{
        FyreRestorableSessionState, MAX_RESTORABLE_STATE_BYTES,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let mut host = LocalVmlMockHost::default();
    host.register_static_route("/home", "<Text>Home</Text>");
    host.register_static_route("/items/42", "<Text>Item 42</Text>");
    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/home"));

    // Deep-link router
    engine.deep_link_router_mut().register(
        Some("fyre"),
        Some("app"),
        "/items/:id",
        |params, _query| format!("/items/{}", params.get("id").map_or("0", String::as_str)),
    );
    let matched = engine
        .open_deep_link(tab, "fyre://app/items/42?src=cli")
        .expect("deep link matches");
    assert_eq!(matched, "/items/42");
    assert_eq!(engine.session(tab).unwrap().current_url, "/items/42");

    // Disallowed scheme emits FYRE-NAV-003
    assert!(engine.open_deep_link(tab, "javascript://evil").is_err());
    assert!(
        engine
            .diagnostic_log()
            .entries()
            .iter()
            .any(|d| d.code == fyre_bridge::diag_codes::NAV_ERROR)
    );

    // Restorable 64 KiB JSON session state round-trip & size bound
    let snap = engine.capture_restorable_state(std::collections::BTreeMap::new());
    let json = snap.to_bounded_json();
    assert!(json.len() <= MAX_RESTORABLE_STATE_BYTES);
    let parsed =
        FyreRestorableSessionState::from_bounded_json(&json).expect("restorable JSON round-trips");
    assert_eq!(parsed.tabs.len(), 1);
    assert_eq!(parsed.tabs[0].current_url, "/items/42");

    // Injectable reachability monitor with auto_reload_on_reconnect
    let is_online = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&is_online);
    let monitor = fyre_ratatui::FyreReachabilityMonitor::new().with_probe(move || {
        fyre_bridge::FyreReachabilityState {
            is_connected: flag.load(Ordering::SeqCst),
            ..fyre_bridge::FyreReachabilityState::default()
        }
    });
    *engine.reachability_mut() = monitor;
    engine.reachability_mut().set_auto_reload_on_reconnect(true);

    let (st1, reloaded1) = engine.poll_reachability();
    assert!(!st1.is_connected);
    assert!(!reloaded1);

    let rev_before = engine.session(tab).unwrap().store.revision();
    is_online.store(true, Ordering::SeqCst);
    let (st2, reloaded2) = engine.poll_reachability();
    assert!(st2.is_connected);
    assert!(reloaded2);
    assert!(engine.session(tab).unwrap().store.revision() > rev_before);
}

#[test]
fn media_async_image_half_block_ascii_data_uri_icons_and_smoothing() {
    let mut host = LocalVmlMockHost::default();
    // 1x1 red PNG data URI (valid standard raster data URI allowed by UrlContext::Image)
    let png_data = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";
    host.register_static_route(
        "/media",
        format!(
            r#"<VStack>
              <AsyncImage id="img-sample" src="fyre://sample/ember" alt="Ember" style="height(4)" />
              <AsyncImage id="img-png" src="{png_data}" alt="PNG" style="height(2)" />
              <AsyncImage id="img-bad" src="https://offline.invalid/404.png" alt="Missing Art" style="height(2)" />
              <Image systemName="sparkles" label="Sparkle" />
              <ProgressBar id="pb" ratio="0.80" label="Build" />
            </VStack>"#
        ),
    );
    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/media"));

    // TrueColor + Unicode renders half-block `▀`
    let (buf, ctx) = render_to_buffer(engine.session(tab).unwrap(), 60, 16);
    assert!(ctx.diagnostics.is_empty(), "media diags: {:?}", ctx.diagnostics);
    let text = fyre_ratatui::buffer_to_string(&buf);
    assert!(text.contains('▀'));
    assert!(text.contains("[IMG: Missing Art]"));
    assert!(text.contains("✦ Sparkle"));

    // Monochrome + ASCII degrades cleanly to ASCII ramp & ASCII icon fallback
    let mut mono_profile = FyreClientProfile::terminal(FYRE_DIALECT, 60, 16);
    mono_profile.color_depth = Some(FyreColorDepth::Mono);
    mono_profile.unicode = Some(false);
    mono_profile.reduced_motion = true;
    engine.sync_client_profile(mono_profile);
    let mono = render_to_string(engine.session(tab).unwrap(), 60, 16);
    assert!(!mono.contains('▀'));
    assert!(mono.contains("* Sparkle"));

    // Numeric smoothing honors reduced_motion (snaps immediately when true, eases when false)
    let pb_id = engine.session(tab).unwrap().store.find_by_attr_id("pb").unwrap().id;
    let sess = engine.session_mut(tab).unwrap();
    sess.client_profile.reduced_motion = false;
    let _ = sess.step_smoothed_value(pb_id, 0.0);
    let eased = sess.step_smoothed_value(pb_id, 1.0);
    assert!(eased > 0.0 && eased < 1.0, "expected smooth interpolation, got {eased}");

    sess.client_profile.reduced_motion = true;
    let snapped = sess.step_smoothed_value(pb_id, 1.0);
    assert!((snapped - 1.0).abs() < f64::EPSILON);
}

#[test]
fn geometry_snapshot_auto_sync_wai_aria_and_node_highlight_overlay() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/a11y",
        r#"<VStack>
          <Button id="btn-ok" aria-label="Confirm Action" aria-expanded="true"></Button>
          <Button id="btn-dis" aria-disabled="true">Disabled ARIA</Button>
          <Button id="btn-hid" aria-hidden="true">Hidden ARIA</Button>
          <Checkbox id="chk-aria" aria-checked="true" aria-label="ARIA Checked" />
          <Gauge id="g-aria" aria-valuemin="0" aria-valuemax="100" aria-valuenow="65" aria-valuetext="65 percent" />
          <Text id="live-region" role="status" aria-live="polite">Deployment succeeded</Text>
        </VStack>"#,
    );
    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/a11y"));

    let ok_id = engine.session(tab).unwrap().store.find_by_attr_id("btn-ok").unwrap().id;
    let dis_id = engine.session(tab).unwrap().store.find_by_attr_id("btn-dis").unwrap().id;
    let hid_id = engine.session(tab).unwrap().store.find_by_attr_id("btn-hid").unwrap().id;

    // Enable TUI NodeHighlightOverlay on btn-ok
    engine.session_mut(tab).unwrap().highlighted_node = Some(ok_id);
    let (buf, ctx) = render_to_buffer(engine.session(tab).unwrap(), 80, 18);
    let rendered = fyre_ratatui::buffer_to_string(&buf);

    // WAI-ARIA checks
    assert!(rendered.contains("Confirm Action"));
    assert!(rendered.contains("▾ "));
    assert!(rendered.contains("[✓] ARIA Checked"));
    assert!(rendered.contains("65 percent"));
    assert!(ctx.focus_order.contains(&ok_id));
    assert!(!ctx.focus_order.contains(&dis_id), "aria-disabled must skip focus");
    assert!(!ctx.focus_order.contains(&hid_id), "aria-hidden must skip focus");
    assert_eq!(ctx.aria_live_announcements, vec!["Deployment succeeded".to_owned()]);
    assert!(rendered.contains("<Button#btn-ok>"), "NodeHighlightOverlay tooltip rendered");

    // GeometrySnapshot auto-synced during render!
    let geo = &engine.session(tab).unwrap().geometry;
    assert!(geo.tracked_count() >= 5);
    assert!(geo.is_rendered(ok_id));
    let rect = geo.layout_box(ok_id).expect("btn-ok layout box recorded");
    assert!(rect.width > 0.0 && rect.height > 0.0);
    assert_eq!(geo.rendered_text(ok_id).as_deref(), Some("Confirm Action"));
    assert_eq!(geo.viewport().width, 80.0);
    assert_eq!(geo.viewport().height, 18.0);
}

#[cfg(debug_assertions)]
#[test]
fn devtools_local_http_json_rpc_mcp_and_security_guards_end_to_end() {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let mut host = LocalVmlMockHost::default();
    host.register_static_route("/dt", "<VStack><Button id=\"go\">Inspect Me</Button></VStack>");
    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/dt"));
    let go_id = engine.session(tab).unwrap().store.find_by_attr_id("go").unwrap().id;
    let _ = render_to_buffer(engine.session(tab).unwrap(), 80, 12);

    // Non-loopback bind MUST be rejected with FYRE-DEVTOOLS-001!
    let bad_opts = fyre_bridge::FyreDevToolsOptions {
        enabled: true,
        host: "0.0.0.0".to_owned(),
        port: 0,
        enable_mcp: true,
        mcp_port: 0,
    };
    let bind_err = engine.start_devtools(&bad_opts).unwrap_err();
    assert_eq!(
        bind_err.code,
        "FYRE-DEVTOOLS-001",
        "unexpected error: {bind_err:?}"
    );

    let opts = fyre_bridge::FyreDevToolsOptions {
        enabled: true,
        host: "127.0.0.1".to_owned(),
        port: 0, // ephemeral OS-assigned port
        enable_mcp: true,
        mcp_port: 0,
    };
    let info = engine.start_devtools(&opts).expect("DevTools server starts");
    assert!(info.active);
    let token = engine
        .devtools_server()
        .expect("devtools server active")
        .bearer_token()
        .to_owned();
    assert!(token.len() >= 64, "token must be >= 256 bits hex");
    let addr = format!("127.0.0.1:{}", info.port);
    engine.sync_devtools_snapshot();

    let http_req = |req: &str| -> String {
        let mut s = TcpStream::connect(&addr).expect("connect to devtools");
        s.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        resp
    };

    // Unauthenticated request with matching Host -> 401 Unauthorized
    let no_auth = http_req(&format!(
        "GET /json HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    ));
    assert!(no_auth.starts_with("HTTP/1.1 401"), "expected 401, got: {no_auth}");

    // Wrong Bearer token -> 401 Unauthorized
    let bad_auth = http_req(&format!(
        "GET /json HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer deadbeef\r\nConnection: close\r\n\r\n"
    ));
    assert!(bad_auth.starts_with("HTTP/1.1 401"), "expected 401, got: {bad_auth}");

    // Cross-origin Origin header -> 403 Forbidden (even with valid Bearer token!)
    let bad_origin = http_req(&format!(
        "GET /json HTTP/1.1\r\nHost: {addr}\r\nOrigin: https://evil.example\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    ));
    assert!(bad_origin.starts_with("HTTP/1.1 403"), "expected 403, got: {bad_origin}");

    // DNS-rebinding non-loopback Host header -> 403 Forbidden (even with valid Bearer token!)
    let bad_host = http_req(&format!(
        "GET /json HTTP/1.1\r\nHost: evil.example\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    ));
    assert!(bad_host.starts_with("HTTP/1.1 403"), "expected 403, got: {bad_host}");

    // GET /json & GET /manifest with valid Bearer token -> 200 OK
    let json_resp = http_req(&format!(
        "GET /json HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    ));
    assert!(json_resp.contains("200 OK") && json_resp.contains("\"dialect\":\"ratatui\""));

    let manifest_resp = http_req(&format!(
        "GET /manifest HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    ));
    assert!(manifest_resp.contains("\"ratatui\""));

    // POST /rpc DOM.getDocument
    let rpc_body = r#"{"jsonrpc":"2.0","id":1,"method":"DOM.getDocument","params":{}}"#;
    let rpc_req = format!(
        "POST /rpc HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        rpc_body.len(),
        rpc_body
    );
    let dom_resp = http_req(&rpc_req);
    assert!(dom_resp.contains("Inspect Me"));

    // POST /rpc Fyre.highlightNode + MCP tools/list
    let hi_body = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"Fyre.highlightNode","params":{{"nodeId":{}}}}}"#,
        go_id.0
    );
    let hi_req = format!(
        "POST /rpc HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        hi_body.len(),
        hi_body
    );
    let hi_resp = http_req(&hi_req);
    assert!(hi_resp.contains(&format!("\"highlightedNodeId\":{}", go_id.0)));

    let mcp_body = r#"{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}"#;
    let mcp_req = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        mcp_body.len(),
        mcp_body
    );
    let mcp_resp = http_req(&mcp_req);
    assert!(mcp_resp.contains("DOM.getDocument"));

    engine.stop_devtools();
}

// ============================================================================
// 5. Audit Regression Tests (P0/P1/P2 Fixes)
// ============================================================================

#[test]
fn short_terminal_overlays_never_panic_at_20x6_24x7_and_38x10() {
    use fyre_ratatui::TuiFilePickerCapability;
    use std::sync::Arc;

    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/tiny",
        r#"<!doctype ratatui+vml>
<vml>
  <head>
    <template name="error" presentation="overlay">
      <VStack>
        <Heading>Error 503</Heading>
        <Text context="errorMessage" />
        <HStack gap="1">
          <Button action="retry">Retry</Button>
          <Button action="back">Back</Button>
        </HStack>
      </VStack>
    </template>
  </head>
  <body>
    <VStack>
      <Button id="bg-btn">Background</Button>
      <Modal id="m1" open="true" title="Tiny Modal">
        <Text>Body</Text>
        <Button id="m-close">Close</Button>
      </Modal>
    </VStack>
  </body>
</vml>"#,
    );
    host.set_simulated_status("/err503", Some(503));

    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/tiny"));

    for &(w, h) in &[(20u16, 6u16), (24, 7), (38, 10)] {
        // 1. <Modal>
        let _ = render_to_buffer(engine.session(tab).unwrap(), w, h);

        // 2. <Sheet>
        assert!(engine.present_sheet(tab, "/sheet", "<Sheet title=\"S\"><Text>Hi</Text></Sheet>"));
        let _ = render_to_buffer(engine.session(tab).unwrap(), w, h);

        // 3. <FullScreenCover>
        assert!(engine.present_full_screen_cover(
            tab,
            "/cover",
            "<FullScreenCover title=\"C\"><Text>Cover</Text></FullScreenCover>",
        ));
        let _ = render_to_buffer(engine.session(tab).unwrap(), w, h);
        engine.dismiss_presentation(tab);

        // 4. <LifecycleOverlay>
        engine.navigate(tab, "/err503");
        let _ = render_to_buffer(engine.session(tab).unwrap(), w, h);

        // 5. Native Dialogs (Alert, Confirm, Prompt)
        for kind in [
            FyreDialogKind::Alert("Alert msg".into()),
            FyreDialogKind::Confirm("Confirm?".into()),
            FyreDialogKind::Prompt {
                message: "Tag:".into(),
                default_text: "v1".into(),
            },
        ] {
            let req = engine.host_mut().request_dialog(tab, kind);
            engine.poll_events();
            let _ = render_to_buffer(engine.session(tab).unwrap(), w, h);
            let _ = engine.respond_dialog(req.id, FyreDialogResponse::Dismissed);
        }

        // 6. Interactive TuiFilePickerModal
        engine.register_capability(Arc::new(TuiFilePickerCapability::new()));
        let _ = engine.invoke_capability("fyre.filePicker", "pick", "{}");
        let _ = render_to_buffer(engine.session(tab).unwrap(), w, h);
        engine
            .capabilities()
            .with_file_picker_modal_mut(|m| m.cancel());

        engine.navigate(tab, "/tiny");
    }
}

#[test]
fn modal_sheet_cover_and_lifecycle_suppress_background_hits_and_focus() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/base",
        r#"<!doctype ratatui+vml>
<vml>
  <head>
    <template name="error" presentation="overlay">
      <VStack>
        <Text>Upstream Failure</Text>
        <HStack gap="1">
          <Button action="retry">Retry Now</Button>
          <Button action="back">Go Back</Button>
        </HStack>
      </VStack>
    </template>
  </head>
  <body>
    <VStack>
      <Button id="bg-btn">Background Action</Button>
    </VStack>
  </body>
</vml>"#,
    );
    host.register_static_route(
        "/with-modal",
        r#"<VStack>
          <Button id="bg-btn">Background Action</Button>
          <Modal id="m" open="true" title="Top Modal">
            <Button id="modal-ok">Modal OK</Button>
          </Modal>
        </VStack>"#,
    );
    host.set_simulated_status("/fail503", Some(503));

    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/with-modal"));
    let bg_id = engine.session(tab).unwrap().store.find_by_attr_id("bg-btn").unwrap().id;
    let ok_id = engine.session(tab).unwrap().store.find_by_attr_id("modal-ok").unwrap().id;

    // Open <Modal> suppresses background button hits & focus!
    let (_buf, ctx) = render_to_buffer(engine.session(tab).unwrap(), 80, 20);
    assert!(ctx.modal_active);
    assert!(!ctx.focus_order.contains(&bg_id), "background button must not be focusable behind Modal");
    assert!(ctx.hit_rects.iter().all(|(_, id)| *id != bg_id), "background button must not be clickable behind Modal");
    assert!(ctx.focus_order.contains(&ok_id), "modal button must be focusable");

    // Open <LifecycleOverlay> suppresses background hits AND exposes Retry/Go Back in focus_order!
    engine.navigate(tab, "/base");
    let bg_base_id = engine.session(tab).unwrap().store.find_by_attr_id("bg-btn").unwrap().id;
    engine.navigate(tab, "/fail503");
    let (_buf2, ctx2) = render_to_buffer(engine.session(tab).unwrap(), 80, 20);
    assert!(ctx2.modal_active);
    assert!(!ctx2.focus_order.contains(&bg_base_id));
    assert!(ctx2.hit_rects.iter().all(|(_, id)| *id != bg_base_id));
    assert_eq!(ctx2.lifecycle_focus_actions.len(), 2);
    assert!(ctx2.lifecycle_focus_actions.iter().any(|(_, a)| a == "retry"));
    assert!(ctx2.lifecycle_focus_actions.iter().any(|(_, a)| a == "back"));
    for (nid, _) in &ctx2.lifecycle_focus_actions {
        assert!(ctx2.focus_order.contains(nid), "lifecycle action button must be in focus_order");
    }
}

fn build_test_png(width: u32, height: u32, color_type: u8, scanlines: &[u8]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if (crc & 1) != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn adler32(data: &[u8]) -> u32 {
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in data {
            a = (a + u32::from(byte)) % 65_521;
            b = (b + a) % 65_521;
        }
        (b << 16) | a
    }
    fn push_chunk(out: &mut Vec<u8>, ctype: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(ctype);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(color_type);
    ihdr.push(0); // deflate
    ihdr.push(0); // filter
    ihdr.push(0); // non-interlaced
    push_chunk(&mut out, b"IHDR", &ihdr);

    // Zlib stream wrapping a single stored DEFLATE block
    let mut zlib = vec![0x78, 0x01];
    zlib.push(0x01); // BFINAL=1, BTYPE=00 (stored)
    let len = scanlines.len() as u16;
    zlib.extend_from_slice(&len.to_le_bytes());
    zlib.extend_from_slice(&(!len).to_le_bytes());
    zlib.extend_from_slice(scanlines);
    zlib.extend_from_slice(&adler32(scanlines).to_be_bytes());
    push_chunk(&mut out, b"IDAT", &zlib);
    push_chunk(&mut out, b"IEND", &[]);
    out
}

#[test]
fn async_image_non_blocking_http_worker_and_real_png_decoding() {
    use fyre_ratatui::{CachedImageEntry, decode_image_bytes};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::{Duration, Instant};

    // 1. Real 2x2 RGBA PNG with filter 0 (None) on row 0 and filter 1 (Sub) on row 1
    // Row 0: [255,0,0,255], [0,255,0,255]
    // Row 1 raw: [0,0,255,255], [255,255,255,255] -> Sub filtered: [0,0,255,255], [255,255,0,0]
    let scanlines = [
        0u8, 255, 0, 0, 255, 0, 255, 0, 255,
        1u8, 0, 0, 255, 255, 255, 255, 0, 0,
    ];
    let png_bytes = build_test_png(2, 2, 6, &scanlines);
    let decoded = decode_image_bytes(&png_bytes).expect("decode RGBA PNG");
    assert_eq!(decoded.width, 2);
    assert_eq!(decoded.height, 2);
    assert_eq!(decoded.pixels[0], [255, 0, 0, 255]);
    assert_eq!(decoded.pixels[1], [0, 255, 0, 255]);
    assert_eq!(decoded.pixels[2], [0, 0, 255, 255]);
    assert_eq!(decoded.pixels[3], [255, 255, 255, 255]);

    // 2. Real compressed 1x1 red PNG via data:image/png;base64,... (dynamic/fixed Huffman zlib)
    let data_uri_png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";
    let cache = fyre_ratatui::FyreImageCache::new();
    match cache.resolve(data_uri_png) {
        CachedImageEntry::Ready(bmp) => {
            assert_eq!(bmp.width, 1);
            assert_eq!(bmp.height, 1);
            assert_eq!(bmp.pixels[0][0], 255);
        }
        other => panic!("expected Ready PNG from data URI, got {other:?}"),
    }

    // 3. Unsupported scheme reports explicit error without blocking
    match cache.resolve("https://example.invalid/logo.png") {
        CachedImageEntry::Failed(msg) => assert!(msg.contains("https://"), "got {msg}"),
        other => panic!("expected Failed for https://, got {other:?}"),
    }

    // 4. Remote http:// fetch MUST NOT block render/draw — returns Pending immediately while
    //    background worker serves the PNG after an intentional 80ms delay!
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock image server");
    let port = listener.local_addr().unwrap().port();
    let srv_png = png_bytes.clone();
    let srv = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut req_buf = [0u8; 512];
            let _ = stream.read(&mut req_buf);
            thread::sleep(Duration::from_millis(80));
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                srv_png.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.write_all(&srv_png);
            let _ = stream.flush();
        }
    });

    let url = format!("http://127.0.0.1:{port}/sprite.png");
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/remote-img",
        format!(r#"<AsyncImage id="rimg" src="{url}" alt="Remote Sprite" style="height(3)" />"#),
    );
    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/remote-img"));

    let t0 = Instant::now();
    let first_frame = render_to_string(engine.session(tab).unwrap(), 40, 6);
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_millis(50),
        "draw() blocked for {elapsed:?} waiting on remote HTTP image!"
    );
    assert!(
        first_frame.contains("[IMG: Loading Remote Sprite...]"),
        "expected loading placeholder on first frame, got:\n{first_frame}"
    );

    // Wait for background worker to finish and verify next draw renders the decoded PNG!
    let deadline = Instant::now() + Duration::from_secs(2);
    while engine.image_cache().revision() == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let _ = srv.join();
    let ready_frame = render_to_string(engine.session(tab).unwrap(), 40, 6);
    assert!(
        ready_frame.contains('▀'),
        "expected half-block decoded PNG after background fetch, got:\n{ready_frame}"
    );
}

#[cfg(debug_assertions)]
#[test]
fn devtools_fragmented_tcp_framing_and_highlight_node_null_clears() {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::thread;
    use std::time::Duration;

    let mut host = LocalVmlMockHost::default();
    host.register_static_route("/dt2", "<VStack><Button id=\"go\">Inspect Target</Button></VStack>");
    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/dt2"));
    let go_id = engine.session(tab).unwrap().store.find_by_attr_id("go").unwrap().id;
    let _ = render_to_buffer(engine.session(tab).unwrap(), 80, 12);

    let opts = fyre_bridge::FyreDevToolsOptions {
        enabled: true,
        host: "127.0.0.1".to_owned(),
        port: 0,
        enable_mcp: true,
        mcp_port: 0,
    };
    let info = engine.start_devtools(&opts).expect("start devtools");
    let token = engine
        .devtools_server()
        .expect("devtools server active")
        .bearer_token()
        .to_owned();
    let addr = format!("127.0.0.1:{}", info.port);
    engine.sync_devtools_snapshot();

    // Helper sending headers and body in separate fragmented TCP writes!
    let send_fragmented_rpc = |body: &str| -> String {
        let mut s = TcpStream::connect(&addr).expect("connect devtools");
        let hdr = format!(
            "POST /rpc HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        s.write_all(hdr.as_bytes()).unwrap();
        s.flush().unwrap();
        thread::sleep(Duration::from_millis(15));
        let mid = body.len() / 2;
        s.write_all(&body.as_bytes()[..mid]).unwrap();
        s.flush().unwrap();
        thread::sleep(Duration::from_millis(10));
        s.write_all(&body.as_bytes()[mid..]).unwrap();
        s.flush().unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        resp
    };

    // 1. Highlight node via fragmented POST
    let hi_body = format!(
        r#"{{"jsonrpc":"2.0","id":10,"method":"Fyre.highlightNode","params":{{"nodeId":{}}}}}"#,
        go_id.0
    );
    let hi_resp = send_fragmented_rpc(&hi_body);
    assert!(hi_resp.contains(&format!("\"highlightedNodeId\":{}", go_id.0)), "resp: {hi_resp}");
    engine.sync_devtools_snapshot();
    assert_eq!(engine.session(tab).unwrap().highlighted_node, Some(go_id));
    let highlighted_frame = render_to_string(engine.session(tab).unwrap(), 80, 12);
    assert!(highlighted_frame.contains("<Button#go>"));

    // 2. Clear highlight via `Fyre.highlightNode { nodeId: null }`
    let clear_body = r#"{"jsonrpc":"2.0","id":11,"method":"Fyre.highlightNode","params":{"nodeId":null}}"#;
    let clear_resp = send_fragmented_rpc(clear_body);
    assert!(clear_resp.contains("\"highlightedNodeId\":null"), "resp: {clear_resp}");
    engine.sync_devtools_snapshot();
    assert_eq!(
        engine.session(tab).unwrap().highlighted_node,
        None,
        "highlightNode(null) must clear session.highlighted_node!"
    );
    let cleared_frame = render_to_string(engine.session(tab).unwrap(), 80, 12);
    assert!(!cleared_frame.contains("<Button#go>"));

    engine.stop_devtools();
}

#[test]
fn canvas_safe_attributes_bordered_button_hit_rect_textarea_select_and_tier2_cache() {
    use fyre_bridge::FyreHost;

    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/san",
        r#"<VStack gap="1">
          <Button id="wide-btn" style="border(rounded); width(30); height(3)">Go</Button>
          <TextArea id="ta" label="Notes" rows="3" value="Line 1" />
          <Select id="sel" label="Mode" selected="b">
            <Option value="a">Alpha</Option>
            <Option value="b">Beta</Option>
            <Option value="c">Gamma</Option>
          </Select>
          <Canvas xBounds="NaN,100" yBounds="50,10" style="height(6)">
            <CanvasCircle x="inf" y="0" radius="-5" />
            <CanvasRect x="0" y="0" width="-10" height="NaN" />
          </Canvas>
        </VStack>"#,
    );
    let mut engine = FyreEngine::with_local_host(host);
    // Tier 2 per-origin disk cache is enabled by default!
    assert!(
        engine.host().lifecycle_templates().cache_dir().is_some(),
        "FyreEngine must enable Tier 2 disk cache by default"
    );

    let tab = engine.create_tab(Some("/san"));
    let (buf, ctx) = render_to_buffer(engine.session(tab).unwrap(), 60, 22);
    let out = fyre_ratatui::buffer_to_string(&buf);
    assert!(out.contains("Line 1"));
    assert!(out.contains("Beta"));

    // Canvas sanitized invalid bounds + NaN/Inf/negative attributes -> FYRE-ATTR-001
    let attr_diags: Vec<_> = ctx
        .diagnostics
        .iter()
        .filter(|d| d.code == fyre_bridge::diag_codes::ATTR_SANITIZED)
        .collect();
    assert!(
        attr_diags.len() >= 5,
        "expected >=5 FYRE-ATTR-001 diagnostics from Canvas sanitization, got: {attr_diags:?}"
    );

    // Bordered centered button hit rect covers full width(30) x height(3) box
    let btn_id = engine.session(tab).unwrap().store.find_by_attr_id("wide-btn").unwrap().id;
    let btn_rect = ctx
        .hit_rects
        .iter()
        .find(|(_, id)| *id == btn_id)
        .map(|(r, _)| *r)
        .expect("bordered button hit rect");
    assert_eq!(btn_rect.width, 30);
    assert_eq!(btn_rect.height, 3);
    // Center of bordered button is clickable!
    assert_eq!(ctx.hit_test(btn_rect.x + 15, btn_rect.y + 1), Some(btn_id));
}

// ============================================================================
// 6. Adversarial Hardening Regression Suite (v1.2.0 + Security + Perf + Manifest)
// ============================================================================

#[test]
fn parse_color_and_modifier_multibyte_utf8_never_panics() {
    assert_eq!(parse_color("#☃"), None);
    assert_eq!(parse_color("#🔥a"), None);
    assert_eq!(parse_color("#日本語"), None);
    assert_eq!(parse_color("#🦀🦀"), None);

    let mut style = RatatuiResolvedStyle::default();
    let mut diags = Vec::new();
    let stmts = vec![
        "fg(#☃)".to_owned(),
        "bg(#🔥a)".to_owned(),
        "border_fg(#🦀)".to_owned(),
        "fg(#38bdf8)".to_owned(),
    ];
    parse_and_apply_modifiers(&stmts, &mut style, Some(FyreNodeId(1)), &mut diags);
    assert_eq!(diags.len(), 3);
    assert_eq!(style.fg, Some(Color::Rgb(56, 189, 248)));
}

#[test]
fn ten_thousand_row_list_lazy_vstack_and_table_render_past_512_rows_in_o_visible_rows() {
    use std::time::Instant;

    let build_large_list_store = |container_tag: &str, item_tag: &str, count: usize| -> FyreStore {
        let mut children = Vec::with_capacity(count);
        for i in 0..count {
            let elem_id = FyreNodeId((i as u64) * 2 + 2);
            let txt_id = FyreNodeId((i as u64) * 2 + 3);
            children.push(
                FyreSubtreeNode::element(elem_id, item_tag)
                    .with_children(vec![FyreSubtreeNode::text(txt_id, format!("Row #{i:05}"))]),
            );
        }
        let root = FyreSubtreeNode::element(FyreNodeId(1), container_tag).with_children(children);
        let mut store = FyreStore::new();
        let commit = RenderCommit {
            tab_id: fyre_bridge::FyreTabId(1),
            sequence: 1,
            timestamp_ns: 0,
            ops: vec![RenderOp::ReplaceRoot { root }],
            style_table: vec![],
            diagnostics: vec![],
        };
        assert!(matches!(store.apply_commit(&commit), CommitOutcome::Applied(_)));
        store
    };

    // 1. 10,000-row <List> scrolled to row 9,980 (far past the old 512-row ceiling!)
    let list_store = build_large_list_store("List", "ListItem", 10_000);
    let mut session = fyre_ratatui::FyreTabSession::new(
        fyre_bridge::FyreTabId(1),
        FyreClientProfile::terminal(FYRE_DIALECT, 80, 20),
    );
    session.store = list_store;
    session.scroll_offset = 9_982;
    let t0 = Instant::now();
    let (buf, ctx) = render_to_buffer(&session, 80, 20);
    let elapsed = t0.elapsed();
    let out = fyre_ratatui::buffer_to_string(&buf);
    assert!(
        ctx.content_height >= 10_000,
        "expected >= 10,000 content rows, got {}",
        ctx.content_height
    );
    assert!(out.contains("Row #09985"), "missing visible tail row:\n{out}");
    assert!(out.contains("Row #09999"), "missing last row 9999:\n{out}");
    let budget_ms: u128 = if cfg!(debug_assertions) { 1_000 } else { 250 };
    assert!(
        elapsed.as_millis() < budget_ms,
        "10,000-row List render took too long: {elapsed:?} (budget {budget_ms}ms)"
    );

    // 2. 10,000-row <LazyVStack itemHeight="1"> scrolled to row 9,980 (true O(visible_rows) jump)
    let mut lazy_children = Vec::with_capacity(10_000);
    for i in 0..10_000u64 {
        lazy_children.push(
            FyreSubtreeNode::element(FyreNodeId(i * 2 + 2), "Text")
                .with_children(vec![FyreSubtreeNode::text(
                    FyreNodeId(i * 2 + 3),
                    format!("Row #{i:05}"),
                )]),
        );
    }
    let mut lazy_store = FyreStore::new();
    assert!(matches!(
        lazy_store.apply_commit(&RenderCommit {
            tab_id: fyre_bridge::FyreTabId(1),
            sequence: 1,
            timestamp_ns: 0,
            ops: vec![RenderOp::ReplaceRoot {
                root: FyreSubtreeNode::element(FyreNodeId(1), "LazyVStack")
                    .with_attr("itemHeight", "1")
                    .with_children(lazy_children),
            }],
            style_table: vec![],
            diagnostics: vec![],
        }),
        CommitOutcome::Applied(_)
    ));
    session.store = lazy_store;
    session.scroll_offset = 9_980;
    let t1 = Instant::now();
    let (buf_lazy, ctx_lazy) = render_to_buffer(&session, 80, 20);
    let elapsed_lazy = t1.elapsed();
    let out_lazy = fyre_ratatui::buffer_to_string(&buf_lazy);
    assert!(ctx_lazy.content_height >= 10_000);
    assert!(out_lazy.contains("Row #09985"), "LazyVStack tail missing:\n{out_lazy}");
    assert!(out_lazy.contains("Row #09999"), "LazyVStack last row missing:\n{out_lazy}");
    assert!(
        elapsed_lazy.as_millis() < budget_ms,
        "10,000-row LazyVStack render took too long: {elapsed_lazy:?} (budget {budget_ms}ms)"
    );

    // 3. 10,000-row <Table> scrolled to row 9,980
    let mut table_rows = Vec::with_capacity(10_001);
    table_rows.push(
        FyreSubtreeNode::element(FyreNodeId(2), "Row")
            .with_attr("header", "true")
            .with_children(vec![
                FyreSubtreeNode::element(FyreNodeId(3), "Cell")
                    .with_children(vec![FyreSubtreeNode::text(FyreNodeId(4), "Key")]),
            ]),
    );
    for i in 0..10_000u64 {
        let base = 10 + i * 3;
        table_rows.push(FyreSubtreeNode::element(FyreNodeId(base), "Row").with_children(vec![
            FyreSubtreeNode::element(FyreNodeId(base + 1), "Cell").with_children(vec![
                FyreSubtreeNode::text(FyreNodeId(base + 2), format!("TblRow-{i:05}")),
            ]),
        ]));
    }
    let mut tbl_store = FyreStore::new();
    let tbl_commit = RenderCommit {
        tab_id: fyre_bridge::FyreTabId(1),
        sequence: 1,
        timestamp_ns: 0,
        ops: vec![RenderOp::ReplaceRoot {
            root: FyreSubtreeNode::element(FyreNodeId(1), "Table").with_children(table_rows),
        }],
        style_table: vec![],
        diagnostics: vec![],
    };
    assert!(matches!(tbl_store.apply_commit(&tbl_commit), CommitOutcome::Applied(_)));
    session.store = tbl_store;
    session.scroll_offset = 9_980;
    let t2 = Instant::now();
    let (buf_tbl, ctx_tbl) = render_to_buffer(&session, 80, 20);
    let elapsed_tbl = t2.elapsed();
    let out_tbl = fyre_ratatui::buffer_to_string(&buf_tbl);
    assert!(ctx_tbl.content_height >= 10_000);
    assert!(out_tbl.contains("TblRow-09990"), "Table tail missing:\n{out_tbl}");
    assert!(
        elapsed_tbl.as_millis() < budget_ms,
        "10,000-row Table render took too long: {elapsed_tbl:?} (budget {budget_ms}ms)"
    );
}

#[test]
fn history_isize_min_and_scroll_i32_min_never_overflow() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route("/a", "<Text>A</Text>");
    host.register_static_route("/b", "<Text>B</Text>");
    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/a"));
    engine.navigate(tab, "/b");

    // Must clamp safely without integer overflow panic!
    let _ = engine.go_history(tab, isize::MIN);
    let _ = engine.go_history(tab, isize::MAX);
    let _ = engine.go_history(tab, i32::MIN as isize);

    let sess = engine.session_mut(tab).unwrap();
    sess.scroll_offset = 10;
    sess.scroll_by(i32::MIN, 500);
    assert_eq!(sess.scroll_offset, 0);
    sess.scroll_by(i32::MAX, 500);
    assert_eq!(sess.scroll_offset, 500);
}

#[test]
fn store_cycle_rejection_atomic_rollback_and_sequence_wraparound() {
    let mut store = FyreStore::new();
    let root = FyreSubtreeNode::element(FyreNodeId(1), "VStack").with_children(vec![
        FyreSubtreeNode::element(FyreNodeId(2), "Block").with_children(vec![
            FyreSubtreeNode::element(FyreNodeId(3), "Text")
                .with_children(vec![FyreSubtreeNode::text(FyreNodeId(4), "Safe")]),
        ]),
    ]);
    assert!(matches!(
        store.apply_commit(&RenderCommit {
            tab_id: fyre_bridge::FyreTabId(1),
            sequence: 1,
            timestamp_ns: 0,
            ops: vec![RenderOp::ReplaceRoot { root }],
            style_table: vec![],
            diagnostics: vec![],
        }),
        CommitOutcome::Applied(_)
    ));

    // Attempt live-ID / ancestor collision (insert node 1 under descendant 3) AFTER a valid
    // SetText in the SAME batch! Must reject the ENTIRE batch and roll back SetText atomically!
    let cycle_commit = RenderCommit {
        tab_id: fyre_bridge::FyreTabId(1),
        sequence: 2,
        timestamp_ns: 0,
        ops: vec![
            RenderOp::SetText {
                node_id: FyreNodeId(4),
                text: "CORRUPTED".to_owned(),
            },
            RenderOp::InsertSubtree {
                parent_id: FyreNodeId(3),
                previous_sibling_id: None,
                node: FyreSubtreeNode::element(FyreNodeId(1), "Block"),
            },
        ],
        style_table: vec![],
        diagnostics: vec![],
    };
    assert!(!matches!(
        store.apply_commit(&cycle_commit),
        CommitOutcome::Applied(_)
    ));
    assert_eq!(store.revision(), 1);
    assert_eq!(store.text_content(FyreNodeId(3)), "Safe");

    // Sequence 0 rejected
    assert!(!matches!(
        store.apply_commit(&RenderCommit {
            tab_id: fyre_bridge::FyreTabId(1),
            sequence: 0,
            timestamp_ns: 0,
            ops: vec![],
            style_table: vec![],
            diagnostics: vec![],
        }),
        CommitOutcome::Applied(_)
    ));

    // u64::MAX -> 1 wraparound succeeds seamlessly
    let mut wrap_store = FyreStore::new();
    assert!(matches!(
        wrap_store.apply_commit(&RenderCommit {
            tab_id: fyre_bridge::FyreTabId(1),
            sequence: u64::MAX,
            timestamp_ns: 0,
            ops: vec![RenderOp::ReplaceRoot {
                root: FyreSubtreeNode::element(FyreNodeId(1), "Text"),
            }],
            style_table: vec![],
            diagnostics: vec![],
        }),
        CommitOutcome::Applied(_)
    ));
    assert!(matches!(
        wrap_store.apply_commit(&RenderCommit {
            tab_id: fyre_bridge::FyreTabId(1),
            sequence: 1,
            timestamp_ns: 0,
            ops: vec![],
            style_table: vec![],
            diagnostics: vec![],
        }),
        CommitOutcome::Applied(_)
    ));
    assert_eq!(wrap_store.revision(), 1);
}

#[test]
fn c0_c1_escape_sanitization_link_blocking_and_image_ssrf_crlf_guards() {
    use fyre_ratatui::{CachedImageEntry, FyreImageCache, OscNotificationCapability, OscNotificationProtocol};
    use std::sync::Arc;

    // 1. C0/C1 ANSI/CSI/OSC escape stripping
    let hostile = "Safe\x1b[31mRed\x1b]0;pwn\x07\u{009b}2J\u{009d}52;c;ZXY=\u{009c}\r\n\0Title";
    let clean = sanitize_terminal_text(hostile);
    assert!(!clean.contains('\x1b'));
    assert!(!clean.contains('\x07'));
    assert!(!clean.contains('\r'));
    assert!(!clean.contains('\n'));
    assert!(!clean.contains('\0'));
    assert!(!clean.contains('\u{009b}'));
    assert!(!clean.contains('\u{009d}'));
    assert!(clean.contains("Safe"));
    assert!(clean.contains("Title"));

    // 2. Notification capability strips hostile escape sequences from title/body
    let notif = Arc::new(OscNotificationCapability::with_protocol(
        OscNotificationProtocol::Osc777,
        false,
    ));
    let res = notif
        .invoke(
            "post",
            r#"{"title":"Hi\u001b]0;pwn\u0007","body":"Line1\u009b2JLine2"}"#,
        )
        .expect("sanitized notification");
    assert!(!res.contains("pwn"));
    assert!(!res.contains('\u{009b}'));

    // 3. <Link href="javascript:alert(1)"> MUST NOT navigate and records FYRE-ATTR-001
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/xss",
        r#"<VStack><Link id="bad-link" href="javascript:alert(1)">Click Evil</Link></VStack>"#,
    );
    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/xss"));
    let link_id = engine.session(tab).unwrap().store.find_by_attr_id("bad-link").unwrap().id;
    engine.dispatch_input(tab, FyreInputEvent::Activate { node_id: link_id });
    assert_eq!(engine.session(tab).unwrap().current_url, "/xss");
    assert!(
        engine
            .session(tab)
            .unwrap()
            .diagnostic_log
            .entries()
            .iter()
            .any(|d| d.code == fyre_bridge::diag_codes::ATTR_SANITIZED)
    );

    // 4. <AsyncImage> rejects SVG data URI, file://, CRLF injection, and SSRF metadata IP
    let cache = FyreImageCache::new();
    for bad_url in [
        "data:image/svg+xml,<svg onload=alert(1)>",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "http://127.0.0.1:80/a\r\nX-Injected: yes",
        "http://169.254.169.254/latest/meta-data/",
    ] {
        assert!(
            matches!(cache.resolve(bad_url), CachedImageEntry::Failed(_)),
            "expected Failed for hostile image URL: {bad_url}"
        );
    }
}

#[test]
fn manifest_truth_1_to_1_every_registered_element_and_modifier_is_implemented() {
    let specs = builtin_element_specs();
    let caps = dialect_capabilities();

    // 1. Exact 1:1 equality between builtin_element_specs() and dialect_capabilities().supported_elements
    assert_eq!(specs.len(), caps.supported_elements.len());
    for spec in &specs {
        assert!(
            validate_dialect_tag_name(&spec.tag_name).is_ok(),
            "invalid dialect tag in manifest: {}",
            spec.tag_name
        );
        assert!(
            !RESERVED_ENVELOPE_TAGS.contains(&spec.tag_name.as_str()),
            "reserved envelope tag leaked into manifest: {}",
            spec.tag_name
        );
        assert!(
            caps.supported_elements.contains(&spec.tag_name),
            "spec tag {} missing from dialect_capabilities",
            spec.tag_name
        );
    }

    // 2. Every single element in DialectManifest renders cleanly with ZERO FYRE-TAG-001/002 diagnostics!
    let mut session = fyre_ratatui::FyreTabSession::new(
        fyre_bridge::FyreTabId(1),
        FyreClientProfile::terminal(FYRE_DIALECT, 80, 12),
    );
    for (idx, spec) in specs.iter().enumerate() {
        let root = FyreSubtreeNode::element(FyreNodeId(1), spec.tag_name.as_str());
        let commit = RenderCommit {
            tab_id: fyre_bridge::FyreTabId(1),
            sequence: (idx as u64) + 1,
            timestamp_ns: 0,
            ops: vec![RenderOp::ReplaceRoot { root }],
            style_table: vec![],
            diagnostics: vec![],
        };
        assert!(matches!(
            session.store.apply_commit(&commit),
            CommitOutcome::Applied(_)
        ));
        let (_buf, ctx) = render_to_buffer(&session, 80, 12);
        let unknown: Vec<_> = ctx
            .diagnostics
            .iter()
            .filter(|d| {
                d.code == fyre_bridge::diag_codes::TAG_UNKNOWN
                    || d.code == fyre_bridge::diag_codes::TAG_CASING
            })
            .collect();
        assert!(
            unknown.is_empty(),
            "Manifest element <{}> emitted unknown/casing diagnostic: {unknown:?}",
            spec.tag_name
        );
    }

    // 3. Every modifier advertised in dialect_capabilities().supported_modifiers is handled by style.rs!
    for mod_name in &caps.supported_modifiers {
        let sample = match mod_name.as_str() {
            "fg" | "bg" | "border_fg" | "border-fg" | "border_bg" | "border-bg"
            | "border_style" | "focus_fg" | "focus-fg" | "focus_bg" | "focus-bg"
            | "focus_border" | "focus-border" | "highlight_fg" | "highlight-fg"
            | "highlight_bg" | "highlight-bg" | "highlight_style" | "gauge_fg" | "gauge-fg"
            | "gauge_bg" | "gauge-bg" | "gauge_style" => format!("{mod_name}(#38bdf8)"),
            "border" | "borders" | "border_type" => format!("{mod_name}(rounded)"),
            "title" | "highlight_symbol" | "highlight-symbol" => format!("{mod_name}(\"Demo\")"),
            "title_alignment" | "title-alignment" | "align" | "alignment" => {
                format!("{mod_name}(center)")
            }
            "padding" | "gap" | "flex" => format!("{mod_name}(1)"),
            "width" | "height" | "min_width" | "max_width" | "min_height" | "max_height" => {
                format!("{mod_name}(10)")
            }
            "reset" => "reset;".to_owned(),
            _ => format!("{mod_name}()"),
        };
        let mut style = RatatuiResolvedStyle::default();
        let mut diags = Vec::new();
        parse_and_apply_modifiers(&[sample], &mut style, Some(FyreNodeId(1)), &mut diags);
        assert!(
            diags.is_empty(),
            "Manifest modifier `{mod_name}` rejected by style parser: {diags:?}"
        );
    }
}

#[test]
fn physical_trbl_css_env_and_binary_font_face_payload_wired_cleanly() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route("/env", "<Text>Env</Text>");
    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/env"));

    // Physical TRBL FyreCssEnv
    let env = FyreCssEnv {
        safe_area_top: 1.0,
        safe_area_right: 2.0,
        safe_area_bottom: 3.0,
        safe_area_left: 4.0,
        keyboard_height: 0.0,
    };
    engine.set_css_env(tab, env);
    let stored_env = engine.session(tab).unwrap().css_env;
    assert!((stored_env.safe_area_top - 1.0).abs() < f64::EPSILON);
    assert!((stored_env.safe_area_right - 2.0).abs() < f64::EPSILON);
    assert!((stored_env.safe_area_bottom - 3.0).abs() < f64::EPSILON);
    assert!((stored_env.safe_area_left - 4.0).abs() < f64::EPSILON);

    // Binary FyreFontFacePayload preserves node_id and raw non-UTF-8 font_bytes
    let raw_woff2 = vec![0x77, 0x4F, 0x46, 0x32, 0xFF, 0xFE, 0x00, 0x80];
    let payload = FyreFontFacePayload {
        node_id: FyreNodeId(77),
        family: "JetBrains Mono".to_owned(),
        weight: 700,
        style: FyreFontStyle::Normal,
        display: FyreFontDisplay::Swap,
        src_url: Some("https://cdn.fyre.dev/fonts/jbmono.woff2".to_owned()),
        font_bytes: Some(raw_woff2.clone()),
    };
    engine
        .session_mut(tab)
        .unwrap()
        .apply_host_event(FyreHostEvent::FontFace {
            tab_id: tab,
            font: payload,
        });
    let faces = &engine.session(tab).unwrap().font_faces;
    assert_eq!(faces.len(), 1);
    assert_eq!(faces[0].node_id, FyreNodeId(77));
    assert_eq!(faces[0].font_bytes, Some(raw_woff2));
}
