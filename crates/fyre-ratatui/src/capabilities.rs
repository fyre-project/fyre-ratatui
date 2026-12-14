//! Native terminal capability bridge (`FyreCapability`), C0/C1/ANSI/OSC terminal escape
//! sanitizers, and all 7 canonical `fyre.*` capabilities conforming to `SPEC.md` §8.2 and
//! `fyre-tck/fixtures/capabilities/schemas.json`:
//! - [`Osc52ClipboardCapability`] (`"fyre.clipboard"`): `read`, `write` (OSC-52 + in-memory buffer).
//! - [`TuiFilePickerCapability`] (`"fyre.filePicker"`): user-initiated `pick` ONLY (directory listing forbidden).
//! - [`TuiShareCapability`] (`"fyre.share"`): `share` with strict `http`/`https` URL sanitization.
//! - [`BellHapticsCapability`] (`"fyre.haptics"`): `trigger` with canonical `style` validation.
//! - [`UnavailableGeolocationCapability`] (`"fyre.geolocation"`): honest `{"error":"unavailable"}`.
//! - [`UnavailableMotionCapability`] (`"fyre.motion"`): honest `{"error":"unavailable"}`.
//! - [`OscNotificationCapability`] (`"fyre.notifications"`): `requestPermission`, `post` (OSC-9/777/99).

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use fyre_bridge::{JsonValue, UrlContext, capability_ids, sanitize_url, write_json_string};
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget};

/// Canonical capability ID for terminal clipboard (`SPEC.md` §8.2).
pub const CLIPBOARD_CAPABILITY_ID: &str = capability_ids::CLIPBOARD;
/// Canonical capability ID for user-initiated TUI file picker (`SPEC.md` §8.2).
pub const FILE_PICKER_CAPABILITY_ID: &str = capability_ids::FILE_PICKER;
/// Canonical capability ID for URL/text sharing (`SPEC.md` §8.2).
pub const SHARE_CAPABILITY_ID: &str = capability_ids::SHARE;
/// Canonical capability ID for terminal haptics (`SPEC.md` §8.2).
pub const HAPTICS_CAPABILITY_ID: &str = capability_ids::HAPTICS;
/// Canonical capability ID for geolocation (`SPEC.md` §8.2).
pub const GEOLOCATION_CAPABILITY_ID: &str = capability_ids::GEOLOCATION;
/// Canonical capability ID for IMU motion (`SPEC.md` §8.2).
pub const MOTION_CAPABILITY_ID: &str = capability_ids::MOTION;
/// Canonical capability ID for terminal OSC notifications (`SPEC.md` §8.2).
pub const NOTIFICATIONS_CAPABILITY_ID: &str = capability_ids::NOTIFICATIONS;

/// Returns `true` iff `capability_id` is one of the 7 exact canonical `fyre.*` IDs.
#[must_use]
pub fn is_canonical_capability_id(capability_id: &str) -> bool {
    capability_ids::ALL_CANONICAL.contains(&capability_id)
}

/// Strips ANSI CSI/OSC/DCS escape sequences and ALL C0 (`0x00..=0x1F`), DEL (`0x7F`), and
/// C1 (`\u{0080}..=\u{009F}`) terminal control characters from untrusted single-line text
/// (titles, labels, URLs, OSC payloads, filenames, diagnostics) before writing to a terminal.
#[must_use]
pub fn sanitize_terminal_text(input: &str) -> String {
    sanitize_terminal_inner(input, false)
}

/// Strips ANSI CSI/OSC/DCS escape sequences and all C0/DEL/C1 terminal control characters
/// while preserving intentional `'\n'` line breaks (normalizing `\r\n` to `\n`).
#[must_use]
pub fn sanitize_terminal_multiline(input: &str) -> String {
    sanitize_terminal_inner(input, true)
}

fn sanitize_terminal_inner(input: &str, preserve_newlines: bool) -> String {
    // Fast path: pure printable ASCII / safe UTF-8 with no C0/DEL/C1 bytes.
    if !input.chars().any(|c| {
        let cp = c as u32;
        (cp < 0x20 && !(preserve_newlines && c == '\n')) || cp == 0x7F || (0x80..=0x9F).contains(&cp)
    }) {
        return input.to_owned();
    }

    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < chars.len() {
        let ch = chars[i];
        let cp = ch as u32;

        // 7-bit ESC sequences (`\x1b[...` CSI, `\x1b]...` OSC, `\x1bP`/`X`/`^`/`_` strings, 2-byte ESC).
        if ch == '\x1b' {
            i += 1;
            if i >= chars.len() {
                break;
            }
            match chars[i] {
                '[' => {
                    // CSI sequence ends at final byte 0x40..=0x7E.
                    i += 1;
                    while i < chars.len() {
                        let b = chars[i] as u32;
                        i += 1;
                        if (0x40..=0x7E).contains(&b) {
                            break;
                        }
                    }
                }
                ']' | 'P' | 'X' | '^' | '_' => {
                    // OSC / DCS / SOS / PM / APC ends at BEL (`\x07`), C1 ST (`\u{009C}`), or 7-bit ST (`\x1b\\`).
                    i += 1;
                    while i < chars.len() {
                        if chars[i] == '\x07' || chars[i] == '\u{009C}' {
                            i += 1;
                            break;
                        }
                        if chars[i] == '\x1b' && i + 1 < chars.len() && chars[i + 1] == '\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {
                    // Two-byte escape sequence (`ESC <char>`).
                    i += 1;
                }
            }
            continue;
        }

        // 8-bit C1 CSI (`\u{009B}`)
        if ch == '\u{009B}' {
            i += 1;
            while i < chars.len() {
                let b = chars[i] as u32;
                i += 1;
                if (0x40..=0x7E).contains(&b) {
                    break;
                }
            }
            continue;
        }

        // 8-bit C1 OSC / DCS / SOS / PM / APC (`\u{009D}`, `\u{0090}`, `\u{0098}`, `\u{009E}`, `\u{009F}`)
        if matches!(ch, '\u{009D}' | '\u{0090}' | '\u{0098}' | '\u{009E}' | '\u{009F}') {
            i += 1;
            while i < chars.len() {
                if chars[i] == '\x07' || chars[i] == '\u{009C}' {
                    i += 1;
                    break;
                }
                if chars[i] == '\x1b' && i + 1 < chars.len() && chars[i + 1] == '\\' {
                    i += 2;
                    break;
                }
                i += 1;
            }
            continue;
        }

        // Preserve intentional `\n` in multiline mode (strip `\r`).
        if preserve_newlines && ch == '\n' {
            out.push('\n');
            i += 1;
            continue;
        }

        // Strip all remaining C0 (0x00..=0x1F), DEL (0x7F), and C1 (0x80..=0x9F) control characters.
        if cp < 0x20 || cp == 0x7F || (0x80..=0x9F).contains(&cp) {
            i += 1;
            continue;
        }

        out.push(ch);
        i += 1;
    }

    out
}

/// Native device/terminal capability callable from VML/JS via `crane_mock_host_invoke_capability`.
pub trait FyreCapability: Send + Sync {
    /// Stable canonical `fyre.*` capability identifier (e.g., `"fyre.clipboard"`, `"fyre.filePicker"`).
    fn id(&self) -> &str;

    /// Optional list of supported method names for introspection.
    fn supported_methods(&self) -> &[&str] {
        &[]
    }

    /// Executes `method` with a UTF-8 JSON payload, returning a UTF-8 JSON result string.
    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String>;

    /// Enables or disables live terminal stdout escape emission (OSC-52, BEL, OSC-9/777/99).
    fn set_stdout_emission(&self, _enabled: bool) {}

    /// Consumes a pending visual flash pulse (for terminal haptics visual status-bar flash).
    fn take_visual_flash(&self) -> bool {
        false
    }

    /// Returns a cloned snapshot of an active interactive file picker modal, if open.
    fn active_file_picker_modal(&self) -> Option<TuiFilePickerModal> {
        None
    }

    /// Mutates an active interactive file picker modal in-place (for live keyboard input).
    fn with_file_picker_modal_mut(&self, _f: &mut dyn FnMut(&mut TuiFilePickerModal)) -> bool {
        false
    }
}

/// Thread-safe registry of active [`FyreCapability`] providers.
#[derive(Default, Clone)]
pub struct FyreCapabilityRegistry {
    providers: Arc<RwLock<BTreeMap<String, Arc<dyn FyreCapability>>>>,
}

impl std::fmt::Debug for FyreCapabilityRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FyreCapabilityRegistry")
            .field("ids", &self.capability_ids())
            .finish()
    }
}

impl FyreCapabilityRegistry {
    /// Creates an empty capability registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a registry pre-populated with all 7 canonical `fyre.*` TUI capabilities
    /// matching `fyre-tck/fixtures/capabilities/schemas.json`.
    #[must_use]
    pub fn with_tui_defaults() -> Self {
        let reg = Self::new();
        reg.register(Arc::new(Osc52ClipboardCapability::new()));
        reg.register(Arc::new(TuiFilePickerCapability::new()));
        reg.register(Arc::new(TuiShareCapability::new()));
        reg.register(Arc::new(BellHapticsCapability::new()));
        reg.register(Arc::new(UnavailableGeolocationCapability));
        reg.register(Arc::new(UnavailableMotionCapability));
        reg.register(Arc::new(OscNotificationCapability::new()));
        reg
    }

    /// Registers or replaces a capability provider by its [`FyreCapability::id`].
    pub fn register(&self, capability: Arc<dyn FyreCapability>) -> String {
        let id = capability.id().to_owned();
        if let Ok(mut guard) = self.providers.write() {
            guard.insert(id.clone(), capability);
        }
        id
    }

    /// Unregisters a capability by exact ID, returning `true` if it was present.
    pub fn unregister(&self, capability_id: &str) -> bool {
        self.providers
            .write()
            .map(|mut g| g.remove(capability_id).is_some())
            .unwrap_or(false)
    }

    /// Returns a cloned handle to the capability registered under exact `capability_id`.
    /// Forbidden non-canonical aliases (e.g., `"clipboard"`, `"file_picker"`) are NEVER resolved.
    #[must_use]
    pub fn get(&self, capability_id: &str) -> Option<Arc<dyn FyreCapability>> {
        self.providers
            .read()
            .ok()
            .and_then(|g| g.get(capability_id).cloned())
    }

    /// Returns all registered capability IDs in deterministic sorted order.
    #[must_use]
    pub fn capability_ids(&self) -> Vec<String> {
        self.providers
            .read()
            .map(|g| g.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Enables or disables live terminal stdout emission across all registered capabilities
    /// (OSC-52 clipboard, BEL haptics, and OSC-9/777/99 notifications).
    pub fn set_live_stdout_emission(&self, enabled: bool) {
        if let Ok(guard) = self.providers.read() {
            for cap in guard.values() {
                cap.set_stdout_emission(enabled);
            }
        }
    }

    /// Consumes a pending visual flash pulse from any registered haptics capability.
    #[must_use]
    pub fn take_haptics_visual_flash(&self) -> bool {
        let Ok(guard) = self.providers.read() else {
            return false;
        };
        let mut flashed = false;
        for cap in guard.values() {
            if cap.take_visual_flash() {
                flashed = true;
            }
        }
        flashed
    }

    /// Returns the currently open [`TuiFilePickerModal`] from the registered file picker capability, if any.
    #[must_use]
    pub fn active_file_picker_modal(&self) -> Option<TuiFilePickerModal> {
        let guard = self.providers.read().ok()?;
        for cap in guard.values() {
            if let Some(modal) = cap.active_file_picker_modal()
                && modal.open
            {
                return Some(modal);
            }
        }
        None
    }

    /// Returns `true` when an interactive [`TuiFilePickerModal`] is currently open.
    #[must_use]
    pub fn has_open_file_picker(&self) -> bool {
        self.active_file_picker_modal().is_some()
    }

    /// Mutates the currently open [`TuiFilePickerModal`] in-place (for keyboard/mouse routing).
    pub fn with_file_picker_modal_mut<R>(
        &self,
        f: impl FnOnce(&mut TuiFilePickerModal) -> R,
    ) -> Option<R> {
        let cap = {
            let guard = self.providers.read().ok()?;
            guard
                .values()
                .find(|c| c.active_file_picker_modal().is_some_and(|m| m.open))
                .cloned()?
        };
        let mut out = None;
        let mut f_opt = Some(f);
        let mut cb = |modal: &mut TuiFilePickerModal| {
            if let Some(func) = f_opt.take() {
                out = Some(func(modal));
            }
        };
        cap.with_file_picker_modal_mut(&mut cb);
        out
    }

    /// Dispatches an invocation to the registered capability provider by exact canonical ID.
    pub fn invoke(
        &self,
        capability_id: &str,
        method: &str,
        payload_json: &str,
    ) -> Result<String, String> {
        let provider = self
            .get(capability_id)
            .ok_or_else(|| json_error("not_registered", &format!("Capability '{capability_id}' is not registered")))?;
        provider.invoke(method, payload_json)
    }
}

fn json_error(code: &str, message: &str) -> String {
    let mut out = String::from("{\"error\":");
    write_json_string(&mut out, code);
    out.push_str(",\"message\":");
    write_json_string(&mut out, message);
    out.push('}');
    out
}

// ============================================================================
// 1. OSC-52 Clipboard Capability ("fyre.clipboard")
// ============================================================================

/// Encodes `text` as a standard OSC-52 clipboard escape sequence (`\x1b]52;c;<base64>\x07`).
#[must_use]
pub fn encode_osc52_sequence(text: &str) -> String {
    let encoded = base64_encode(text.as_bytes());
    format!("\x1b]52;c;{encoded}\x07")
}

/// Pure-std RFC 4648 base64 encoder (zero external crate dependencies).
#[must_use]
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0usize;
    while i < input.len() {
        let b0 = input[i];
        let b1 = input.get(i + 1).copied().unwrap_or(0);
        let b2 = input.get(i + 2).copied().unwrap_or(0);
        let triple = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < input.len() {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

/// Terminal clipboard capability (`fyre.clipboard`) using OSC-52 escape sequences plus an
/// in-memory buffer.
pub struct Osc52ClipboardCapability {
    buffer: Mutex<Option<String>>,
    last_sequence: Mutex<Option<String>>,
    emit_to_stdout: AtomicBool,
}

impl Default for Osc52ClipboardCapability {
    fn default() -> Self {
        Self::new()
    }
}

impl Osc52ClipboardCapability {
    /// Creates an OSC-52 clipboard capability (stdout emission disabled by default for test safety).
    #[must_use]
    pub fn new() -> Self {
        Self {
            buffer: Mutex::new(None),
            last_sequence: Mutex::new(None),
            emit_to_stdout: AtomicBool::new(false),
        }
    }

    /// Creates an OSC-52 clipboard capability configured to emit escape sequences to `stdout`.
    #[must_use]
    pub fn with_stdout_emission(emit: bool) -> Self {
        let cap = Self::new();
        cap.emit_to_stdout.store(emit, Ordering::Relaxed);
        cap
    }

    /// Writes `text` to the in-memory clipboard buffer and returns the generated OSC-52 sequence.
    pub fn write_text(&self, text: &str) -> String {
        if let Ok(mut buf) = self.buffer.lock() {
            *buf = Some(text.to_owned());
        }
        let seq = encode_osc52_sequence(text);
        if let Ok(mut last) = self.last_sequence.lock() {
            *last = Some(seq.clone());
        }
        if self.emit_to_stdout.load(Ordering::Relaxed) {
            let mut stdout = io::stdout().lock();
            let _ = stdout.write_all(seq.as_bytes());
            let _ = stdout.flush();
        }
        seq
    }

    /// Reads the current in-memory clipboard buffer (empty string if never written).
    #[must_use]
    pub fn read_text(&self) -> String {
        self.buffer
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_default()
    }

    /// Reads the optional clipboard contents (`None` before first write).
    #[must_use]
    pub fn read_text_opt(&self) -> Option<String> {
        self.buffer.lock().ok().and_then(|g| g.clone())
    }

    /// Returns the most recently generated OSC-52 escape sequence, if any.
    #[must_use]
    pub fn last_sequence(&self) -> Option<String> {
        self.last_sequence.lock().ok().and_then(|g| g.clone())
    }
}

impl FyreCapability for Osc52ClipboardCapability {
    fn id(&self) -> &str {
        CLIPBOARD_CAPABILITY_ID
    }

    fn supported_methods(&self) -> &[&str] {
        &["read", "write"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        match method {
            "write" => {
                let parsed = JsonValue::parse(payload_json)
                    .map_err(|e| json_error("invalid_payload", &format!("Invalid JSON payload: {e}")))?;
                let Some(text) = parsed.get("text").and_then(JsonValue::as_str) else {
                    return Err(json_error(
                        "invalid_arguments",
                        "fyre.clipboard.write requires a string 'text' property",
                    ));
                };
                let seq = self.write_text(text);
                let mut out = String::from("{\"ok\":true,\"bytes\":");
                out.push_str(&text.len().to_string());
                out.push_str(",\"sequence\":");
                write_json_string(&mut out, &seq);
                out.push('}');
                Ok(out)
            }
            "read" => match self.read_text_opt() {
                Some(text) => {
                    let mut out = String::from("{\"text\":");
                    write_json_string(&mut out, &text);
                    out.push('}');
                    Ok(out)
                }
                None => Ok("{\"text\":null}".to_owned()),
            },
            other => Err(json_error(
                "unsupported_method",
                &format!("Unsupported fyre.clipboard method '{other}'"),
            )),
        }
    }

    fn set_stdout_emission(&self, enabled: bool) {
        self.emit_to_stdout.store(enabled, Ordering::Relaxed);
    }
}

// ============================================================================
// 2. Terminal BEL / Visual Flash Haptics Capability ("fyre.haptics")
// ============================================================================

const ALLOWED_HAPTIC_STYLES: &[&str] = &[
    "light",
    "medium",
    "heavy",
    "selection",
    "success",
    "warning",
    "error",
];

/// Terminal haptics capability (`fyre.haptics`) emitting ASCII BEL (`\x07`) and toggling a
/// visual status-bar flash flag.
pub struct BellHapticsCapability {
    visual_flash: AtomicBool,
    bell_count: AtomicUsize,
    emit_to_stdout: AtomicBool,
}

impl Default for BellHapticsCapability {
    fn default() -> Self {
        Self::new()
    }
}

impl BellHapticsCapability {
    /// Creates a new BEL / visual-flash haptics capability.
    #[must_use]
    pub fn new() -> Self {
        Self {
            visual_flash: AtomicBool::new(false),
            bell_count: AtomicUsize::new(0),
            emit_to_stdout: AtomicBool::new(false),
        }
    }

    /// Enables or disables writing `\x07` directly to stdout.
    #[must_use]
    pub fn with_stdout_bell(emit: bool) -> Self {
        let cap = Self::new();
        cap.emit_to_stdout.store(emit, Ordering::Relaxed);
        cap
    }

    /// Triggers a haptic bell/flash pulse.
    pub fn trigger(&self) {
        self.visual_flash.store(true, Ordering::SeqCst);
        self.bell_count.fetch_add(1, Ordering::SeqCst);
        if self.emit_to_stdout.load(Ordering::Relaxed) {
            let mut stdout = io::stdout().lock();
            let _ = stdout.write_all(b"\x07");
            let _ = stdout.flush();
        }
    }

    /// Consumes and resets the visual flash flag (returns `true` if a flash was pending).
    pub fn take_visual_flash(&self) -> bool {
        self.visual_flash.swap(false, Ordering::SeqCst)
    }

    /// Returns whether a visual flash flag is currently raised.
    #[must_use]
    pub fn has_visual_flash(&self) -> bool {
        self.visual_flash.load(Ordering::SeqCst)
    }

    /// Returns total BEL/haptics invocations recorded.
    #[must_use]
    pub fn trigger_count(&self) -> usize {
        self.bell_count.load(Ordering::SeqCst)
    }
}

impl FyreCapability for BellHapticsCapability {
    fn id(&self) -> &str {
        HAPTICS_CAPABILITY_ID
    }

    fn supported_methods(&self) -> &[&str] {
        &["trigger"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        if method != "trigger" {
            return Err(json_error(
                "unsupported_method",
                &format!("Unsupported fyre.haptics method '{method}' (expected 'trigger')"),
            ));
        }
        let parsed = JsonValue::parse(payload_json)
            .map_err(|e| json_error("invalid_payload", &format!("Invalid JSON payload: {e}")))?;
        let Some(style) = parsed.get("style").and_then(JsonValue::as_str) else {
            return Err(json_error(
                "invalid_arguments",
                "fyre.haptics.trigger requires a string 'style' property",
            ));
        };
        if !ALLOWED_HAPTIC_STYLES.contains(&style) {
            return Err(json_error(
                "invalid_arguments",
                &format!("Invalid fyre.haptics style '{style}'"),
            ));
        }
        self.trigger();
        let mut out = String::from("{\"ok\":true,\"style\":");
        write_json_string(&mut out, style);
        out.push_str(",\"visualFlash\":true}");
        Ok(out)
    }

    fn set_stdout_emission(&self, enabled: bool) {
        self.emit_to_stdout.store(enabled, Ordering::Relaxed);
    }

    fn take_visual_flash(&self) -> bool {
        self.take_visual_flash()
    }
}

// ============================================================================
// 3. Terminal Share Capability ("fyre.share")
// ============================================================================

/// Recorded share payload captured by [`TuiShareCapability`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuiShareRecord {
    pub title: Option<String>,
    pub text: Option<String>,
    pub url: Option<String>,
}

/// Terminal share capability (`fyre.share`) strictly enforcing `http`/`https` URL allowlist
/// via [`fyre_bridge::sanitize_url`] (blocking `file://`, `javascript:`, `vbscript:`, `intent:`,
/// `content:`, `data:`, CRLF, userinfo, and dot-segment traversal).
pub struct TuiShareCapability {
    history: Mutex<Vec<TuiShareRecord>>,
}

impl Default for TuiShareCapability {
    fn default() -> Self {
        Self::new()
    }
}

impl TuiShareCapability {
    #[must_use]
    pub fn new() -> Self {
        Self { history: Mutex::new(Vec::new()) }
    }

    #[must_use]
    pub fn history(&self) -> Vec<TuiShareRecord> {
        self.history.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl FyreCapability for TuiShareCapability {
    fn id(&self) -> &str {
        SHARE_CAPABILITY_ID
    }

    fn supported_methods(&self) -> &[&str] {
        &["share"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        if method != "share" {
            return Err(json_error(
                "unsupported_method",
                &format!("Unsupported fyre.share method '{method}' (expected 'share')"),
            ));
        }
        let parsed = if payload_json.trim().is_empty() {
            JsonValue::Object(BTreeMap::new())
        } else {
            JsonValue::parse(payload_json)
                .map_err(|e| json_error("invalid_payload", &format!("Invalid JSON payload: {e}")))?
        };
        let title = match parsed.get("title") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::String(s)) => Some(sanitize_terminal_text(s)),
            Some(_) => {
                return Err(json_error("invalid_arguments", "fyre.share 'title' must be a string"));
            }
        };
        let text = match parsed.get("text") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::String(s)) => Some(sanitize_terminal_multiline(s)),
            Some(_) => {
                return Err(json_error("invalid_arguments", "fyre.share 'text' must be a string"));
            }
        };
        let url = match parsed.get("url") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::String(raw_url)) => {
                let sanitized = sanitize_url(raw_url, UrlContext::Share).map_err(|err| {
                    json_error("unsafe_url", &format!("Rejected unsafe share URL: {err}"))
                })?;
                Some(sanitized)
            }
            Some(_) => {
                return Err(json_error("invalid_arguments", "fyre.share 'url' must be a string"));
            }
        };

        if let Ok(mut hist) = self.history.lock() {
            hist.push(TuiShareRecord { title, text, url });
        }
        Ok("{\"shared\":true,\"cancelled\":false}".to_owned())
    }
}

// ============================================================================
// 4. Honest Unavailable Terminal Sensors ("fyre.geolocation" & "fyre.motion")
// ============================================================================

/// Honest terminal geolocation capability (`fyre.geolocation`) reporting `{"error":"unavailable"}`
/// (NEVER returning hardcoded fake coordinates).
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableGeolocationCapability;

impl FyreCapability for UnavailableGeolocationCapability {
    fn id(&self) -> &str {
        GEOLOCATION_CAPABILITY_ID
    }

    fn supported_methods(&self) -> &[&str] {
        &["getCurrentPosition"]
    }

    fn invoke(&self, method: &str, _payload_json: &str) -> Result<String, String> {
        if method != "getCurrentPosition" {
            return Err(json_error(
                "unsupported_method",
                &format!("Unsupported fyre.geolocation method '{method}'"),
            ));
        }
        Ok("{\"error\":\"unavailable\"}".to_owned())
    }
}

/// Honest terminal motion capability (`fyre.motion`) reporting `{"error":"unavailable"}`
/// when no IMU sensor hardware is present.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableMotionCapability;

impl FyreCapability for UnavailableMotionCapability {
    fn id(&self) -> &str {
        MOTION_CAPABILITY_ID
    }

    fn supported_methods(&self) -> &[&str] {
        &["requestCurrentMotion"]
    }

    fn invoke(&self, method: &str, _payload_json: &str) -> Result<String, String> {
        if method != "requestCurrentMotion" {
            return Err(json_error(
                "unsupported_method",
                &format!("Unsupported fyre.motion method '{method}'"),
            ));
        }
        Ok("{\"error\":\"unavailable\"}".to_owned())
    }
}

// ============================================================================
// 5. OSC-9 / OSC-777 / OSC-99 Terminal Notifications ("fyre.notifications")
// ============================================================================

/// Terminal notification protocol family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OscNotificationProtocol {
    /// iTerm2 / ConEmu OSC-9 (`\x1b]9;<body>\x07`).
    #[default]
    Osc9,
    /// rxvt / Ghostty / WezTerm OSC-777 (`\x1b]777;notify;<title>;<body>\x07`).
    Osc777,
    /// Kitty desktop notification protocol OSC-99.
    Osc99,
}

impl OscNotificationProtocol {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "osc9" | "9" => Some(Self::Osc9),
            "osc777" | "777" => Some(Self::Osc777),
            "osc99" | "99" => Some(Self::Osc99),
            _ => None,
        }
    }
}

/// Recorded terminal notification event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OscNotificationRecord {
    pub id: Option<String>,
    pub protocol: OscNotificationProtocol,
    pub title: String,
    pub body: String,
    pub sequence: String,
}

/// Formats an OSC-9 / OSC-777 / OSC-99 terminal notification escape sequence after stripping
/// ALL C0/DEL/C1/ANSI/OSC/CSI control sequences and semicolon delimiters.
#[must_use]
pub fn format_osc_notification(
    protocol: OscNotificationProtocol,
    title: &str,
    body: &str,
) -> String {
    let clean_title = sanitize_terminal_text(title).replace(';', " ");
    let clean_body = sanitize_terminal_text(body);
    match protocol {
        OscNotificationProtocol::Osc9 => {
            if clean_title.is_empty() {
                format!("\x1b]9;{clean_body}\x07")
            } else if clean_body.is_empty() {
                format!("\x1b]9;{clean_title}\x07")
            } else {
                format!("\x1b]9;{clean_title}: {clean_body}\x07")
            }
        }
        OscNotificationProtocol::Osc777 => {
            let safe_body = clean_body.replace(';', " ");
            format!("\x1b]777;notify;{clean_title};{safe_body}\x07")
        }
        OscNotificationProtocol::Osc99 => {
            let safe_body = clean_body.replace(';', " ");
            format!("\x1b]99;i=1:d=0:p=title;{clean_title}\x1b\\\x1b]99;i=1:d=1:p=body;{safe_body}\x1b\\")
        }
    }
}

/// Terminal desktop notification capability (`fyre.notifications`) emitting sanitized
/// OSC-9 / OSC-777 / OSC-99 sequences (zero OS permissions required per SPEC §8.2 TUI exception).
pub struct OscNotificationCapability {
    default_protocol: OscNotificationProtocol,
    emit_to_stdout: AtomicBool,
    history: Mutex<Vec<OscNotificationRecord>>,
}

impl Default for OscNotificationCapability {
    fn default() -> Self {
        Self::new()
    }
}

impl OscNotificationCapability {
    #[must_use]
    pub fn new() -> Self {
        Self::with_protocol(OscNotificationProtocol::Osc777, false)
    }

    #[must_use]
    pub fn with_protocol(protocol: OscNotificationProtocol, emit_to_stdout: bool) -> Self {
        Self {
            default_protocol: protocol,
            emit_to_stdout: AtomicBool::new(emit_to_stdout),
            history: Mutex::new(Vec::new()),
        }
    }

    /// Emits and records a sanitized notification.
    pub fn notify(
        &self,
        protocol: Option<OscNotificationProtocol>,
        title: &str,
        body: &str,
    ) -> OscNotificationRecord {
        self.post_notification(None, protocol, title, body)
    }

    fn post_notification(
        &self,
        id: Option<String>,
        protocol: Option<OscNotificationProtocol>,
        title: &str,
        body: &str,
    ) -> OscNotificationRecord {
        let proto = protocol.unwrap_or(self.default_protocol);
        let safe_title = sanitize_terminal_text(title);
        let safe_body = sanitize_terminal_text(body);
        let sequence = format_osc_notification(proto, &safe_title, &safe_body);
        if self.emit_to_stdout.load(Ordering::Relaxed) {
            let mut stdout = io::stdout().lock();
            let _ = stdout.write_all(sequence.as_bytes());
            let _ = stdout.flush();
        }
        let rec = OscNotificationRecord {
            id,
            protocol: proto,
            title: safe_title,
            body: safe_body,
            sequence,
        };
        if let Ok(mut hist) = self.history.lock() {
            hist.push(rec.clone());
        }
        rec
    }

    /// Returns all recorded notification records.
    #[must_use]
    pub fn history(&self) -> Vec<OscNotificationRecord> {
        self.history.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl FyreCapability for OscNotificationCapability {
    fn id(&self) -> &str {
        NOTIFICATIONS_CAPABILITY_ID
    }

    fn supported_methods(&self) -> &[&str] {
        &["requestPermission", "post"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        match method {
            "requestPermission" => Ok("{\"status\":\"granted\"}".to_owned()),
            "post" => {
                let parsed = JsonValue::parse(payload_json)
                    .map_err(|e| json_error("invalid_payload", &format!("Invalid JSON payload: {e}")))?;
                let Some(title) = parsed.get("title").and_then(JsonValue::as_str) else {
                    return Err(json_error(
                        "invalid_arguments",
                        "fyre.notifications.post requires a string 'title' property",
                    ));
                };
                let body = parsed
                    .get("body")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("");
                let id = parsed
                    .get("id")
                    .and_then(JsonValue::as_str)
                    .map(sanitize_terminal_text);
                let proto = parsed
                    .get("protocol")
                    .and_then(JsonValue::as_str)
                    .and_then(OscNotificationProtocol::parse);
                let rec = self.post_notification(id.clone(), proto, title, body);
                let mut out = String::from("{\"delivered\":true");
                if let Some(ref notif_id) = id {
                    out.push_str(",\"id\":");
                    write_json_string(&mut out, notif_id);
                }
                out.push_str(",\"sequence\":");
                write_json_string(&mut out, &rec.sequence);
                out.push('}');
                Ok(out)
            }
            other => Err(json_error(
                "unsupported_method",
                &format!("Unsupported fyre.notifications method '{other}'"),
            )),
        }
    }

    fn set_stdout_emission(&self, enabled: bool) {
        self.emit_to_stdout.store(enabled, Ordering::Relaxed);
    }
}

// ============================================================================
// 6. Interactive User-Initiated TUI File Picker ("fyre.filePicker")
// ============================================================================

/// Entry displayed in [`TuiFilePickerModal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePickerEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
}

/// Interactive terminal directory/file browser modal state renderable directly in Ratatui.
#[derive(Debug, Clone)]
pub struct TuiFilePickerModal {
    pub current_dir: PathBuf,
    pub entries: Vec<FilePickerEntry>,
    pub selected: usize,
    pub filter_ext: Option<String>,
    pub open: bool,
    pub chosen_path: Option<PathBuf>,
}

impl TuiFilePickerModal {
    /// Opens a file picker modal starting at `dir` (optional extension filter like `"vml"`).
    #[must_use]
    pub fn open_dir(dir: impl Into<PathBuf>, filter_ext: Option<String>) -> Self {
        let mut modal = Self {
            current_dir: dir.into(),
            entries: Vec::new(),
            selected: 0,
            filter_ext,
            open: true,
            chosen_path: None,
        };
        modal.refresh();
        modal
    }

    /// Reloads directory entries from `self.current_dir` (directories first, then sorted files).
    pub fn refresh(&mut self) {
        self.entries.clear();
        if let Some(parent) = self.current_dir.parent() {
            self.entries.push(FilePickerEntry {
                name: "..".to_owned(),
                path: parent.to_path_buf(),
                is_dir: true,
            });
        }
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        if let Ok(read_dir) = fs::read_dir(&self.current_dir) {
            for entry in read_dir.flatten() {
                let path = entry.path();
                let is_dir = path.is_dir();
                let name = entry.file_name().to_string_lossy().into_owned();
                if !is_dir
                    && let Some(ref ext) = self.filter_ext
                    && path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_none_or(|e| !e.eq_ignore_ascii_case(ext))
                {
                    continue;
                }
                let item = FilePickerEntry { name, path, is_dir };
                if is_dir {
                    dirs.push(item);
                } else {
                    files.push(item);
                }
            }
        }
        dirs.sort_by(|a, b| a.name.cmp(&b.name));
        files.sort_by(|a, b| a.name.cmp(&b.name));
        self.entries.extend(dirs);
        self.entries.extend(files);
        if self.selected >= self.entries.len() {
            self.selected = self.entries.len().saturating_sub(1);
        }
    }

    /// Moves cursor up one entry.
    pub fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    /// Moves cursor down one entry.
    pub fn move_down(&mut self) {
        if self.selected + 1 < self.entries.len() {
            self.selected += 1;
        }
    }

    /// Activates the currently highlighted entry (enters directory or selects file).
    pub fn activate_selected(&mut self) -> Option<PathBuf> {
        let entry = self.entries.get(self.selected)?.clone();
        if entry.is_dir {
            self.current_dir = entry.path;
            self.selected = 0;
            self.refresh();
            None
        } else {
            self.chosen_path = Some(entry.path.clone());
            self.open = false;
            Some(entry.path)
        }
    }

    /// Cancels and closes the picker modal.
    pub fn cancel(&mut self) {
        self.open = false;
        self.chosen_path = None;
    }

    /// Renders the file browser modal centered inside `viewport` (with terminal control escapes stripped).
    pub fn render(&self, viewport: Rect, buf: &mut Buffer, unicode: bool) {
        if !self.open || viewport.width < 12 || viewport.height < 5 {
            return;
        }
        let max_w = viewport.width.saturating_sub(2).clamp(1, 72);
        let min_w = 24u16.min(max_w);
        let w = viewport.width.saturating_sub(8).clamp(min_w, max_w).min(viewport.width);
        let max_h = viewport.height.saturating_sub(2).clamp(1, 20);
        let min_h = 8u16.min(max_h);
        let h = viewport.height.saturating_sub(4).clamp(min_h, max_h).min(viewport.height);
        let rect = Rect::new(
            viewport.x + viewport.width.saturating_sub(w) / 2,
            viewport.y + viewport.height.saturating_sub(h) / 2,
            w,
            h,
        );
        Clear.render(rect, buf);
        let safe_dir = sanitize_terminal_text(&self.current_dir.display().to_string());
        let title = format!(" File Picker: {safe_dir} ");
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(if unicode { BorderType::Rounded } else { BorderType::Plain })
            .border_style(Style::default().fg(Color::Cyan))
            .title(title);
        let inner = block.inner(rect);
        block.render(rect, buf);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(1)])
            .split(inner);

        let visible_rows = usize::from(chunks[0].height);
        let start = if self.selected >= visible_rows {
            self.selected + 1 - visible_rows
        } else {
            0
        };
        let lines: Vec<Line<'static>> = self
            .entries
            .iter()
            .enumerate()
            .skip(start)
            .take(visible_rows)
            .map(|(idx, e)| {
                let is_sel = idx == self.selected;
                let glyph = if e.is_dir {
                    if unicode { "📁 " } else { "[D] " }
                } else if unicode {
                    "📄 "
                } else {
                    "    "
                };
                let style = if is_sel {
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else if e.is_dir {
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::White)
                };
                let safe_name = sanitize_terminal_text(&e.name);
                Line::from(Span::styled(format!("{glyph}{safe_name}"), style))
            })
            .collect();
        Paragraph::new(lines).render(chunks[0], buf);
        Paragraph::new(Line::from(Span::styled(
            "↑/↓ Navigate · Enter Select/Open · Esc Cancel",
            Style::default().fg(Color::DarkGray),
        )))
        .render(chunks[1], buf);
    }
}

type MockPickerFn = Arc<dyn Fn(&Path, Option<&str>) -> Option<PathBuf> + Send + Sync>;

/// User-initiated terminal file picker capability (`fyre.filePicker`) supporting ONLY `"pick"`.
/// Unconfined directory listing methods (`"list"`, `"listDirectory"`, `"readdir"`, `"scan"`)
/// are unconditionally rejected with structured JSON errors per `SPEC.md` §8.2.
pub struct TuiFilePickerCapability {
    root_dir: Mutex<PathBuf>,
    modal: Mutex<Option<TuiFilePickerModal>>,
    mock_picker: Option<MockPickerFn>,
}

impl Default for TuiFilePickerCapability {
    fn default() -> Self {
        Self::new()
    }
}

impl TuiFilePickerCapability {
    /// Creates a file picker rooted at the current working directory.
    #[must_use]
    pub fn new() -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self { root_dir: Mutex::new(cwd), modal: Mutex::new(None), mock_picker: None }
    }

    /// Creates a file picker with a deterministic injectable picker closure for unit tests.
    #[must_use]
    pub fn with_mock_picker<F>(picker: F) -> Self
    where
        F: Fn(&Path, Option<&str>) -> Option<PathBuf> + Send + Sync + 'static,
    {
        let mut cap = Self::new();
        cap.mock_picker = Some(Arc::new(picker));
        cap
    }

    /// Sets the trusted starting directory for interactive user file browsing.
    pub fn set_root_dir(&self, dir: impl Into<PathBuf>) {
        if let Ok(mut guard) = self.root_dir.lock() {
            *guard = dir.into();
        }
    }

    /// Returns a cloned snapshot of the currently active modal, if open.
    #[must_use]
    pub fn active_modal(&self) -> Option<TuiFilePickerModal> {
        self.modal.lock().ok().and_then(|g| g.clone())
    }

    /// Mutates the active interactive file picker modal (for key handling).
    pub fn with_modal_mut<R>(&self, f: impl FnOnce(&mut TuiFilePickerModal) -> R) -> Option<R> {
        self.modal.lock().ok().and_then(|mut g| g.as_mut().map(f))
    }
}

impl FyreCapability for TuiFilePickerCapability {
    fn id(&self) -> &str {
        FILE_PICKER_CAPABILITY_ID
    }

    fn supported_methods(&self) -> &[&str] {
        &["pick"]
    }

    fn active_file_picker_modal(&self) -> Option<TuiFilePickerModal> {
        self.active_modal()
    }

    fn with_file_picker_modal_mut(&self, f: &mut dyn FnMut(&mut TuiFilePickerModal)) -> bool {
        if let Ok(mut guard) = self.modal.lock()
            && let Some(modal) = guard.as_mut()
        {
            f(modal);
            return true;
        }
        false
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        if method != "pick" {
            return Err(json_error(
                "forbidden_method",
                &format!(
                    "Method '{method}' is forbidden on fyre.filePicker; only user-initiated 'pick' is allowed"
                ),
            ));
        }
        let parsed = if payload_json.trim().is_empty() {
            JsonValue::Object(BTreeMap::new())
        } else {
            JsonValue::parse(payload_json)
                .map_err(|e| json_error("invalid_payload", &format!("Invalid JSON payload: {e}")))?
        };
        // Security: always start from host-configured `root_dir`, never arbitrary untrusted paths.
        let dir = self
            .root_dir
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| PathBuf::from("."));

        // Extract optional extension filter from `accept: [".vml", ...]` (canonical schema).
        let ext = parsed
            .get("accept")
            .and_then(JsonValue::as_array)
            .and_then(|arr| arr.iter().find_map(JsonValue::as_str))
            .map(|token| token.trim().trim_start_matches('.').to_owned())
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()));

        if let Some(ref picker) = self.mock_picker {
            return match picker(&dir, ext.as_deref()) {
                Some(path) => {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.to_string_lossy().into_owned());
                    let uri = format!("file://{}", path.to_string_lossy());
                    let mut file_obj = BTreeMap::new();
                    file_obj.insert("name".to_owned(), JsonValue::String(name));
                    file_obj.insert("uri".to_owned(), JsonValue::String(uri));
                    if let Ok(meta) = fs::metadata(&path) {
                        #[allow(clippy::cast_precision_loss)]
                        file_obj.insert("size".to_owned(), JsonValue::Number(meta.len() as f64));
                    }
                    let mut resp = BTreeMap::new();
                    resp.insert(
                        "files".to_owned(),
                        JsonValue::Array(vec![JsonValue::Object(file_obj)]),
                    );
                    resp.insert("cancelled".to_owned(), JsonValue::Bool(false));
                    Ok(JsonValue::Object(resp).to_json_string())
                }
                None => Ok("{\"files\":[],\"cancelled\":true}".to_owned()),
            };
        }

        let modal = TuiFilePickerModal::open_dir(dir, ext);
        if let Ok(mut guard) = self.modal.lock() {
            *guard = Some(modal);
        }
        Ok("{\"files\":[],\"cancelled\":false,\"modalOpen\":true}".to_owned())
    }
}
