<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/fyre-project/fyre-brand/main/svg/fyre-lockup-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/fyre-project/fyre-brand/main/svg/fyre-lockup-light.svg" />
    <img alt="fyre" src="https://raw.githubusercontent.com/fyre-project/fyre-brand/main/svg/fyre-lockup-dark.svg" height="64" />
  </picture>
</p>

# Fyre Ratatui

A native **Ratatui 0.30.2** (`crossterm 0.29.0`) runtime for **VML (`text/ratatui+vml`)** and **View Style Sheets (`text/ratatui+vss` & `text/vss`)** in pure Rust.

Fyre Ratatui translates live server-driven VML trees, atomic `RenderOp` diffs, and VSS 1.0 Core stylesheets into cell-diffed, keyboard- and mouse-driven Terminal UIs with native Ratatui `Table`, `List`, `Gauge`, `LineGauge`, `Sparkline`, `BarChart`, and Braille `Canvas` widgets across macOS, Linux, Windows, `tmux`, and SSH.

## Media Types & Dialect

| Concept | Value |
| --- | --- |
| **Dialect** | `ratatui` |
| **VML Media Type** | `text/ratatui+vml` (legacy alias `application/ratatui+vml`) |
| **VSS Media Type** | `text/ratatui+vss` (legacy alias `application/ratatui+vss`, generic `text/vss`) |
| **Doctype** | `<!doctype ratatui+vml>` (or `<!doctype vml>`) |
| **Accept Header** | `Accept: text/ratatui+vml; target=desktop; color-depth=truecolor; color-scheme=dark; cols=120; rows=36; unicode=true; mouse=true; locale=en-US; os=macos` |

## Architecture

| Crate | Purpose |
| --- | --- |
| **`crates/fyre-bridge`** | Zero-dependency Rust bridge crate delegating VML 2.0 parsing/serialization (with strict XXE/DTD guards), VSS 1.0 Core cascade resolution (`@import`, `@layer`, `@media`, `@supports`, `&` nesting, `--*` tokens, `var()`, `attr()`, `reset;`, interned `style_table` diffs), RFC 9110 `FyreClientProfile` negotiation, and `LocalVmlMockHost` over `FYRE_WIRE_V1` FFI to the shared Zig `crane-mock` static library (`libcrane_mock.a`), paired with VML §5 4-tier `FyreLifecycleTemplateStore`. |
| **`crates/fyre-ratatui`** | O(1) reactive `FyreStore`, authentic Ratatui VSS modifier parser (`RatatuiResolvedStyle`), `FyreTabSession` / `FyreEngine`, native Ratatui `Frame` widget renderer (layouts, typography, controls, `Table`, `List`, `Gauge`, `LineGauge`, `Sparkline`, `BarChart`, Braille `Canvas`, animations, `Clear`-backed modals/dialogs/lifecycle overlays), mouse hit-testing, and `TestBackend` snapshot/ANSI helpers. |
| **`crates/fyre-showcase-kit`** | Interactive **14-screen showcase** (`ShowcaseApp`, `ShowcaseController`, fixtures, `/styles/ratatui.vss` + `/styles/tokens.vss`), adaptive sidebar (`>= 90` cols) / compact top strip (`< 90` cols), and 3-tab Source Inspector (`i`). |
| **`crates/fyre-showcase-cli`** | `fyre-ratatui` binary with panic-safe `crossterm` event loop and deterministic headless `TestBackend` `--dump` mode. |

## 14-Screen Showcase Catalog

| # | Route | Screen | Highlights |
| --- | --- | --- | --- |
| 01 | `/counter` | Counter & Live Diffs | Atomic `RenderOp::SetText` diffs, commit latency telemetry & history log |
| 02 | `/terminal-native` | Terminal Native | RFC 9110 `Accept: text/ratatui+vml` negotiation (`Desktop`, `Narrow`, `SSH 256`, `Mono`, `Light`) |
| 03 | `/vss` | View Style Sheets (VSS) | `/styles/ratatui.vss` + `@import /styles/tokens.vss` + inline `<style>`, `@layer`, `@media`, `@supports`, `&` nesting, `var()`, `attr()`, `reset;` |
| 04 | `/typography` | Typography & Formatters | Nested `<Span>` styles, `<Markdown>`, `<Badge>`, `<Code>`, currency/percent/number formatters |
| 05 | `/controls` | Controls & Dialogs | Button variants, `Checkbox`, `RadioGroup`, live echo, and `Clear`-backed `Alert`/`Confirm`/`Prompt` dialogs |
| 06 | `/forms` | Interactive Forms | Two-way `TextInput`, password masking, `Checkbox`, `Stepper`, live echo & Reset |
| 07 | `/layout` | Adaptive Layouts | `VStack`, `HStack`, `Grid`, and `Block` borders (`plain`, `rounded`, `double`, `thick`) |
| 08 | `/collections` | Lists, Tables & Tabs | Selectable `List`, native Ratatui `Table`, and live `Tabs` filtering |
| 09 | `/charts` | Charts & Braille Canvas | Native `Gauge`, `LineGauge`, `Sparkline`, `BarChart`, and Braille `Canvas` shapes/sine wave |
| 10 | `/animations` | 60fps Tick Motion | Animated `Spinner`, `PhaseAnimator`, `AnimatedCounter`, Braille wave & orbital trace |
| 11 | `/navigation` | History & Modals | History stack (`Detail #1` → `Detail #2` → `Go Back` → `Pop to Root`), `Clear` `Modal`, and dialogs |
| 12 | `/lifecycle` | Lifecycle & PWA | VML `<head>` lifecycle templates, PWA offline cache hit/miss, HTTP 503 error recovery & `action="retry"` |
| 13 | `/resiliency` | Resiliency Lab | Fault-isolated unknown tags, casing typos, and invalid modifiers with live diagnostics |
| 14 | `/benchmark` | 200-Op Burst Benchmark | 200 atomic `RenderOp::SetText` mutations across 20 live rows with nearest-rank `p50`/`p95` latency |

## Quick Start

### Prerequisites

- **Rust 1.85+** (Rust 2024 edition)

### Run, Test, Lint, and Dump

```bash
# Run full workspace test suite
./scripts/run-showcase.sh test

# Strict clippy check (-D warnings)
./scripts/run-showcase.sh clippy

# Build release/debug binary
./scripts/run-showcase.sh build

# Launch the interactive 14-screen showcase
./scripts/run-showcase.sh run --route /vss

# Deterministic headless TestBackend dumps
./scripts/run-showcase.sh dump --route /vss --cols 120 --rows 36
./scripts/run-showcase.sh dump --route /charts --cols 120 --rows 36 --ansi
./scripts/run-showcase.sh dump --route /terminal-native --cols 64 --rows 22 --target narrow
```

### Rendering `text/ratatui+vml` & `text/ratatui+vss` in Rust

```rust
use fyre_bridge::LocalVmlMockHost;
use fyre_ratatui::{FyreEngine, render_to_string};

let mut host = LocalVmlMockHost::new();
host.register_stylesheet(
    "/styles/app.vss",
    "text/ratatui+vss",
    r#"@layer components {
        .hero { border(rounded); border_fg(#38bdf8); padding(1); }
    }"#,
);
host.register_static_route(
    "/hello",
    r#"<!doctype ratatui+vml>
    <vml>
      <head>
        <title>Hello Fyre</title>
        <link rel="stylesheet" type="text/ratatui+vss" href="/styles/app.vss" />
      </head>
      <body>
        <Block class="hero" title="Fyre Ratatui">
          <VStack gap="1">
            <Text style="bold(); fg(#f8fafc)">Hello from Fyre Ratatui</Text>
            <Button id="btn-ping" variant="primary">Ping Host</Button>
          </VStack>
        </Block>
      </body>
    </vml>"#,
);

let mut engine = FyreEngine::new(host);
let tab_id = engine.open_tab("https://app.fyre.local/hello");
let frame = render_to_string(engine.session(tab_id).unwrap(), 100, 24);
println!("{frame}");
```

## Keybindings

- `↑`/`↓` or `j`/`k` — Navigate routes (sidebar) or scroll/select rows (canvas)
- `Tab` / `Shift+Tab` — Switch focus and cycle interactive controls
- `Enter` / `Space` — Activate focused button, checkbox, radio, tab, or link
- `←`/`→` or `-`/`+` — Adjust focused `Slider` / `Stepper`
- `i` — Toggle live **Source Inspector** (`1: VML` · `2: ratatui.vss` · `3: tokens.vss`)
- `r` — Reload current route / retry failed navigation
- `[` / `]` — Previous / next showcase route
- Mouse click & scroll wheel supported natively
- `q` / `Ctrl+C` — Quit

## Specifications & Shared Engine

- **VML 2.0 Specification (`text/ratatui+vml`)**: https://github.com/fyre-project/vml-spec
- **VSS 1.0 Specification (`text/ratatui+vss` & `text/vss`)**: https://github.com/fyre-project/vss-spec
- **Shared Zig Mock Crane Engine (`crane-mock`)**: https://github.com/fyre-project/crane-mock (refresh vendored static libraries via `./scripts/sync-crane-mock.sh`)
- **Fyre Client Specification & Skill**: https://github.com/fyre-project/client-spec
