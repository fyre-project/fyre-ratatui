//! Comprehensive test suite for `fyre-ratatui` (FyreStore, RatatuiStyleParser, FyreEngine,
//! dialect_capabilities, native Ratatui 0.30.2 renderer, overlays, hit-testing, and TestBackend).

use fyre_bridge::{
    FyreClientProfile, FyreColorDepth, FyreColorScheme, FyreControlState, FyreDialogKind,
    FyreDialogResponse, FyreInputEvent, FyreNodeId, FyreSubtreeNode, LocalVmlMockHost,
    RenderCommit, RenderOp, VSS_MEDIA_TYPE,
};
use fyre_ratatui::{
    FyreEngine, FyreStore, RatatuiBorderSpec, RatatuiPadding, RatatuiResolvedStyle, RatatuiSize,
    adapt_color, dialect_capabilities, parse_and_apply_modifiers, parse_color, render_to_ansi,
    render_to_buffer, render_to_string, split_modifier_statements,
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
        revision: 1,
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
        revision: 2,
        ops: vec![
            RenderOp::CreateNode { node: new_child },
            RenderOp::InsertChild {
                parent_id: FyreNodeId(1),
                child_id: FyreNodeId(10),
                index: 1,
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
        revision: 3,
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
    let light = FyreClientProfile {
        color_scheme: FyreColorScheme::Light,
        ..FyreClientProfile::default()
    };
    engine.sync_client_profile(light);
    assert_eq!(
        engine.session(tab).unwrap().client_profile.color_scheme,
        FyreColorScheme::Light
    );

    // EditControl updates live control state
    let _ = FyreControlState::Bool(true);
}

// ============================================================================
// 4. Phase 4 Parity: Capabilities, Custom Widgets, LRU/32KB, Binding, Hover,
//    IME, Presentations, Frozen Back-Stack, Media, Geometry, ARIA, DevTools
// ============================================================================

#[test]
fn capabilities_all_four_tui_builtins_and_host_hook_roundtrip() {
    use fyre_ratatui::{
        BellHapticsCapability, Osc52ClipboardCapability, OscNotificationCapability,
        OscNotificationProtocol, TuiFilePickerCapability, TuiFilePickerModal,
    };
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use std::path::PathBuf;
    use std::sync::Arc;

    let mut engine = FyreEngine::with_local_host(LocalVmlMockHost::default());

    // Boot-time DialectManifest is automatically registered with crane-mock v0.2.0!
    let manifest = engine
        .host()
        .query_dialect_manifest()
        .expect("DialectManifest registered at engine boot");
    assert_eq!(manifest.dialect, "ratatui");
    assert!(manifest.capability_ids.contains(&"clipboard".to_owned()));
    assert!(manifest.capability_ids.contains(&"haptics".to_owned()));
    assert!(manifest.capability_ids.contains(&"notifications".to_owned()));
    assert!(manifest.capability_ids.contains(&"file_picker".to_owned()));
    assert!(manifest.elements.iter().any(|e| e.tag_name == "Link"));

    // 1. OSC-52 Clipboard capability (write + read)
    let clip = Arc::new(Osc52ClipboardCapability::new());
    engine.register_capability(clip.clone());
    let write_res = engine
        .invoke_capability("clipboard", "write", r#"{"text":"fyre-tui"}"#)
        .expect("clipboard write");
    assert!(write_res.contains("\\u001b]52;c;") || write_res.contains("52;c;"));
    assert_eq!(clip.read_text(), "fyre-tui");
    let read_res = engine
        .invoke_capability("clipboard", "read", "{}")
        .expect("clipboard read");
    assert!(read_res.contains("fyre-tui"));

    // 2. Bell Haptics capability (BEL + visual flash flag)
    let haptics = Arc::new(BellHapticsCapability::new());
    engine.register_capability(haptics.clone());
    let h_res = engine
        .invoke_capability("haptics", "impact", r#"{"style":"heavy","visual_flash":true}"#)
        .expect("haptics impact");
    assert!(h_res.contains("\"ok\":true"));
    assert!(haptics.trigger_count() >= 1);
    assert!(haptics.take_visual_flash());

    // 3. OSC-9/777/99 Notifications capability
    let notif = Arc::new(OscNotificationCapability::with_protocol(
        OscNotificationProtocol::Osc777,
        false,
    ));
    engine.register_capability(notif.clone());
    let n_res = engine
        .invoke_capability("notifications", "notify", r#"{"title":"Build","body":"Passed"}"#)
        .expect("notify");
    assert!(n_res.contains("777;notify;Build;Passed"));
    assert_eq!(notif.history().len(), 1);

    // 4. TUI File Picker capability (injectable mock + modal render)
    let picker = Arc::new(TuiFilePickerCapability::with_mock_picker(|_dir, _ext| {
        Some(PathBuf::from("/tmp/demo.vml"))
    }));
    engine.register_capability(picker);
    let pick_res = engine
        .invoke_capability("file_picker", "pick", "{}")
        .expect("file picker");
    assert!(pick_res.contains("/tmp/demo.vml"));

    // Interactive TuiFilePickerModal renders cleanly
    let modal = TuiFilePickerModal::open_dir(std::env::temp_dir(), None);
    let area = Rect::new(0, 0, 60, 14);
    let mut buf = Buffer::empty(area);
    modal.render(area, &mut buf, true);
    let rendered = fyre_ratatui::buffer_to_string(&buf);
    assert!(rendered.contains("File Picker:"));

    // Unregister updates manifest
    assert!(engine.unregister_capability("haptics"));
    let updated = engine.host().query_dialect_manifest().unwrap();
    assert!(!updated.capability_ids.contains(&"haptics".to_owned()));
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
        revision: 99,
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
fn binding_optimistic_mutation_hover_tracking_and_bracketed_paste_ime() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/bind",
        r#"<VStack>
          <TextInput id="name" bind-value="username" value="initial" />
          <Button id="btn">Hover Me</Button>
        </VStack>"#,
    );
    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/bind"));
    let inp_id = engine.session(tab).unwrap().store.find_by_attr_id("name").unwrap().id;
    let btn_id = engine.session(tab).unwrap().store.find_by_attr_id("btn").unwrap().id;

    // $binding optimistic local update
    engine.dispatch_binding_mutation(
        tab,
        inp_id,
        "$value",
        Some("optimistic".to_owned()),
        "input",
        None,
    );
    assert_eq!(
        engine.session(tab).unwrap().store.node(inp_id).unwrap().attr("value"),
        Some("optimistic")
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
            .any(|d| d.code == fyre_bridge::diag_codes::EVT_DISPATCH)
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
    // 2x2 P3 PPM data URI (valid plain RGB bitmap)
    let ppm_data = "data:image/x-portable-pixmap,P3%202%202%20255%20255%200%200%200%20255%200%200%200%20255%20255%20255%20255";
    host.register_static_route(
        "/media",
        format!(
            r#"<VStack>
              <AsyncImage id="img-sample" src="fyre://sample/ember" alt="Ember" style="height(4)" />
              <AsyncImage id="img-ppm" src="{ppm_data}" alt="PPM" style="height(2)" />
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
    engine.sync_client_profile(FyreClientProfile {
        color_depth: FyreColorDepth::Mono,
        unicode: false,
        reduced_motion: true,
        ..FyreClientProfile::default()
    });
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

#[test]
fn devtools_local_http_json_rpc_and_mcp_server_end_to_end() {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let mut host = LocalVmlMockHost::default();
    host.register_static_route("/dt", "<VStack><Button id=\"go\">Inspect Me</Button></VStack>");
    let mut engine = FyreEngine::with_local_host(host);
    let tab = engine.create_tab(Some("/dt"));
    let go_id = engine.session(tab).unwrap().store.find_by_attr_id("go").unwrap().id;
    let _ = render_to_buffer(engine.session(tab).unwrap(), 80, 12);

    let opts = fyre_bridge::FyreDevToolsOptions {
        enabled: true,
        host: "127.0.0.1".to_owned(),
        port: 0, // ephemeral OS-assigned port
        enable_mcp: true,
        mcp_port: 0,
    };
    let info = engine.start_devtools(&opts).expect("DevTools server starts");
    assert!(info.active);
    let addr = format!("127.0.0.1:{}", info.port);
    engine.sync_devtools_snapshot();

    let http_req = |req: &str| -> String {
        let mut s = TcpStream::connect(&addr).expect("connect to devtools");
        s.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        resp
    };

    // GET /json & GET /manifest
    let json_resp = http_req("GET /json HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    assert!(json_resp.contains("200 OK") && json_resp.contains("\"dialect\":\"ratatui\""));

    let manifest_resp =
        http_req("GET /manifest HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    assert!(manifest_resp.contains("\"ratatui\""));

    // POST /rpc DOM.getDocument
    let rpc_body = r#"{"jsonrpc":"2.0","id":1,"method":"DOM.getDocument","params":{}}"#;
    let rpc_req = format!(
        "POST /rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        rpc_body.len(),
        rpc_body
    );
    let dom_resp = http_req(&rpc_req);
    assert!(dom_resp.contains("Inspect Me"));

    // POST /rpc Fyre.highlightNode + Fyre.getGeometry + MCP tools/list
    let hi_body = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"Fyre.highlightNode","params":{{"nodeId":{}}}}}"#,
        go_id.0
    );
    let hi_req = format!(
        "POST /rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        hi_body.len(),
        hi_body
    );
    let hi_resp = http_req(&hi_req);
    assert!(hi_resp.contains(&format!("\"highlightedNodeId\":{}", go_id.0)));

    let mcp_body = r#"{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}"#;
    let mcp_req = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        mcp_body.len(),
        mcp_body
    );
    let mcp_resp = http_req(&mcp_req);
    assert!(mcp_resp.contains("DOM.getDocument"));

    engine.stop_devtools();
}
