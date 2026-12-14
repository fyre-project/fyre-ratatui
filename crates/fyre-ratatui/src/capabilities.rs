//! Native terminal capability bridge (`FyreCapability`) with 4 built-in TUI capabilities:
//! - [`Osc52ClipboardCapability`] (`"clipboard"`): OSC-52 terminal clipboard + in-memory buffer.
//! - [`BellHapticsCapability`] (`"haptics"`): BEL (`\x07`) + visual flash flag.
//! - [`OscNotificationCapability`] (`"notifications"`): OSC-9 / OSC-777 / OSC-99 terminal notifications.
//! - [`TuiFilePickerCapability`] (`"fyre.filePicker"`, alias `"file_picker"`): interactive TUI file browser modal + injectable test picker.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use fyre_bridge::{JsonValue, write_json_string};
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget};

/// Canonical capability identifier for the built-in interactive TUI file picker (SPEC §8.2).
pub const FILE_PICKER_CAPABILITY_ID: &str = "fyre.filePicker";

/// Normalizes legacy/alias capability identifiers to their canonical IDs.
#[must_use]
pub fn canonical_capability_id(capability_id: &str) -> &str {
    match capability_id {
        "file_picker" | "file-picker" => FILE_PICKER_CAPABILITY_ID,
        other => other,
    }
}

/// Native device/terminal capability callable from VML/JS via `crane_mock_host_invoke_capability`.
pub trait FyreCapability: Send + Sync {
    /// Stable capability identifier (e.g., `"clipboard"`, `"haptics"`, `"notifications"`, `"fyre.filePicker"`).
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

    /// Creates a registry pre-populated with all 4 built-in TUI capabilities.
    #[must_use]
    pub fn with_tui_defaults() -> Self {
        let reg = Self::new();
        reg.register(Arc::new(Osc52ClipboardCapability::new()));
        reg.register(Arc::new(BellHapticsCapability::new()));
        reg.register(Arc::new(OscNotificationCapability::new()));
        reg.register(Arc::new(TuiFilePickerCapability::new()));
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

    /// Unregisters a capability by ID, returning `true` if it was present.
    pub fn unregister(&self, capability_id: &str) -> bool {
        let canonical = canonical_capability_id(capability_id);
        self.providers
            .write()
            .map(|mut g| g.remove(capability_id).or_else(|| g.remove(canonical)).is_some())
            .unwrap_or(false)
    }

    /// Returns a cloned handle to the capability registered under `capability_id`
    /// (resolving aliases like `"file_picker"` -> `"fyre.filePicker"`).
    #[must_use]
    pub fn get(&self, capability_id: &str) -> Option<Arc<dyn FyreCapability>> {
        let canonical = canonical_capability_id(capability_id);
        self.providers.read().ok().and_then(|g| {
            g.get(capability_id)
                .or_else(|| g.get(canonical))
                .cloned()
        })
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
    pub fn with_file_picker_modal_mut<R>(&self, f: impl FnOnce(&mut TuiFilePickerModal) -> R) -> Option<R> {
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

    /// Dispatches an invocation to the registered capability provider.
    pub fn invoke(
        &self,
        capability_id: &str,
        method: &str,
        payload_json: &str,
    ) -> Result<String, String> {
        let provider = self
            .get(capability_id)
            .ok_or_else(|| format!("Capability '{capability_id}' is not registered"))?;
        provider.invoke(method, payload_json)
    }
}

// ============================================================================
// 1. OSC-52 Clipboard Capability ("clipboard")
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

/// Terminal clipboard capability using OSC-52 escape sequences plus an in-memory buffer.
pub struct Osc52ClipboardCapability {
    buffer: Mutex<String>,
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
            buffer: Mutex::new(String::new()),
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
            buf.clear();
            buf.push_str(text);
        }
        let seq = encode_osc52_sequence(text);
        if let Ok(mut last) = self.last_sequence.lock() {
            *last = Some(seq.clone());
        }
        if self.emit_to_stdout.load(Ordering::Relaxed) {
            let mut stdout = io::stdout();
            let _ = stdout.write_all(seq.as_bytes());
            let _ = stdout.flush();
        }
        seq
    }

    /// Reads the current in-memory clipboard buffer.
    #[must_use]
    pub fn read_text(&self) -> String {
        self.buffer.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Returns the most recently generated OSC-52 escape sequence, if any.
    #[must_use]
    pub fn last_sequence(&self) -> Option<String> {
        self.last_sequence.lock().ok().and_then(|g| g.clone())
    }
}

impl FyreCapability for Osc52ClipboardCapability {
    fn id(&self) -> &str {
        "clipboard"
    }

    fn supported_methods(&self) -> &[&str] {
        &["writeText", "readText", "write", "read"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        match method {
            "writeText" | "write" => {
                let text = if payload_json.trim().is_empty() {
                    String::new()
                } else {
                    let parsed = JsonValue::parse(payload_json)?;
                    parsed
                        .get("text")
                        .and_then(JsonValue::as_str)
                        .or_else(|| parsed.as_str())
                        .unwrap_or("")
                        .to_owned()
                };
                let seq = self.write_text(&text);
                let mut out = String::from("{\"ok\":true,\"bytes\":");
                out.push_str(&text.len().to_string());
                out.push_str(",\"sequence\":");
                write_json_string(&mut out, &seq);
                out.push('}');
                Ok(out)
            }
            "readText" | "read" => {
                let text = self.read_text();
                let mut out = String::from("{\"text\":");
                write_json_string(&mut out, &text);
                out.push('}');
                Ok(out)
            }
            other => Err(format!("Unsupported clipboard method '{other}'")),
        }
    }

    fn set_stdout_emission(&self, enabled: bool) {
        self.emit_to_stdout.store(enabled, Ordering::Relaxed);
    }
}

// ============================================================================
// 2. Terminal BEL / Visual Flash Haptics Capability ("haptics")
// ============================================================================

/// Terminal haptics fallback emitting ASCII BEL (`\x07`) and toggling a visual flash flag.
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
            let mut stdout = io::stdout();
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
        "haptics"
    }

    fn supported_methods(&self) -> &[&str] {
        &["impact", "notification", "selection", "bell"]
    }

    fn invoke(&self, method: &str, _payload_json: &str) -> Result<String, String> {
        match method {
            "impact" | "notification" | "selection" | "bell" => {
                self.trigger();
                Ok(format!(
                    "{{\"ok\":true,\"method\":\"{method}\",\"bell\":\"\\u0007\",\"visualFlash\":true}}"
                ))
            }
            other => Err(format!("Unsupported haptics method '{other}'")),
        }
    }

    fn set_stdout_emission(&self, enabled: bool) {
        self.emit_to_stdout.store(enabled, Ordering::Relaxed);
    }

    fn take_visual_flash(&self) -> bool {
        self.take_visual_flash()
    }
}

// ============================================================================
// 3. OSC-9 / OSC-777 / OSC-99 Terminal Notifications Capability ("notifications")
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
    pub protocol: OscNotificationProtocol,
    pub title: String,
    pub body: String,
    pub sequence: String,
}

/// Formats an OSC-9 / OSC-777 / OSC-99 terminal notification escape sequence.
#[must_use]
pub fn format_osc_notification(
    protocol: OscNotificationProtocol,
    title: &str,
    body: &str,
) -> String {
    let clean_title = title.replace(['\x07', '\x1b', ';'], " ");
    let clean_body = body.replace(['\x07', '\x1b'], " ");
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
            format!("\x1b]99;i=1:d=0:p=title;{clean_title}\x1b\\\x1b]99;i=1:d=1:p=body;{clean_body}\x1b\\")
        }
    }
}

/// Terminal desktop notification capability emitting OSC-9 / OSC-777 / OSC-99 sequences.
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

    /// Emits and records a notification.
    pub fn notify(
        &self,
        protocol: Option<OscNotificationProtocol>,
        title: &str,
        body: &str,
    ) -> OscNotificationRecord {
        let proto = protocol.unwrap_or(self.default_protocol);
        let sequence = format_osc_notification(proto, title, body);
        if self.emit_to_stdout.load(Ordering::Relaxed) {
            let mut stdout = io::stdout();
            let _ = stdout.write_all(sequence.as_bytes());
            let _ = stdout.flush();
        }
        let rec = OscNotificationRecord {
            protocol: proto,
            title: title.to_owned(),
            body: body.to_owned(),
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
        "notifications"
    }

    fn supported_methods(&self) -> &[&str] {
        &["notify", "show", "send"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        match method {
            "notify" | "show" | "send" => {
                let parsed = if payload_json.trim().is_empty() {
                    JsonValue::Object(BTreeMap::new())
                } else {
                    JsonValue::parse(payload_json)?
                };
                let title = parsed.get("title").and_then(JsonValue::as_str).unwrap_or("Fyre");
                let body = parsed
                    .get("body")
                    .or_else(|| parsed.get("message"))
                    .and_then(JsonValue::as_str)
                    .unwrap_or("");
                let proto = parsed
                    .get("protocol")
                    .and_then(JsonValue::as_str)
                    .and_then(OscNotificationProtocol::parse);
                let rec = self.notify(proto, title, body);
                let mut out = String::from("{\"ok\":true,\"sequence\":");
                write_json_string(&mut out, &rec.sequence);
                out.push('}');
                Ok(out)
            }
            other => Err(format!("Unsupported notifications method '{other}'")),
        }
    }

    fn set_stdout_emission(&self, enabled: bool) {
        self.emit_to_stdout.store(enabled, Ordering::Relaxed);
    }
}

// ============================================================================
// 4. Interactive TUI File Picker Capability ("file_picker")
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

    /// Renders the file browser modal centered inside `viewport`.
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
        let title = format!(" File Picker: {} ", self.current_dir.display());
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
                Line::from(Span::styled(format!("{glyph}{}", e.name), style))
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

/// Terminal file picker capability supporting an interactive [`TuiFilePickerModal`] and an
/// injectable test picker callback.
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

    /// Sets the default starting directory for interactive file browsing.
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
        &["pick", "open", "list"]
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
        let parsed = if payload_json.trim().is_empty() {
            JsonValue::Object(BTreeMap::new())
        } else {
            JsonValue::parse(payload_json)?
        };
        let dir = parsed
            .get("dir")
            .and_then(JsonValue::as_str)
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                self.root_dir
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_else(|_| PathBuf::from("."))
            });
        let ext = parsed.get("extension").and_then(JsonValue::as_str).map(str::to_owned);

        match method {
            "pick" | "open" => {
                if let Some(ref picker) = self.mock_picker {
                    return match picker(&dir, ext.as_deref()) {
                        Some(path) => {
                            let mut out = String::from("{\"cancelled\":false,\"path\":");
                            write_json_string(&mut out, &path.to_string_lossy());
                            out.push('}');
                            Ok(out)
                        }
                        None => Ok("{\"cancelled\":true,\"path\":null}".to_owned()),
                    };
                }
                let modal = TuiFilePickerModal::open_dir(dir, ext);
                let count = modal.entries.len();
                if let Ok(mut guard) = self.modal.lock() {
                    *guard = Some(modal);
                }
                Ok(format!("{{\"modalOpen\":true,\"entries\":{count}}}"))
            }
            "list" => {
                let modal = TuiFilePickerModal::open_dir(dir, ext);
                let items: Vec<JsonValue> = modal
                    .entries
                    .iter()
                    .map(|e| {
                        let mut m = BTreeMap::new();
                        m.insert("name".to_owned(), JsonValue::String(e.name.clone()));
                        m.insert(
                            "path".to_owned(),
                            JsonValue::String(e.path.to_string_lossy().into_owned()),
                        );
                        m.insert("isDir".to_owned(), JsonValue::Bool(e.is_dir));
                        JsonValue::Object(m)
                    })
                    .collect();
                let mut root = BTreeMap::new();
                root.insert("entries".to_owned(), JsonValue::Array(items));
                Ok(JsonValue::Object(root).to_json_string())
            }
            other => Err(format!("Unsupported file_picker method '{other}'")),
        }
    }
}
