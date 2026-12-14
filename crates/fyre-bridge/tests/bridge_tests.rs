//! Comprehensive test suite for `fyre-bridge` (VML 2.0, VSS 1.0, RFC 9110 profile, lifecycle cascade, and LocalVmlMockHost).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use fyre_bridge::{
    FYRE_DIALECT, FyreClientProfile, FyreColorDepth, FyreColorScheme, FyreConnectionState,
    FyreControlState, FyreDiagnosticSeverity, FyreDialectCapabilities, FyreDialogKind,
    FyreDialogResponse, FyreHost, FyreHostEvent, FyreInputEvent, FyreInteractionStates,
    FyreLifecyclePresentation, FyreLifecycleTemplate, FyreLifecycleTemplateKind,
    FyreLifecycleTemplateStore, FyreLifecycleTemplateTier, FyreNavigationEvent, FyreNodeId,
    FyreNodeKind, FyreRouteResponse, FyreSubtreeNode, FyreTerminalTarget, LocalVmlMockHost,
    LocalVmlParser, LocalVssEngine, LocalVssParser, MAX_VAR_EXPANDED_BYTES, RenderOp,
    VML_LEGACY_MEDIA_TYPE, VML_MEDIA_TYPE, VSS_GENERIC_MEDIA_TYPE, VSS_LEGACY_MEDIA_TYPE,
    VSS_MEDIA_TYPE, VmlParseError, VssLoadedStylesheet, VssStylesheetSource, parse_accept_header,
};

// ============================================================================
// 1. VML 2.0 Parser & XXE/DTD Security Guards
// ============================================================================

#[test]
fn vml_parses_full_document_with_safe_doctype_and_head_metadata() {
    let vml = r#"<!doctype ratatui+vml>
<vml>
  <head>
    <title>Fyre Dashboard</title>
    <meta name="viewport" content="terminal" />
    <link rel="stylesheet" type="text/ratatui+vss" href="/styles/app.vss" />
    <style type="text/ratatui+vss">Block { fg(cyan); }</style>
    <template name="disconnected" presentation="overlay">
      <Block title="Offline Banner"><Paragraph>Reconnecting...</Paragraph></Block>
    </template>
    <template name="not-found" presentation="replace">
      <Block title="Missing"><Paragraph>Custom 404</Paragraph></Block>
    </template>
  </head>
  <body>
    <VStack id="root-stack" gap="1">
      <Block borderType="Rounded" highlightSymbol="&gt;&gt; ">
        <Paragraph>Hello &amp; welcome &#x2728;</Paragraph>
      </Block>
    </VStack>
  </body>
</vml>"#;

    let doc = LocalVmlParser::parse(vml).expect("valid VML should parse");
    assert!(!doc.is_fragment);
    assert_eq!(doc.doctype.as_deref(), Some("ratatui+vml"));
    assert_eq!(doc.head.title.as_deref(), Some("Fyre Dashboard"));
    assert_eq!(doc.head.meta.len(), 1);
    assert_eq!(doc.head.meta[0].name.as_deref(), Some("viewport"));
    assert_eq!(doc.head.stylesheet_links.len(), 1);
    assert_eq!(doc.head.stylesheet_links[0].href, "/styles/app.vss");
    assert_eq!(
        doc.head.stylesheet_links[0].content_type.as_deref(),
        Some(VSS_MEDIA_TYPE)
    );
    assert_eq!(doc.head.inline_styles.len(), 1);
    assert_eq!(doc.head.lifecycle_templates.len(), 2);
    assert_eq!(
        doc.head.lifecycle_templates[0].kind,
        FyreLifecycleTemplateKind::Disconnected
    );
    assert_eq!(
        doc.head.lifecycle_templates[0].presentation,
        FyreLifecyclePresentation::Overlay
    );
    assert_eq!(
        doc.head.lifecycle_templates[1].kind,
        FyreLifecycleTemplateKind::NotFound
    );
    assert_eq!(
        doc.head.lifecycle_templates[1].presentation,
        FyreLifecyclePresentation::Replace
    );

    assert_eq!(doc.root.tag, "body");
    let stack = doc.root.find_by_attr_id("root-stack").expect("VStack found");
    assert_eq!(stack.tag, "VStack");
    let block = &stack.children[0];
    assert_eq!(block.tag, "Block");
    assert_eq!(block.attr("borderType"), Some("Rounded"));
    assert_eq!(block.attr("highlightSymbol"), Some(">> "));
    let para = &block.children[0];
    assert_eq!(para.tag, "Paragraph");
    assert_eq!(para.text_content(), "Hello & welcome ✨");
}

#[test]
fn vml_parses_fragment_mode_and_generic_doctype_and_bom() {
    let vml = "\u{FEFF}<!DOCTYPE vml><HStack data-Role=\"NavBar\"><Text>  spaced   text  </Text><Code><![CDATA[<raw & preserved>]]></Code></HStack>";
    let doc = LocalVmlParser::parse(vml).expect("fragment with BOM + <!DOCTYPE vml> parses");
    assert!(doc.is_fragment);
    assert_eq!(doc.doctype.as_deref(), Some("vml"));
    assert_eq!(doc.root.tag, "HStack");
    assert_eq!(doc.root.attr("data-Role"), Some("NavBar"));
    assert_eq!(doc.root.children[0].text_content(), "  spaced   text  ");
    assert_eq!(doc.root.children[1].text_content(), "<raw & preserved>");
}

#[test]
fn vml_rejects_xxe_internal_dtd_subset() {
    let malicious = r#"<!DOCTYPE ratatui+vml [ <!ENTITY xxe SYSTEM "file:///etc/passwd"> ]>
<Block><Text>&xxe;</Text></Block>"#;
    let err = LocalVmlParser::parse(malicious).expect_err("internal DTD subset must be rejected");
    assert!(matches!(err, VmlParseError::DisallowedDtd { .. }));
}

#[test]
fn vml_rejects_external_system_and_public_dtds() {
    let sys_dtd = r#"<!DOCTYPE ratatui+vml SYSTEM "http://attacker.invalid/evil.dtd"><Block/>"#;
    assert!(matches!(
        LocalVmlParser::parse(sys_dtd),
        Err(VmlParseError::DisallowedDtd { .. })
    ));

    let pub_dtd = r#"<!DOCTYPE ratatui+vml PUBLIC "-//W3C//DTD X//EN" "http://attacker.invalid/evil.dtd"><Block/>"#;
    assert!(matches!(
        LocalVmlParser::parse(pub_dtd),
        Err(VmlParseError::DisallowedDtd { .. })
    ));
}

#[test]
fn vml_rejects_entity_attlist_element_notation_and_wrong_dialect_doctypes() {
    for bad in [
        r#"<!ENTITY foo "bar"><Block/>"#,
        r#"<!ATTLIST Block id ID #IMPLIED><Block/>"#,
        r#"<!ELEMENT Block EMPTY><Block/>"#,
        r#"<!NOTATION gif SYSTEM "image/gif"><Block/>"#,
        r#"<!doctype swiftui+vml><Block/>"#,
        r#"<!doctype html><Block/>"#,
        r#"<!doctype ratatui+vml><!doctype ratatui+vml><Block/>"#,
        r#"<Block><!doctype ratatui+vml></Block>"#,
    ] {
        let err = LocalVmlParser::parse(bad).expect_err(&format!("must reject: {bad}"));
        assert!(
            matches!(err, VmlParseError::DisallowedDtd { .. }),
            "unexpected error for `{bad}`: {err:?}"
        );
    }
}

#[test]
fn vml_rejects_unknown_custom_entities() {
    let in_text = r#"<Text>&customEntity;</Text>"#;
    assert!(matches!(
        LocalVmlParser::parse(in_text),
        Err(VmlParseError::XmlError { .. })
    ));

    let in_attr = r#"<Block title="&customEntity;" />"#;
    assert!(matches!(
        LocalVmlParser::parse(in_attr),
        Err(VmlParseError::XmlError { .. })
    ));
}

#[test]
fn vml_infers_control_and_interaction_states() {
    let vml = r#"<VStack>
      <TextInput id="name" value="Alice" focused="true" />
      <Checkbox id="agree" checked="true" />
      <Slider id="vol" value="72.5" disabled="true" />
      <Tabs id="tabs" selected="overview" />
    </VStack>"#;
    let doc = LocalVmlParser::parse(vml).unwrap();

    let name = doc.root.find_by_attr_id("name").unwrap();
    assert_eq!(name.control_state, Some(FyreControlState::Text("Alice".into())));
    assert!(name.interaction_states.contains(FyreInteractionStates::FOCUS));

    let agree = doc.root.find_by_attr_id("agree").unwrap();
    assert_eq!(agree.control_state, Some(FyreControlState::Bool(true)));
    assert!(agree.interaction_states.contains(FyreInteractionStates::CHECKED));

    let vol = doc.root.find_by_attr_id("vol").unwrap();
    assert_eq!(vol.control_state, Some(FyreControlState::Number(72.5)));
    assert!(vol.interaction_states.contains(FyreInteractionStates::DISABLED));

    let tabs = doc.root.find_by_attr_id("tabs").unwrap();
    assert_eq!(
        tabs.control_state,
        Some(FyreControlState::Selection("overview".into()))
    );
}

// ============================================================================
// 2. RFC 9110 FyreClientProfile Negotiation
// ============================================================================

#[test]
fn profile_rfc9110_accept_header_round_trip() {
    let profile = FyreClientProfile {
        dialect: FYRE_DIALECT.to_owned(),
        target: FyreTerminalTarget::Tmux,
        color_depth: FyreColorDepth::Ansi256,
        color_scheme: FyreColorScheme::Light,
        cols: 132,
        rows: 48,
        unicode: true,
        mouse: false,
        locale: "en-GB".to_owned(),
        os: "macos".to_owned(),
        term: "tmux-256color".to_owned(),
        reduced_motion: true,
    };

    let header = profile.accept_header();
    assert!(header.starts_with(VML_MEDIA_TYPE));
    assert!(header.contains("target=tmux"));
    assert!(header.contains("color-depth=256"));
    assert!(header.contains("color-scheme=light"));
    assert!(header.contains("cols=132"));
    assert!(header.contains("rows=48"));
    assert!(header.contains("unicode=true"));
    assert!(header.contains("mouse=false"));
    assert!(header.contains("locale=en-GB"));
    assert!(header.contains("os=macos"));
    assert!(header.contains("reduced-motion=true"));

    let parsed = parse_accept_header(&header).expect("header should round-trip");
    assert_eq!(parsed, profile);
    assert_eq!(parsed.dialect, "ratatui");
}

#[test]
fn profile_parses_legacy_media_type_quoted_params_and_rejects_other_dialects() {
    let legacy = format!(
        "text/html; q=0.5, {VML_LEGACY_MEDIA_TYPE}; target=ssh; color-depth=16; cols=80; rows=24; term=\"xterm / special; \\\"quoted\\\"\""
    );
    let parsed = parse_accept_header(&legacy).expect("legacy application/ratatui+vml accepted");
    assert_eq!(parsed.target, FyreTerminalTarget::Ssh);
    assert_eq!(parsed.color_depth, FyreColorDepth::Ansi16);
    assert_eq!(parsed.cols, 80);
    assert_eq!(parsed.rows, 24);
    assert_eq!(parsed.term, "xterm / special; \"quoted\"");

    assert!(parse_accept_header("text/swiftui+vml; target=ios").is_none());
    assert!(parse_accept_header("text/jetpack+vml; target=android").is_none());
    assert!(parse_accept_header("text/html").is_none());
}

// ============================================================================
// 3. VSS 1.0 Core Parser & Cascade Engine
// ============================================================================

#[test]
fn vss_strip_comments_preserves_urls_and_strings() {
    let raw = "\u{FEFF}/* header comment */\n@import url(https://cdn.fyre.dev/theme.vss); /* trailing */\nBlock { title(\"a /* not a comment */ b\"); fg(cyan); }";
    let stripped = LocalVssParser::strip_comments(raw);
    assert!(!stripped.contains("header comment"));
    assert!(!stripped.contains("trailing"));
    assert!(stripped.contains("https://cdn.fyre.dev/theme.vss"));
    assert!(stripped.contains("title(\"a /* not a comment */ b\")"));
}

#[test]
fn vss_import_resolution_cycle_guard_depth_limit_and_scheme_blocking() {
    // 1. Cycle detection: a.vss -> b.vss -> a.vss
    let sheets: BTreeMap<&str, &str> = BTreeMap::from([
        ("/b.vss", "@import url(\"/a.vss\"); Block { bg(black); }"),
        ("/a.vss", "@import url(\"/b.vss\"); Block { fg(cyan); }"),
    ]);
    let loader = |url: &str| {
        sheets.get(url).map(|css| VssLoadedStylesheet {
            css: (*css).to_owned(),
            content_type: Some(VSS_MEDIA_TYPE.to_owned()),
        })
    };
    let compiled = LocalVssEngine::compile(
        &[VssStylesheetSource::new(sheets["/a.vss"])
            .with_url("/a.vss")
            .with_content_type(VSS_MEDIA_TYPE)],
        FYRE_DIALECT,
        Some(&loader),
    );
    assert!(
        compiled
            .diagnostics
            .iter()
            .any(|d| d.code == "vss.import-cycle"),
        "expected cycle diagnostic, got: {:?}",
        compiled.diagnostics
    );
    assert_eq!(compiled.rules.len(), 2);

    // 2. Depth cap (> 8)
    let mut chain = BTreeMap::new();
    for i in 0..=10 {
        let css = if i < 10 {
            format!("@import url(\"/s{}.vss\"); Block {{ padding({i}); }}", i + 1)
        } else {
            "Block { bold(); }".to_owned()
        };
        chain.insert(format!("/s{i}.vss"), css);
    }
    let chain_loader = |url: &str| {
        chain.get(url).map(|css| VssLoadedStylesheet {
            css: css.clone(),
            content_type: Some(VSS_MEDIA_TYPE.to_owned()),
        })
    };
    let depth_compiled = LocalVssEngine::compile(
        &[VssStylesheetSource::new(chain["/s0.vss"].clone()).with_url("/s0.vss")],
        FYRE_DIALECT,
        Some(&chain_loader),
    );
    assert!(
        depth_compiled
            .diagnostics
            .iter()
            .any(|d| d.code == "vss.import-depth-exceeded")
    );

    // 3. Blocked URL schemes
    let blocked_css = r#"
        @import url("javascript:alert(1)");
        @import url("vbscript:msgbox(1)");
        @import url("file:///etc/passwd");
        Block { fg(green); }
    "#;
    let blocked_compiled =
        LocalVssEngine::compile(&[VssStylesheetSource::new(blocked_css)], FYRE_DIALECT, None);
    let blocked_count = blocked_compiled
        .diagnostics
        .iter()
        .filter(|d| d.code == "vss.blocked-import-scheme")
        .count();
    assert_eq!(blocked_count, 3);
    assert_eq!(blocked_compiled.rules.len(), 1);
}

#[test]
fn vss_layer_cascade_ordering_and_unlayered_precedence() {
    let css = r#"
        @layer base, components, utilities;

        @layer utilities {
            Block { fg(green); }
        }
        @layer base {
            #hero.card { fg(red); }
        }
        @layer components {
            Block.card { fg(blue); }
        }
        /* Unlayered rule beats every layered rule even with lower specificity! */
        Block { fg(yellow); }
    "#;
    let doc = LocalVmlParser::parse(r#"<Block id="hero" class="card" />"#).unwrap();
    let compiled = LocalVssEngine::compile(&[VssStylesheetSource::new(css)], FYRE_DIALECT, None);
    let res = LocalVssEngine::resolve(
        &doc.root,
        &compiled,
        &FyreClientProfile::default(),
        &FyreDialectCapabilities::ratatui_default(),
    );

    // Order must be: base -> components -> utilities -> unlayered
    assert_eq!(
        res.resolved_by_node[&doc.root.id],
        vec!["fg(red)", "fg(blue)", "fg(green)", "fg(yellow)"]
    );
}

#[test]
fn vss_media_queries_evaluate_terminal_features() {
    let css = r#"
        @media (color-scheme: dark) and (color-depth: truecolor) {
            Block { fg(cyan); }
        }
        @media (color-scheme: light) {
            Block { fg(black); }
        }
        @media (target: narrow), (max-cols: 79) {
            Block { padding(0); }
        }
        @media (min-cols: 100) and (min-rows: 30) {
            Block { padding(2); }
        }
        @media (prefers-reduced-motion: reduce) {
            Block { slow_blink(false); }
        }
        @media (unicode: true) {
            Block { border(rounded); }
        }
        @media not (target: dumb) {
            Block { bold(); }
        }
    "#;
    let doc = LocalVmlParser::parse("<Block/>").unwrap();
    let compiled = LocalVssEngine::compile(&[VssStylesheetSource::new(css)], FYRE_DIALECT, None);
    let caps = FyreDialectCapabilities::ratatui_default();

    // Desktop dark 120x40 truecolor unicode
    let desktop = FyreClientProfile {
        target: FyreTerminalTarget::Desktop,
        color_depth: FyreColorDepth::TrueColor,
        color_scheme: FyreColorScheme::Dark,
        cols: 120,
        rows: 40,
        unicode: true,
        reduced_motion: false,
        ..FyreClientProfile::default()
    };
    let res_desktop = LocalVssEngine::resolve(&doc.root, &compiled, &desktop, &caps);
    assert_eq!(
        res_desktop.resolved_by_node[&doc.root.id],
        vec!["fg(cyan)", "padding(2)", "border(rounded)", "bold()"]
    );

    // Narrow light reduced-motion ascii terminal
    let narrow = FyreClientProfile {
        target: FyreTerminalTarget::Narrow,
        color_depth: FyreColorDepth::Ansi16,
        color_scheme: FyreColorScheme::Light,
        cols: 60,
        rows: 20,
        unicode: false,
        reduced_motion: true,
        ..FyreClientProfile::default()
    };
    let res_narrow = LocalVssEngine::resolve(&doc.root, &compiled, &narrow, &caps);
    assert_eq!(
        res_narrow.resolved_by_node[&doc.root.id],
        vec!["fg(black)", "padding(0)", "slow_blink(false)", "bold()"]
    );
}

#[test]
fn vss_supports_queries_and_capability_memoization() {
    let probe_calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&probe_calls);
    let caps = FyreDialectCapabilities::ratatui_default().with_signature_probe(move |sig| {
        counter.fetch_add(1, Ordering::SeqCst);
        sig == "border(rounded)"
    });

    let css = r#"
        @supports element(Sparkline) and (border(rounded)) {
            Block { border(rounded); }
        }
        @supports not (nonexistent_mod) {
            Block { fg(white); }
        }
        @supports (border(rounded)) or element(NonExistentWidget) {
            Block { bold(); }
        }
        @supports (border(unsupported_style)) {
            Block { fg(red); }
        }
    "#;
    let doc = LocalVmlParser::parse("<Block/>").unwrap();
    let compiled = LocalVssEngine::compile(&[VssStylesheetSource::new(css)], FYRE_DIALECT, None);
    let profile = FyreClientProfile::default();

    let res1 = LocalVssEngine::resolve(&doc.root, &compiled, &profile, &caps);
    let res2 = LocalVssEngine::resolve(&doc.root, &compiled, &profile, &caps);
    assert_eq!(
        res1.resolved_by_node[&doc.root.id],
        vec!["border(rounded)", "fg(white)", "bold()"]
    );
    assert_eq!(res1.resolved_by_node, res2.resolved_by_node);
    // Two distinct signature queries ("border(rounded)" and "border(unsupported_style)") evaluated ONCE total across BOTH resolves!
    assert_eq!(probe_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn vss_css_nesting_and_depth_guard() {
    let css = r#"
        Block {
            fg(white);
            &.active {
                border(double);
                &:focus {
                    fg(cyan);
                }
            }
            & > Paragraph {
                italic();
            }
            Span {
                bold();
            }
        }
    "#;
    let doc = LocalVmlParser::parse(
        r#"<Block id="b" class="active" focused="true"><Paragraph id="p"><Span id="s">hi</Span></Paragraph></Block>"#,
    )
    .unwrap();
    let compiled = LocalVssEngine::compile(&[VssStylesheetSource::new(css)], FYRE_DIALECT, None);
    let res = LocalVssEngine::resolve(
        &doc.root,
        &compiled,
        &FyreClientProfile::default(),
        &FyreDialectCapabilities::ratatui_default(),
    );

    let b = doc.root.find_by_attr_id("b").unwrap();
    let p = doc.root.find_by_attr_id("p").unwrap();
    let s = doc.root.find_by_attr_id("s").unwrap();
    assert_eq!(
        res.resolved_by_node[&b.id],
        vec!["fg(white)", "border(double)", "fg(cyan)"]
    );
    assert_eq!(res.resolved_by_node[&p.id], vec!["italic()"]);
    assert_eq!(res.resolved_by_node[&s.id], vec!["bold()"]);

    // Exceed MAX_NESTING_DEPTH (64)
    let mut deep = String::new();
    for _ in 0..70 {
        deep.push_str("Block { ");
    }
    deep.push_str("fg(red);");
    for _ in 0..70 {
        deep.push_str(" }");
    }
    let parsed = LocalVssParser::parse_stylesheet(&deep);
    assert!(
        parsed
            .diagnostics
            .iter()
            .any(|d| d.code == "vss.max-nesting-depth")
    );
}

#[test]
fn vss_case_sensitive_selectors_combinators_attributes_and_pseudo_classes() {
    let vml = r#"<VStack id="app">
      <Block id="first" class="card" data-url="https://fyre.dev/docs/vss.md" focused="true" />
      <Block id="second" class="card" data-url="https://fyre.dev/guide" disabled="true" />
      <Checkbox id="third" checked="true" />
    </VStack>"#;
    let css = r#"
        :root { bg(black); }
        block { fg(wrong_case); }
        Block { fg(base); }
        Block#first { fg(id_wins); }
        [data-url^="https://"] { a(); }
        [data-url$=".md"] { b(); }
        [data-url*="docs"] { c(); }
        VStack > Block:first-child { first(); }
        Block + Block { adj(); }
        Block ~ Checkbox:checked:last-child { sib_checked(); }
        Block:focus { focused_ring(); }
        Block:disabled { dim(); }
        VStack > :nth-child(2n+1) { odd_row(); }
        VStack > :nth-child(even) { even_row(); }
    "#;
    let doc = LocalVmlParser::parse(vml).unwrap();
    let compiled = LocalVssEngine::compile(&[VssStylesheetSource::new(css)], FYRE_DIALECT, None);
    let res = LocalVssEngine::resolve(
        &doc.root,
        &compiled,
        &FyreClientProfile::default(),
        &FyreDialectCapabilities::ratatui_default(),
    );

    assert_eq!(res.resolved_by_node[&doc.root.id], vec!["bg(black)"]);

    let first = doc.root.find_by_attr_id("first").unwrap();
    let first_styles = &res.resolved_by_node[&first.id];
    assert!(!first_styles.contains(&"fg(wrong_case)".to_owned()));
    assert!(first_styles.contains(&"fg(base)".to_owned()));
    assert!(first_styles.contains(&"a()".to_owned()));
    assert!(first_styles.contains(&"b()".to_owned()));
    assert!(first_styles.contains(&"c()".to_owned()));
    assert!(first_styles.contains(&"first()".to_owned()));
    assert!(first_styles.contains(&"focused_ring()".to_owned()));
    assert!(first_styles.contains(&"odd_row()".to_owned()));
    assert!(!first_styles.contains(&"even_row()".to_owned()));
    // Highest specificity `#first` applies last
    assert_eq!(first_styles.last().map(String::as_str), Some("fg(id_wins)"));

    let second = doc.root.find_by_attr_id("second").unwrap();
    let second_styles = &res.resolved_by_node[&second.id];
    assert!(second_styles.contains(&"adj()".to_owned()));
    assert!(second_styles.contains(&"dim()".to_owned()));
    assert!(second_styles.contains(&"even_row()".to_owned()));
    assert!(!second_styles.contains(&"odd_row()".to_owned()));

    let third = doc.root.find_by_attr_id("third").unwrap();
    let third_styles = &res.resolved_by_node[&third.id];
    assert!(third_styles.contains(&"sib_checked()".to_owned()));
    assert!(third_styles.contains(&"odd_row()".to_owned()));
}

#[test]
fn vss_custom_properties_inheritance_attr_reset_and_inline_folding() {
    let vml = r#"<VStack>
      <Block id="a" data-color="magenta" style=".underline().fg(var(--accent))">
        <Text id="t" style="reset; fg(var(--missing, yellow)); bold()" />
      </Block>
    </VStack>"#;
    let css = r#"
        :root {
            --accent: cyan;
            --pad: 2;
        }
        Block {
            fg(attr(data-color, white));
            padding(var(--pad));
        }
        Text {
            fg(red);
            italic();
        }
    "#;
    let doc = LocalVmlParser::parse(vml).unwrap();
    let compiled = LocalVssEngine::compile(&[VssStylesheetSource::new(css)], FYRE_DIALECT, None);
    let res = LocalVssEngine::resolve(
        &doc.root,
        &compiled,
        &FyreClientProfile::default(),
        &FyreDialectCapabilities::ratatui_default(),
    );

    let a = doc.root.find_by_attr_id("a").unwrap();
    assert_eq!(
        res.resolved_by_node[&a.id],
        vec!["fg(magenta)", "padding(2)", "underline()", "fg(cyan)"]
    );

    let t = doc.root.find_by_attr_id("t").unwrap();
    // Inline `reset;` wiped stylesheet `fg(red)` and `italic()`!
    assert_eq!(
        res.resolved_by_node[&t.id],
        vec!["fg(yellow)", "bold()"]
    );
}

#[test]
fn vss_var_billion_laughs_and_cycle_guards() {
    let css = r#"
        Block#bomb {
            --v0: AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA;
            --v1: var(--v0) var(--v0) var(--v0) var(--v0);
            --v2: var(--v1) var(--v1) var(--v1) var(--v1);
            --v3: var(--v2) var(--v2) var(--v2) var(--v2);
            --v4: var(--v3) var(--v3) var(--v3) var(--v3);
            --v5: var(--v4) var(--v4) var(--v4) var(--v4);
            title(var(--v5));
        }
        Block#cycle {
            --a: var(--b);
            --b: var(--a, fallback_ok);
            fg(var(--a));
        }
        Block#cycle_nofb {
            --x: var(--y);
            --y: var(--x);
            fg(var(--x));
        }
    "#;
    let doc = LocalVmlParser::parse(
        r#"<VStack><Block id="bomb"/><Block id="cycle"/><Block id="cycle_nofb"/></VStack>"#,
    )
    .unwrap();
    let compiled = LocalVssEngine::compile(&[VssStylesheetSource::new(css)], FYRE_DIALECT, None);
    let res = LocalVssEngine::resolve(
        &doc.root,
        &compiled,
        &FyreClientProfile::default(),
        &FyreDialectCapabilities::ratatui_default(),
    );

    // Per VSS 1.0 §8.2, exceeding MAX_VAR_EXPANDED_BYTES (4096) drops the overflowing statement
    // and emits a byte-budget diagnostic.
    let bomb = doc.root.find_by_attr_id("bomb").unwrap();
    assert!(
        res.resolved_by_node[&bomb.id]
            .iter()
            .all(|s| s.len() <= MAX_VAR_EXPANDED_BYTES)
    );
    assert!(res.resolved_by_node[&bomb.id].is_empty());
    assert!(
        res.diagnostics
            .iter()
            .any(|d| d.code == "vss.var-byte-budget-exceeded")
    );

    // Cyclic custom property with fallback resolves cleanly to fallback.
    let cycle = doc.root.find_by_attr_id("cycle").unwrap();
    assert_eq!(res.resolved_by_node[&cycle.id], vec!["fg(fallback_ok)"]);

    // Cyclic custom property without fallback drops the statement and emits `vss.var-cycle`.
    let cycle_nofb = doc.root.find_by_attr_id("cycle_nofb").unwrap();
    assert!(res.resolved_by_node[&cycle_nofb.id].is_empty());
    assert!(res.diagnostics.iter().any(|d| d.code == "vss.var-cycle"));
}

#[test]
fn vss_dialect_mismatch_filtering_and_interned_diff() {
    let sources = vec![
        VssStylesheetSource::new("Block { fg(swift_only); }")
            .with_url("/swift.vss")
            .with_content_type("text/swiftui+vss"),
        VssStylesheetSource::new("Block { fg(jetpack_only); }")
            .with_url("/jetpack.vss")
            .with_content_type("text/jetpack+vss"),
        VssStylesheetSource::new("Block { fg(cyan); }")
            .with_url("/ratatui.vss")
            .with_content_type(VSS_MEDIA_TYPE),
        VssStylesheetSource::new("Block { bold(); }")
            .with_url("/legacy.vss")
            .with_content_type(VSS_LEGACY_MEDIA_TYPE),
        VssStylesheetSource::new("Block { padding(1); }")
            .with_url("/generic.vss")
            .with_content_type(VSS_GENERIC_MEDIA_TYPE),
    ];

    let compiled = LocalVssEngine::compile(&sources, FYRE_DIALECT, None);
    let mismatch_infos: Vec<_> = compiled
        .diagnostics
        .iter()
        .filter(|d| d.code == "vss.dialect-mismatch" && d.severity == FyreDiagnosticSeverity::Info)
        .collect();
    assert_eq!(mismatch_infos.len(), 2);

    let mut doc = LocalVmlParser::parse("<VStack><Block id=\"b1\"/><Block id=\"b2\"/></VStack>")
        .unwrap();
    let res = LocalVssEngine::resolve(
        &doc.root,
        &compiled,
        &FyreClientProfile::default(),
        &FyreDialectCapabilities::ratatui_default(),
    );
    let diff = LocalVssEngine::apply_and_diff(&mut doc.root, &BTreeMap::new(), &res);

    // 3 unique modifier strings shared by BOTH Block nodes (interned once!)
    assert_eq!(diff.style_table, vec!["fg(cyan)", "bold()", "padding(1)"]);
    let interned_ops: Vec<_> = diff
        .ops
        .iter()
        .filter(|op| matches!(op, RenderOp::SetInternedStyles { .. }))
        .collect();
    assert_eq!(interned_ops.len(), 2);

    // Subsequent diff with identical resolution must be completely empty!
    let diff2 = LocalVssEngine::apply_and_diff(&mut doc.root, &res.resolved_by_node, &res);
    assert!(diff2.is_empty());
}

// ============================================================================
// 4. VML §5 4-Tier Lifecycle Template Cascade
// ============================================================================

#[test]
fn lifecycle_template_4_tier_cascade_order() {
    let mut store = FyreLifecycleTemplateStore::new();
    let kind = FyreLifecycleTemplateKind::Disconnected;

    // Tier 4: Built-in default
    let (tpl, tier) = store.resolve(kind).unwrap();
    assert_eq!(tier, FyreLifecycleTemplateTier::BuiltIn);
    assert_eq!(tpl.root.attr("data-lifecycle"), Some("disconnected"));

    // Tier 3: App-bundled overrides Built-in
    let app_tpl = FyreLifecycleTemplate {
        kind,
        presentation: FyreLifecyclePresentation::Overlay,
        root: FyreSubtreeNode::element(FyreNodeId(10), "Block").with_attr("title", "App Offline"),
    };
    store.set_app_bundled_template(app_tpl);
    let (tpl, tier) = store.resolve(kind).unwrap();
    assert_eq!(tier, FyreLifecycleTemplateTier::AppBundled);
    assert_eq!(tpl.root.attr("title"), Some("App Offline"));

    // Tier 2: Persisted <head> overrides App-bundled
    let persisted_tpl = FyreLifecycleTemplate {
        kind,
        presentation: FyreLifecyclePresentation::Replace,
        root: FyreSubtreeNode::element(FyreNodeId(20), "Block")
            .with_attr("title", "Persisted Offline"),
    };
    store.set_persisted_template(persisted_tpl);
    let (tpl, tier) = store.resolve(kind).unwrap();
    assert_eq!(tier, FyreLifecycleTemplateTier::PersistedHead);
    assert_eq!(tpl.root.attr("title"), Some("Persisted Offline"));

    // Tier 1: Live <head> overrides Persisted <head>
    let live_tpl = FyreLifecycleTemplate {
        kind,
        presentation: FyreLifecyclePresentation::Overlay,
        root: FyreSubtreeNode::element(FyreNodeId(30), "Block").with_attr("title", "Live Offline"),
    };
    store.set_live_templates(vec![live_tpl], false);
    let (tpl, tier) = store.resolve(kind).unwrap();
    assert_eq!(tier, FyreLifecycleTemplateTier::LiveHead);
    assert_eq!(tpl.root.attr("title"), Some("Live Offline"));

    // Clearing Live <head> cleanly falls back to Persisted <head>
    store.clear_live_templates();
    let (tpl, tier) = store.resolve(kind).unwrap();
    assert_eq!(tier, FyreLifecycleTemplateTier::PersistedHead);
    assert_eq!(tpl.root.attr("title"), Some("Persisted Offline"));
}

// ============================================================================
// 5. LocalVmlMockHost: Routes, Offline PWA Cache, Faults, History, Dialogs, Reactivity
// ============================================================================

#[test]
fn mock_host_offline_pwa_cache_hit_and_miss_with_persisted_template() {
    let mut host = LocalVmlMockHost::default();
    host.register_stylesheet("/theme.vss", VSS_MEDIA_TYPE, "Block { fg(cyan); }");
    host.register_static_route(
        "/home",
        r#"<!doctype ratatui+vml>
        <vml>
          <head>
            <title>Home</title>
            <link rel="stylesheet" type="text/ratatui+vss" href="/theme.vss" />
            <template name="disconnected" presentation="replace">
              <Block id="persisted-offline" title="Custom Offline"><Paragraph>You are offline!</Paragraph></Block>
            </template>
          </head>
          <body><Block id="home-block"><Paragraph>Welcome Home</Paragraph></Block></body>
        </vml>"#,
    );
    host.mark_cached_route(
        "/cached-only",
        r#"<Block id="cached-block"><Paragraph>Cached Page</Paragraph></Block>"#,
    );

    let tab = host.create_tab(Some("/home"));
    assert_eq!(host.connection_state(tab), Some(FyreConnectionState::Connected));
    assert!(host.is_route_cached("/home")); // automatic cache-on-fetch!

    // Go offline -> /cached-only is a PWA cache HIT
    host.set_simulated_offline(true);
    host.navigate(tab, "/cached-only");
    let snap = host.node_snapshot(tab).unwrap();
    assert!(snap.find_by_attr_id("cached-block").is_some());
    assert!(matches!(
        host.connection_state(tab),
        Some(FyreConnectionState::Disconnected { .. })
    ));

    // Navigate to uncached /uncached while offline -> MISS triggers persisted Disconnected template!
    let events = host.subscribe_events();
    host.navigate(tab, "/uncached");
    let snap_miss = host.node_snapshot(tab).unwrap();
    assert!(snap_miss.find_by_attr_id("persisted-offline").is_some());
    let (_, tier) = host.active_lifecycle_template(tab).unwrap();
    assert_eq!(tier, FyreLifecycleTemplateTier::PersistedHead);

    let drained: Vec<_> = events.try_iter().collect();
    assert!(drained.iter().any(|e| matches!(
        e,
        FyreHostEvent::Navigation(FyreNavigationEvent::Failed { status_code: None, .. })
    )));
}

#[test]
fn mock_host_http_503_and_404_simulation() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route("/ok", "<Block id=\"ok\"/>");
    host.set_simulated_status("/ok", Some(503));

    let events = host.subscribe_events();
    let tab = host.create_tab(Some("/ok"));
    assert!(matches!(
        host.connection_state(tab),
        Some(FyreConnectionState::Error {
            status_code: Some(503),
            ..
        })
    ));
    let (tpl, _) = host.active_lifecycle_template(tab).unwrap();
    assert_eq!(tpl.kind, FyreLifecycleTemplateKind::Error);

    // Unregistered route -> HTTP 404 NotFound
    host.navigate(tab, "/does-not-exist");
    assert!(matches!(
        host.connection_state(tab),
        Some(FyreConnectionState::Error {
            status_code: Some(404),
            ..
        })
    ));
    let (tpl_404, _) = host.active_lifecycle_template(tab).unwrap();
    assert_eq!(tpl_404.kind, FyreLifecycleTemplateKind::NotFound);

    let drained: Vec<_> = events.try_iter().collect();
    assert!(drained.iter().any(|e| matches!(
        e,
        FyreHostEvent::Navigation(FyreNavigationEvent::Failed {
            status_code: Some(503),
            ..
        })
    )));
    assert!(drained.iter().any(|e| matches!(
        e,
        FyreHostEvent::Navigation(FyreNavigationEvent::Failed {
            status_code: Some(404),
            ..
        })
    )));
}

#[test]
fn mock_host_history_push_back_forward_reload_and_pop_to_root() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route("/", "<Block id=\"root\"/>");
    host.register_static_route("/list", "<Block id=\"list\"/>");
    host.register_static_route("/detail", "<Block id=\"detail\"/>");
    host.register_static_route("/branch", "<Block id=\"branch\"/>");

    let tab = host.create_tab(Some("/"));
    assert_eq!(host.history(tab), Some(["/".to_owned()].as_slice()));
    assert!(!host.can_go_back(tab));
    assert!(!host.can_go_forward(tab));

    host.navigate(tab, "/list");
    host.navigate(tab, "/detail");
    assert_eq!(host.current_url(tab), Some("/detail"));
    assert!(host.can_go_back(tab));
    assert!(!host.can_go_forward(tab));

    assert!(host.go_back(tab));
    assert_eq!(host.current_url(tab), Some("/list"));
    assert!(host.can_go_back(tab));
    assert!(host.can_go_forward(tab));

    assert!(host.go_forward(tab));
    assert_eq!(host.current_url(tab), Some("/detail"));

    // Branch from /list -> truncates /detail
    assert!(host.go_back(tab));
    host.navigate(tab, "/branch");
    assert_eq!(
        host.history(tab),
        Some(["/".to_owned(), "/list".to_owned(), "/branch".to_owned()].as_slice())
    );
    assert!(!host.can_go_forward(tab));

    // Reload preserves history stack
    host.reload(tab);
    assert_eq!(host.current_url(tab), Some("/branch"));
    assert_eq!(host.history(tab).unwrap().len(), 3);

    // pop_to_root returns to "/" and clears forward history
    assert!(host.pop_to_root(tab));
    assert_eq!(host.current_url(tab), Some("/"));
    assert_eq!(host.history(tab), Some(["/".to_owned()].as_slice()));
    assert!(!host.can_go_back(tab));
    assert!(!host.can_go_forward(tab));
}

#[test]
fn mock_host_atomic_emit_ops_recomputes_vss_and_broadcasts_commit() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/",
        r#"<vml>
          <head>
            <style type="text/ratatui+vss">
              Button { fg(white); }
              Button.primary { fg(cyan); bold(); }
              Button[disabled="true"] { dim(); }
            </style>
          </head>
          <body><VStack id="box"><Button id="btn">Save</Button></VStack></body>
        </vml>"#,
    );

    let commits = host.subscribe_commits();
    let tab = host.create_tab(Some("/"));
    let _initial = commits.try_recv().expect("initial commit received");

    let snap = host.node_snapshot(tab).unwrap();
    let box_id = snap.find_by_attr_id("box").unwrap().id;
    let btn_id = snap.find_by_attr_id("btn").unwrap().id;
    assert_eq!(snap.find_by_id(btn_id).unwrap().resolved_styles, vec!["fg(white)"]);

    // Atomic emit_ops: add class="primary" + insert a new child Button with disabled="true"
    let new_id = host.allocate_node_id(tab).unwrap();
    let new_btn = FyreSubtreeNode::element(new_id, "Button")
        .with_attr("id", "btn2")
        .with_attr("disabled", "true");

    let commit = host
        .emit_ops(
            tab,
            vec![
                RenderOp::SetAttribute {
                    node_id: btn_id,
                    name: "class".into(),
                    value: "primary".into(),
                },
                RenderOp::CreateNode { node: new_btn },
                RenderOp::InsertChild {
                    parent_id: box_id,
                    child_id: new_id,
                    index: 1,
                },
            ],
        )
        .expect("emit_ops produced commit");

    let received = commits.try_recv().expect("subscriber received atomic commit");
    assert_eq!(received.revision, commit.revision);
    assert!(
        commit
            .ops
            .iter()
            .any(|op| matches!(op, RenderOp::SetInternedStyles { node_id, .. } if *node_id == btn_id))
    );
    assert!(
        commit
            .ops
            .iter()
            .any(|op| matches!(op, RenderOp::SetInternedStyles { node_id, .. } if *node_id == new_id))
    );

    let updated = host.node_snapshot(tab).unwrap();
    assert_eq!(
        updated.find_by_id(btn_id).unwrap().resolved_styles,
        vec!["fg(white)", "fg(cyan)", "bold()"]
    );
    assert_eq!(
        updated.find_by_id(new_id).unwrap().resolved_styles,
        vec!["fg(white)", "dim()"]
    );
}

#[test]
fn mock_host_sync_client_profile_and_focus_input_reactivity() {
    let mut host = LocalVmlMockHost::new(FyreClientProfile {
        color_scheme: FyreColorScheme::Dark,
        cols: 120,
        ..FyreClientProfile::default()
    });

    host.register_route("/responsive", |profile| {
        let label = format!("cols={}", profile.cols);
        FyreRouteResponse::vml(format!(
            r#"<vml>
              <head>
                <style type="text/ratatui+vss">
                  @media (color-scheme: dark) {{ Button {{ fg(cyan); }} }}
                  @media (color-scheme: light) {{ Button {{ fg(blue); }} }}
                  @media (max-cols: 79) {{ Button {{ padding(0); }} }}
                  Button:focus {{ reversed(); }}
                </style>
              </head>
              <body><Button id="cta" label="{label}">Go</Button></body>
            </vml>"#
        ))
    });

    let commits = host.subscribe_commits();
    let tab = host.create_tab(Some("/responsive"));
    let _ = commits.try_recv().unwrap();

    let btn_id = host
        .node_snapshot(tab)
        .unwrap()
        .find_by_attr_id("cta")
        .unwrap()
        .id;
    assert_eq!(
        host.node_snapshot(tab)
            .unwrap()
            .find_by_id(btn_id)
            .unwrap()
            .resolved_styles,
        vec!["fg(cyan)"]
    );

    // Focus change activates :focus style immediately
    host.dispatch_input(tab, FyreInputEvent::FocusChanged { node_id: Some(btn_id) });
    let focus_commit = commits.try_recv().expect("focus style commit emitted");
    assert!(!focus_commit.ops.is_empty());
    assert_eq!(
        host.node_snapshot(tab)
            .unwrap()
            .find_by_id(btn_id)
            .unwrap()
            .resolved_styles,
        vec!["fg(cyan)", "reversed()"]
    );

    // Terminal resized narrow + switched to Light theme -> live @media re-evaluation!
    host.sync_client_profile(FyreClientProfile {
        color_scheme: FyreColorScheme::Light,
        cols: 60,
        ..FyreClientProfile::default()
    });
    let media_commit = commits.try_recv().expect("media profile commit emitted");
    assert!(!media_commit.ops.is_empty());
    assert_eq!(
        host.node_snapshot(tab)
            .unwrap()
            .find_by_id(btn_id)
            .unwrap()
            .resolved_styles,
        vec!["fg(blue)", "padding(0)", "reversed()"]
    );
}

#[test]
fn mock_host_input_and_dialog_callbacks_mutate_host_ergonomically() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/dialog",
        r#"<VStack><Button id="ask">Ask</Button><Text id="out">pending</Text></VStack>"#,
    );

    host.on_input(|host, tab_id, event| {
        if let FyreInputEvent::Activate { .. } = event {
            host.request_dialog(
                tab_id,
                FyreDialogKind::Prompt {
                    message: "Your name?".into(),
                    default_text: "Fyre".into(),
                },
            );
        }
    });

    host.on_dialog_response(|host, _req_id, response| {
        let answer = match response {
            FyreDialogResponse::Accepted(Some(text)) => text.clone(),
            FyreDialogResponse::Accepted(None) => "ok".into(),
            FyreDialogResponse::Dismissed => "cancelled".into(),
        };
        let tab_id = fyre_bridge::FyreTabId(1);
        if let Some(out_node) = host
            .node_snapshot(tab_id)
            .and_then(|root| root.find_by_attr_id("out").cloned())
        {
            let text_child_id = out_node.children[0].id;
            host.emit_ops(
                tab_id,
                vec![RenderOp::SetText {
                    node_id: text_child_id,
                    text: answer,
                }],
            );
        }
    });

    let tab = host.create_tab(Some("/dialog"));
    let ask_id = host
        .node_snapshot(tab)
        .unwrap()
        .find_by_attr_id("ask")
        .unwrap()
        .id;

    host.dispatch_input(tab, FyreInputEvent::Activate { node_id: ask_id });
    let pending = host.pending_dialogs();
    assert_eq!(pending.len(), 1);
    let req_id = pending[0].id;

    assert!(host.respond_dialog(req_id, FyreDialogResponse::Accepted(Some("Ratatui".into()))));
    assert!(host.pending_dialogs().is_empty());

    let out = host
        .node_snapshot(tab)
        .unwrap()
        .find_by_attr_id("out")
        .unwrap()
        .text_content();
    assert_eq!(out, "Ratatui");
}

#[test]
fn vss_inline_style_dot_chaining_and_semicolons_and_custom_props() {
    let parsed_dot = LocalVssParser::parse_inline_style(".fg(cyan).bg(black).bold()");
    assert!(parsed_dot.diagnostics.is_empty());
    assert_eq!(parsed_dot.statements.len(), 3);

    let parsed_semi = LocalVssParser::parse_inline_style(
        "--c: green; fg(var(--c)); padding(1.5); border(rounded)",
    );
    assert!(parsed_semi.diagnostics.is_empty());
    assert_eq!(parsed_semi.custom_properties.len(), 1);
    assert_eq!(parsed_semi.statements.len(), 3);
}

#[test]
fn vss_nth_child_and_adjacent_sibling_skip_text_nodes() {
    let vml = r#"<VStack>
      <Text id="n1">one</Text>
      hello
      <Text id="n2">two</Text>
      <Text id="n3">three</Text>
    </VStack>"#;
    let css = r#"
        Text + Text { after_text(); }
        Text:nth-child(2) { second(); }
        Text:nth-child(3) { third(); }
    "#;
    let doc = LocalVmlParser::parse(vml).unwrap();
    let compiled = LocalVssEngine::compile(&[VssStylesheetSource::new(css)], FYRE_DIALECT, None);
    let res = LocalVssEngine::resolve(
        &doc.root,
        &compiled,
        &FyreClientProfile::default(),
        &FyreDialectCapabilities::ratatui_default(),
    );

    let n1 = doc.root.find_by_attr_id("n1").unwrap();
    let n2 = doc.root.find_by_attr_id("n2").unwrap();
    let n3 = doc.root.find_by_attr_id("n3").unwrap();
    assert!(res.resolved_by_node[&n1.id].is_empty());
    assert_eq!(res.resolved_by_node[&n2.id], vec!["after_text()", "second()"]);
    assert_eq!(res.resolved_by_node[&n3.id], vec!["after_text()", "third()"]);
}

#[test]
fn mock_host_edit_control_updates_checked_pseudo_class_live() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/form",
        r#"<vml>
          <head>
            <style type="text/ratatui+vss">
              Checkbox { fg(gray); }
              Checkbox:checked { fg(green); bold(); }
            </style>
          </head>
          <body><Checkbox id="cb" checked="false" /></body>
        </vml>"#,
    );

    let tab = host.create_tab(Some("/form"));
    let cb_id = host
        .node_snapshot(tab)
        .unwrap()
        .find_by_attr_id("cb")
        .unwrap()
        .id;
    assert_eq!(
        host.node_snapshot(tab)
            .unwrap()
            .find_by_id(cb_id)
            .unwrap()
            .resolved_styles,
        vec!["fg(gray)"]
    );

    host.dispatch_input(
        tab,
        FyreInputEvent::EditControl {
            node_id: cb_id,
            state: FyreControlState::Bool(true),
        },
    );
    assert_eq!(
        host.node_snapshot(tab)
            .unwrap()
            .find_by_id(cb_id)
            .unwrap()
            .resolved_styles,
        vec!["fg(gray)", "fg(green)", "bold()"]
    );
}

#[test]
fn vss_nested_layers_and_media_inside_style_rules() {
    let css = r#"
        @layer framework, app;
        @layer framework {
            @layer reset {
                Block { fg(gray); }
            }
            Block { fg(white); }
        }
        @layer app {
            Block {
                fg(blue);
                @media (color-scheme: dark) {
                    fg(cyan);
                }
            }
        }
    "#;
    let doc = LocalVmlParser::parse("<Block/>").unwrap();
    let compiled = LocalVssEngine::compile(&[VssStylesheetSource::new(css)], FYRE_DIALECT, None);
    let res = LocalVssEngine::resolve(
        &doc.root,
        &compiled,
        &FyreClientProfile::default(),
        &FyreDialectCapabilities::ratatui_default(),
    );

    // framework.reset < framework < app < app (@media dark)
    assert_eq!(
        res.resolved_by_node[&doc.root.id],
        vec!["fg(gray)", "fg(white)", "fg(blue)", "fg(cyan)"]
    );
}

#[test]
fn vml_whitespace_and_entities_and_error_cases() {
    assert!(matches!(
        LocalVmlParser::parse("   \n\t  "),
        Err(VmlParseError::EmptyInput)
    ));
    assert!(matches!(
        LocalVmlParser::parse("<!-- just a comment -->"),
        Err(VmlParseError::MissingRootElement)
    ));
    assert!(matches!(
        LocalVmlParser::parse("<Block><Paragraph></Block>"),
        Err(VmlParseError::XmlError { .. } | VmlParseError::MismatchedTag { .. })
    ));
    assert!(matches!(
        LocalVmlParser::parse("<Block>"),
        Err(VmlParseError::UnclosedTag { .. })
    ));
}

#[test]
fn vss_media_kleene_three_valued_logic_and_range_syntax() {
    let css = r#"
        @media not (unknown-feature: foo) {
            Block { fg(should_not_apply); }
        }
        @media (cols >= 100) and (rows <= 50) {
            Block { fg(range_ok); }
        }
        @media print {
            Block { fg(never_print); }
        }
        @media tty {
            Block { fg(tty_ok); }
        }
    "#;
    let doc = LocalVmlParser::parse("<Block/>").unwrap();
    let compiled = LocalVssEngine::compile(&[VssStylesheetSource::new(css)], FYRE_DIALECT, None);
    let res = LocalVssEngine::resolve(
        &doc.root,
        &compiled,
        &FyreClientProfile {
            cols: 120,
            rows: 40,
            ..FyreClientProfile::default()
        },
        &FyreDialectCapabilities::ratatui_default(),
    );
    assert_eq!(
        res.resolved_by_node[&doc.root.id],
        vec!["fg(range_ok)", "fg(tty_ok)"]
    );
}

#[test]
fn vss_clear_styles_emitted_when_styled_node_loses_all_rules() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/clear",
        r#"<vml>
          <head><style type="text/ratatui+vss">Block.alert { fg(red); }</style></head>
          <body><Block id="b" class="alert" /></body>
        </vml>"#,
    );

    let tab = host.create_tab(Some("/clear"));
    let b_id = host
        .node_snapshot(tab)
        .unwrap()
        .find_by_attr_id("b")
        .unwrap()
        .id;
    assert_eq!(
        host.node_snapshot(tab)
            .unwrap()
            .find_by_id(b_id)
            .unwrap()
            .resolved_styles,
        vec!["fg(red)"]
    );

    let commit = host
        .emit_ops(
            tab,
            vec![RenderOp::RemoveAttribute {
                node_id: b_id,
                name: "class".into(),
            }],
        )
        .unwrap();
    assert!(
        commit
            .ops
            .iter()
            .any(|op| matches!(op, RenderOp::ClearStyles { node_id } if *node_id == b_id))
    );
    assert!(
        host.node_snapshot(tab)
            .unwrap()
            .find_by_id(b_id)
            .unwrap()
            .resolved_styles
            .is_empty()
    );
}

#[test]
fn render_commit_resolve_styles_helper_and_custom_events() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route("/ev", r#"<Block id="b" style=".fg(cyan).bold()" />"#);
    let captured = Arc::new(AtomicUsize::new(0));
    let cap_clone = Arc::clone(&captured);
    host.on_input(move |_host, _tab, event| {
        if let FyreInputEvent::CustomEvent { name, payload, .. } = event
            && name == "refresh"
            && payload.get("source").map(String::as_str) == Some("shortcut")
        {
            cap_clone.fetch_add(1, Ordering::SeqCst);
        }
    });

    let tab = host.create_tab(Some("/ev"));
    let commit = host.last_commit(tab).unwrap().clone();
    let b_id = host
        .node_snapshot(tab)
        .unwrap()
        .find_by_attr_id("b")
        .unwrap()
        .id;

    let style_indices = commit
        .ops
        .iter()
        .find_map(|op| match op {
            RenderOp::SetInternedStyles {
                node_id,
                style_indices,
            } if *node_id == b_id => Some(style_indices.as_slice()),
            _ => None,
        })
        .expect("interned styles op present");
    assert_eq!(commit.resolve_styles(style_indices), vec!["fg(cyan)", "bold()"]);

    let mut payload = BTreeMap::new();
    payload.insert("source".into(), "shortcut".into());
    host.dispatch_input(
        tab,
        FyreInputEvent::CustomEvent {
            node_id: b_id,
            name: "refresh".into(),
            payload,
        },
    );
    assert_eq!(captured.load(Ordering::SeqCst), 1);
}

#[test]
fn vss_import_relative_path_layer_and_media_guard() {
    let sheets: BTreeMap<&str, &str> = BTreeMap::from([(
        "/styles/tokens.vss",
        ":root { --brand: magenta; } Block { fg(var(--brand)); }",
    )]);
    let loader = |url: &str| {
        sheets.get(url).map(|css| VssLoadedStylesheet {
            css: (*css).to_owned(),
            content_type: Some(VSS_MEDIA_TYPE.to_owned()),
        })
    };
    let app_css = r#"
        @layer theme, overrides;
        @import url("tokens.vss") layer(theme) (color-scheme: dark);
        @layer overrides {
            Block { bold(); }
        }
    "#;
    let compiled = LocalVssEngine::compile(
        &[VssStylesheetSource::new(app_css).with_url("/styles/app.vss")],
        FYRE_DIALECT,
        Some(&loader),
    );
    let doc = LocalVmlParser::parse("<Block/>").unwrap();
    let caps = FyreDialectCapabilities::ratatui_default();

    let dark = FyreClientProfile {
        color_scheme: FyreColorScheme::Dark,
        ..FyreClientProfile::default()
    };
    let res_dark = LocalVssEngine::resolve(&doc.root, &compiled, &dark, &caps);
    assert_eq!(
        res_dark.resolved_by_node[&doc.root.id],
        vec!["fg(magenta)", "bold()"]
    );

    let light = FyreClientProfile {
        color_scheme: FyreColorScheme::Light,
        ..FyreClientProfile::default()
    };
    let res_light = LocalVssEngine::resolve(&doc.root, &compiled, &light, &caps);
    assert_eq!(res_light.resolved_by_node[&doc.root.id], vec!["bold()"]);
}

#[test]
fn mock_host_remove_node_and_clears_styles() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/rm",
        r#"<vml>
          <head><style type="text/ratatui+vss">Text { fg(green); }</style></head>
          <body><VStack id="s"><Text id="t1">keep</Text><Text id="t2">drop</Text></VStack></body>
        </vml>"#,
    );

    let tab = host.create_tab(Some("/rm"));
    let t2_id = host
        .node_snapshot(tab)
        .unwrap()
        .find_by_attr_id("t2")
        .unwrap()
        .id;

    let commit = host
        .emit_ops(tab, vec![RenderOp::RemoveNode { node_id: t2_id }])
        .unwrap();
    assert!(
        commit
            .ops
            .iter()
            .any(|op| matches!(op, RenderOp::ClearStyles { node_id } if *node_id == t2_id))
    );
    let snap = host.node_snapshot(tab).unwrap();
    assert!(snap.find_by_attr_id("t2").is_none());
    assert!(snap.find_by_attr_id("t1").is_some());
}

#[test]
fn vml_multi_root_fragment_wraps_in_fragment_node() {
    let doc = LocalVmlParser::parse("<Text>One</Text><Text>Two</Text>").unwrap();
    assert!(doc.is_fragment);
    assert_eq!(doc.root.kind, FyreNodeKind::Fragment);
    assert_eq!(doc.root.children.len(), 2);
    assert_eq!(doc.root.children[0].text_content(), "One");
    assert_eq!(doc.root.children[1].text_content(), "Two");
}

#[test]
fn mock_host_overlay_lifecycle_preserves_live_dom_tree() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/live",
        r#"<vml>
          <head>
            <template name="disconnected" presentation="overlay">
              <Block id="offline-banner" title="Offline"><Paragraph>Banner</Paragraph></Block>
            </template>
          </head>
          <body><Block id="live-content"><Paragraph>Keep me visible</Paragraph></Block></body>
        </vml>"#,
    );

    let tab = host.create_tab(Some("/live"));
    host.set_simulated_offline(true);
    host.navigate(tab, "/uncached-route");

    // Overlay preserves live DOM underneath while exposing the overlay lifecycle template!
    let snap = host.node_snapshot(tab).unwrap();
    assert!(snap.find_by_attr_id("live-content").is_some());
    let (tpl, tier) = host.active_lifecycle_template(tab).unwrap();
    assert_eq!(tpl.kind, FyreLifecycleTemplateKind::Disconnected);
    assert_eq!(tpl.presentation, FyreLifecyclePresentation::Overlay);
    assert_eq!(tier, FyreLifecycleTemplateTier::LiveHead);
    assert!(tpl.root.find_by_attr_id("offline-banner").is_some());
}

#[test]
fn mock_host_skips_other_dialect_inline_style_and_applies_link_media_attr() {
    let mut host = LocalVmlMockHost::default();
    host.register_stylesheet("/narrow.vss", VSS_MEDIA_TYPE, "Block { padding(0); }");
    host.register_static_route(
        "/dialects",
        r#"<vml>
          <head>
            <link rel="stylesheet" type="text/ratatui+vss" href="/narrow.vss" media="(max-cols: 80)" />
            <style type="text/swiftui+vss">Block { fg(ignored_swift); }</style>
            <style type="text/ratatui+vss">Block { fg(cyan); }</style>
          </head>
          <body><Block id="b"/></body>
        </vml>"#,
    );

    let tab = host.create_tab(Some("/dialects"));
    let commit = host.last_commit(tab).unwrap();
    assert!(
        commit
            .diagnostics
            .iter()
            .any(|d| d.code == "vss.dialect-mismatch")
    );
    let b_id = host
        .node_snapshot(tab)
        .unwrap()
        .find_by_attr_id("b")
        .unwrap()
        .id;
    assert_eq!(
        host.node_snapshot(tab)
            .unwrap()
            .find_by_id(b_id)
            .unwrap()
            .resolved_styles,
        vec!["fg(cyan)"]
    );

    // Resize below 80 cols -> linked stylesheet with media="(max-cols: 80)" activates!
    host.sync_client_profile(FyreClientProfile {
        cols: 72,
        ..FyreClientProfile::default()
    });
    assert_eq!(
        host.node_snapshot(tab)
            .unwrap()
            .find_by_id(b_id)
            .unwrap()
            .resolved_styles,
        vec!["padding(0)", "fg(cyan)"]
    );
}

#[test]
fn profile_detect_from_env_populates_valid_ratatui_profile() {
    let p = FyreClientProfile::detect_from_env(100, 32);
    assert_eq!(p.dialect, FYRE_DIALECT);
    assert_eq!(p.cols, 100);
    assert_eq!(p.rows, 32);
    assert!(!p.os.is_empty());
    assert!(!p.locale.is_empty());
    let header = p.accept_header();
    assert!(header.starts_with(VML_MEDIA_TYPE));
    let reparsed = parse_accept_header(&header).expect("detected profile must round-trip");
    assert_eq!(reparsed, p);
}

#[test]
fn vml_serialize_round_trips_and_crane_mock_version_is_non_empty() {
    assert!(!fyre_bridge::crane_mock_version().is_empty());

    let doc = LocalVmlParser::parse(
        r#"<VStack id="root" gap="1"><Block title="Hello &amp; World"><Text>Hi</Text></Block></VStack>"#,
    )
    .expect("valid VML");
    let serialized = LocalVmlParser::serialize(&doc.root).expect("serialize should succeed");
    let reparsed = LocalVmlParser::parse(&serialized).expect("serialized VML must reparse");
    assert_eq!(reparsed.root.tag, "VStack");
    assert_eq!(reparsed.root.attr("id"), Some("root"));
    assert_eq!(reparsed.root.attr("gap"), Some("1"));
    assert_eq!(reparsed.root.children[0].attr("title"), Some("Hello & World"));
    assert_eq!(reparsed.root.children[0].text_content(), "Hi");
}

// ============================================================================
// 6. crane-mock v0.2.0 Parity: DialectManifest, Hooks, Geometry, DevTools, Disk Cache
// ============================================================================

#[test]
fn crane_mock_v0_2_0_dialect_manifest_roundtrip_and_pascal_case_link() {
    assert_eq!(fyre_bridge::crane_mock_version(), "0.2.0");

    let mut host = LocalVmlMockHost::default();
    let manifest = fyre_bridge::FyreDialectManifest {
        dialect: FYRE_DIALECT.to_owned(),
        content_type: VML_MEDIA_TYPE.to_owned(),
        vss_media_type: VSS_MEDIA_TYPE.to_owned(),
        elements: vec![
            fyre_bridge::FyreElementDefinitionSpec {
                tag_name: "Link".to_owned(), // PascalCase Link accepted after crane-mock 1179c88!
                observed_attributes: vec!["href".to_owned(), "label".to_owned()],
                form_associated: false,
                control_state_schema: fyre_bridge::FyreControlStateSchema::None,
                default_aria_role: "link".to_owned(),
                template_slots: vec![],
                context_specific_modifiers: false,
                js_properties: vec!["href".to_owned()],
                js_methods: vec!["click".to_owned()],
                dispatched_events: vec!["activate".to_owned()],
            },
            fyre_bridge::FyreElementDefinitionSpec {
                tag_name: "Slider".to_owned(),
                observed_attributes: vec!["value".to_owned(), "min".to_owned(), "max".to_owned()],
                form_associated: true,
                control_state_schema: fyre_bridge::FyreControlStateSchema::Numeric,
                default_aria_role: "slider".to_owned(),
                template_slots: vec!["thumb".to_owned()],
                context_specific_modifiers: true,
                js_properties: vec!["value".to_owned()],
                js_methods: vec![],
                dispatched_events: vec!["input".to_owned(), "change".to_owned()],
            },
        ],
        modifiers: vec!["fg".to_owned(), "border".to_owned()],
        native_functions: vec!["focusNode".to_owned()],
        capability_ids: vec!["clipboard".to_owned(), "haptics".to_owned()],
    };

    assert!(host.register_dialect_manifest(&manifest));
    let queried = host
        .query_dialect_manifest()
        .expect("crane-mock should return registered DialectManifest");
    assert_eq!(queried, manifest);

    let json = LocalVmlMockHost::dialect_manifest_to_json(&manifest)
        .expect("crane_wire_to_json(CRANE_WIRE_KIND_DIALECT_MANIFEST) should succeed");
    assert!(json.contains("\"Link\""));
    assert!(json.contains("\"ratatui\""));
    assert!(json.contains("\"clipboard\""));
}

#[test]
fn crane_mock_v0_2_0_capability_and_native_function_hooks() {
    use std::sync::Arc;

    let mut host = LocalVmlMockHost::default();
    host.register_capability_id("clipboard");
    host.register_capability_id("haptics");
    let ids = host.query_capability_ids();
    assert!(ids.contains(&"clipboard".to_owned()));
    assert!(ids.contains(&"haptics".to_owned()));

    host.set_capability_hook(Some(Arc::new(|cap_id, method, payload| {
        Ok(format!("{{\"cap\":\"{cap_id}\",\"method\":\"{method}\",\"len\":{}}}", payload.len()))
    })));
    let res = host
        .invoke_capability("clipboard", "write", "{\"text\":\"hi\"}")
        .expect("capability hook invocation succeeds");
    assert!(res.contains("\"cap\":\"clipboard\""));
    assert!(res.contains("\"method\":\"write\""));

    host.unregister_capability_id("haptics");
    assert!(!host.query_capability_ids().contains(&"haptics".to_owned()));

    let tab = host.create_tab(None);
    host.set_native_function_hook(Some(Arc::new(|tab_id, node_id, fn_name, arg_json| {
        Ok(format!(
            "{{\"tab\":{},\"node\":{},\"fn\":\"{fn_name}\",\"arg\":{arg_json}}}",
            tab_id.0, node_id.0
        ))
    })));
    let fn_res = host
        .invoke_native_function(tab, FyreNodeId(99), "measure", "{\"units\":\"cells\"}")
        .expect("native function hook invocation succeeds");
    assert!(fn_res.contains(&format!("\"tab\":{}", tab.0)));
    assert!(fn_res.contains("\"node\":99"));
    assert!(fn_res.contains("\"fn\":\"measure\""));
    // Non-existent tab_id returns Err (NoSuchTab)
    assert!(
        host.invoke_native_function(fyre_bridge::FyreTabId(9999), FyreNodeId(1), "measure", "{}")
            .is_err()
    );
}

#[test]
fn crane_mock_v0_2_0_devtools_start_query_stop() {
    let mut host = LocalVmlMockHost::default();
    let opts = fyre_bridge::FyreDevToolsOptions {
        enabled: true,
        host: "127.0.0.1".to_owned(),
        port: 9229,
        enable_mcp: true,
        mcp_port: 9230,
    };
    let info = host
        .start_devtools(&opts)
        .expect("start_devtools should succeed");
    assert!(info.active);
    assert_eq!(info.port, 9229);
    assert!(!info.inspector_url.is_empty());

    let queried = host
        .query_devtools_info()
        .expect("query_devtools_info should succeed");
    assert!(queried.active);
    assert_eq!(queried.port, 9229);

    host.stop_devtools();
    let after = host
        .query_devtools_info()
        .expect("query_devtools_info after stop");
    assert!(!after.active);
}

#[test]
fn geometry_snapshot_binds_all_14_crane_geometry_functions() {
    let geo = fyre_bridge::GeometrySnapshot::new();
    assert_eq!(geo.tracked_count(), 0);

    let vp = fyre_bridge::FyreViewportMetrics {
        width: 120.0,
        height: 40.0,
        scale_factor: 1.0,
        refresh_rate_hz: 60.0,
    };
    geo.update_viewport(vp);
    assert_eq!(geo.viewport(), vp);

    let bg_rect = fyre_bridge::FyreRect { x: 0.0, y: 0.0, width: 100.0, height: 30.0 };
    let fg_rect = fyre_bridge::FyreRect { x: 10.0, y: 5.0, width: 20.0, height: 3.0 };
    let scroll = fyre_bridge::FyreScrollMetrics {
        offset_x: 0.0,
        offset_y: 4.0,
        content_width: 100.0,
        content_height: 80.0,
        viewport_width: 100.0,
        viewport_height: 30.0,
    };

    geo.update_node(FyreNodeId(1), bg_rect, true, 1, Some(scroll), Some("Container"));
    geo.update_node(FyreNodeId(2), fg_rect, true, 10, None, Some("Submit"));
    assert_eq!(geo.tracked_count(), 2);
    assert!(geo.is_rendered(FyreNodeId(1)));
    assert!(geo.is_rendered(FyreNodeId(2)));
    assert_eq!(geo.layout_box(FyreNodeId(2)), Some(fg_rect));
    assert_eq!(geo.rendered_text(FyreNodeId(2)).as_deref(), Some("Submit"));
    assert_eq!(geo.scroll_metrics(FyreNodeId(1)), Some(scroll));

    // Higher z-order node wins hit test inside overlap
    assert_eq!(geo.hit_test(15.0, 6.0), Some(FyreNodeId(2)));
    assert_eq!(geo.hit_test(50.0, 20.0), Some(FyreNodeId(1)));
    assert_eq!(geo.hit_test(115.0, 39.0), None);

    // Update scroll independently
    let scroll2 = fyre_bridge::FyreScrollMetrics { offset_y: 12.0, ..scroll };
    geo.update_scroll(FyreNodeId(1), scroll2);
    assert_eq!(geo.scroll_metrics(FyreNodeId(1)), Some(scroll2));

    // Remove single node, then reset
    geo.remove_node(FyreNodeId(2));
    assert_eq!(geo.tracked_count(), 1);
    assert!(!geo.is_rendered(FyreNodeId(2)));

    geo.reset();
    assert_eq!(geo.tracked_count(), 0);
}

#[test]
fn bridge_all_13_render_ops_and_control_state_bounds_selection() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/controls13",
        r#"<VStack id="root">
          <TextInput id="inp" value="hello" selectionStart="1" selectionEnd="4" />
          <Slider id="sld" value="50" min="10" max="90" step="5" />
        </VStack>"#,
    );
    let tab = host.create_tab(Some("/controls13"));
    let snap = host.node_snapshot(tab).unwrap();
    let inp_id = snap.find_by_attr_id("inp").unwrap().id;
    let sld_id = snap.find_by_attr_id("sld").unwrap().id;

    let inp_state = snap.find_by_id(inp_id).unwrap().control_state.as_ref().unwrap();
    assert_eq!(inp_state.as_text(), Some("hello"));
    assert_eq!(inp_state.selection_start(), Some(1));
    assert_eq!(inp_state.selection_end(), Some(4));

    let sld_state = snap.find_by_id(sld_id).unwrap().control_state.as_ref().unwrap();
    assert_eq!(sld_state.as_number(), Some(50.0));
    assert_eq!(sld_state.min(), Some(10.0));
    assert_eq!(sld_state.max(), Some(90.0));
    assert_eq!(sld_state.step(), Some(5.0));

    // Emit the 5 newly wired RenderOps: SetControlState, SetFocus, SetInteractionStates, ScrollTo, ScrollIntoView
    let commit = host
        .emit_ops(
            tab,
            vec![
                RenderOp::SetControlState {
                    node_id: sld_id,
                    state: FyreControlState::NumberWithBounds {
                        value: 75.0,
                        min: Some(10.0),
                        max: Some(90.0),
                        step: Some(5.0),
                    },
                },
                RenderOp::SetFocus { node_id: Some(inp_id) },
                RenderOp::SetInteractionStates {
                    node_id: inp_id,
                    states: FyreInteractionStates::FOCUS.union(FyreInteractionStates::HOVER),
                },
                RenderOp::ScrollTo { node_id: FyreNodeId(1), x: 0.0, y: 12.0, animated: true },
                RenderOp::ScrollIntoView {
                    node_id: sld_id,
                    anchor: fyre_bridge::FyreScrollAnchor::Center,
                    animated: false,
                },
            ],
        )
        .unwrap();
    assert_eq!(commit.ops.len(), 5);
    assert!(matches!(commit.ops[0], RenderOp::SetControlState { .. }));
    assert!(matches!(commit.ops[1], RenderOp::SetFocus { node_id: Some(id) } if id == inp_id));
    assert!(matches!(commit.ops[2], RenderOp::SetInteractionStates { .. }));
    assert!(matches!(commit.ops[3], RenderOp::ScrollTo { y, .. } if (y - 12.0).abs() < f64::EPSILON));
    assert!(matches!(commit.ops[4], RenderOp::ScrollIntoView { anchor: fyre_bridge::FyreScrollAnchor::Center, .. }));
}

#[test]
fn bridge_console_events_connection_state_launch_history_delta_and_preferences() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route("/p1", "<Block id=\"p1\"><Text>One</Text></Block>");
    host.register_static_route("/p2", "<Block id=\"p2\"><Text>Two</Text></Block>");
    host.register_static_route("/p3", "<Block id=\"p3\"><Text>Three</Text></Block>");

    let events = host.subscribe_events();
    let tab = host.create_tab(Some("/p1"));
    host.navigate(tab, "/p2");
    host.navigate(tab, "/p3");

    // go_history(-2) jumps straight back to /p1
    assert!(host.go_history(tab, -2));
    assert!(host.node_snapshot(tab).unwrap().find_by_attr_id("p1").is_some());
    assert!(host.go_history(tab, 2));
    assert!(host.node_snapshot(tab).unwrap().find_by_attr_id("p3").is_some());

    // same_document_replace updates root without growing history stack
    assert!(host.same_document_replace(tab, "/p3#updated", "<Block id=\"p3b\"><Text>Replaced</Text></Block>"));
    assert!(host.node_snapshot(tab).unwrap().find_by_attr_id("p3b").is_some());

    // Console, Launch connection state, preferences, memory pressure, flush storage, reachability, viewport, visibility, resync
    host.emit_console(fyre_bridge::FyreConsoleLevel::Warning, "test console warning");
    host.simulate_connection_state(tab, FyreConnectionState::Launch);
    host.set_preferences(fyre_bridge::FyreUserPreferences::default());
    host.notify_memory_pressure(fyre_bridge::FyreMemoryPressureLevel::Warning);
    host.flush_storage();
    host.set_network_reachability(fyre_bridge::FyreReachabilityState::default());
    host.set_viewport(
        tab,
        fyre_bridge::FyreViewportMetrics {
            width: 100.0,
            height: 30.0,
            scale_factor: 1.0,
            refresh_rate_hz: 60.0,
        },
    );
    host.set_visibility(tab, true);
    host.request_resync(tab);

    let drained: Vec<_> = events.try_iter().collect();
    assert!(drained.iter().any(|e| matches!(
        e,
        FyreHostEvent::Console(msg)
            if msg.level == fyre_bridge::FyreConsoleLevel::Warning
            && msg.message == "test console warning"
            && msg.to_diagnostic().code == fyre_bridge::diag_codes::CONSOLE_MESSAGE
    )));
    assert!(drained.iter().any(|e| matches!(
        e,
        FyreHostEvent::ConnectionChanged { state: FyreConnectionState::Launch, .. }
    )));
}

#[test]
fn bridge_custom_event_json_validation_and_diagnostic_dedupe_ring() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route("/ev", "<Button id=\"b\">Go</Button>");
    let events = host.subscribe_events();
    let tab = host.create_tab(Some("/ev"));
    let btn_id = host.node_snapshot(tab).unwrap().find_by_attr_id("b").unwrap().id;

    // Invalid JSON detail on CustomEventJson emits FYRE-EVT-001 diagnostic!
    host.dispatch_input(
        tab,
        FyreInputEvent::CustomEventJson {
            node_id: btn_id,
            name: "my-event".to_owned(),
            detail_json: "{not valid json".to_owned(),
        },
    );
    let drained: Vec<_> = events.try_iter().collect();
    assert!(drained.iter().any(|e| matches!(
        e,
        FyreHostEvent::Diagnostic { diagnostic, .. }
            if diagnostic.code == fyre_bridge::diag_codes::EVT_INVALID_JSON
    )));

    // Dedupe ring holds up to 1024 unique keys and deduplicates repeats
    let mut log = fyre_bridge::FyreDiagnosticLog::new();
    assert!(log.record(fyre_bridge::FyreDiagnostic::warning("FYRE-MOD-001", "dup")));
    assert!(!log.record(fyre_bridge::FyreDiagnostic::warning("FYRE-MOD-001", "dup")));
    for i in 0..1100 {
        log.record(fyre_bridge::FyreDiagnostic::warning("FYRE-MOD-001", format!("msg-{i}")));
    }
    assert_eq!(log.dedupe_ring_len(), fyre_bridge::MAX_DIAGNOSTIC_DEDUPE_KEYS);
}

#[test]
fn lifecycle_tier2_per_origin_disk_json_cache_persists_across_instances() {
    let cache_dir = std::env::temp_dir().join(format!(
        "fyre-bridge-tier2-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&cache_dir);

    {
        let mut store = FyreLifecycleTemplateStore::with_cache_dir(&cache_dir);
        store.set_origin_from_url("https://alpha.fyre.dev/page");
        let tpl = FyreLifecycleTemplate {
            kind: FyreLifecycleTemplateKind::Disconnected,
            presentation: FyreLifecyclePresentation::Overlay,
            root: FyreSubtreeNode::element(FyreNodeId(42), "Block")
                .with_attr("title", "Alpha Disk Offline"),
        };
        store.set_live_templates(vec![tpl], true);
        assert_eq!(store.cached_origin_count(), 1);
    }

    // Reload into a brand-new store from disk and verify schemaVersion=1 & origin isolation!
    let mut reloaded = FyreLifecycleTemplateStore::with_cache_dir(&cache_dir);
    reloaded.set_origin_from_url("https://alpha.fyre.dev/other");
    let (tpl, tier) = reloaded.resolve(FyreLifecycleTemplateKind::Disconnected).unwrap();
    assert_eq!(tier, FyreLifecycleTemplateTier::PersistedHead);
    assert_eq!(tpl.root.attr("title"), Some("Alpha Disk Offline"));

    // Different origin does NOT inherit Alpha's persisted template
    reloaded.set_origin_from_url("https://beta.fyre.dev/");
    let (_beta_tpl, beta_tier) = reloaded.resolve(FyreLifecycleTemplateKind::Disconnected).unwrap();
    assert_eq!(beta_tier, FyreLifecycleTemplateTier::BuiltIn);

    // LRU cap of 32 origins
    for i in 0..40 {
        reloaded.set_active_origin(format!("https://origin-{i}.fyre.dev"));
        reloaded.set_persisted_template(FyreLifecycleTemplate {
            kind: FyreLifecycleTemplateKind::Error,
            presentation: FyreLifecyclePresentation::Replace,
            root: FyreSubtreeNode::element(FyreNodeId(1), "Block"),
        });
    }
    assert!(reloaded.cached_origin_count() <= fyre_bridge::MAX_LIFECYCLE_CACHED_ORIGINS);

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn profile_osc11_colorfgbg_parsers_and_multi_tab_media_reeval() {
    assert_eq!(
        fyre_bridge::parse_osc11_rgb_response("\x1b]11;rgb:ffff/ffff/ffff\x07"),
        Some(FyreColorScheme::Light)
    );
    assert_eq!(
        fyre_bridge::parse_osc11_rgb_response("\x1b]11;rgb:0f0f/1717/2a2a\x1b\\"),
        Some(FyreColorScheme::Dark)
    );
    assert_eq!(fyre_bridge::parse_colorfgbg("0;15"), Some(FyreColorScheme::Light));
    assert_eq!(fyre_bridge::parse_colorfgbg("15;0"), Some(FyreColorScheme::Dark));

    // Multi-tab reactive sync_client_profile re-evaluates @media across ALL open tabs!
    let mut host = LocalVmlMockHost::default();
    let vml = r#"<vml>
      <head><style type="text/ratatui+vss">
        @media (prefers-color-scheme: light) { Block { fg(black); } }
        @media (prefers-color-scheme: dark) { Block { fg(white); } }
      </style></head>
      <body><Block id="card"/></body>
    </vml>"#;
    host.register_static_route("/t1", vml);
    host.register_static_route("/t2", vml);
    let tab1 = host.create_tab(Some("/t1"));
    let tab2 = host.create_tab(Some("/t2"));

    host.sync_client_profile(FyreClientProfile {
        color_scheme: FyreColorScheme::Light,
        ..FyreClientProfile::default()
    });
    for t in [tab1, tab2] {
        let snap = host.node_snapshot(t).unwrap();
        let styles = &snap.find_by_attr_id("card").unwrap().resolved_styles;
        assert_eq!(styles, &vec!["fg(black)".to_owned()]);
    }
}

#[test]
fn ffi_trampolines_catch_panics_without_aborting_and_default_cache_dir_is_ratatui() {
    use std::sync::Arc;

    // 1. Default Tier 2 cache dir points at `fyre/ratatui/lifecycle` (unless env override set)
    if std::env::var_os("FYRE_LIFECYCLE_CACHE_DIR").is_none() {
        let dir = FyreLifecycleTemplateStore::default_cache_dir();
        let norm = dir.to_string_lossy().replace('\\', "/");
        assert!(
            norm.ends_with("fyre/ratatui/lifecycle") || norm.ends_with("fyre-ratatui-lifecycle-cache"),
            "unexpected default cache dir: {norm}"
        );
    }

    // 2. Panicking capability hook, native function hook, dynamic route handler, and probe
    //    are caught at every `unsafe extern "C"` FFI boundary without aborting the process.
    let mut host = LocalVmlMockHost::default();
    host.register_capability_id("panic.cap");
    host.set_capability_hook(Some(Arc::new(|_id, _method, _payload| {
        panic!("simulated panic in capability FFI callback");
    })));
    let cap_res = host.invoke_capability("panic.cap", "boom", "{}");
    match cap_res {
        Ok(json) => assert!(json.contains("panicked"), "expected error json, got {json}"),
        Err(err) => assert!(!err.is_empty()),
    }

    host.set_native_function_hook(Some(Arc::new(|_tab, _node, _fn_name, _arg| {
        panic!("simulated panic in native function FFI callback");
    })));
    let fn_res = host.invoke_native_function(fyre_bridge::FyreTabId(1), FyreNodeId(1), "boom", "{}");
    match fn_res {
        Ok(json) => assert!(json.contains("panicked"), "expected error json, got {json}"),
        Err(err) => assert!(!err.is_empty()),
    }

    host.register_route("/panic-route", |_profile| {
        panic!("simulated panic in dynamic route FFI callback");
    });
    let tab = host.create_tab(Some("/panic-route"));
    assert!(tab.0 > 0);

    let caps = FyreDialectCapabilities::empty("ratatui")
        .with_signature_probe(|_stmt| panic!("simulated panic in VSS probe FFI callback"));
    host.set_dialect_capabilities(caps);
    host.register_static_route(
        "/probe-panic",
        r#"<vml><head><style type="text/ratatui+vss">@supports (foo(bar)) { Text { bold(); } }</style></head><body><Text>Safe</Text></body></vml>"#,
    );
    host.navigate(tab, "/probe-panic");
    let snap = host.node_snapshot(tab).unwrap();
    assert!(!snap.tag.is_empty());
}
