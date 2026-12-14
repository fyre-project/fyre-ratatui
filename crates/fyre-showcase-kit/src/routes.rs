//! Showcase route registry and terminal target presets for the 16-screen Ratatui showcase.

use fyre_bridge::{FyreClientProfile, FyreColorDepth, FyreColorScheme};
use fyre_ratatui::FYRE_DIALECT;

/// All 16 interactive screens in the Fyre Ratatui Showcase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShowcaseRoute {
    /// 01: Counter & Live Atomic Diffs.
    Counter,
    /// 02: Terminal Native Negotiation (`Accept: text/ratatui+vml`).
    TerminalNative,
    /// 03: View Style Sheets (VSS 1.0 Core).
    Vss,
    /// 04: Text, Inline Spans, Markdown & Formatters.
    Typography,
    /// 05: Buttons, Toggles, Radios & Dialogs.
    Controls,
    /// 06: Interactive Forms & Control State.
    Forms,
    /// 07: Adaptive Layouts, Splits, Grids & Borders.
    Layout,
    /// 08: Selectable List, Ratatui Table & Live Tabs.
    Collections,
    /// 09: Native Ratatui Gauge, LineGauge, Sparkline, BarChart & Braille Canvas.
    Charts,
    /// 10: 60fps Tick Motion (Spinner, PhaseAnimator, AnimatedCounter, Braille Wave).
    Animations,
    /// 11: Navigation History Stack, Modal Popup & Dialogs.
    Navigation,
    /// 12: VML `<head>` Lifecycle Templates & PWA Offline Cache.
    Lifecycle,
    /// 13: Fault Isolation & Diagnostics Lab.
    Resiliency,
    /// 14: 200-Op Live RenderCommit Burst Benchmark.
    Benchmark,
    /// 15: Terminal Media (`<AsyncImage>` Half-Block/ASCII & `<Image>` Icons).
    Media,
    /// 16: Indicators (`<Gauge>`, `<LineGauge>`, `<ProgressBar>`, `<Spinner>`, `<StatusBadge>`).
    Indicators,
}

impl ShowcaseRoute {
    /// Ordered list of all 16 showcase routes.
    pub const ALL: [Self; 16] = [
        Self::Counter,
        Self::TerminalNative,
        Self::Vss,
        Self::Typography,
        Self::Controls,
        Self::Forms,
        Self::Layout,
        Self::Collections,
        Self::Charts,
        Self::Animations,
        Self::Navigation,
        Self::Lifecycle,
        Self::Resiliency,
        Self::Benchmark,
        Self::Media,
        Self::Indicators,
    ];

    /// Canonical route path (e.g. `"/vss"`).
    #[must_use]
    pub const fn path(self) -> &'static str {
        match self {
            Self::Counter => "/counter",
            Self::TerminalNative => "/terminal-native",
            Self::Vss => "/vss",
            Self::Typography => "/typography",
            Self::Controls => "/controls",
            Self::Forms => "/forms",
            Self::Layout => "/layout",
            Self::Collections => "/collections",
            Self::Charts => "/charts",
            Self::Animations => "/animations",
            Self::Navigation => "/navigation",
            Self::Lifecycle => "/lifecycle",
            Self::Resiliency => "/resiliency",
            Self::Benchmark => "/benchmark",
            Self::Media => "/media",
            Self::Indicators => "/indicators",
        }
    }

    /// Full screen title shown in header bar.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Counter => "Counter & Live Atomic Diffs",
            Self::TerminalNative => "Terminal Native Negotiation",
            Self::Vss => "View Style Sheets (VSS 1.0)",
            Self::Typography => "Typography, Markdown & Formats",
            Self::Controls => "Controls, Radios & Dialogs",
            Self::Forms => "Forms & Control State",
            Self::Layout => "Adaptive Layouts & Borders",
            Self::Collections => "Lists, Tables & Live Tabs",
            Self::Charts => "Charts & Braille Canvas",
            Self::Animations => "60fps Tick Motion & Waves",
            Self::Navigation => "History Stack & Modals",
            Self::Lifecycle => "Lifecycle Templates & Cache",
            Self::Resiliency => "Fault Isolation & Diagnostics",
            Self::Benchmark => "200-Op RenderCommit Burst",
            Self::Media => "Media, AsyncImage & Icons",
            Self::Indicators => "Indicators & Status",
        }
    }

    /// Compact sidebar label (fits cleanly inside 24 columns).
    #[must_use]
    pub const fn sidebar_label(self) -> &'static str {
        match self {
            Self::Counter => "01 Counter & Diffs",
            Self::TerminalNative => "02 Terminal Native",
            Self::Vss => "03 VSS 1.0 Styles",
            Self::Typography => "04 Typography & MD",
            Self::Controls => "05 Controls & Dlgs",
            Self::Forms => "06 Forms & Inputs",
            Self::Layout => "07 Adaptive Layout",
            Self::Collections => "08 Lists & Tables",
            Self::Charts => "09 Charts & Canvas",
            Self::Animations => "10 Tick Motion",
            Self::Navigation => "11 History & Modal",
            Self::Lifecycle => "12 Lifecycle/PWA",
            Self::Resiliency => "13 Resiliency Lab",
            Self::Benchmark => "14 200-Op Bench",
            Self::Media => "15 Media & Icons",
            Self::Indicators => "16 Indicators",
        }
    }

    /// Short label for compact narrow top route bar.
    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Counter => "Counter",
            Self::TerminalNative => "Terminal",
            Self::Vss => "VSS 1.0",
            Self::Typography => "Type",
            Self::Controls => "Controls",
            Self::Forms => "Forms",
            Self::Layout => "Layout",
            Self::Collections => "Tables",
            Self::Charts => "Charts",
            Self::Animations => "Motion",
            Self::Navigation => "Nav",
            Self::Lifecycle => "Offline",
            Self::Resiliency => "Faults",
            Self::Benchmark => "Bench",
            Self::Media => "Media",
            Self::Indicators => "Status",
        }
    }

    /// Zero-based index in [`Self::ALL`].
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Counter => 0,
            Self::TerminalNative => 1,
            Self::Vss => 2,
            Self::Typography => 3,
            Self::Controls => 4,
            Self::Forms => 5,
            Self::Layout => 6,
            Self::Collections => 7,
            Self::Charts => 8,
            Self::Animations => 9,
            Self::Navigation => 10,
            Self::Lifecycle => 11,
            Self::Resiliency => 12,
            Self::Benchmark => 13,
            Self::Media => 14,
            Self::Indicators => 15,
        }
    }

    /// Next route in circular order.
    #[must_use]
    pub const fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    /// Previous route in circular order.
    #[must_use]
    pub const fn prev(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    /// Resolves a URL/route path (including sub-routes like `/navigation/detail-1`) to its top-level route.
    #[must_use]
    pub fn from_path(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().trim_end_matches('/');
        let normalized = if trimmed.is_empty() { "/" } else { trimmed };
        if normalized.starts_with("/navigation") {
            return Some(Self::Navigation);
        }
        if normalized.starts_with("/lifecycle") {
            return Some(Self::Lifecycle);
        }
        Self::ALL.into_iter().find(|r| r.path() == normalized)
    }
}

/// Interactive terminal capability presets for `/terminal-native` and `--target`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetPreset {
    /// Desktop TrueColor dark terminal (`120×36`).
    Desktop,
    /// Narrow pane / mobile SSH terminal (`64×22`).
    Narrow,
    /// Remote SSH 256-color terminal (`100×32`).
    Ssh,
    /// Monochrome / NO_COLOR ASCII terminal (`80×24`).
    Mono,
    /// Light-theme TrueColor desktop terminal (`120×36`).
    Light,
}

impl TargetPreset {
    /// Parses a CLI `--target` token into a [`TargetPreset`].
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "desktop" | "dark" => Some(Self::Desktop),
            "narrow" | "mobile" | "compact" => Some(Self::Narrow),
            "ssh" | "256" | "ansi256" => Some(Self::Ssh),
            "mono" | "monochrome" | "dumb" | "ascii" => Some(Self::Mono),
            "light" => Some(Self::Light),
            _ => None,
        }
    }

    /// Human-readable preset name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop 120×36",
            Self::Narrow => "Narrow 64×22",
            Self::Ssh => "SSH 256-Color",
            Self::Mono => "Monochrome ASCII",
            Self::Light => "Light Theme",
        }
    }

    /// Short pill label for header bar button.
    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop",
            Self::Narrow => "Narrow",
            Self::Ssh => "SSH-256",
            Self::Mono => "Mono",
            Self::Light => "Light",
        }
    }

    /// Cycles to the next target preset.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Desktop => Self::Narrow,
            Self::Narrow => Self::Ssh,
            Self::Ssh => Self::Mono,
            Self::Mono => Self::Light,
            Self::Light => Self::Desktop,
        }
    }

    /// Constructs the [`FyreClientProfile`] corresponding to this preset.
    #[must_use]
    pub fn to_profile(self) -> FyreClientProfile {
        match self {
            Self::Desktop => {
                let mut profile = FyreClientProfile::terminal(FYRE_DIALECT, 120, 36);
                profile.color_depth = Some(FyreColorDepth::TrueColor);
                profile.color_scheme = FyreColorScheme::Dark;
                profile.unicode = Some(true);
                profile.mouse = Some(true);
                profile.reduced_motion = false;
                profile
                    .extra_params
                    .insert("term".to_owned(), "xterm-256color".to_owned());
                profile
            }
            Self::Narrow => {
                let mut profile = FyreClientProfile::terminal(FYRE_DIALECT, 64, 22);
                profile.color_depth = Some(FyreColorDepth::TrueColor);
                profile.color_scheme = FyreColorScheme::Dark;
                profile.unicode = Some(true);
                profile.mouse = Some(true);
                profile.reduced_motion = false;
                profile
                    .extra_params
                    .insert("term".to_owned(), "xterm-256color".to_owned());
                profile
            }
            Self::Ssh => {
                let mut profile = FyreClientProfile::terminal(FYRE_DIALECT, 100, 32);
                profile.color_depth = Some(FyreColorDepth::Ansi256);
                profile.color_scheme = FyreColorScheme::Dark;
                profile.unicode = Some(true);
                profile.mouse = Some(false);
                profile.os = "linux".to_owned();
                profile.reduced_motion = false;
                profile
                    .extra_params
                    .insert("term".to_owned(), "xterm-256color".to_owned());
                profile
            }
            Self::Mono => {
                let mut profile = FyreClientProfile::terminal(FYRE_DIALECT, 80, 24);
                profile.color_depth = Some(FyreColorDepth::Mono);
                profile.color_scheme = FyreColorScheme::Dark;
                profile.unicode = Some(false);
                profile.mouse = Some(false);
                profile.os = "linux".to_owned();
                profile.reduced_motion = true;
                profile
                    .extra_params
                    .insert("term".to_owned(), "dumb".to_owned());
                profile
            }
            Self::Light => {
                let mut profile = FyreClientProfile::terminal(FYRE_DIALECT, 120, 36);
                profile.color_depth = Some(FyreColorDepth::TrueColor);
                profile.color_scheme = FyreColorScheme::Light;
                profile.unicode = Some(true);
                profile.mouse = Some(true);
                profile.reduced_motion = false;
                profile
                    .extra_params
                    .insert("term".to_owned(), "xterm-256color".to_owned());
                profile
            }
        }
    }
}
