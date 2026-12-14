//! Shared reactive state and VML 2.0 (`text/ratatui+vml`) document builders for all 16 showcase screens.

use fyre_bridge::FyreClientProfile;
use fyre_ratatui::{
    profile_color_depth, profile_cols, profile_mouse, profile_rows, profile_term, profile_unicode,
};

use crate::routes::TargetPreset;

/// Fault mode injectable in `/resiliency` (all normal routes run with `None` = 0 diagnostics).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ResiliencyFault {
    /// Clean healthy VML document with zero diagnostics.
    #[default]
    None,
    /// Inject an unregistered custom tag `<HoloWidget>`.
    UnknownTag,
    /// Inject lowercase casing typos (`<text>`, `<block>`).
    CasingTypo,
    /// Inject an invalid VSS modifier (`glow_turbo(9000)` + `fg(notacolor)`).
    InvalidModifier,
    /// Inject all three fault categories simultaneously.
    All,
}

impl ResiliencyFault {
    /// Human-readable label for this fault mode.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "Clean (0 faults)",
            Self::UnknownTag => "Unknown Tag (<HoloWidget>)",
            Self::CasingTypo => "Casing Typo (<text>/<block>)",
            Self::InvalidModifier => "Invalid VSS Modifier",
            Self::All => "All Faults Combined",
        }
    }
}

/// Live reactive state backing all 16 interactive showcase routes.
#[derive(Debug, Clone)]
pub struct ShowcaseState {
    // 01 Counter
    pub counter: i64,
    pub counter_ops: usize,
    pub counter_last_us: u64,
    pub counter_history: Vec<String>,

    // 02 Terminal Native Negotiation
    pub active_preset: TargetPreset,

    // 03 VSS 1.0 Lab
    pub vss_compact: bool,
    pub vss_highlight: bool,
    pub vss_inline_reset: bool,

    // 05 Controls & Dialogs
    pub controls_clicks: usize,
    pub controls_dark_sync: bool,
    pub controls_notifications: bool,
    pub controls_radio: String,
    pub controls_last_dialog: String,

    // 06 Interactive Forms
    pub form_username: String,
    pub form_password: String,
    pub form_subscribe: bool,
    pub form_replicas: i64,

    // 08 Collections
    pub collections_list_selected: usize,
    pub collections_table_selected: usize,
    pub collections_active_tab: String,

    // 09 Charts & Canvas
    pub chart_cpu: f64,
    pub chart_mem: f64,
    pub chart_spark: Vec<u64>,
    pub chart_bars: Vec<(String, u64)>,
    pub chart_wave_phase: f64,

    // 10 Animations
    pub anim_running: bool,
    pub anim_step_offset: u64,

    // 11 Navigation & Modals
    pub nav_modal_open: bool,
    pub nav_last_dialog: String,

    // 12 Lifecycle & Offline PWA
    pub lifecycle_status_note: String,

    // 13 Resiliency
    pub resiliency_fault: ResiliencyFault,

    // 14 Benchmark
    pub bench_runs: usize,
    pub bench_ops: usize,
    pub bench_total_us: u64,
    pub bench_p50_us: u64,
    pub bench_p95_us: u64,
    pub bench_max_us: u64,
    pub bench_rows: Vec<String>,

    // 15 Media & Icons
    pub media_sample: String,

    // 16 Indicators
    pub ind_progress: f64,
    pub ind_indeterminate: bool,
    pub ind_status: String,
    pub ind_aria_note: String,
}

impl Default for ShowcaseState {
    fn default() -> Self {
        Self {
            counter: 42,
            counter_ops: 0,
            counter_last_us: 0,
            counter_history: vec!["Initialized counter at 42".to_owned()],

            active_preset: TargetPreset::Desktop,

            vss_compact: false,
            vss_highlight: false,
            vss_inline_reset: false,

            controls_clicks: 0,
            controls_dark_sync: true,
            controls_notifications: true,
            controls_radio: "braille".to_owned(),
            controls_last_dialog: "No dialog triggered yet.".to_owned(),

            form_username: "ada.lovelace".to_owned(),
            form_password: "fyre-secret".to_owned(),
            form_subscribe: true,
            form_replicas: 3,

            collections_list_selected: 0,
            collections_table_selected: 0,
            collections_active_tab: "overview".to_owned(),

            chart_cpu: 0.68,
            chart_mem: 0.54,
            chart_spark: vec![12, 18, 24, 21, 34, 42, 38, 51, 47, 63, 58, 72, 69, 81],
            chart_bars: vec![
                ("Parse".to_owned(), 18),
                ("VSS".to_owned(), 32),
                ("Diff".to_owned(), 12),
                ("Draw".to_owned(), 26),
                ("Flush".to_owned(), 9),
            ],
            chart_wave_phase: 0.0,

            anim_running: true,
            anim_step_offset: 0,

            nav_modal_open: false,
            nav_last_dialog: "Ready to push routes or open overlays.".to_owned(),

            lifecycle_status_note: "Online — routes auto-cache on fetch.".to_owned(),

            resiliency_fault: ResiliencyFault::None,

            bench_runs: 0,
            bench_ops: 0,
            bench_total_us: 0,
            bench_p50_us: 0,
            bench_p95_us: 0,
            bench_max_us: 0,
            bench_rows: (1..=20)
                .map(|i| format!("Row #{i:02} · Ready (0 mutations)"))
                .collect(),

            media_sample: "ember".to_owned(),

            ind_progress: 0.72,
            ind_indeterminate: false,
            ind_status: "online".to_owned(),
            ind_aria_note: "System health nominal (72%)".to_owned(),
        }
    }
}

/// Escapes special XML characters before interpolating dynamic text into VML templates.
#[must_use]
pub fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn wrap_vml(title: &str, extra_head: &str, body: &str) -> String {
    format!(
        r#"<!doctype ratatui+vml>
<vml>
  <head>
    <title>{title}</title>
    <meta name="dialect" content="ratatui" />
    <link rel="stylesheet" type="text/ratatui+vss" href="/styles/ratatui.vss" />
{extra_head}
  </head>
  <body>
    <VStack gap="1">
{body}
    </VStack>
  </body>
</vml>"#,
        title = xml_escape(title)
    )
}

/// Formats the latest 5 counter mutation history entries for `#counter-log-text`.
#[must_use]
pub fn format_counter_history_lines(history: &[String]) -> String {
    history
        .iter()
        .rev()
        .take(5)
        .map(|entry| format!("• {entry}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Computes the 3 normalized `[0.0, 1.0]` progress race ratios for `/animations` at `effective_tick`.
#[must_use]
pub fn animation_race_ratios(effective_tick: u64) -> (f64, f64, f64) {
    #[allow(clippy::cast_precision_loss)]
    let r1 = (((effective_tick + 14) % 40) as f64) / 39.0;
    #[allow(clippy::cast_precision_loss)]
    let r2 = ((((effective_tick.wrapping_mul(3) / 2) + 24) % 40) as f64) / 39.0;
    #[allow(clippy::cast_precision_loss)]
    let r3 = ((((effective_tick.wrapping_mul(2)) + 31) % 40) as f64) / 39.0;
    (r1, r2, r3)
}

/// Route 01: `/counter` — Counter & Live Atomic Diffs.
#[must_use]
pub fn build_counter_vml(state: &ShowcaseState) -> String {
    let history_text = xml_escape(&format_counter_history_lines(&state.counter_history));

    let latency_ms = {
        #[allow(clippy::cast_precision_loss)]
        let ms = state.counter_last_us as f64 / 1000.0;
        format!("{} µs ({ms:.3} ms)", state.counter_last_us)
    };

    wrap_vml(
        "Counter & Live Atomic Diffs",
        "",
        &format!(
            r#"      <Block class="hero" title="Atomic RenderCommit Counter">
        <HStack gap="2">
          <VStack>
            <Text class="muted">LIVE VALUE (UPDATED VIA RenderOp::SetText)</Text>
            <Text id="counter-value" style="fg(#38bdf8); bold()">Count: {count}</Text>
          </VStack>
          <VStack>
            <Text class="muted">DIFF TELEMETRY</Text>
            <Text id="counter-telemetry" class="success">Ops: {ops} · Last Commit: {latency}</Text>
          </VStack>
        </HStack>
      </Block>
      <Block class="card accent" title="Actions">
        <HStack gap="1">
          <Button id="btn-inc-1" variant="primary">+1</Button>
          <Button id="btn-dec-1" variant="secondary">-1</Button>
          <Button id="btn-inc-10" variant="tonal">+10</Button>
          <Button id="btn-reset" variant="danger">Reset</Button>
        </HStack>
      </Block>
      <Block class="card" title="Recent Atomic Mutation Log">
        <VStack id="counter-log">
          <Text id="counter-log-text" class="muted">{history_text}</Text>
        </VStack>
      </Block>"#,
            count = state.counter,
            ops = state.counter_ops,
            latency = xml_escape(&latency_ms),
        ),
    )
}

/// Route 02: `/terminal-native` — Terminal Native Negotiation.
#[must_use]
pub fn build_terminal_native_vml(state: &ShowcaseState, profile: &FyreClientProfile) -> String {
    let accept = xml_escape(&profile.accept_header());
    let btn_variant = |p: TargetPreset| {
        if state.active_preset == p {
            "primary"
        } else {
            "secondary"
        }
    };

    let cols = profile_cols(profile);
    let rows = profile_rows(profile);
    let depth = profile_color_depth(profile);
    let unicode = profile_unicode(profile);
    let mouse = profile_mouse(profile);
    let term = profile_term(profile);
    let preset_buttons = if cols < 85 {
        format!(
            r#"        <Grid columns="3" gap="1">
          <Button id="preset-desktop" variant="{v_desk}">Desktop</Button>
          <Button id="preset-narrow" variant="{v_nar}">Narrow</Button>
          <Button id="preset-ssh" variant="{v_ssh}">SSH 256</Button>
          <Button id="preset-mono" variant="{v_mono}">Mono</Button>
          <Button id="preset-light" variant="{v_light}">Light</Button>
        </Grid>"#,
            v_desk = btn_variant(TargetPreset::Desktop),
            v_nar = btn_variant(TargetPreset::Narrow),
            v_ssh = btn_variant(TargetPreset::Ssh),
            v_mono = btn_variant(TargetPreset::Mono),
            v_light = btn_variant(TargetPreset::Light),
        )
    } else {
        format!(
            r#"        <HStack gap="1">
          <Button id="preset-desktop" variant="{v_desk}">Desktop 120×36</Button>
          <Button id="preset-narrow" variant="{v_nar}">Narrow 64×22</Button>
          <Button id="preset-ssh" variant="{v_ssh}">SSH 256-Color</Button>
          <Button id="preset-mono" variant="{v_mono}">Monochrome</Button>
          <Button id="preset-light" variant="{v_light}">Light Theme</Button>
        </HStack>"#,
            v_desk = btn_variant(TargetPreset::Desktop),
            v_nar = btn_variant(TargetPreset::Narrow),
            v_ssh = btn_variant(TargetPreset::Ssh),
            v_mono = btn_variant(TargetPreset::Mono),
            v_light = btn_variant(TargetPreset::Light),
        )
    };

    wrap_vml(
        "Terminal Native Negotiation",
        "",
        &format!(
            r#"      <Block class="hero" title="RFC 9110 Content Negotiation (text/ratatui+vml)">
        <Text class="muted">ACTIVE ACCEPT HEADER</Text>
        <Code>{accept}</Code>
      </Block>
      <Block class="card accent" title="Simulate Client Profile Preset">
{preset_buttons}
      </Block>
      <Grid columns="2" gap="1">
        <Block class="card" title="Negotiated Capabilities">
          <Text>Dialect: <Span style="fg(#38bdf8); bold()">{dialect}</Span></Text>
          <Text>Target: <Span style="fg(#a78bfa); bold()">{target}</Span></Text>
          <Text>Color Depth: <Span style="fg(#4ade80); bold()">{depth}</Span></Text>
          <Text>Color Scheme: <Span style="fg(#fbbf24); bold()">{scheme}</Span></Text>
        </Block>
        <Block class="card" title="Viewport &amp; Features">
          <Text>Dimensions: <Span style="fg(#38bdf8); bold()">{cols} × {rows}</Span></Text>
          <Text>Unicode Box Drawing: <Span style="bold()">{unicode}</Span></Text>
          <Text>Mouse Capture: <Span style="bold()">{mouse}</Span></Text>
          <Text>Reduced Motion: <Span style="bold()">{motion}</Span> · TERM={term}</Text>
        </Block>
      </Grid>"#,
            preset_buttons = preset_buttons,
            dialect = xml_escape(&profile.dialect),
            target = profile.target.as_str(),
            depth = depth.as_str(),
            scheme = profile.color_scheme.as_str(),
            cols = cols,
            rows = rows,
            unicode = unicode,
            mouse = mouse,
            motion = profile.reduced_motion,
            term = xml_escape(term),
        ),
    )
}

/// Route 03: `/vss` — View Style Sheets (VSS 1.0 Core).
#[must_use]
pub fn build_vss_vml(state: &ShowcaseState, profile: &FyreClientProfile) -> String {
    let mut demo_classes = vec!["card"];
    if state.vss_compact {
        demo_classes.push("compact");
    }
    if state.vss_highlight {
        demo_classes.push("highlighted");
    }
    let class_str = demo_classes.join(" ");

    let inline_reset_style = if state.vss_inline_reset {
        "reset; fg(#4ade80); bold()"
    } else {
        "fg(#f87171); italic()"
    };

    let inline_vss = r#"    <style type="text/ratatui+vss">
      Block#inline-layer-demo {
        border(thick);
        border_fg(var(--accent-2));
      }
    </style>"#;

    wrap_vml(
        "View Style Sheets (VSS 1.0)",
        inline_vss,
        &format!(
            r##"      <Block class="hero" title="VSS 1.0 Core Cascade (text/ratatui+vss)">
        <Text>External <Span style="fg(#38bdf8); bold()">/styles/ratatui.vss</Span> + <Span style="fg(#a78bfa); bold()">@import /styles/tokens.vss</Span> + inline <Span style="fg(#4ade80); bold()">&lt;style&gt;</Span></Text>
        <Text class="muted">Layers: base → components → utilities → unlayered · Active Theme: {scheme} · Cols: {cols}</Text>
      </Block>
      <Block class="card accent" title="Live Incremental VSS Controls">
        <HStack gap="1">
          <Button id="vss-toggle-compact" variant="{v_comp}">Compact: {comp_txt}</Button>
          <Button id="vss-toggle-highlight" variant="{v_hi}">Highlight: {hi_txt}</Button>
          <Button id="vss-toggle-theme" variant="tonal">Theme: {scheme}</Button>
          <Button id="vss-toggle-reset" variant="{v_rst}">Reset;: {rst_txt}</Button>
        </HStack>
      </Block>
      <Grid columns="2" gap="1">
        <Block id="vss-live-card" class="{class_str}" title="Live Nesting &amp; Cascade Target">
          <Heading>Live Class Cascade</Heading>
          <Text>Classes: <Span id="vss-classes-text" style="fg(#fbbf24); bold()">{class_str}</Span></Text>
          <Text id="vss-reset-text" style="{inline_reset_style}">{reset_copy}</Text>
        </Block>
        <Block id="inline-layer-demo" class="attr-demo" data-accent="#a78bfa" title="@layer + attr() + @supports">
          <Text>attr(data-accent) drives dynamic border tint.</Text>
          <Text class="success">@supports element(Canvas) &amp; border(rounded) = TRUE</Text>
          <Text class="muted">@media ({media_label}) active at {cols} cols.</Text>
        </Block>
      </Grid>
      <Block class="responsive-card supports-card" title="@media + @supports Adaptive Banner">
        <Text>Press 'i' to inspect the live VML, ratatui.vss, and tokens.vss stylesheets.</Text>
      </Block>"##,
            scheme = profile.color_scheme.as_str(),
            cols = profile_cols(profile),
            v_comp = if state.vss_compact { "primary" } else { "secondary" },
            comp_txt = if state.vss_compact { "ON" } else { "OFF" },
            v_hi = if state.vss_highlight { "primary" } else { "secondary" },
            hi_txt = if state.vss_highlight { "ON" } else { "OFF" },
            v_rst = if state.vss_inline_reset { "primary" } else { "secondary" },
            rst_txt = if state.vss_inline_reset { "ON" } else { "OFF" },
            reset_copy = if state.vss_inline_reset {
                "Inline `reset;` wiped stylesheet rules -> clean emerald bold!"
            } else {
                "Normal cascade active (toggle Inline reset; to wipe inherited styles)."
            },
            media_label = if profile_cols(profile) >= 90 { "min-cols: 90" } else { "max-cols: 89" },
        ),
    )
}

/// Route 04: `/typography` — Text, Inline Spans, Markdown & Formatters.
#[must_use]
pub fn build_typography_vml() -> String {
    wrap_vml(
        "Typography, Markdown & Formatters",
        "",
        r#"      <Block class="hero" title="Inline Spans &amp; Modifier Styling">
        <Paragraph>
          <Span style="fg(#38bdf8); bold()">Fyre Ratatui</Span> composes <Span style="italic(); fg(#a78bfa)">italic</Span>, <Span style="underlined(); fg(#4ade80)">underlined</Span>, <Span style="crossed_out(); fg(#f87171)">crossed_out</Span>, and <Span style="reversed()">reversed</Span> spans in a single Paragraph.
        </Paragraph>
        <HStack gap="1">
          <Badge variant="info">INFO</Badge>
          <Badge variant="success">VERIFIED</Badge>
          <Badge variant="warning">BETA</Badge>
          <Badge variant="danger">ALERT</Badge>
          <Badge variant="accent">VSS 1.0</Badge>
        </HStack>
      </Block>
      <Grid columns="2" gap="1">
        <Block class="card accent" title="Rich Markdown Renderer">
          <Markdown>
# Heading One
## Subheading Two
- Native **bold**, *italic*, and `inline code`
- Zero external markdown crate overhead
> Fyre brings declarative VML 2.0 to Ratatui 0.30.2.
          </Markdown>
        </Block>
        <Block class="card" title="Built-in Numeric Formatters">
          <VStack gap="0">
            <Text class="muted">CURRENCY (USD / EUR / JPY)</Text>
            <Text>ARR: <Span format="currency" currency="USD" style="fg(#4ade80); bold()">1284500.5</Span> · EU: <Span format="currency" currency="EUR" style="fg(#38bdf8); bold()">94200.75</Span></Text>
            <Text class="muted">PERCENTAGE &amp; GROUPED NUMBERS</Text>
            <Text>SLA Uptime: <Span format="percent" decimals="2" style="fg(#4ade80); bold()">0.9994</Span> · Requests: <Span format="number" style="fg(#fbbf24); bold()">8429100</Span></Text>
            <Divider label="Inline Code" />
            <Code>Accept: text/ratatui+vml; color-depth=truecolor</Code>
          </VStack>
        </Block>
      </Grid>"#,
    )
}

/// Route 05: `/controls` — Buttons, Toggles, Radios & Dialogs.
#[must_use]
pub fn build_controls_vml(state: &ShowcaseState) -> String {
    let radio_sel = |v: &str| if state.controls_radio == v { "true" } else { "false" };
    wrap_vml(
        "Controls, Radios & Dialogs",
        "",
        &format!(
            r#"      <Block class="card accent" title="Button Variants (Click or Tab + Enter)">
        <HStack gap="1">
          <Button id="ctrl-btn-primary" variant="primary">Primary</Button>
          <Button id="ctrl-btn-secondary" variant="secondary">Secondary</Button>
          <Button id="ctrl-btn-tonal" variant="tonal">Tonal</Button>
          <Button id="ctrl-btn-outlined" variant="outlined">Outlined</Button>
          <Button id="ctrl-btn-danger" variant="danger">Danger</Button>
          <Button id="ctrl-btn-ghost" variant="ghost">Ghost</Button>
        </HStack>
        <Text id="ctrl-click-count" class="muted">Total button activations: <Span style="fg(#38bdf8); bold()">{clicks}</Span></Text>
      </Block>
      <Grid columns="2" gap="1">
        <Block class="card" title="Checkboxes &amp; Toggles">
          <VStack gap="0">
            <Toggle id="ctrl-toggle-sync" checked="{sync}">Auto-Sync Profile on Resize</Toggle>
            <Checkbox id="ctrl-check-notify" checked="{notify}">Enable Diff Telemetry Alerts</Checkbox>
            <Text id="ctrl-states-text" class="muted">States: sync={sync} · alerts={notify} · marker={radio}</Text>
          </VStack>
        </Block>
        <Block class="card" title="Radio Group (Canvas Marker)">
          <RadioGroup id="ctrl-radio-group">
            <RadioItem id="ctrl-radio-braille" value="braille" selected="{r_braille}">Braille High-Resolution (2×4 dots)</RadioItem>
            <RadioItem id="ctrl-radio-halfblock" value="halfblock" selected="{r_half}">HalfBlock Solid Pixels</RadioItem>
            <RadioItem id="ctrl-radio-dot" value="dot" selected="{r_dot}">ASCII Dot Fallback</RadioItem>
          </RadioGroup>
        </Block>
      </Grid>
      <Block class="card warning" title="Native Modal Dialogs (Alert / Confirm / Prompt)">
        <HStack gap="1">
          <Button id="ctrl-dlg-alert" variant="tonal">Open Alert</Button>
          <Button id="ctrl-dlg-confirm" variant="primary">Open Confirm</Button>
          <Button id="ctrl-dlg-prompt" variant="outlined">Open Prompt</Button>
        </HStack>
        <Text id="ctrl-dlg-result" class="accent">Last Dialog Result: {dlg_res}</Text>
      </Block>"#,
            clicks = state.controls_clicks,
            sync = state.controls_dark_sync,
            notify = state.controls_notifications,
            radio = xml_escape(&state.controls_radio),
            r_braille = radio_sel("braille"),
            r_half = radio_sel("halfblock"),
            r_dot = radio_sel("dot"),
            dlg_res = xml_escape(&state.controls_last_dialog),
        ),
    )
}

/// Route 06: `/forms` — Interactive Forms & Control State.
#[must_use]
pub fn build_forms_vml(state: &ShowcaseState) -> String {
    let pw_len = state.form_password.chars().count();
    wrap_vml(
        "Interactive Forms & Control State",
        "",
        &format!(
            r#"      <Grid columns="2" gap="1">
        <Block class="card accent" title="Credentials Form (Focus &amp; Type Directly)">
          <VStack gap="1">
            <TextInput id="form-username" label="Username" placeholder="Enter handle..." value="{user}" />
            <TextInput id="form-password" label="API Secret (Masked)" type="password" placeholder="Secret token..." value="{pass}" />
            <Checkbox id="form-subscribe" checked="{sub}">Subscribe to VML Release Notes</Checkbox>
            <Stepper id="form-replicas" label="Cluster Replicas" value="{rep}" min="1" max="32" step="1" />
            <HStack gap="1">
              <Button id="form-btn-reset" variant="danger">Reset Form</Button>
            </HStack>
          </VStack>
        </Block>
        <Block class="card success" title="Live Control State Echo">
          <VStack gap="1">
            <Text class="muted">LIVE HOST CONTROL STATE</Text>
            <Text id="form-echo-user">Username: <Span style="fg(#38bdf8); bold()">{user_disp}</Span></Text>
            <Text id="form-echo-pass">Secret Length: <Span style="fg(#a78bfa); bold()">{pw_len} chars</Span></Text>
            <Text id="form-echo-sub">Release Notes: <Span style="fg(#4ade80); bold()">{sub_disp}</Span></Text>
            <Text id="form-echo-rep">Replicas: <Span style="fg(#fbbf24); bold()">{rep} nodes</Span></Text>
            <Divider label="How It Works" />
            <Text class="muted">Typing inside focused TextInput emits FyreInputEvent::EditControl, updating the host DOM and `:checked`/`:focus` rules immediately.</Text>
          </VStack>
        </Block>
      </Grid>"#,
            user = xml_escape(&state.form_username),
            pass = xml_escape(&state.form_password),
            sub = state.form_subscribe,
            rep = state.form_replicas,
            user_disp = if state.form_username.is_empty() {
                "(empty)".to_owned()
            } else {
                xml_escape(&state.form_username)
            },
            sub_disp = if state.form_subscribe { "Subscribed" } else { "Opted out" },
        ),
    )
}

/// Route 07: `/layout` — Adaptive Layouts, Splits, Grids & Block Borders.
#[must_use]
pub fn build_layout_vml(profile: &FyreClientProfile) -> String {
    wrap_vml(
        "Adaptive Layouts & Block Borders",
        "",
        &format!(
            r#"      <Block class="hero" title="Ratatui Block Border Gallery ({cols}×{rows})">
        <Grid columns="4" gap="1">
          <Block style="border(plain); border_fg(#94a3b8)" title="Plain">
            <Text>Single box</Text>
          </Block>
          <Block style="border(rounded); border_fg(#38bdf8)" title="Rounded">
            <Text>Soft corners</Text>
          </Block>
          <Block style="border(double); border_fg(#a78bfa)" title="Double">
            <Text>Elevated</Text>
          </Block>
          <Block style="border(thick); border_fg(#4ade80)" title="Thick">
            <Text>Heavy edge</Text>
          </Block>
        </Grid>
      </Block>
      <Block class="card" title="Proportional HStack Split (30% / 70%)">
        <HStack gap="1">
          <Block style="width(30%); border(rounded); border_fg(#fbbf24)" title="30% Rail">
            <Text>Left rail pane</Text>
            <Text class="muted">width(30%)</Text>
          </Block>
          <Block style="width(70%); border(rounded); border_fg(#38bdf8)" title="70% Workspace">
            <Text>Primary content workspace automatically flexes with terminal width.</Text>
            <Text class="muted">At &lt; 90 cols the outer shell collapses its sidebar into a compact top strip.</Text>
          </Block>
        </HStack>
      </Block>
      <Block class="card" title="Adaptive 3-Column Grid (Auto-Stacks on Narrow Terminals)">
        <Grid columns="3" gap="1">
          <Block class="card accent" title="Tile A"><Text>Auto-responsive cell</Text></Block>
          <Block class="card success" title="Tile B"><Text>Zero clipped borders</Text></Block>
          <Block class="card warning" title="Tile C"><Text>Deterministic layout</Text></Block>
        </Grid>
      </Block>"#,
            cols = profile_cols(profile),
            rows = profile_rows(profile),
        ),
    )
}

/// Route 08: `/collections` — Selectable List, Ratatui Table & Live Tabs.
#[must_use]
pub fn build_collections_vml(state: &ShowcaseState) -> String {
    let tab_body = match state.collections_active_tab.as_str() {
        "metrics" => "Metrics Tab: 0.14ms median commit diff · 100% interned VSS style sharing · 0 allocations on unchanged subtrees.",
        "protocol" => "Protocol Tab: Negotiates Accept: text/ratatui+vml and consumes text/ratatui+vss stylesheets with RFC 9110 parameters.",
        _ => "Overview Tab: Native Ratatui ListState + TableState + Tabs rendered from declarative VML elements.",
    };

    wrap_vml(
        "Lists, Tables & Live Tabs",
        "",
        &format!(
            r#"      <Block class="card accent" title="Live Tabs (Click or Focus + Enter)">
        <VStack gap="1">
          <Tabs id="col-tabs" selected="{tab}">
            <Tab id="tab-overview" value="overview">Overview</Tab>
            <Tab id="tab-metrics" value="metrics">Metrics</Tab>
            <Tab id="tab-protocol" value="protocol">Protocol</Tab>
          </Tabs>
          <Text id="col-tab-content">{tab_body}</Text>
        </VStack>
      </Block>
      <Grid columns="2" gap="1">
        <List id="col-list" title="Selectable Services List" selected="{list_sel}">
          <ListItem id="list-item-0" value="0">fyre-bridge · VML/VSS Parser</ListItem>
          <ListItem id="list-item-1" value="1">fyre-ratatui · Native Renderer</ListItem>
          <ListItem id="list-item-2" value="2">fyre-showcase-kit · 16 Routes</ListItem>
          <ListItem id="list-item-3" value="3">fyre-showcase-cli · Crossterm Loop</ListItem>
        </List>
        <Table id="col-table" title="Ratatui Table (Stateful Highlight)" selected="{tbl_sel}" widths="34%,33%,33%">
          <Row header="true">
            <Cell>Crate</Cell>
            <Cell>Role</Cell>
            <Cell>Status</Cell>
          </Row>
          <Row id="tbl-row-0" value="0">
            <Cell>fyre-bridge</Cell>
            <Cell>VML + VSS</Cell>
            <Cell>Healthy</Cell>
          </Row>
          <Row id="tbl-row-1" value="1">
            <Cell>fyre-ratatui</Cell>
            <Cell>Frame Engine</Cell>
            <Cell>Active</Cell>
          </Row>
          <Row id="tbl-row-2" value="2">
            <Cell>showcase-kit</Cell>
            <Cell>16 Screens</Cell>
            <Cell>Live</Cell>
          </Row>
          <Row id="tbl-row-3" value="3">
            <Cell>showcase-cli</Cell>
            <Cell>TUI Runner</Cell>
            <Cell>Ready</Cell>
          </Row>
        </Table>
      </Grid>"#,
            tab = xml_escape(&state.collections_active_tab),
            tab_body = xml_escape(tab_body),
            list_sel = state.collections_list_selected,
            tbl_sel = state.collections_table_selected,
        ),
    )
}

/// Route 09: `/charts` — Native Ratatui Gauge, LineGauge, Sparkline, BarChart & Braille Canvas.
#[must_use]
pub fn build_charts_vml(state: &ShowcaseState) -> String {
    let spark_csv: String = state
        .chart_spark
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let bars_xml: String = state
        .chart_bars
        .iter()
        .enumerate()
        .map(|(i, (lbl, val))| {
            let color = match i % 5 {
                0 => "#38bdf8",
                1 => "#a78bfa",
                2 => "#4ade80",
                3 => "#fbbf24",
                _ => "#f87171",
            };
            format!(
                "          <Bar label=\"{}\" value=\"{}\" color=\"{}\" />",
                xml_escape(lbl),
                val,
                color
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    wrap_vml(
        "Charts & Braille Canvas",
        "",
        &format!(
            r##"      <Block class="card accent" title="Data Controls">
        <HStack gap="1">
          <Button id="chart-step" variant="primary">Step +10%</Button>
          <Button id="chart-randomize" variant="tonal">Pulse Data</Button>
          <Button id="chart-reset" variant="secondary">Reset</Button>
        </HStack>
      </Block>
      <Grid columns="2" gap="1">
        <Block class="card" title="Gauge &amp; LineGauge">
          <VStack gap="1">
            <Gauge id="chart-gauge-cpu" ratio="{cpu:.2}" label="CPU Cluster {cpu_pct:.0}%" style="gauge_fg(#38bdf8)" />
            <LineGauge id="chart-line-mem" ratio="{mem:.2}" label="Memory Pool {mem_pct:.0}%" style="gauge_fg(#4ade80)" />
            <Sparkline id="chart-sparkline" title="Commit Throughput (ops/s)" data="{spark_csv}" style="fg(#fbbf24); height(4)" />
          </VStack>
        </Block>
        <BarChart id="chart-barchart" title="Pipeline Stage Latency (µs)" barWidth="5" barGap="2" style="height(9)">
{bars_xml}
        </BarChart>
      </Grid>
      <Canvas id="chart-canvas" title="Native Ratatui Canvas (Marker: {marker})" marker="{marker}" xBounds="-100,100" yBounds="-50,50" style="height(9)">
        <CanvasLine x1="-95" y1="0" x2="95" y2="0" color="#475569" />
        <CanvasRect x="-85" y="-36" width="44" height="28" color="#a78bfa" />
        <CanvasCircle x="58" y="0" radius="24" color="#4ade80" />
        <CanvasWave amplitude="30" frequency="0.065" phase="{phase:.2}" color="#38bdf8" animate="false" />
      </Canvas>"##,
            cpu = state.chart_cpu,
            cpu_pct = state.chart_cpu * 100.0,
            mem = state.chart_mem,
            mem_pct = state.chart_mem * 100.0,
            phase = state.chart_wave_phase,
            marker = xml_escape(&state.controls_radio),
        ),
    )
}

/// Route 10: `/animations` — 60fps Tick Motion.
#[must_use]
pub fn build_animations_vml(state: &ShowcaseState, tick: u64) -> String {
    let effective_tick = tick.wrapping_add(state.anim_step_offset);
    let (r1, r2, r3) = animation_race_ratios(effective_tick);

    wrap_vml(
        "60fps Tick Motion & Waves",
        "",
        &format!(
            r##"      <Block class="card accent" title="Motion Controls">
        <HStack gap="1">
          <Button id="anim-toggle" variant="primary">{toggle_lbl}</Button>
          <Button id="anim-step" variant="tonal">Step +5 Ticks</Button>
          <Button id="anim-reset" variant="secondary">Reset Race</Button>
          <Spinner id="anim-spinner" label="Live Tick #{effective_tick}" style="fg(#4ade80)" />
        </HStack>
      </Block>
      <Grid columns="2" gap="1">
        <Block class="card" title="PhaseAnimator &amp; AnimatedCounter">
          <VStack gap="1">
            <PhaseAnimator label="Pipeline" phases="Parse,VSS,Diff,Paint" speed="6" style="fg(#38bdf8)" />
            <HStack gap="2">
              <Text class="muted">Rendered Frames:</Text>
              <AnimatedCounter value="1200" rate="1" suffix=" frames" style="fg(#fbbf24)" />
            </HStack>
          </VStack>
        </Block>
        <Block class="card" title="Animated Progress Race">
          <VStack gap="0">
            <LineGauge id="anim-race-alpha" ratio="{r1:.2}" label="Alpha  {p1:.0}%" style="gauge_fg(#38bdf8)" />
            <LineGauge id="anim-race-beta" ratio="{r2:.2}" label="Beta   {p2:.0}%" style="gauge_fg(#a78bfa)" />
            <LineGauge id="anim-race-gamma" ratio="{r3:.2}" label="Gamma  {p3:.0}%" style="gauge_fg(#4ade80)" />
          </VStack>
        </Block>
      </Grid>
      <Canvas id="anim-canvas" title="Live Braille Sine Wave + Orbital Trace" marker="{marker}" xBounds="-100,100" yBounds="-50,50" style="height(10)">
        <CanvasLine x1="-95" y1="0" x2="95" y2="0" color="#475569" />
        <CanvasWave id="anim-wave-1" amplitude="34" frequency="0.07" phase="0.0" color="#38bdf8" animate="{animate}" />
        <CanvasWave id="anim-wave-2" amplitude="22" frequency="0.11" phase="1.4" color="#a78bfa" animate="{animate}" />
        <CanvasOrbit id="anim-orbit-1" cx="0" cy="0" rx="68" ry="34" color="#4ade80" animate="{animate}" />
      </Canvas>"##,
            toggle_lbl = if state.anim_running { "Pause Motion" } else { "Resume Motion" },
            p1 = r1 * 100.0,
            p2 = r2 * 100.0,
            p3 = r3 * 100.0,
            animate = state.anim_running,
            marker = xml_escape(&state.controls_radio),
        ),
    )
}

/// Route 11: `/navigation` (root, detail-1, detail-2) — History Stack, Modal Popup & Dialogs.
#[must_use]
pub fn build_navigation_vml(
    state: &ShowcaseState,
    subpath: &str,
    history_depth: usize,
    can_back: bool,
) -> String {
    let modal_xml = if state.nav_modal_open {
        r#"      <Modal id="nav-modal" open="true" title="Ratatui Clear Modal Popup">
        <Text>This overlay uses Ratatui's native Clear widget to cleanly erase cells beneath the centered modal box.</Text>
        <Text class="muted">Focus remains interactive while underlying DOM stays preserved.</Text>
        <HStack gap="1">
          <Button id="nav-close-modal" variant="primary">Close Modal</Button>
        </HStack>
      </Modal>"#
    } else {
        ""
    };

    let (heading, copy, push_btn) = match subpath {
        "/navigation/detail-1" => (
            "Detail #1 — Stack Level 2",
            "You pushed /navigation/detail-1 onto the Fyre tab history stack. Push deeper to Detail #2 or pop back.",
            r#"<Button id="nav-push-2" variant="primary">Push Detail #2 →</Button>"#,
        ),
        "/navigation/detail-2" => (
            "Detail #2 — Stack Level 3 (Deepest)",
            "You reached /navigation/detail-2! Use Go Back to step back to Detail #1 or Pop to Root to unwind the entire stack.",
            r#"<Badge variant="success">DEPTH 3</Badge>"#,
        ),
        _ => (
            "Navigation Root — Stack Level 1",
            "Push nested routes onto the tab history stack, open a Clear-backed Modal popup, or trigger a native Confirm dialog.",
            r#"<Button id="nav-push-1" variant="primary">Push Detail #1 →</Button>"#,
        ),
    };

    wrap_vml(
        heading,
        "",
        &format!(
            r#"      <Block class="hero" title="{heading}">
        <Text>{copy}</Text>
        <Text class="muted">Active Path: <Span style="fg(#38bdf8); bold()">{subpath}</Span> · History Depth: <Span style="fg(#4ade80); bold()">{history_depth}</Span> · Can Go Back: {can_back}</Text>
      </Block>
      <Block class="card accent" title="Stack Navigation">
        <HStack gap="1">
          {push_btn}
          <Button id="nav-go-back" variant="secondary">← Go Back</Button>
          <Button id="nav-pop-root" variant="tonal">⤒ Pop to Root</Button>
        </HStack>
      </Block>
      <Block class="card" title="Overlays &amp; Dialogs">
        <HStack gap="1">
          <Button id="nav-open-modal" variant="outlined">Open Modal Popup</Button>
          <Button id="nav-open-dialog" variant="secondary">Open Confirm Dialog</Button>
        </HStack>
        <Text id="nav-dlg-status" class="muted">{dlg_status}</Text>
      </Block>
{modal_xml}"#,
            dlg_status = xml_escape(&state.nav_last_dialog),
        ),
    )
}

/// Route 12: `/lifecycle` — VML `<head>` Lifecycle Templates & PWA Offline Cache.
#[must_use]
pub fn build_lifecycle_vml(
    state: &ShowcaseState,
    offline: bool,
    cached_count: usize,
) -> String {
    let head_templates = r#"    <template name="disconnected" presentation="overlay">
      <VStack gap="1">
        <Heading>Offline — Route Not In PWA Cache</Heading>
        <Text>Reason: <Text context="errorMessage" /></Text>
        <Text class="muted">Failed URL: <Text context="failedURL" /></Text>
        <HStack gap="1">
          <Button id="tpl-retry-offline" action="retry" variant="primary">Retry Connection</Button>
          <Button id="tpl-back-offline" action="back" variant="secondary">Go Back</Button>
        </HStack>
      </VStack>
    </template>
    <template name="error" presentation="overlay">
      <VStack gap="1">
        <Heading>Service Error (HTTP <Text context="statusCode" />)</Heading>
        <Text context="errorMessage" />
        <Text class="muted">Target URL: <Text context="failedURL" /></Text>
        <HStack gap="1">
          <Button id="tpl-retry-err" action="retry" variant="primary">Retry Route</Button>
          <Button id="tpl-back-err" action="back" variant="secondary">Go Back</Button>
        </HStack>
      </VStack>
    </template>"#;

    wrap_vml(
        "Lifecycle Templates & Offline PWA Cache",
        head_templates,
        &format!(
            r#"      <Block class="hero" title="VML §5 4-Tier Lifecycle Templates &amp; PWA Cache">
        <Text>Tier Cascade: <Span style="fg(#38bdf8); bold()">1. Live &lt;head&gt;</Span> &gt; <Span style="fg(#a78bfa); bold()">2. Persisted &lt;head&gt;</Span> &gt; <Span style="fg(#fbbf24); bold()">3. App-Bundled</Span> &gt; <Span style="fg(#94a3b8); bold()">4. Built-In</Span></Text>
        <Text id="life-status" class="success">Status: {status_note} · Network: {net} · Cached Routes: {cached_count}</Text>
      </Block>
      <Block class="card accent" title="Simulate Network &amp; HTTP States">
        <HStack gap="1">
          <Button id="life-online" variant="primary">Go Online</Button>
          <Button id="life-cache-hit" variant="tonal">Offline Cache Hit</Button>
          <Button id="life-cache-miss" variant="warning">Offline Cache Miss</Button>
          <Button id="life-http-503" variant="danger">HTTP 503 Error</Button>
        </HStack>
      </Block>
      <Block class="card" title="How Local Recovery Works">
        <Text>Both &lt;template name="disconnected"&gt; and &lt;template name="error"&gt; are declared inside this route's &lt;head&gt;.</Text>
        <Text class="muted">When offline cache misses or HTTP 503 triggers, Fyre renders the overlay with live context="errorMessage|statusCode|failedURL" bindings and local Retry/Back buttons.</Text>
      </Block>"#,
            status_note = xml_escape(&state.lifecycle_status_note),
            net = if offline { "OFFLINE" } else { "ONLINE" },
        ),
    )
}

/// Cached offline route served during `/lifecycle` Offline Cache Hit.
#[must_use]
pub fn build_lifecycle_cached_vml() -> String {
    wrap_vml(
        "PWA Offline Cache Hit",
        "",
        r#"      <Block class="hero" title="PWA Offline Cache HIT">
        <Badge variant="success">SERVED FROM LOCAL PWA CACHE</Badge>
        <Text>This route (/lifecycle/cached) was pre-cached and rendered cleanly while the host is completely OFFLINE.</Text>
        <HStack gap="1">
          <Button id="life-back-home" variant="primary">Back to /lifecycle</Button>
          <Button id="life-online" variant="tonal">Reconnect Online</Button>
        </HStack>
      </Block>"#,
    )
}

/// Route 13: `/resiliency` — Fault Isolation & Diagnostics Lab.
#[must_use]
pub fn build_resiliency_vml(state: &ShowcaseState, diag_count: usize, diag_lines: &[String]) -> String {
    let fault_markup = match state.resiliency_fault {
        ResiliencyFault::None => {
            r#"        <Text class="success">All widgets and VSS modifiers on this page are valid — 0 diagnostics.</Text>"#
        }
        ResiliencyFault::UnknownTag => {
            r#"        <HoloWidget>Injected unknown widget payload</HoloWidget>
        <Text class="success">Sibling widget below unknown tag still renders cleanly!</Text>"#
        }
        ResiliencyFault::CasingTypo => {
            r#"        <text>Lowercase tag typo caught by case-sensitive VML renderer</text>
        <block>Lowercase block typo isolated safely</block>"#
        }
        ResiliencyFault::InvalidModifier => {
            r#"        <Block style="glow_turbo(9000); fg(notacolor); border(rounded)" title="Invalid Modifier Sandbox">
          <Text>Valid border(rounded) still applied even after bad modifiers were warned &amp; skipped!</Text>
        </Block>"#
        }
        ResiliencyFault::All => {
            r#"        <HoloWidget>Unknown element</HoloWidget>
        <text>Case typo element</text>
        <Block style="glow_turbo(9000); border(rounded)" title="Combined Fault Isolation">
          <Text class="success">Page stays 100% interactive with zero panics.</Text>
        </Block>"#
        }
    };

    let (diags_class, diags_text) = if diag_lines.is_empty() {
        (
            "muted",
            "No active diagnostics. Inject a fault above to observe live non-fatal isolation."
                .to_owned(),
        )
    } else {
        (
            "warning",
            diag_lines
                .iter()
                .take(5)
                .map(|d| format!("! {d}"))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    };
    let diags_xml = format!(
        "        <Text id=\"res-diag-stream\" class=\"{diags_class}\">{}</Text>",
        xml_escape(&diags_text)
    );

    wrap_vml(
        "Fault Isolation & Diagnostics Lab",
        "",
        &format!(
            r#"      <Block class="card accent" title="Inject Non-Fatal Fault Scenario">
        <HStack gap="1">
          <Button id="res-fault-clean" variant="{v_clean}">Clean</Button>
          <Button id="res-fault-unknown" variant="{v_unk}">Unknown Tag</Button>
          <Button id="res-fault-casing" variant="{v_case}">Casing Typo</Button>
          <Button id="res-fault-mod" variant="{v_mod}">Bad Modifier</Button>
          <Button id="res-fault-all" variant="{v_all}">All Faults</Button>
        </HStack>
        <Text class="muted">Active Scenario: <Span style="fg(#fbbf24); bold()">{fault_lbl}</Span> · Live Diagnostics: <Span id="res-diag-count" style="fg(#38bdf8); bold()">{diag_count}</Span></Text>
      </Block>
      <Block class="card" title="Fault Isolation Sandbox (Zero Panics)">
{fault_markup}
      </Block>
      <Block class="card warning" title="Live Diagnostics Stream">
{diags_xml}
      </Block>"#,
            v_clean = if state.resiliency_fault == ResiliencyFault::None { "primary" } else { "secondary" },
            v_unk = if state.resiliency_fault == ResiliencyFault::UnknownTag { "primary" } else { "secondary" },
            v_case = if state.resiliency_fault == ResiliencyFault::CasingTypo { "primary" } else { "secondary" },
            v_mod = if state.resiliency_fault == ResiliencyFault::InvalidModifier { "primary" } else { "secondary" },
            v_all = if state.resiliency_fault == ResiliencyFault::All { "danger" } else { "secondary" },
            fault_lbl = xml_escape(state.resiliency_fault.label()),
        ),
    )
}

/// Route 14: `/benchmark` — 200-Op Live RenderCommit Burst Benchmark.
#[must_use]
pub fn build_benchmark_vml(state: &ShowcaseState) -> String {
    let rows_left: String = state
        .bench_rows
        .iter()
        .enumerate()
        .take(10)
        .map(|(idx, text)| {
            format!(
                "          <Text id=\"bench-row-{idx}\">{}</Text>",
                xml_escape(text)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    let rows_right: String = state
        .bench_rows
        .iter()
        .enumerate()
        .skip(10)
        .take(10)
        .map(|(idx, text)| {
            format!(
                "          <Text id=\"bench-row-{idx}\">{}</Text>",
                xml_escape(text)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    let throughput = if state.bench_total_us > 0 {
        #[allow(clippy::cast_precision_loss)]
        let ops_sec = (state.bench_ops as f64) / (state.bench_total_us as f64 / 1_000_000.0);
        format!("{ops_sec:.0} ops/s")
    } else {
        "Not run yet".to_owned()
    };

    wrap_vml(
        "200-Op Live RenderCommit Burst",
        "",
        &format!(
            r#"      <Block class="hero" title="Atomic RenderCommit Burst Benchmark (200 × RenderOp::SetText)">
        <HStack gap="1">
          <Button id="bench-run-200" variant="primary">Run 200-Op Burst</Button>
          <Button id="bench-reset" variant="secondary">Reset</Button>
          <Badge id="bench-runs-badge" variant="accent">RUNS: {runs}</Badge>
        </HStack>
        <Text id="bench-summary" class="success">Ops: {ops} · Total: {total_us} µs · p50: {p50} µs · p95: {p95} µs · Max: {max_us} µs · {throughput}</Text>
      </Block>
      <Grid columns="2" gap="1">
        <Block class="card" title="Live Mutated Rows 01–10">
{rows_left}
        </Block>
        <Block class="card" title="Live Mutated Rows 11–20">
{rows_right}
        </Block>
      </Grid>"#,
            runs = state.bench_runs,
            ops = state.bench_ops,
            total_us = state.bench_total_us,
            p50 = state.bench_p50_us,
            p95 = state.bench_p95_us,
            max_us = state.bench_max_us,
            throughput = xml_escape(&throughput),
        ),
    )
}

/// Route 15: `/media` — `<AsyncImage>` half-block/ASCII terminal renderer & `<Image>` icons.
#[must_use]
pub fn build_media_vml(state: &ShowcaseState, profile: &FyreClientProfile) -> String {
    let (src, alt, caption) = match state.media_sample.as_str() {
        "spectrum" => (
            "fyre://sample/spectrum",
            "TrueColor RGB gradient spectrum",
            "Procedural 32x16 TrueColor spectrum rendered via half-block ▀/▄ cells",
        ),
        "topology" => (
            "fyre://sample/topology",
            "Wavefront network topology map",
            "Waveform topology bitmap with bounded 64-entry / 4 MiB LRU image cache",
        ),
        "checker" => (
            "fyre://sample/checker",
            "Calibration checkerboard bitmap",
            "High-contrast calibration pattern adapting cleanly to Ansi256 & Mono ASCII",
        ),
        "broken" => (
            "https://offline.invalid/missing-asset.png",
            "Remote artwork unavailable — safe alt fallback rendered",
            "Demonstrates graceful alt-text fallback when a remote HTTP asset fails",
        ),
        _ => (
            "fyre://sample/ember",
            "Fyre Ember radial glow bitmap",
            "Fyre Ember radial bitmap — 2 vertical pixels per terminal cell via ▀/▄",
        ),
    };
    let mode = if profile_unicode(profile) && profile_color_depth(profile) != fyre_bridge::FyreColorDepth::Mono {
        "Half-Block TrueColor (▀/▄)"
    } else {
        "ASCII Luminance Ramp ( .:-=+*#%@)"
    };
    let btn_var = |name: &str| {
        if state.media_sample == name { "primary" } else { "secondary" }
    };

    wrap_vml(
        "Media, AsyncImage & Icons",
        "",
        &format!(
            r#"      <Block class="hero" title="Terminal Media — &lt;AsyncImage&gt; &amp; &lt;Image systemName&gt;">
        <Text>Mode: <Span style="fg(#38bdf8); bold()">{mode}</Span> · Sample: <Span style="fg(#fbbf24); bold()">{sample}</Span></Text>
        <HStack gap="1">
          <Button id="media-sample-ember" variant="{v_ember}">Ember</Button>
          <Button id="media-sample-spectrum" variant="{v_spec}">Spectrum</Button>
          <Button id="media-sample-topology" variant="{v_topo}">Topology</Button>
          <Button id="media-sample-checker" variant="{v_chk}">Checker</Button>
          <Button id="media-sample-broken" variant="{v_brk}">Alt Fallback</Button>
        </HStack>
      </Block>
      <Grid columns="2" gap="1">
        <Block class="card accent" title="AsyncImage Preview">
          <AsyncImage id="media-preview" src="{src}" alt="{alt}" style="height(7)" />
          <Text class="muted">{caption}</Text>
        </Block>
        <Block class="card" title="System Icon Catalog (&lt;Image systemName&gt;)">
          <VStack gap="0">
            <HStack gap="2">
              <Image systemName="sparkles" label="sparkles" />
              <Image systemName="flame.fill" label="flame.fill" />
            </HStack>
            <HStack gap="2">
              <Image systemName="bolt.fill" label="bolt.fill" />
              <Image systemName="checkmark.circle.fill" label="checkmark" />
            </HStack>
            <HStack gap="2">
              <Image systemName="exclamationmark.triangle" label="warning" />
              <Image systemName="wifi" label="wifi" />
            </HStack>
            <HStack gap="2">
              <Image systemName="folder.fill" label="folder.fill" />
              <Image systemName="terminal" label="terminal" />
            </HStack>
            <HStack gap="2">
              <Image systemName="lock.fill" label="lock.fill" />
              <Image systemName="cpu" label="cpu" />
            </HStack>
            <HStack gap="2">
              <Image systemName="globe" label="globe" />
              <Image systemName="doc.on.doc" label="clipboard" />
            </HStack>
          </VStack>
        </Block>
      </Grid>"#,
            sample = xml_escape(&state.media_sample),
            v_ember = btn_var("ember"),
            v_spec = btn_var("spectrum"),
            v_topo = btn_var("topology"),
            v_chk = btn_var("checker"),
            v_brk = btn_var("broken"),
        ),
    )
}

/// Route 16: `/indicators` — Gauges, ProgressBar, Spinner, StatusBadge & WAI-ARIA live regions.
#[must_use]
pub fn build_indicators_vml(state: &ShowcaseState) -> String {
    let pct = (state.ind_progress * 100.0).round();
    let indet_attr = if state.ind_indeterminate { "true" } else { "false" };
    let status_lbl = match state.ind_status.as_str() {
        "degraded" => "Degraded Latency",
        "syncing" => "Syncing State",
        "offline" => "Offline Mode",
        "error" => "Shard Error",
        _ => "Cluster Online",
    };

    wrap_vml(
        "Gauges, Progress & Status Indicators",
        "",
        &format!(
            r#"      <Block class="hero" title="Indicators — Gauges, ProgressBar, Spinner &amp; StatusBadge">
        <HStack gap="1">
          <Button id="ind-dec" variant="secondary">-10%</Button>
          <Button id="ind-inc" variant="primary">+10%</Button>
          <Button id="ind-toggle-indet" variant="tonal">Indeterminate: {indet_lbl}</Button>
          <Button id="ind-cycle-status" variant="outlined">Cycle Status</Button>
          <Button id="ind-reset" variant="secondary">Reset</Button>
        </HStack>
        <Text id="ind-aria-live" role="status" aria-live="polite" class="success">{aria_note}</Text>
      </Block>
      <Block class="card accent" title="Determinate &amp; Indeterminate Progress">
        <Gauge id="ind-gauge" ratio="{ratio:.2}" label="Release Rollout ({pct:.0}%)" />
        <LineGauge id="ind-line-gauge" ratio="{ratio:.2}" label="Sync Pipeline" />
        <ProgressBar id="ind-progress" ratio="{ratio:.2}" indeterminate="{indet_attr}" label="Worker Batch" />
        <HStack gap="2">
          <Spinner label="Active Heartbeat" />
          <StatusBadge id="ind-live-badge" status="{live_status}" label="{status_lbl}" />
        </HStack>
      </Block>
      <Block class="card" title="Semantic StatusBadge Gallery">
        <HStack gap="2">
          <StatusBadge status="online" label="Online" />
          <StatusBadge status="warn" label="Degraded" />
          <StatusBadge status="syncing" label="Syncing" />
          <StatusBadge status="offline" label="Offline" />
          <StatusBadge status="error" label="Critical" />
        </HStack>
      </Block>"#,
            ratio = state.ind_progress.clamp(0.0, 1.0),
            indet_lbl = if state.ind_indeterminate { "ON" } else { "OFF" },
            live_status = xml_escape(&state.ind_status),
            aria_note = xml_escape(&state.ind_aria_note),
        ),
    )
}
