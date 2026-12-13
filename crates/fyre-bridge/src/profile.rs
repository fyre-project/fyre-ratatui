//! Terminal-authentic client capability profile and RFC 9110 `Accept` negotiation for `text/ratatui+vml`,
//! delegating header parsing and formatting to the shared Zig `crane-mock` engine.

use std::collections::BTreeMap;
use std::env;

use crate::ffi;
use crate::wire::{WireClientProfile, WireReader, encode_client_profile};
use crate::{FYRE_DIALECT, VML_MEDIA_TYPE};

/// Terminal environment target family negotiated in `Accept: text/ratatui+vml; target=...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FyreTerminalTarget {
    /// Standard desktop terminal emulator (e.g., Ghostty, Kitty, iTerm2, Alacritty, WezTerm).
    #[default]
    Desktop,
    /// Narrow terminal pane or mobile SSH viewport (e.g., `< 80` columns).
    Narrow,
    /// Terminal multiplexer session (`tmux` / `screen`).
    Tmux,
    /// Remote SSH terminal session.
    Ssh,
    /// Basic / dumb terminal with minimal control sequences (`TERM=dumb`).
    Dumb,
}

impl FyreTerminalTarget {
    /// Returns the canonical lowercase RFC 9110 wire token.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Narrow => "narrow",
            Self::Tmux => "tmux",
            Self::Ssh => "ssh",
            Self::Dumb => "dumb",
        }
    }

    /// Parses a wire token into a [`FyreTerminalTarget`].
    #[must_use]
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "desktop" => Some(Self::Desktop),
            "narrow" => Some(Self::Narrow),
            "tmux" | "screen" => Some(Self::Tmux),
            "ssh" => Some(Self::Ssh),
            "dumb" => Some(Self::Dumb),
            _ => None,
        }
    }
}

/// Terminal color capability tier negotiated via `color-depth=...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FyreColorDepth {
    /// 24-bit RGB truecolor (`COLORTERM=truecolor` or `24bit`).
    #[default]
    TrueColor,
    /// 256-color xterm palette (`xterm-256color`).
    Ansi256,
    /// Basic 16-color ANSI palette.
    Ansi16,
    /// Monochrome / `NO_COLOR`.
    Mono,
}

impl FyreColorDepth {
    /// Returns the canonical lowercase wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TrueColor => "truecolor",
            Self::Ansi256 => "256",
            Self::Ansi16 => "16",
            Self::Mono => "mono",
        }
    }

    /// Parses a wire value into a [`FyreColorDepth`].
    #[must_use]
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "truecolor" | "24bit" | "rgb" => Some(Self::TrueColor),
            "256" | "ansi256" | "256color" => Some(Self::Ansi256),
            "16" | "ansi16" | "ansi" => Some(Self::Ansi16),
            "mono" | "monochrome" | "none" | "1" => Some(Self::Mono),
            _ => None,
        }
    }
}

/// Terminal appearance polarity negotiated via `color-scheme=...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FyreColorScheme {
    /// Dark terminal background.
    #[default]
    Dark,
    /// Light terminal background.
    Light,
}

impl FyreColorScheme {
    /// Returns the canonical lowercase wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    /// Parses a wire value into a [`FyreColorScheme`].
    #[must_use]
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            _ => None,
        }
    }
}

/// Terminal-authentic Fyre client capability profile serialized into RFC 9110
/// `Accept: text/ratatui+vml; ...` and evaluated by VSS `@media (...)` queries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreClientProfile {
    /// Active VML/VSS dialect identifier (always `"ratatui"`).
    pub dialect: String,
    /// Terminal environment family.
    pub target: FyreTerminalTarget,
    /// Terminal color capability tier.
    pub color_depth: FyreColorDepth,
    /// Terminal dark/light polarity.
    pub color_scheme: FyreColorScheme,
    /// Viewport width in terminal columns.
    pub cols: u16,
    /// Viewport height in terminal rows.
    pub rows: u16,
    /// Whether UTF-8 box drawing / Unicode glyphs are supported.
    pub unicode: bool,
    /// Whether terminal mouse capture is enabled/available.
    pub mouse: bool,
    /// BCP 47 locale tag (e.g., `"en-US"`).
    pub locale: String,
    /// Operating system identifier (e.g., `"macos"`, `"linux"`, `"windows"`).
    pub os: String,
    /// Raw `$TERM` value (e.g., `"xterm-256color"`, `"tmux-256color"`, `"dumb"`).
    pub term: String,
    /// Whether reduced-motion / static rendering is preferred.
    pub reduced_motion: bool,
}

impl Default for FyreClientProfile {
    fn default() -> Self {
        Self {
            dialect: FYRE_DIALECT.to_owned(),
            target: FyreTerminalTarget::Desktop,
            color_depth: FyreColorDepth::TrueColor,
            color_scheme: FyreColorScheme::Dark,
            cols: 120,
            rows: 40,
            unicode: true,
            mouse: true,
            locale: "en-US".to_owned(),
            os: env::consts::OS.to_owned(),
            term: "xterm-256color".to_owned(),
            reduced_motion: false,
        }
    }
}

impl FyreClientProfile {
    /// Detects a terminal capability profile from the current process environment and dimensions.
    #[must_use]
    pub fn detect_from_env(cols: u16, rows: u16) -> Self {
        let term = env::var("TERM")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "xterm-256color".to_owned());
        let colorterm = env::var("COLORTERM")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let no_color = env::var_os("NO_COLOR").is_some();
        let in_tmux = env::var_os("TMUX").is_some()
            || term.starts_with("tmux")
            || term.starts_with("screen");
        let in_ssh = env::var_os("SSH_CONNECTION").is_some()
            || env::var_os("SSH_CLIENT").is_some()
            || env::var_os("SSH_TTY").is_some();
        let is_dumb = term.eq_ignore_ascii_case("dumb");

        let target = if is_dumb {
            FyreTerminalTarget::Dumb
        } else if in_tmux {
            FyreTerminalTarget::Tmux
        } else if in_ssh {
            FyreTerminalTarget::Ssh
        } else if cols > 0 && cols < 80 {
            FyreTerminalTarget::Narrow
        } else {
            FyreTerminalTarget::Desktop
        };

        let color_depth = if no_color || is_dumb {
            FyreColorDepth::Mono
        } else if colorterm.contains("truecolor") || colorterm.contains("24bit") {
            FyreColorDepth::TrueColor
        } else if term.contains("256color") {
            FyreColorDepth::Ansi256
        } else {
            FyreColorDepth::Ansi16
        };

        let raw_locale = env::var("LC_ALL")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| env::var("LANG").ok().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "en_US.UTF-8".to_owned());
        let unicode = !is_dumb
            && (raw_locale.to_ascii_uppercase().contains("UTF-8")
                || raw_locale.to_ascii_uppercase().contains("UTF8"));
        let locale = normalize_locale(&raw_locale);

        let color_scheme = env::var("FYRE_COLOR_SCHEME")
            .ok()
            .and_then(|v| FyreColorScheme::from_wire(&v))
            .or_else(|| env::var("COLORFGBG").ok().and_then(|v| parse_colorfgbg(&v)))
            .unwrap_or(FyreColorScheme::Dark);

        let reduced_motion = env::var("REDUCED_MOTION")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);

        Self {
            dialect: FYRE_DIALECT.to_owned(),
            target,
            color_depth,
            color_scheme,
            cols,
            rows,
            unicode,
            mouse: !is_dumb,
            locale,
            os: env::consts::OS.to_owned(),
            term,
            reduced_motion,
        }
    }

    /// Emits an RFC 9110 `Accept` header value negotiating `text/ratatui+vml` with all profile
    /// parameters via `crane_accept_format`.
    #[must_use]
    pub fn accept_header(&self) -> String {
        let wire = WireClientProfile::from_fyre(self);
        let bytes = encode_client_profile(&wire);
        ffi::accept_format(&bytes).unwrap_or_else(|_| VML_MEDIA_TYPE.to_owned())
    }

    /// Parses an RFC 9110 `Accept` header containing `text/ratatui+vml` or legacy
    /// `application/ratatui+vml` via `crane_accept_parse_detailed`.
    #[must_use]
    pub fn parse_accept_header(header: &str) -> Option<Self> {
        let (owned_wire, _quality) = ffi::accept_parse_detailed(header, FYRE_DIALECT)?;
        let mut reader = WireReader::new(owned_wire.as_slice());
        let wire = reader.read_client_profile().ok()?;
        Some(Self::from_wire_profile(&wire))
    }

    /// Converts a decoded `crane-mock` [`WireClientProfile`] into a Ratatui [`FyreClientProfile`].
    #[must_use]
    pub(crate) fn from_wire_profile(wire: &WireClientProfile) -> Self {
        let params: BTreeMap<&str, &str> = wire
            .params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();

        let mut profile = Self::default();
        if let Some(target) = params
            .get("target")
            .and_then(|v| FyreTerminalTarget::from_wire(v))
        {
            profile.target = target;
        }
        if let Some(depth) = params
            .get("color-depth")
            .and_then(|v| FyreColorDepth::from_wire(v))
        {
            profile.color_depth = depth;
        }
        if let Some(scheme) = params
            .get("color-scheme")
            .and_then(|v| FyreColorScheme::from_wire(v))
        {
            profile.color_scheme = scheme;
        }
        if let Some(cols) = params.get("cols").and_then(|v| v.parse::<u16>().ok()) {
            profile.cols = cols;
        }
        if let Some(rows) = params.get("rows").and_then(|v| v.parse::<u16>().ok()) {
            profile.rows = rows;
        }
        if let Some(unicode) = params.get("unicode").and_then(|v| parse_bool_token(v)) {
            profile.unicode = unicode;
        }
        if let Some(mouse) = params.get("mouse").and_then(|v| parse_bool_token(v)) {
            profile.mouse = mouse;
        }
        if let Some(locale) = params.get("locale").filter(|v| !v.trim().is_empty()) {
            profile.locale = (*locale).to_owned();
        }
        if let Some(os) = params.get("os").filter(|v| !v.trim().is_empty()) {
            profile.os = (*os).to_owned();
        }
        if let Some(term) = params.get("term").filter(|v| !v.trim().is_empty()) {
            profile.term = (*term).to_owned();
        }
        if let Some(rm) = params
            .get("reduced-motion")
            .and_then(|v| parse_bool_token(v))
        {
            profile.reduced_motion = rm;
        }
        profile
    }
}

/// Top-level convenience wrapper for [`FyreClientProfile::parse_accept_header`].
#[must_use]
pub fn parse_accept_header(header: &str) -> Option<FyreClientProfile> {
    FyreClientProfile::parse_accept_header(header)
}

/// Parses an OSC-11 terminal background color query response (e.g., `\x1b]11;rgb:ffff/ffff/ffff\x07`
/// or `\x1b]11;rgb:1e1e/2929/3b3b\x1b\\`) into [`FyreColorScheme::Light`] or [`FyreColorScheme::Dark`]
/// using BT.709 relative luminance.
#[must_use]
pub fn parse_osc11_rgb_response(raw: &str) -> Option<FyreColorScheme> {
    let idx = raw.find("rgb:")?;
    let rest = &raw[idx + 4..];
    let end = rest
        .find(|c: char| c == '\x07' || c == '\x1b' || c.is_ascii_whitespace())
        .unwrap_or(rest.len());
    let spec = &rest[..end];
    let mut parts = spec.split('/');
    let r = parse_osc_channel(parts.next()?)?;
    let g = parse_osc_channel(parts.next()?)?;
    let b = parse_osc_channel(parts.next()?)?;
    let luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    if luminance >= 0.5 {
        Some(FyreColorScheme::Light)
    } else {
        Some(FyreColorScheme::Dark)
    }
}

fn parse_osc_channel(hex: &str) -> Option<f64> {
    let trimmed = hex.trim();
    if trimmed.is_empty() || trimmed.len() > 4 {
        return None;
    }
    let val = u32::from_str_radix(trimmed, 16).ok()?;
    let max_val = (1u32 << (trimmed.len() * 4)) - 1;
    if max_val == 0 {
        None
    } else {
        Some(f64::from(val) / f64::from(max_val))
    }
}

/// Parses a terminal `COLORFGBG` environment variable (e.g., `"15;0"` => Dark, `"0;15"` => Light).
#[must_use]
pub fn parse_colorfgbg(raw: &str) -> Option<FyreColorScheme> {
    let bg_token = raw.trim().rsplit(';').next()?.trim();
    let bg = bg_token.parse::<u8>().ok()?;
    match bg {
        0..=6 | 8 => Some(FyreColorScheme::Dark),
        7 | 9..=15 => Some(FyreColorScheme::Light),
        _ => None,
    }
}

/// Resolves terminal color scheme with priority:
/// `FYRE_COLOR_SCHEME` > optional OSC-11 probe result > `COLORFGBG` > [`FyreColorScheme::Dark`].
#[must_use]
pub fn resolve_color_scheme_with_osc11(osc11_result: Option<FyreColorScheme>) -> FyreColorScheme {
    env::var("FYRE_COLOR_SCHEME")
        .ok()
        .and_then(|v| FyreColorScheme::from_wire(&v))
        .or(osc11_result)
        .or_else(|| env::var("COLORFGBG").ok().and_then(|v| parse_colorfgbg(&v)))
        .unwrap_or(FyreColorScheme::Dark)
}

fn parse_bool_token(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

fn normalize_locale(raw: &str) -> String {
    let base = raw
        .split('.')
        .next()
        .unwrap_or(raw)
        .split('@')
        .next()
        .unwrap_or(raw)
        .trim();
    if base.is_empty() || base.eq_ignore_ascii_case("C") || base.eq_ignore_ascii_case("POSIX") {
        "en-US".to_owned()
    } else {
        base.replace('_', "-")
    }
}
