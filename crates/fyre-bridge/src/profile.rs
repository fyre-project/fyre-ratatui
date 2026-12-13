//! Terminal-authentic client capability profile and RFC 9110 `Accept` negotiation for `text/ratatui+vml`.

use std::collections::BTreeMap;
use std::env;

use crate::{FYRE_DIALECT, VML_LEGACY_MEDIA_TYPE, VML_MEDIA_TYPE};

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

        let color_scheme = match env::var("FYRE_COLOR_SCHEME")
            .ok()
            .and_then(|v| FyreColorScheme::from_wire(&v))
        {
            Some(scheme) => scheme,
            None => FyreColorScheme::Dark,
        };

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

    /// Emits an RFC 9110 `Accept` header value negotiating `text/ratatui+vml` with all profile parameters.
    #[must_use]
    pub fn accept_header(&self) -> String {
        let parts = [
            VML_MEDIA_TYPE.to_owned(),
            format!("target={}", self.target.as_str()),
            format!("color-depth={}", self.color_depth.as_str()),
            format!("color-scheme={}", self.color_scheme.as_str()),
            format!("cols={}", self.cols),
            format!("rows={}", self.rows),
            format!("unicode={}", self.unicode),
            format!("mouse={}", self.mouse),
            format!("locale={}", format_rfc9110_param_value(&self.locale)),
            format!("os={}", format_rfc9110_param_value(&self.os)),
            format!("term={}", format_rfc9110_param_value(&self.term)),
            format!("reduced-motion={}", self.reduced_motion),
        ];
        parts.join("; ")
    }

    /// Parses an RFC 9110 `Accept` header containing `text/ratatui+vml` or legacy `application/ratatui+vml`.
    #[must_use]
    pub fn parse_accept_header(header: &str) -> Option<Self> {
        for media_range in split_outside_quotes(header, ',') {
            let mut segments = split_outside_quotes(media_range, ';');
            let media_type = segments.next()?.trim().to_ascii_lowercase();
            if media_type != VML_MEDIA_TYPE && media_type != VML_LEGACY_MEDIA_TYPE {
                continue;
            }

            let mut params = BTreeMap::new();
            for segment in segments {
                let seg = segment.trim();
                let Some((raw_key, raw_val)) = seg.split_once('=') else {
                    continue;
                };
                let key = raw_key.trim().to_ascii_lowercase();
                if key.is_empty() {
                    continue;
                }
                let val = unquote_rfc9110(raw_val.trim());
                params.insert(key, val);
            }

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
                profile.locale = locale.clone();
            }
            if let Some(os) = params.get("os").filter(|v| !v.trim().is_empty()) {
                profile.os = os.clone();
            }
            if let Some(term) = params.get("term").filter(|v| !v.trim().is_empty()) {
                profile.term = term.clone();
            }
            if let Some(rm) = params
                .get("reduced-motion")
                .and_then(|v| parse_bool_token(v))
            {
                profile.reduced_motion = rm;
            }

            return Some(profile);
        }

        None
    }
}

/// Top-level convenience wrapper for [`FyreClientProfile::parse_accept_header`].
#[must_use]
pub fn parse_accept_header(header: &str) -> Option<FyreClientProfile> {
    FyreClientProfile::parse_accept_header(header)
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

fn is_rfc9110_tchar(byte: u8) -> bool {
    matches!(
        byte,
        b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_'
            | b'`' | b'|' | b'~' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z'
    )
}

fn format_rfc9110_param_value(raw: &str) -> String {
    if !raw.is_empty() && raw.bytes().all(is_rfc9110_tchar) {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        if ch == '\\' || ch == '"' {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

fn unquote_rfc9110(raw: &str) -> String {
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        let inner = &raw[1..raw.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                if let Some(escaped) = chars.next() {
                    out.push(escaped);
                }
            } else {
                out.push(ch);
            }
        }
        out
    } else {
        raw.to_owned()
    }
}

fn split_outside_quotes(input: &str, delimiter: char) -> impl Iterator<Item = &str> {
    let mut slices = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;

    for (idx, ch) in input.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == delimiter {
            slices.push(&input[start..idx]);
            start = idx + ch.len_utf8();
        }
    }
    slices.push(&input[start..]);
    slices.into_iter()
}
