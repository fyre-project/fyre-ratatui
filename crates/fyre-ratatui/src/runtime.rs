//! Runtime parity utilities:
//! - [`FyreDeepLinkRouter`]: hardened custom-scheme & route-pattern deep-link resolver (`FYRE-NAV-003`).
//! - [`FyreRestorableSessionState`]: bounded 64 KiB JSON session snapshot & restoration.
//! - [`FyreReachabilityMonitor`]: injectable + TCP/env network reachability monitor with `auto_reload_on_reconnect`.
//! - [`detect_terminal_profile`] & [`probe_terminal_color_scheme`]: timeout-guarded OSC-11 light/dark probe
//!   and terminal capability helpers over shared [`fyre_bridge::FyreClientProfile`].

use std::collections::BTreeMap;
use std::env;
use std::io::{self, IsTerminal, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use fyre_bridge::{
    FyreClientProfile, FyreColorDepth, FyreColorScheme, FyreDiagnostic, FyreReachabilityState,
    JsonValue, UrlContext, diag_codes, parse_osc11_rgb_response, resolve_color_scheme_with_osc11,
    sanitize_url,
};

use crate::FYRE_DIALECT;

/// Maximum serialized UTF-8 byte length of [`FyreRestorableSessionState`] (64 KiB).
pub const MAX_RESTORABLE_STATE_BYTES: usize = 64 * 1024;
/// Restorable session schema version.
pub const RESTORABLE_STATE_SCHEMA_VERSION: u32 = 1;

// ============================================================================
// Terminal Client Profile Accessors
// ============================================================================

/// Returns the negotiated terminal column width from `profile`.
#[must_use]
pub fn profile_cols(profile: &FyreClientProfile) -> u16 {
    profile
        .cols
        .unwrap_or_else(|| u16::try_from(profile.width).unwrap_or(80).max(1))
}

/// Returns the negotiated terminal row height from `profile`.
#[must_use]
pub fn profile_rows(profile: &FyreClientProfile) -> u16 {
    profile
        .rows
        .unwrap_or_else(|| u16::try_from(profile.height).unwrap_or(24).max(1))
}

/// Returns the negotiated terminal color depth (defaults to [`FyreColorDepth::TrueColor`]).
#[must_use]
pub fn profile_color_depth(profile: &FyreClientProfile) -> FyreColorDepth {
    profile.color_depth.unwrap_or(FyreColorDepth::TrueColor)
}

/// Returns whether Unicode box-drawing glyphs are enabled (defaults to `true`).
#[must_use]
pub fn profile_unicode(profile: &FyreClientProfile) -> bool {
    profile.unicode.unwrap_or(true)
}

/// Returns whether SGR mouse tracking is enabled (defaults to `true`).
#[must_use]
pub fn profile_mouse(profile: &FyreClientProfile) -> bool {
    profile.mouse.unwrap_or(true)
}

/// Returns the terminal `$TERM` token from `profile.extra_params`.
#[must_use]
pub fn profile_term(profile: &FyreClientProfile) -> &str {
    profile
        .extra_params
        .get("term")
        .map_or("xterm-256color", String::as_str)
}

// ============================================================================
// 1. Hardened Deep-Link URL Router (`FyreDeepLinkRouter`)
// ============================================================================

/// Resolved deep-link destination matched by [`FyreDeepLinkRouter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeepLinkMatch {
    pub route: String,
    pub params: BTreeMap<String, String>,
    pub query: BTreeMap<String, String>,
}

type DeepLinkHandler =
    Arc<dyn Fn(&BTreeMap<String, String>, &BTreeMap<String, String>) -> String + Send + Sync>;

#[derive(Clone)]
struct DeepLinkRule {
    scheme: Option<String>,
    host: Option<String>,
    pattern_segments: Vec<String>,
    handler: DeepLinkHandler,
}

const FORBIDDEN_DEEP_LINK_SCHEMES: &[&str] = &[
    "javascript",
    "vbscript",
    "data",
    "file",
    "intent",
    "content",
];

/// Hardened URL deep-link router mapping external URIs (`fyre://...`, `https://...`) to internal
/// Fyre routes while rejecting control chars, CRLF, backslashes, userinfo, traversal, and unsafe schemes.
#[derive(Default, Clone)]
pub struct FyreDeepLinkRouter {
    allowed_schemes: Vec<String>,
    rules: Vec<DeepLinkRule>,
}

impl std::fmt::Debug for FyreDeepLinkRouter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FyreDeepLinkRouter")
            .field("allowed_schemes", &self.allowed_schemes)
            .field("rule_count", &self.rules.len())
            .finish()
    }
}

impl FyreDeepLinkRouter {
    /// Creates a router allowing `fyre`, `http`, and `https` schemes by default.
    #[must_use]
    pub fn new() -> Self {
        Self {
            allowed_schemes: vec!["fyre".to_owned(), "http".to_owned(), "https".to_owned()],
            rules: Vec::new(),
        }
    }

    /// Registers an additional permitted URL scheme (e.g., `"myapp"`), ignoring forbidden schemes.
    pub fn allow_scheme(&mut self, scheme: impl Into<String>) {
        let s = scheme.into().trim().to_ascii_lowercase();
        if !s.is_empty()
            && !FORBIDDEN_DEEP_LINK_SCHEMES.contains(&s.as_str())
            && !self.allowed_schemes.contains(&s)
        {
            self.allowed_schemes.push(s);
        }
    }

    /// Registers a deep-link pattern (e.g., `scheme = Some("fyre")`, `host = Some("app")`,
    /// `path_pattern = "/items/:id"`) mapped via `handler(params, query) -> internal_url`.
    pub fn register<F>(
        &mut self,
        scheme: Option<&str>,
        host: Option<&str>,
        path_pattern: &str,
        handler: F,
    ) where
        F: Fn(&BTreeMap<String, String>, &BTreeMap<String, String>) -> String
            + Send
            + Sync
            + 'static,
    {
        let segs: Vec<String> = path_pattern
            .trim()
            .trim_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        self.rules.push(DeepLinkRule {
            scheme: scheme.map(|s| s.trim().to_ascii_lowercase()),
            host: host.map(|h| h.trim().to_ascii_lowercase()),
            pattern_segments: segs,
            handler: Arc::new(handler),
        });
    }

    /// Resolves `raw_url` into a [`DeepLinkMatch`] or returns a `FYRE-NAV-003` diagnostic on
    /// rejected/malformed/unmatched deep links.
    pub fn resolve(&self, raw_url: &str) -> Result<DeepLinkMatch, FyreDiagnostic> {
        // Reject raw control/C1 bytes and backslashes before parsing.
        if raw_url.chars().any(|c| {
            let cp = c as u32;
            cp < 0x20 || cp == 0x7F || (0x80..=0x9F).contains(&cp) || c == '\\'
        }) {
            return Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                "Rejected deep-link URL containing control characters or backslash.",
            ));
        }

        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                "Deep-link URL is empty.",
            ));
        }
        if trimmed.starts_with("//") {
            return Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!("Rejected protocol-relative deep-link URI '{trimmed}'."),
            ));
        }
        if contains_forbidden_percent_escape(trimmed) {
            return Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!("Rejected deep-link URI with percent-encoded control/backslash: '{trimmed}'."),
            ));
        }

        let (scheme, rest) = trimmed.split_once("://").ok_or_else(|| {
            FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!("Malformed deep-link URI '{trimmed}' (missing '://')."),
            )
        })?;
        let scheme_lower = scheme.trim().to_ascii_lowercase();
        if FORBIDDEN_DEEP_LINK_SCHEMES.contains(&scheme_lower.as_str())
            || !self.allowed_schemes.iter().any(|s| s == &scheme_lower)
        {
            return Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!("Rejected disallowed deep-link scheme '{scheme_lower}' in '{trimmed}'."),
            ));
        }

        // For standard schemes (`http`, `https`, `fyre`), delegate directly to `sanitize_url` as well.
        if matches!(scheme_lower.as_str(), "http" | "https" | "fyre")
            && let Err(err) = sanitize_url(trimmed, UrlContext::DeepLink)
        {
            return Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!("Rejected unsafe deep-link URI '{trimmed}': {err}"),
            ));
        }

        let (before_frag, _frag) = rest.split_once('#').unwrap_or((rest, ""));
        let (before_query, query_raw) = before_frag.split_once('?').unwrap_or((before_frag, ""));
        let (host_raw, path_raw) = match before_query.find('/') {
            Some(idx) => (&before_query[..idx], &before_query[idx..]),
            None => (before_query, "/"),
        };
        if host_raw.is_empty() || host_raw.contains('@') {
            return Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!("Rejected deep-link URI with missing authority or userinfo: '{trimmed}'."),
            ));
        }
        if has_dot_segment_traversal(path_raw) {
            return Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!("Rejected deep-link URI with dot-segment traversal: '{trimmed}'."),
            ));
        }

        let host_lower = host_raw.trim().to_ascii_lowercase();
        let path_segs: Vec<&str> = path_raw
            .trim_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();

        let mut query = BTreeMap::new();
        for pair in query_raw.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            query.insert(k.to_owned(), v.to_owned());
        }

        for rule in &self.rules {
            if let Some(ref rs) = rule.scheme
                && rs != &scheme_lower
            {
                continue;
            }
            if let Some(ref rh) = rule.host
                && rh != &host_lower
            {
                continue;
            }
            if rule.pattern_segments.len() != path_segs.len() {
                continue;
            }
            let mut params = BTreeMap::new();
            let mut matched = true;
            for (pat, actual) in rule.pattern_segments.iter().zip(path_segs.iter()) {
                if let Some(key) = pat.strip_prefix(':') {
                    params.insert(key.to_owned(), (*actual).to_owned());
                } else if pat != actual {
                    matched = false;
                    break;
                }
            }
            if matched {
                let route = (rule.handler)(&params, &query);
                return Ok(DeepLinkMatch { route, params, query });
            }
        }

        // Default pass-through for `fyre://<host>/<path>` when no explicit rule matched.
        if scheme_lower == "fyre" && !path_raw.is_empty() && path_raw != "/" {
            return Ok(DeepLinkMatch {
                route: path_raw.to_owned(),
                params: BTreeMap::new(),
                query,
            });
        }

        Err(FyreDiagnostic::warning(
            diag_codes::NAV_ERROR,
            format!("No deep-link route matched URI '{trimmed}'."),
        ))
    }
}

fn contains_forbidden_percent_escape(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            let decoded = (hi << 4) | lo;
            if decoded < 0x20 || decoded == 0x7F || decoded == b'\\' {
                return true;
            }
            i += 3;
            continue;
        }
        i += 1;
    }
    false
}

fn has_dot_segment_traversal(path: &str) -> bool {
    for seg in path.split('/') {
        let mut decoded = String::with_capacity(seg.len());
        let bytes = seg.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%'
                && i + 2 < bytes.len()
                && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
            {
                let b = (hi << 4) | lo;
                if b.is_ascii() {
                    decoded.push(b as char);
                    i += 3;
                    continue;
                }
            }
            decoded.push(bytes[i] as char);
            i += 1;
        }
        if decoded == "." || decoded == ".." {
            return true;
        }
    }
    false
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// ============================================================================
// 2. Bounded 64 KiB JSON Restorable Session State
// ============================================================================

/// Serializable state for a single open tab inside [`FyreRestorableSessionState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorableTabState {
    pub tab_id: u64,
    pub current_url: String,
    pub history: Vec<String>,
    pub entry_index: usize,
    pub scroll_offset: u32,
    pub focused_attr_id: Option<String>,
}

/// Bounded ≤64 KiB JSON session state enabling clean shutdown/restart restoration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FyreRestorableSessionState {
    pub schema_version: u32,
    pub active_tab_id: Option<u64>,
    pub tabs: Vec<RestorableTabState>,
    pub custom_state: BTreeMap<String, String>,
}

impl FyreRestorableSessionState {
    /// Serializes this session state to strict UTF-8 JSON guaranteed to be `<= 65,536` bytes.
    /// Automatically trims oldest history entries and then custom_state entries if oversized.
    #[must_use]
    pub fn to_bounded_json(&self) -> String {
        let mut working = self.clone();
        working.schema_version = RESTORABLE_STATE_SCHEMA_VERSION;

        let mut encoded = working.encode_json_raw();
        while encoded.len() > MAX_RESTORABLE_STATE_BYTES {
            let mut trimmed = false;
            for tab in &mut working.tabs {
                if tab.history.len() > 1 {
                    tab.history.remove(0);
                    tab.entry_index = tab.entry_index.saturating_sub(1);
                    trimmed = true;
                    break;
                }
            }
            if !trimmed {
                if let Some(last_key) = working.custom_state.keys().next_back().cloned() {
                    working.custom_state.remove(&last_key);
                    trimmed = true;
                } else if working.tabs.len() > 1 {
                    working.tabs.pop();
                    trimmed = true;
                }
            }
            if !trimmed {
                break;
            }
            encoded = working.encode_json_raw();
        }
        encoded
    }

    /// Parses and validates a bounded ≤64 KiB JSON session snapshot (`FYRE-NAV-003` on error).
    pub fn from_bounded_json(raw: &str) -> Result<Self, FyreDiagnostic> {
        if raw.len() > MAX_RESTORABLE_STATE_BYTES {
            return Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!(
                    "Restorable session JSON exceeded 64 KiB limit ({} > {}).",
                    raw.len(),
                    MAX_RESTORABLE_STATE_BYTES
                ),
            ));
        }
        let parsed = JsonValue::parse(raw).map_err(|err| {
            FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!("Failed to parse restorable session JSON: {err}"),
            )
        })?;
        let version = parsed
            .get("schemaVersion")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0);
        if version != u64::from(RESTORABLE_STATE_SCHEMA_VERSION) {
            return Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!("Unsupported restorable session schemaVersion={version}."),
            ));
        }
        let active_tab_id = parsed.get("activeTabId").and_then(JsonValue::as_u64);
        let mut tabs = Vec::new();
        if let Some(arr) = parsed.get("tabs").and_then(JsonValue::as_array) {
            for item in arr {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                let tab_id = obj.get("tabId").and_then(JsonValue::as_u64).unwrap_or(1);
                let raw_url = obj
                    .get("currentUrl")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("");
                let current_url = if raw_url.is_empty() {
                    String::new()
                } else {
                    sanitize_url(raw_url, UrlContext::Navigation).map_err(|err| {
                        FyreDiagnostic::warning(
                            diag_codes::NAV_ERROR,
                            format!("Rejected unsafe URL in restorable session '{raw_url}': {err}"),
                        )
                    })?
                };
                let mut history = Vec::new();
                if let Some(h_arr) = obj.get("history").and_then(JsonValue::as_array) {
                    for h_item in h_arr {
                        if let Some(h_url) = h_item.as_str()
                            && !h_url.is_empty()
                            && let Ok(safe) = sanitize_url(h_url, UrlContext::Navigation)
                        {
                            history.push(safe);
                        }
                    }
                }
                let entry_index = obj
                    .get("entryIndex")
                    .and_then(JsonValue::as_u64)
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(0);
                let scroll_offset = obj
                    .get("scrollOffset")
                    .and_then(JsonValue::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0);
                let focused_attr_id = obj
                    .get("focusedAttrId")
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned);
                tabs.push(RestorableTabState {
                    tab_id,
                    current_url,
                    history,
                    entry_index,
                    scroll_offset,
                    focused_attr_id,
                });
            }
        }
        let mut custom_state = BTreeMap::new();
        if let Some(obj) = parsed.get("customState").and_then(JsonValue::as_object) {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    custom_state.insert(k.clone(), s.to_owned());
                }
            }
        }
        Ok(Self {
            schema_version: RESTORABLE_STATE_SCHEMA_VERSION,
            active_tab_id,
            tabs,
            custom_state,
        })
    }

    fn encode_json_raw(&self) -> String {
        let mut root = BTreeMap::new();
        root.insert(
            "schemaVersion".to_owned(),
            JsonValue::Number(f64::from(self.schema_version)),
        );
        if let Some(active) = self.active_tab_id {
            #[allow(clippy::cast_precision_loss)]
            root.insert("activeTabId".to_owned(), JsonValue::Number(active as f64));
        }
        let tabs_arr: Vec<JsonValue> = self
            .tabs
            .iter()
            .map(|t| {
                let mut m = BTreeMap::new();
                #[allow(clippy::cast_precision_loss)]
                m.insert("tabId".to_owned(), JsonValue::Number(t.tab_id as f64));
                m.insert("currentUrl".to_owned(), JsonValue::String(t.current_url.clone()));
                m.insert(
                    "history".to_owned(),
                    JsonValue::Array(t.history.iter().cloned().map(JsonValue::String).collect()),
                );
                #[allow(clippy::cast_precision_loss)]
                m.insert("entryIndex".to_owned(), JsonValue::Number(t.entry_index as f64));
                m.insert("scrollOffset".to_owned(), JsonValue::Number(f64::from(t.scroll_offset)));
                if let Some(ref fid) = t.focused_attr_id {
                    m.insert("focusedAttrId".to_owned(), JsonValue::String(fid.clone()));
                }
                JsonValue::Object(m)
            })
            .collect();
        root.insert("tabs".to_owned(), JsonValue::Array(tabs_arr));
        if !self.custom_state.is_empty() {
            let cs = self
                .custom_state
                .iter()
                .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
                .collect();
            root.insert("customState".to_owned(), JsonValue::Object(cs));
        }
        JsonValue::Object(root).to_json_string()
    }
}

// ============================================================================
// 3. Network Reachability Monitor (`FyreReachabilityMonitor`)
// ============================================================================

type ReachabilityProbeFn = Arc<dyn Fn() -> FyreReachabilityState + Send + Sync>;

/// Monitors network reachability using an injectable probe (for tests) or a lightweight
/// environment + TCP socket probe, supporting `auto_reload_on_reconnect`.
#[derive(Clone)]
pub struct FyreReachabilityMonitor {
    state: FyreReachabilityState,
    auto_reload_on_reconnect: bool,
    tcp_target: Option<String>,
    probe_timeout: Duration,
    probe: Option<ReachabilityProbeFn>,
}

impl std::fmt::Debug for FyreReachabilityMonitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FyreReachabilityMonitor")
            .field("state", &self.state)
            .field("auto_reload_on_reconnect", &self.auto_reload_on_reconnect)
            .field("tcp_target", &self.tcp_target)
            .finish()
    }
}

impl Default for FyreReachabilityMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl FyreReachabilityMonitor {
    /// Creates a new [`FyreReachabilityMonitor`] with `auto_reload_on_reconnect = true`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: FyreReachabilityState::default(),
            auto_reload_on_reconnect: true,
            tcp_target: None,
            probe_timeout: Duration::from_millis(150),
            probe: None,
        }
    }

    /// Configures a deterministic injectable probe closure (ideal for unit/integration tests).
    #[must_use]
    pub fn with_probe<F>(mut self, probe: F) -> Self
    where
        F: Fn() -> FyreReachabilityState + Send + Sync + 'static,
    {
        self.probe = Some(Arc::new(probe));
        self
    }

    /// Configures a real TCP `host:port` target for non-blocking reachability checks.
    #[must_use]
    pub fn with_tcp_target(mut self, host_port: impl Into<String>, timeout: Duration) -> Self {
        self.tcp_target = Some(host_port.into());
        self.probe_timeout = timeout;
        self
    }

    /// Enables or disables automatic reload of open tabs on offline -> online transition.
    pub fn set_auto_reload_on_reconnect(&mut self, enabled: bool) {
        self.auto_reload_on_reconnect = enabled;
    }

    /// Returns whether `auto_reload_on_reconnect` is enabled.
    #[must_use]
    pub const fn auto_reload_on_reconnect(&self) -> bool {
        self.auto_reload_on_reconnect
    }

    /// Returns the most recently observed [`FyreReachabilityState`].
    #[must_use]
    pub const fn current_state(&self) -> &FyreReachabilityState {
        &self.state
    }

    /// Manually sets the reachability state and returns `(changed, reconnected)`.
    pub fn update_state(&mut self, next: FyreReachabilityState) -> (bool, bool) {
        let was_connected = self.state.is_connected;
        let changed = self.state != next;
        let reconnected = !was_connected && next.is_connected;
        self.state = next;
        (changed, reconnected)
    }

    /// Executes one probe cycle (injectable probe > `FYRE_OFFLINE` env > optional TCP target > online)
    /// and returns `(new_state, changed, reconnected)`.
    pub fn poll(&mut self) -> (FyreReachabilityState, bool, bool) {
        let next = if let Some(ref probe) = self.probe {
            probe()
        } else if env::var("FYRE_OFFLINE")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        {
            FyreReachabilityState {
                is_connected: false,
                is_expensive: false,
                is_constrained: false,
                interface_kind: "offline".to_owned(),
            }
        } else if let Some(ref target) = self.tcp_target {
            let connected = probe_tcp_endpoint(target, self.probe_timeout);
            FyreReachabilityState {
                is_connected: connected,
                is_expensive: false,
                is_constrained: false,
                interface_kind: if connected { "tcp".to_owned() } else { "offline".to_owned() },
            }
        } else {
            FyreReachabilityState::default()
        };
        let (changed, reconnected) = self.update_state(next.clone());
        (next, changed, reconnected)
    }
}

fn probe_tcp_endpoint(host_port: &str, timeout: Duration) -> bool {
    let Ok(mut addrs) = host_port.to_socket_addrs() else {
        return false;
    };
    let Some(addr): Option<SocketAddr> = addrs.next() else {
        return false;
    };
    TcpStream::connect_timeout(&addr, timeout).is_ok()
}

// ============================================================================
// 4. Safe Timeout-Guarded OSC-11 Light/Dark Terminal Background Probe
// ============================================================================

/// Probes the active terminal emulator's background color using OSC-11 (`\x1b]11;?\x07`) with
/// a strict timeout guard, falling back cleanly to `FYRE_COLOR_SCHEME` > `COLORFGBG` > `Dark`.
///
/// Never blocks or writes escape sequences when stdin/stdout are not a TTY, when `TERM=dumb`,
/// or when `FYRE_COLOR_SCHEME` / `FYRE_NO_OSC11` is set.
#[must_use]
pub fn probe_terminal_color_scheme(timeout: Duration) -> FyreColorScheme {
    if let Ok(explicit) = env::var("FYRE_COLOR_SCHEME")
        && let Some(scheme) = FyreColorScheme::from_wire(&explicit)
    {
        return scheme;
    }

    let osc11 = try_probe_osc11_tty(timeout);
    resolve_color_scheme_with_osc11(osc11)
}

/// Detects a complete terminal [`FyreClientProfile`] from environment variables and safe OSC-11 probing.
#[must_use]
pub fn detect_terminal_profile(cols: u16, rows: u16, osc11_timeout: Duration) -> FyreClientProfile {
    let mut profile = FyreClientProfile::terminal(FYRE_DIALECT, cols, rows);

    let term = env::var("TERM").unwrap_or_else(|_| "xterm-256color".to_owned());
    let term_lower = term.to_ascii_lowercase();
    let colorterm = env::var("COLORTERM").unwrap_or_default().to_ascii_lowercase();

    let depth = if env::var_os("NO_COLOR").is_some() || term_lower == "dumb" {
        FyreColorDepth::Mono
    } else if let Ok(explicit) = env::var("FYRE_COLOR_DEPTH")
        && let Some(parsed) = FyreColorDepth::from_wire(&explicit)
    {
        parsed
    } else if colorterm.contains("truecolor") || colorterm.contains("24bit") {
        FyreColorDepth::TrueColor
    } else if term_lower.contains("256color") {
        FyreColorDepth::Ansi256
    } else if term_lower.contains("color") || term_lower.contains("ansi") || term_lower.contains("xterm") {
        FyreColorDepth::Ansi16
    } else {
        FyreColorDepth::TrueColor
    };

    let lang = env::var("LC_ALL")
        .or_else(|_| env::var("LC_CTYPE"))
        .or_else(|_| env::var("LANG"))
        .unwrap_or_else(|_| "en_US.UTF-8".to_owned());
    let unicode = if let Ok(v) = env::var("FYRE_UNICODE") {
        matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
    } else {
        term_lower != "dumb" && lang.to_ascii_uppercase().contains("UTF")
    };
    let mouse = if let Ok(v) = env::var("FYRE_MOUSE") {
        matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
    } else {
        term_lower != "dumb"
    };
    let reduced_motion = env::var("FYRE_REDUCED_MOTION")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));

    profile.color_depth = Some(depth);
    profile.unicode = Some(unicode);
    profile.mouse = Some(mouse);
    profile.reduced_motion = reduced_motion;
    profile.color_scheme = probe_terminal_color_scheme(osc11_timeout);
    profile.extra_params.insert("term".to_owned(), term);
    profile
}

fn try_probe_osc11_tty(timeout: Duration) -> Option<FyreColorScheme> {
    if env::var_os("FYRE_NO_OSC11").is_some() {
        return None;
    }
    if env::var("TERM").is_ok_and(|t| t.eq_ignore_ascii_case("dumb")) {
        return None;
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return None;
    }
    #[cfg(unix)]
    {
        try_probe_osc11_unix(timeout)
    }
    #[cfg(not(unix))]
    {
        let _ = timeout;
        None
    }
}

#[cfg(unix)]
fn try_probe_osc11_unix(timeout: Duration) -> Option<FyreColorScheme> {
    use std::os::unix::io::AsRawFd;

    struct RawModeGuard(bool);
    impl Drop for RawModeGuard {
        fn drop(&mut self) {
            if self.0 {
                let _ = crossterm::terminal::disable_raw_mode();
            }
        }
    }

    struct NonBlockGuard {
        fd: libc::c_int,
        orig_flags: libc::c_int,
    }
    impl Drop for NonBlockGuard {
        fn drop(&mut self) {
            // SAFETY: Restores the original file status flags on a live stdin descriptor.
            unsafe {
                let _ = libc::fcntl(self.fd, libc::F_SETFL, self.orig_flags);
            }
        }
    }

    let was_raw = crossterm::terminal::is_raw_mode_enabled().unwrap_or(false);
    if !was_raw && crossterm::terminal::enable_raw_mode().is_err() {
        return None;
    }
    let _raw_guard = RawModeGuard(!was_raw);

    let stdin = io::stdin();
    let fd = stdin.as_raw_fd();
    // SAFETY: `fd` is the live stdin file descriptor; `F_GETFL` takes no extra args.
    let orig_flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if orig_flags < 0 {
        return None;
    }
    // SAFETY: Sets `O_NONBLOCK` on `fd`; restored unconditionally by `_nb_guard`.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, orig_flags | libc::O_NONBLOCK) } < 0 {
        return None;
    }
    let _nb_guard = NonBlockGuard { fd, orig_flags };

    {
        let mut stdout = io::stdout().lock();
        stdout.write_all(b"\x1b]11;?\x07").ok()?;
        stdout.flush().ok()?;
    }

    let deadline = Instant::now() + timeout;
    let mut collected = String::new();
    let mut buf = [0u8; 64];

    while Instant::now() < deadline && collected.len() < 256 {
        let rem = deadline.saturating_duration_since(Instant::now());
        let rem_ms = i32::try_from(rem.as_millis().max(1)).unwrap_or(i32::MAX);
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` points to a single valid `pollfd` struct for `poll(2)`.
        let rc = unsafe { libc::poll(&mut pfd, 1, rem_ms) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if rc == 0 {
            break;
        }
        if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            break;
        }
        if (pfd.revents & libc::POLLIN) != 0 {
            // SAFETY: `fd` has `O_NONBLOCK` set and `buf` is valid for `buf.len()` bytes.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast::<libc::c_void>(), buf.len()) };
            if n > 0 {
                #[allow(clippy::cast_sign_loss)]
                let len = (n as usize).min(buf.len());
                collected.push_str(&String::from_utf8_lossy(&buf[..len]));
                if let Some(osc_start) = collected.find("\x1b]11;") {
                    let tail = &collected[osc_start + 5..];
                    if tail.contains('\x07') || tail.contains("\x1b\\") {
                        break;
                    }
                }
            } else if n == 0 {
                break;
            } else {
                let kind = io::Error::last_os_error().kind();
                if matches!(kind, io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) {
                    continue;
                }
                break;
            }
        }
    }

    parse_osc11_rgb_response(&collected)
}
