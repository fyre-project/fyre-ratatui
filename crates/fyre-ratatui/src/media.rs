//! Terminal media renderer (`<AsyncImage>` half-block `▀`/`▄` truecolor + ASCII fallback,
//! bounded LRU image cache, data URI & local HTTP fetcher) and `<Image systemName="...">`
//! Unicode/ASCII icon fallback table.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fyre_bridge::FyreColorDepth;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};

use crate::style::adapt_color;

/// Maximum cached decoded images in [`FyreImageCache`].
pub const MAX_CACHED_IMAGES: usize = 64;
/// Maximum total decoded pixel bytes retained across [`FyreImageCache`] (4 MiB).
pub const MAX_CACHED_IMAGE_BYTES: usize = 4 * 1024 * 1024;

/// Decoded RGBA bitmap suitable for half-block (`▀`/`▄`) or ASCII terminal rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreImageBitmap {
    pub width: u32,
    pub height: u32,
    /// Row-major RGBA pixels (`width * height` entries).
    pub pixels: Vec<[u8; 4]>,
}

impl FyreImageBitmap {
    /// Returns the total byte footprint of this decoded bitmap.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.pixels.len().saturating_mul(4)
    }

    /// Samples the nearest pixel at normalized coordinates `(u, v)` in `[0.0, 1.0)`.
    #[must_use]
    pub fn sample(&self, u: f64, v: f64) -> [u8; 4] {
        if self.width == 0 || self.height == 0 || self.pixels.is_empty() {
            return [0, 0, 0, 0];
        }
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let x = ((u.clamp(0.0, 0.9999) * self.width as f64) as u32).min(self.width - 1);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let y = ((v.clamp(0.0, 0.9999) * self.height as f64) as u32).min(self.height - 1);
        let idx = (y as usize)
            .saturating_mul(self.width as usize)
            .saturating_add(x as usize);
        self.pixels.get(idx).copied().unwrap_or([0, 0, 0, 255])
    }

    /// Renders this bitmap into `area` using half-block `▀`/`▄` truecolor cells when
    /// `unicode && depth != Mono`, or an ASCII luminance ramp otherwise.
    pub fn render_into(&self, area: Rect, buf: &mut Buffer, depth: FyreColorDepth, unicode: bool) {
        if area.width == 0 || area.height == 0 || self.width == 0 || self.height == 0 {
            return;
        }
        const ASCII_RAMP: &[u8] = b" .:-=+*#%@";
        let use_half_blocks = unicode && depth != FyreColorDepth::Mono;
        let cols = usize::from(area.width);
        let rows = usize::from(area.height);

        for row in 0..rows {
            for col in 0..cols {
                let x = area.x.saturating_add(u16::try_from(col).unwrap_or(0));
                let y = area.y.saturating_add(u16::try_from(row).unwrap_or(0));
                let Some(cell) = buf.cell_mut((x, y)) else {
                    continue;
                };
                #[allow(clippy::cast_precision_loss)]
                let u = (col as f64 + 0.5) / (cols as f64);

                if use_half_blocks {
                    #[allow(clippy::cast_precision_loss)]
                    let v_top = (row as f64 * 2.0 + 0.5) / (rows as f64 * 2.0);
                    #[allow(clippy::cast_precision_loss)]
                    let v_bot = (row as f64 * 2.0 + 1.5) / (rows as f64 * 2.0);
                    let top = self.sample(u, v_top);
                    let bot = self.sample(u, v_bot);
                    let top_visible = top[3] >= 32;
                    let bot_visible = bot[3] >= 32;
                    match (top_visible, bot_visible) {
                        (true, true) => {
                            let fg = adapt_color(Color::Rgb(top[0], top[1], top[2]), depth);
                            let bg = adapt_color(Color::Rgb(bot[0], bot[1], bot[2]), depth);
                            cell.set_symbol("▀").set_style(Style::default().fg(fg).bg(bg));
                        }
                        (true, false) => {
                            let fg = adapt_color(Color::Rgb(top[0], top[1], top[2]), depth);
                            cell.set_symbol("▀").set_style(Style::default().fg(fg));
                        }
                        (false, true) => {
                            let fg = adapt_color(Color::Rgb(bot[0], bot[1], bot[2]), depth);
                            cell.set_symbol("▄").set_style(Style::default().fg(fg));
                        }
                        (false, false) => {
                            cell.set_symbol(" ");
                        }
                    }
                } else {
                    #[allow(clippy::cast_precision_loss)]
                    let v = (row as f64 + 0.5) / (rows as f64);
                    let px = self.sample(u, v);
                    let lum = (0.2126 * f64::from(px[0])
                        + 0.7152 * f64::from(px[1])
                        + 0.0722 * f64::from(px[2]))
                        / 255.0;
                    #[allow(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        clippy::cast_precision_loss
                    )]
                    let idx = ((lum.clamp(0.0, 1.0) * (ASCII_RAMP.len() - 1) as f64).round()
                        as usize)
                        .min(ASCII_RAMP.len() - 1);
                    let ch = ASCII_RAMP[idx] as char;
                    let mut st = Style::default();
                    if depth != FyreColorDepth::Mono {
                        let fg = adapt_color(Color::Rgb(px[0], px[1], px[2]), depth);
                        if fg != Color::Reset {
                            st = st.fg(fg);
                        }
                    }
                    cell.set_symbol(&ch.to_string()).set_style(st);
                }
            }
        }
    }
}

/// Cached fetch outcome for an `<AsyncImage src="...">`.
#[derive(Debug, Clone)]
pub enum CachedImageEntry {
    Ready(FyreImageBitmap),
    Failed(String),
}

struct ImageCacheInner {
    max_entries: usize,
    max_bytes: usize,
    total_bytes: usize,
    entries: HashMap<String, CachedImageEntry>,
    order: VecDeque<String>,
}

impl ImageCacheInner {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1024),
            total_bytes: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&mut self, key: &str) -> Option<CachedImageEntry> {
        let val = self.entries.get(key).cloned()?;
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.to_owned());
        Some(val)
    }

    fn insert(&mut self, key: String, val: CachedImageEntry) {
        let entry_bytes = match &val {
            CachedImageEntry::Ready(bmp) => bmp.byte_len(),
            CachedImageEntry::Failed(s) => s.len(),
        };
        if let Some(old) = self.entries.remove(&key) {
            let old_bytes = match old {
                CachedImageEntry::Ready(bmp) => bmp.byte_len(),
                CachedImageEntry::Failed(s) => s.len(),
            };
            self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
        }
        while !self.order.is_empty()
            && (self.order.len() >= self.max_entries
                || self.total_bytes.saturating_add(entry_bytes) > self.max_bytes)
        {
            if let Some(oldest) = self.order.pop_front()
                && let Some(evicted) = self.entries.remove(&oldest)
            {
                let eb = match evicted {
                    CachedImageEntry::Ready(bmp) => bmp.byte_len(),
                    CachedImageEntry::Failed(s) => s.len(),
                };
                self.total_bytes = self.total_bytes.saturating_sub(eb);
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(entry_bytes);
        self.order.push_back(key.clone());
        self.entries.insert(key, val);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
    }
}

/// Thread-safe bounded LRU image cache supporting `data:` URIs, procedural `fyre://sample/*`
/// assets, and local `http://` fetches.
#[derive(Clone)]
pub struct FyreImageCache {
    inner: Arc<Mutex<ImageCacheInner>>,
}

impl std::fmt::Debug for FyreImageCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FyreImageCache")
            .field("len", &self.len())
            .field("bytes", &self.byte_len())
            .finish()
    }
}

impl Default for FyreImageCache {
    fn default() -> Self {
        Self::new()
    }
}

impl FyreImageCache {
    /// Creates a new bounded LRU image cache (64 entries, 4 MiB pixel budget).
    #[must_use]
    pub fn new() -> Self {
        Self::with_limits(MAX_CACHED_IMAGES, MAX_CACHED_IMAGE_BYTES)
    }

    /// Creates a cache with explicit entry and byte limits.
    #[must_use]
    pub fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self { inner: Arc::new(Mutex::new(ImageCacheInner::new(max_entries, max_bytes))) }
    }

    /// Inserts a pre-decoded bitmap under `src` (useful for tests or app-bundled assets).
    pub fn insert_bitmap(&self, src: impl Into<String>, bitmap: FyreImageBitmap) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.insert(src.into(), CachedImageEntry::Ready(bitmap));
        }
    }

    /// Resolves `src` from cache, or decodes/fetches and caches it on miss.
    #[must_use]
    pub fn resolve(&self, src: &str) -> CachedImageEntry {
        if let Ok(mut guard) = self.inner.lock()
            && let Some(hit) = guard.get(src)
        {
            return hit;
        }

        let loaded = match load_image_from_src(src) {
            Ok(bmp) => CachedImageEntry::Ready(bmp),
            Err(err) => CachedImageEntry::Failed(err),
        };
        if let Ok(mut guard) = self.inner.lock() {
            guard.insert(src.to_owned(), loaded.clone());
        }
        loaded
    }

    /// Returns the number of cached entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.lock().map(|g| g.entries.len()).unwrap_or(0)
    }

    /// Returns `true` when the cache is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns total decoded pixel bytes currently cached.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.inner.lock().map(|g| g.total_bytes).unwrap_or(0)
    }

    /// Evicts all cached images (called under memory pressure).
    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.clear();
        }
    }
}

fn load_image_from_src(src: &str) -> Result<FyreImageBitmap, String> {
    let trimmed = src.trim();
    if trimmed.is_empty() {
        return Err("empty image src".to_owned());
    }
    if let Some(rest) = trimmed.strip_prefix("fyre://sample/") {
        return Ok(generate_sample_bitmap(rest));
    }
    if let Some(rest) = trimmed.strip_prefix("data:") {
        return decode_data_uri(rest);
    }
    if trimmed.starts_with("http://") {
        let bytes = http_get_bytes(trimmed, Duration::from_millis(300))?;
        return decode_image_bytes(&bytes);
    }
    Err(format!("unsupported or offline image URL '{trimmed}'"))
}

fn decode_data_uri(rest: &str) -> Result<FyreImageBitmap, String> {
    let (meta, data_part) = rest
        .split_once(',')
        .ok_or_else(|| "malformed data: URI (missing comma)".to_owned())?;
    let is_base64 = meta.split(';').any(|p| p.eq_ignore_ascii_case("base64"));
    let raw_bytes = if is_base64 {
        base64_decode(data_part)?
    } else {
        percent_decode(data_part)
    };
    if meta.to_ascii_lowercase().starts_with("image/fyre+rgba") {
        return decode_fyre_rgba(&raw_bytes);
    }
    decode_image_bytes(&raw_bytes)
}

/// Decodes a raw BMP, Netpbm PPM (`P3`/`P6`), or `fyre+rgba` byte stream into [`FyreImageBitmap`].
pub fn decode_image_bytes(bytes: &[u8]) -> Result<FyreImageBitmap, String> {
    if bytes.len() >= 2 && &bytes[0..2] == b"BM" {
        return decode_bmp(bytes);
    }
    if bytes.len() >= 2 && (bytes.starts_with(b"P6") || bytes.starts_with(b"P3")) {
        return decode_ppm(bytes);
    }
    Err("unsupported binary image format (supported: BMP, PPM P3/P6, data:image/fyre+rgba)".to_owned())
}

fn decode_fyre_rgba(bytes: &[u8]) -> Result<FyreImageBitmap, String> {
    if bytes.len() < 4 {
        return Err("truncated fyre+rgba header".to_owned());
    }
    let width = u32::from(u16::from_le_bytes([bytes[0], bytes[1]]));
    let height = u32::from(u16::from_le_bytes([bytes[2], bytes[3]]));
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if width == 0 || height == 0 || bytes.len() < 4 + expected {
        return Err("invalid fyre+rgba dimensions or payload size".to_owned());
    }
    let mut pixels = Vec::with_capacity((width as usize) * (height as usize));
    for chunk in bytes[4..4 + expected].chunks_exact(4) {
        pixels.push([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    Ok(FyreImageBitmap { width, height, pixels })
}

fn decode_bmp(bytes: &[u8]) -> Result<FyreImageBitmap, String> {
    if bytes.len() < 54 {
        return Err("truncated BMP header".to_owned());
    }
    let data_offset = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]) as usize;
    let width = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
    let height_signed = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]);
    let bpp = u16::from_le_bytes([bytes[28], bytes[29]]);
    let compression = u32::from_le_bytes([bytes[30], bytes[31], bytes[32], bytes[33]]);
    if width <= 0 || height_signed == 0 || compression != 0 || (bpp != 24 && bpp != 32) {
        return Err("unsupported BMP variant (need uncompressed 24/32-bit BMP)".to_owned());
    }
    let top_down = height_signed < 0;
    let w = width as usize;
    let h = height_signed.unsigned_abs() as usize;
    if w > 1024 || h > 1024 {
        return Err("BMP dimensions exceed 1024x1024 limit".to_owned());
    }
    let bytes_per_px = usize::from(bpp / 8);
    let row_stride = (w * bytes_per_px).div_ceil(4) * 4;
    if data_offset.saturating_add(row_stride.saturating_mul(h)) > bytes.len() {
        return Err("truncated BMP pixel buffer".to_owned());
    }
    let mut pixels = vec![[0u8; 4]; w * h];
    for row in 0..h {
        let src_row = if top_down { row } else { h - 1 - row };
        let row_start = data_offset + src_row * row_stride;
        for col in 0..w {
            let p = row_start + col * bytes_per_px;
            let b = bytes[p];
            let g = bytes[p + 1];
            let r = bytes[p + 2];
            let a = if bytes_per_px == 4 { bytes[p + 3] } else { 255 };
            pixels[row * w + col] = [r, g, b, a];
        }
    }
    Ok(FyreImageBitmap {
        width: u32::try_from(w).unwrap_or(1),
        height: u32::try_from(h).unwrap_or(1),
        pixels,
    })
}

fn decode_ppm(bytes: &[u8]) -> Result<FyreImageBitmap, String> {
    let is_binary = bytes.starts_with(b"P6");
    let mut pos = 2usize;
    let mut header_nums = Vec::with_capacity(3);
    while header_nums.len() < 3 && pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos < bytes.len() && bytes[pos] == b'#' {
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        let start = pos;
        while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() && bytes[pos] != b'#' {
            pos += 1;
        }
        let tok = std::str::from_utf8(&bytes[start..pos]).map_err(|_| "invalid PPM header")?;
        let val = tok.parse::<usize>().map_err(|_| "invalid PPM dimension")?;
        header_nums.push(val);
    }
    if header_nums.len() < 3 {
        return Err("incomplete PPM header".to_owned());
    }
    let (w, h, maxval) = (header_nums[0], header_nums[1], header_nums[2]);
    if w == 0 || h == 0 || w > 1024 || h > 1024 || maxval == 0 || maxval > 255 {
        return Err("unsupported PPM dimensions or maxval".to_owned());
    }
    if pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    let mut pixels = Vec::with_capacity(w * h);
    if is_binary {
        let need = w * h * 3;
        if pos + need > bytes.len() {
            return Err("truncated P6 PPM data".to_owned());
        }
        for chunk in bytes[pos..pos + need].chunks_exact(3) {
            pixels.push([chunk[0], chunk[1], chunk[2], 255]);
        }
    } else {
        let rest = std::str::from_utf8(&bytes[pos..]).map_err(|_| "invalid P3 UTF-8")?;
        let mut nums = rest
            .split_whitespace()
            .filter_map(|t| t.parse::<u8>().ok());
        for _ in 0..(w * h) {
            let r = nums.next().ok_or_else(|| "truncated P3 RGB data".to_owned())?;
            let g = nums.next().ok_or_else(|| "truncated P3 RGB data".to_owned())?;
            let b = nums.next().ok_or_else(|| "truncated P3 RGB data".to_owned())?;
            pixels.push([r, g, b, 255]);
        }
    }
    Ok(FyreImageBitmap {
        width: u32::try_from(w).unwrap_or(1),
        height: u32::try_from(h).unwrap_or(1),
        pixels,
    })
}

fn http_get_bytes(url: &str, timeout: Duration) -> Result<Vec<u8>, String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| "only http:// supported in built-in std fetcher".to_owned())?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let addr_str = if host_port.contains(':') {
        host_port.to_owned()
    } else {
        format!("{host_port}:80")
    };
    let addr = addr_str
        .to_socket_addrs()
        .map_err(|e| format!("DNS resolution failed: {e}"))?
        .next()
        .ok_or_else(|| "no socket address found".to_owned())?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("HTTP connect failed: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\nUser-Agent: fyre-ratatui/0.2\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("HTTP write failed: {e}"))?;
    let mut raw = Vec::new();
    stream
        .take(2 * 1024 * 1024)
        .read_to_end(&mut raw)
        .map_err(|e| format!("HTTP read failed: {e}"))?;
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed HTTP response".to_owned())?;
    let status_line = std::str::from_utf8(&raw[..sep])
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or("");
    if !status_line.contains(" 200 ") {
        return Err(format!("HTTP error: {status_line}"));
    }
    Ok(raw[sep + 4..].to_vec())
}

/// Generates crisp procedural TrueColor sample bitmaps for `fyre://sample/<name>`.
#[must_use]
pub fn generate_sample_bitmap(name: &str) -> FyreImageBitmap {
    let (w, h) = (32u32, 16u32);
    let mut pixels = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            #[allow(clippy::cast_precision_loss)]
            let u = x as f64 / (w - 1) as f64;
            #[allow(clippy::cast_precision_loss)]
            let v = y as f64 / (h - 1) as f64;
            let px = match name.trim().to_ascii_lowercase().as_str() {
                "ember" => {
                    let dx = (u - 0.5) * 2.0;
                    let dy = (v - 0.55) * 2.0;
                    let d = (dx * dx + dy * dy).sqrt();
                    if d < 0.35 {
                        [255, 196, 20, 255]
                    } else if d < 0.65 {
                        [255, 92, 31, 255]
                    } else if d < 0.92 {
                        [217, 38, 78, 255]
                    } else {
                        [15, 23, 42, 255]
                    }
                }
                "topology" => {
                    let wave = ((u * std::f64::consts::TAU * 2.0).sin() * 0.25 + 0.5 - v).abs();
                    if wave < 0.08 {
                        [56, 189, 248, 255]
                    } else if wave < 0.18 {
                        [167, 139, 250, 255]
                    } else {
                        let bg = (20.0 + v * 35.0) as u8;
                        [15, bg, bg.saturating_add(24), 255]
                    }
                }
                "checker" => {
                    let on = ((x / 4) + (y / 2)).is_multiple_of(2);
                    if on { [56, 189, 248, 255] } else { [30, 41, 59, 255] }
                }
                _ => {
                    // "spectrum" default
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let r = (u * 240.0 + 15.0) as u8;
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let g = ((1.0 - v) * 200.0 + 40.0) as u8;
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let b = ((1.0 - u) * 220.0 + 35.0) as u8;
                    [r, g, b, 255]
                }
            };
            pixels.push(px);
        }
    }
    FyreImageBitmap { width: w, height: h, pixels }
}

/// Pure-std base64 decoder.
pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let mut vals = Vec::with_capacity(input.len());
    for b in input.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' | b'\t' => continue,
            _ => return Err(format!("invalid base64 byte 0x{b:02x}")),
        };
        vals.push(v);
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    for chunk in vals.chunks(4) {
        if chunk.len() >= 2 {
            out.push((chunk[0] << 2) | (chunk[1] >> 4));
        }
        if chunk.len() >= 3 {
            out.push((chunk[1] << 4) | (chunk[2] >> 2));
        }
        if chunk.len() == 4 {
            out.push((chunk[2] << 6) | chunk[3]);
        }
    }
    Ok(out)
}

fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// Renders an `<AsyncImage>` fallback box displaying `alt` text when loading fails.
pub fn render_image_alt_fallback(area: Rect, buf: &mut Buffer, alt: &str, style: Style) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let label = if alt.trim().is_empty() { "[image]" } else { alt.trim() };
    Paragraph::new(Line::from(Span::styled(
        format!("[IMG: {label}]"),
        style.add_modifier(Modifier::ITALIC),
    )))
    .render(Rect::new(area.x, area.y, area.width, 1), buf);
}

/// Resolves `<Image systemName="...">` to a crisp Unicode glyph or pure ASCII fallback.
#[must_use]
pub fn resolve_system_icon(system_name: &str, unicode: bool) -> &'static str {
    let key = system_name.trim().to_ascii_lowercase();
    let (uni, ascii) = match key.as_str() {
        "heart" => ("♡", "<3"),
        "heart.fill" => ("♥", "<3"),
        "star" => ("☆", "*"),
        "star.fill" => ("★", "*"),
        "flame" | "flame.fill" => ("🔥", "^"),
        "bolt" | "bolt.fill" => ("⚡", "!"),
        "gear" | "gearshape" | "settings" => ("⚙", "[*]"),
        "bell" | "bell.fill" => ("🔔", "(!)"),
        "checkmark" => ("✓", "OK"),
        "checkmark.circle" | "checkmark.circle.fill" => ("✔", "[OK]"),
        "xmark" => ("✕", "X"),
        "xmark.circle" | "xmark.circle.fill" => ("✖", "[X]"),
        "exclamationmark.triangle" | "warning" => ("⚠", "/!\\"),
        "info.circle" | "info" => ("ℹ", "(i)"),
        "wifi" => ("📶", "[W]"),
        "wifi.slash" | "offline" => ("⊘", "[/]"),
        "folder" | "folder.fill" => ("📁", "[D]"),
        "doc" | "doc.text" => ("📄", "[F]"),
        "doc.on.doc" | "copy" | "clipboard" => ("⧉", "[CP]"),
        "terminal" | "chevron.left.forwardslash.chevron.right" => ("⌘", ">_"),
        "magnifyingglass" | "search" => ("🔍", "[?]"),
        "arrow.left" => ("←", "<-"),
        "arrow.right" => ("→", "->"),
        "arrow.up" => ("↑", "^"),
        "arrow.down" => ("↓", "v"),
        "chevron.left" => ("‹", "<"),
        "chevron.right" => ("›", ">"),
        "chevron.up" => ("⌃", "^"),
        "chevron.down" => ("⌄", "v"),
        "play" | "play.fill" => ("▶", ">"),
        "pause" | "pause.fill" => ("⏸", "||"),
        "stop" | "stop.fill" => ("⏹", "[]"),
        "plus" | "plus.circle" => ("+", "+"),
        "minus" | "minus.circle" => ("−", "-"),
        "trash" | "trash.fill" => ("🗑", "[DEL]"),
        "lock" | "lock.fill" => ("🔒", "[L]"),
        "lock.open" | "unlock" => ("🔓", "[U]"),
        "person" | "person.fill" => ("👤", "[P]"),
        "globe" => ("🌐", "(G)"),
        "cloud" | "cloud.fill" => ("☁", "(C)"),
        "cpu" => ("▣", "[CPU]"),
        "memorychip" => ("▤", "[MEM]"),
        "network" | "antenna.radiowaves.left.and.right" => ("◎", "(~)"),
        "photo" | "photo.fill" => ("🖼", "[IMG]"),
        "sparkles" => ("✦", "*"),
        "circle.fill" => ("●", "*"),
        "circle" => ("○", "o"),
        _ => ("◈", "[?]"),
    };
    if unicode { uni } else { ascii }
}
