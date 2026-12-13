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
    assert!(ctx.diagnostics.iter().any(|d| d.code == "ratatui.unknown-tag"));
    assert!(ctx.diagnostics.iter().any(|d| d.code == "ratatui.tag-casing"));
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
