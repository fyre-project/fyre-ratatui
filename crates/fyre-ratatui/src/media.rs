//! Terminal media renderer (`<AsyncImage>` half-block `▀`/`▄` truecolor + ASCII fallback,
//! bounded LRU image cache, non-blocking background HTTP fetcher, pure-Rust PNG/BMP/PPM decoder)
//! and `<Image systemName="...">` Unicode/ASCII icon fallback table.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use fyre_bridge::{FyreColorDepth, UrlContext, sanitize_url};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};

use crate::capabilities::sanitize_terminal_text;
use crate::registry::is_allowed_internal_image_uri;
use crate::style::adapt_color;

/// Maximum cached decoded images in [`FyreImageCache`].
pub const MAX_CACHED_IMAGES: usize = 64;
/// Maximum total decoded pixel bytes retained across [`FyreImageCache`] (4 MiB).
pub const MAX_CACHED_IMAGE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum PNG decompressed scanline payload (16 MiB) to guard against decompression bombs.
const MAX_PNG_RAW_BYTES: usize = 16 * 1024 * 1024;
/// Maximum PNG width/height dimension supported in terminal rendering.
const MAX_PNG_DIM: u32 = 2048;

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
    /// Background worker is currently fetching/decoding this remote URL (non-blocking).
    Pending,
    /// Decoded RGBA bitmap ready for rendering.
    Ready(FyreImageBitmap),
    /// Fetch or decode failed with a descriptive reason.
    Failed(String),
}

impl CachedImageEntry {
    fn byte_len(&self) -> usize {
        match self {
            Self::Pending => 0,
            Self::Ready(bmp) => bmp.byte_len(),
            Self::Failed(s) => s.len(),
        }
    }
}

struct ImageCacheInner {
    max_entries: usize,
    max_bytes: usize,
    total_bytes: usize,
    entries: HashMap<String, CachedImageEntry>,
    order: VecDeque<String>,
    in_flight: HashSet<String>,
}

impl ImageCacheInner {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1024),
            total_bytes: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
            in_flight: HashSet::new(),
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
        let entry_bytes = val.byte_len();
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.byte_len());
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
                self.total_bytes = self.total_bytes.saturating_sub(evicted.byte_len());
                self.in_flight.remove(&oldest);
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(entry_bytes);
        self.order.push_back(key.clone());
        self.entries.insert(key, val);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.in_flight.clear();
        self.total_bytes = 0;
    }
}

/// Thread-safe bounded LRU image cache supporting `data:` URIs, procedural `fyre://sample/*`
/// assets, and non-blocking background `http://` fetches (PNG, BMP, PPM P3/P6, `fyre+rgba`).
#[derive(Clone)]
pub struct FyreImageCache {
    inner: Arc<Mutex<ImageCacheInner>>,
    revision: Arc<AtomicU64>,
    worker_tx: Arc<Mutex<Option<Sender<String>>>>,
}

impl std::fmt::Debug for FyreImageCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FyreImageCache")
            .field("len", &self.len())
            .field("bytes", &self.byte_len())
            .field("revision", &self.revision())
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
        Self {
            inner: Arc::new(Mutex::new(ImageCacheInner::new(max_entries, max_bytes))),
            revision: Arc::new(AtomicU64::new(0)),
            worker_tx: Arc::new(Mutex::new(None)),
        }
    }

    /// Inserts a pre-decoded bitmap under `src` (useful for tests or app-bundled assets).
    pub fn insert_bitmap(&self, src: impl Into<String>, bitmap: FyreImageBitmap) {
        if let Ok(mut guard) = self.inner.lock() {
            let key = src.into();
            guard.in_flight.remove(&key);
            guard.insert(key, CachedImageEntry::Ready(bitmap));
            self.revision.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Returns a monotonic counter incremented whenever a background image load finishes.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    /// Resolves `src` without blocking the UI draw thread.
    ///
    /// - `fyre://sample/*` and `data:*` URIs decode immediately.
    /// - `http://` URLs return [`CachedImageEntry::Pending`] immediately on miss and fetch
    ///   asynchronously on a background worker thread, bumping [`Self::revision()`] when ready.
    /// - Unsupported schemes (e.g. `https://` without TLS or `ftp://`) return a descriptive
    ///   [`CachedImageEntry::Failed`] immediately without blocking.
    #[must_use]
    pub fn resolve(&self, src: &str) -> CachedImageEntry {
        let trimmed = src.trim();
        if trimmed.is_empty() {
            return CachedImageEntry::Failed("empty image src".to_owned());
        }

        if let Ok(mut guard) = self.inner.lock()
            && let Some(hit) = guard.get(trimmed)
        {
            return hit;
        }

        // Reject raw control/C1 bytes or whitespace inside URLs before any local or network handling.
        if trimmed.chars().any(|c| {
            let cp = c as u32;
            cp < 0x20 || cp == 0x7F || (0x80..=0x9F).contains(&cp)
        }) {
            return self.cache_failed(trimmed, "rejected image URL containing control characters".to_owned());
        }

        // Fast synchronous local sources (`fyre://sample/<alnum>` and validated `data:` URIs).
        if let Some(rest) = trimmed.strip_prefix("fyre://sample/") {
            if !is_allowed_internal_image_uri(trimmed) {
                return self.cache_failed(trimmed, "invalid procedural fyre://sample/ identifier".to_owned());
            }
            let entry = CachedImageEntry::Ready(generate_sample_bitmap(rest));
            if let Ok(mut guard) = self.inner.lock() {
                guard.insert(trimmed.to_owned(), entry.clone());
            }
            return entry;
        }

        // Enforce strict per-context URL policy (`UrlContext::Image`) — blocks SVG data URIs,
        // `file://`, `javascript:`, CRLF smuggling, userinfo, dot-segments, and unknown schemes.
        let is_internal_rgba = is_allowed_internal_image_uri(trimmed);
        if !is_internal_rgba
            && let Err(err) = sanitize_url(trimmed, UrlContext::Image)
        {
            return self.cache_failed(trimmed, format!("blocked unsafe image URL: {err}"));
        }

        if let Some(rest) = trimmed.strip_prefix("data:") {
            let entry = match decode_data_uri(rest) {
                Ok(bmp) => CachedImageEntry::Ready(bmp),
                Err(err) => CachedImageEntry::Failed(err),
            };
            if let Ok(mut guard) = self.inner.lock() {
                guard.insert(trimmed.to_owned(), entry.clone());
            }
            return entry;
        }

        // Remote `http://` URLs MUST NEVER block `terminal.draw()` — validate authority/SSRF
        // synchronously first, then enqueue onto background worker!
        if trimmed.starts_with("http://") {
            if let Err(err) = validate_http_image_url_sync(trimmed) {
                return self.cache_failed(trimmed, err);
            }
            let should_enqueue = if let Ok(mut guard) = self.inner.lock() {
                if let Some(hit) = guard.get(trimmed) {
                    return hit;
                }
                guard.insert(trimmed.to_owned(), CachedImageEntry::Pending);
                guard.in_flight.insert(trimmed.to_owned())
            } else {
                false
            };
            if should_enqueue {
                self.enqueue_http_fetch(trimmed.to_owned());
            }
            return CachedImageEntry::Pending;
        }

        // Clear descriptive error for unsupported schemes (including `https://` when TLS is absent).
        let err = if trimmed.starts_with("https://") {
            format!(
                "unsupported scheme 'https://' in built-in std image fetcher (use http://, data:, or fyre://sample/): '{trimmed}'"
            )
        } else {
            format!(
                "unsupported image URL scheme in '{trimmed}' (supported: http://, data:, fyre://sample/)"
            )
        };
        self.cache_failed(trimmed, err)
    }

    fn cache_failed(&self, key: &str, err: String) -> CachedImageEntry {
        let entry = CachedImageEntry::Failed(err);
        if let Ok(mut guard) = self.inner.lock() {
            guard.insert(key.to_owned(), entry.clone());
        }
        entry
    }

    fn enqueue_http_fetch(&self, url: String) {
        let tx = {
            let Ok(mut slot) = self.worker_tx.lock() else {
                return;
            };
            if let Some(ref existing) = *slot {
                existing.clone()
            } else {
                let (tx, rx) = mpsc::channel::<String>();
                let inner = Arc::clone(&self.inner);
                let rev = Arc::clone(&self.revision);
                let _ = thread::Builder::new()
                    .name("fyre-ratatui-image-worker".to_owned())
                    .spawn(move || {
                        while let Ok(target_url) = rx.recv() {
                            let outcome = match http_get_bytes(&target_url, Duration::from_secs(2))
                                .and_then(|bytes| decode_image_bytes(&bytes))
                            {
                                Ok(bmp) => CachedImageEntry::Ready(bmp),
                                Err(err) => CachedImageEntry::Failed(err),
                            };
                            if let Ok(mut guard) = inner.lock() {
                                guard.in_flight.remove(&target_url);
                                guard.insert(target_url, outcome);
                            }
                            rev.fetch_add(1, Ordering::SeqCst);
                        }
                    });
                *slot = Some(tx.clone());
                tx
            }
        };
        if tx.send(url.clone()).is_err()
            && let Ok(mut guard) = self.inner.lock()
        {
            guard.in_flight.remove(&url);
            guard.insert(
                url,
                CachedImageEntry::Failed("background image worker unavailable".to_owned()),
            );
            self.revision.fetch_add(1, Ordering::SeqCst);
        }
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

/// Decodes a raw PNG, BMP, Netpbm PPM (`P3`/`P6`), or `fyre+rgba` byte stream into [`FyreImageBitmap`].
pub fn decode_image_bytes(bytes: &[u8]) -> Result<FyreImageBitmap, String> {
    if bytes.len() >= 8 && bytes[..8] == [137, 80, 78, 71, 13, 10, 26, 10] {
        return decode_png(bytes);
    }
    if bytes.len() >= 2 && &bytes[0..2] == b"BM" {
        return decode_bmp(bytes);
    }
    if bytes.len() >= 2 && (bytes.starts_with(b"P6") || bytes.starts_with(b"P3")) {
        return decode_ppm(bytes);
    }
    Err("unsupported binary image format (supported: PNG, BMP, PPM P3/P6, data:image/fyre+rgba)".to_owned())
}

// ============================================================================
// Pure-Rust PNG + Zlib (RFC 1950) + DEFLATE (RFC 1951) Decoder
// ============================================================================

fn decode_png(bytes: &[u8]) -> Result<FyreImageBitmap, String> {
    const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if bytes.len() < 33 || bytes[..8] != PNG_SIG {
        return Err("invalid PNG signature".to_owned());
    }

    let mut pos = 8usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut bit_depth = 0u8;
    let mut color_type = 0u8;
    let mut interlace = 0u8;
    let mut seen_ihdr = false;
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();

    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let ctype = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let Some(data_end) = data_start.checked_add(len) else {
            return Err("PNG chunk length overflow".to_owned());
        };
        if data_end + 4 > bytes.len() {
            return Err("truncated PNG chunk".to_owned());
        }
        let data = &bytes[data_start..data_end];
        pos = data_end + 4; // skip 4-byte CRC

        match ctype {
            b"IHDR" => {
                if data.len() != 13 {
                    return Err("invalid PNG IHDR length".to_owned());
                }
                width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                bit_depth = data[8];
                color_type = data[9];
                let compression = data[10];
                let filter = data[11];
                interlace = data[12];
                if width == 0 || height == 0 || width > MAX_PNG_DIM || height > MAX_PNG_DIM {
                    return Err(format!("PNG dimensions {width}x{height} out of supported range"));
                }
                if compression != 0 || filter != 0 || interlace > 1 {
                    return Err("unsupported PNG compression/filter/interlace method".to_owned());
                }
                let valid_combo = matches!(
                    (color_type, bit_depth),
                    (0, 1 | 2 | 4 | 8 | 16)
                        | (2, 8 | 16)
                        | (3, 1 | 2 | 4 | 8)
                        | (4, 8 | 16)
                        | (6, 8 | 16)
                );
                if !valid_combo {
                    return Err(format!(
                        "unsupported PNG color_type={color_type} bit_depth={bit_depth}"
                    ));
                }
                seen_ihdr = true;
            }
            b"PLTE" => {
                if !data.len().is_multiple_of(3) {
                    return Err("invalid PNG PLTE chunk length".to_owned());
                }
                palette.clear();
                for rgb in data.chunks_exact(3) {
                    palette.push([rgb[0], rgb[1], rgb[2]]);
                }
            }
            b"tRNS" => {
                trns.clear();
                trns.extend_from_slice(data);
            }
            b"IDAT" => {
                if idat.len().saturating_add(data.len()) > 8 * 1024 * 1024 {
                    return Err("PNG IDAT exceeds 8 MiB limit".to_owned());
                }
                idat.extend_from_slice(data);
            }
            b"IEND" => break,
            _ => {}
        }
    }

    if !seen_ihdr || idat.is_empty() {
        return Err("incomplete PNG stream (missing IHDR or IDAT)".to_owned());
    }
    if color_type == 3 && palette.is_empty() {
        return Err("indexed PNG missing PLTE palette".to_owned());
    }

    let raw = zlib_decompress(&idat, MAX_PNG_RAW_BYTES)?;
    let channels: usize = match color_type {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return Err("unsupported PNG color type".to_owned()),
    };
    let bits_per_pixel = channels * usize::from(bit_depth);
    let bpp = bits_per_pixel.div_ceil(8).max(1);
    let w = width as usize;
    let h = height as usize;
    let mut pixels = vec![[0u8; 4]; w * h];

    let unpack_row = |scanline: &[u8], row_w: usize, emit: &mut dyn FnMut(usize, [u8; 4])| -> Result<(), String> {
        for x in 0..row_w {
            let rgba = decode_png_pixel(
                scanline,
                x,
                bit_depth,
                color_type,
                &palette,
                &trns,
            )?;
            emit(x, rgba);
        }
        Ok(())
    };

    if interlace == 0 {
        let stride = (w * bits_per_pixel).div_ceil(8);
        let expected = h.saturating_mul(stride.saturating_add(1));
        if raw.len() < expected {
            return Err("truncated decompressed PNG scanlines".to_owned());
        }
        let mut prev = vec![0u8; stride];
        let mut curr = vec![0u8; stride];
        for y in 0..h {
            let row_start = y * (stride + 1);
            let filter_type = raw[row_start];
            unfilter_png_scanline(filter_type, &raw[row_start + 1..row_start + 1 + stride], &prev, &mut curr, bpp)?;
            let row_out = &mut pixels[y * w..(y + 1) * w];
            unpack_row(&curr, w, &mut |x, rgba| {
                row_out[x] = rgba;
            })?;
            prev.copy_from_slice(&curr);
        }
    } else {
        // Adam7 interlaced decoding (7 sub-passes).
        const ADAM7: [(usize, usize, usize, usize); 7] = [
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ];
        let mut offset = 0usize;
        for &(x0, y0, dx, dy) in &ADAM7 {
            if x0 >= w || y0 >= h {
                continue;
            }
            let pw = (w - x0).div_ceil(dx);
            let ph = (h - y0).div_ceil(dy);
            let stride = (pw * bits_per_pixel).div_ceil(8);
            let need = ph.saturating_mul(stride.saturating_add(1));
            if offset.saturating_add(need) > raw.len() {
                return Err("truncated Adam7 interlaced PNG data".to_owned());
            }
            let mut prev = vec![0u8; stride];
            let mut curr = vec![0u8; stride];
            for py in 0..ph {
                let row_start = offset + py * (stride + 1);
                let filter_type = raw[row_start];
                unfilter_png_scanline(filter_type, &raw[row_start + 1..row_start + 1 + stride], &prev, &mut curr, bpp)?;
                let dst_y = y0 + py * dy;
                unpack_row(&curr, pw, &mut |px, rgba| {
                    let dst_x = x0 + px * dx;
                    pixels[dst_y * w + dst_x] = rgba;
                })?;
                prev.copy_from_slice(&curr);
            }
            offset += need;
        }
    }

    Ok(FyreImageBitmap { width, height, pixels })
}

fn unfilter_png_scanline(
    filter_type: u8,
    src: &[u8],
    prev: &[u8],
    dst: &mut [u8],
    bpp: usize,
) -> Result<(), String> {
    match filter_type {
        0 => dst.copy_from_slice(src),
        1 => {
            for i in 0..src.len() {
                let a = if i >= bpp { dst[i - bpp] } else { 0 };
                dst[i] = src[i].wrapping_add(a);
            }
        }
        2 => {
            for i in 0..src.len() {
                dst[i] = src[i].wrapping_add(prev[i]);
            }
        }
        3 => {
            for i in 0..src.len() {
                let a = if i >= bpp { u16::from(dst[i - bpp]) } else { 0 };
                let b = u16::from(prev[i]);
                #[allow(clippy::cast_possible_truncation)]
                let avg = ((a + b) >> 1) as u8;
                dst[i] = src[i].wrapping_add(avg);
            }
        }
        4 => {
            for i in 0..src.len() {
                let a = if i >= bpp { dst[i - bpp] } else { 0 };
                let b = prev[i];
                let c = if i >= bpp { prev[i - bpp] } else { 0 };
                dst[i] = src[i].wrapping_add(paeth_predictor(a, b, c));
            }
        }
        other => return Err(format!("invalid PNG scanline filter type {other}")),
    }
    Ok(())
}

const fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let ai = a as i32;
    let bi = b as i32;
    let ci = c as i32;
    let p = ai + bi - ci;
    let pa = (p - ai).abs();
    let pb = (p - bi).abs();
    let pc = (p - ci).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn extract_subbyte_sample(row: &[u8], index: usize, bit_depth: u8) -> u8 {
    let bd = usize::from(bit_depth);
    let bit_offset = index * bd;
    let byte = row.get(bit_offset / 8).copied().unwrap_or(0);
    let shift = 8 - bd - (bit_offset % 8);
    let mask = (1u8 << bit_depth) - 1;
    (byte >> shift) & mask
}

fn scale_sample_to_u8(sample: u8, bit_depth: u8) -> u8 {
    match bit_depth {
        1 => if sample != 0 { 255 } else { 0 },
        2 => sample * 85,
        4 => sample * 17,
        _ => sample,
    }
}

fn decode_png_pixel(
    row: &[u8],
    x: usize,
    bit_depth: u8,
    color_type: u8,
    palette: &[[u8; 3]],
    trns: &[u8],
) -> Result<[u8; 4], String> {
    match color_type {
        0 => {
            // Grayscale
            let (raw_val, g) = if bit_depth < 8 {
                let s = extract_subbyte_sample(row, x, bit_depth);
                (u16::from(s), scale_sample_to_u8(s, bit_depth))
            } else if bit_depth == 8 {
                let v = row[x];
                (u16::from(v), v)
            } else {
                let p = x * 2;
                let v = u16::from_be_bytes([row[p], row[p + 1]]);
                (v, row[p])
            };
            let a = if trns.len() >= 2 && u16::from_be_bytes([trns[0], trns[1]]) == raw_val {
                0
            } else {
                255
            };
            Ok([g, g, g, a])
        }
        2 => {
            // Truecolor RGB
            let (r, g, b, r16, g16, b16) = if bit_depth == 8 {
                let p = x * 3;
                (row[p], row[p + 1], row[p + 2], u16::from(row[p]), u16::from(row[p + 1]), u16::from(row[p + 2]))
            } else {
                let p = x * 6;
                (
                    row[p],
                    row[p + 2],
                    row[p + 4],
                    u16::from_be_bytes([row[p], row[p + 1]]),
                    u16::from_be_bytes([row[p + 2], row[p + 3]]),
                    u16::from_be_bytes([row[p + 4], row[p + 5]]),
                )
            };
            let a = if trns.len() >= 6
                && u16::from_be_bytes([trns[0], trns[1]]) == r16
                && u16::from_be_bytes([trns[2], trns[3]]) == g16
                && u16::from_be_bytes([trns[4], trns[5]]) == b16
            {
                0
            } else {
                255
            };
            Ok([r, g, b, a])
        }
        3 => {
            // Indexed PLTE
            let idx = if bit_depth < 8 {
                usize::from(extract_subbyte_sample(row, x, bit_depth))
            } else {
                usize::from(row[x])
            };
            let rgb = palette
                .get(idx)
                .copied()
                .ok_or_else(|| "PNG palette index out of range".to_owned())?;
            let a = trns.get(idx).copied().unwrap_or(255);
            Ok([rgb[0], rgb[1], rgb[2], a])
        }
        4 => {
            // Grayscale + Alpha
            let (g, a) = if bit_depth == 8 {
                let p = x * 2;
                (row[p], row[p + 1])
            } else {
                let p = x * 4;
                (row[p], row[p + 2])
            };
            Ok([g, g, g, a])
        }
        6 => {
            // Truecolor RGBA
            if bit_depth == 8 {
                let p = x * 4;
                Ok([row[p], row[p + 1], row[p + 2], row[p + 3]])
            } else {
                let p = x * 8;
                Ok([row[p], row[p + 2], row[p + 4], row[p + 6]])
            }
        }
        _ => Err("unsupported PNG color type".to_owned()),
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u32,
    bit_count: u8,
}

impl<'a> BitReader<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self { data, byte_pos: 0, bit_buf: 0, bit_count: 0 }
    }

    fn fill(&mut self, needed: u8) -> Result<(), String> {
        while self.bit_count < needed {
            let b = *self
                .data
                .get(self.byte_pos)
                .ok_or_else(|| "unexpected EOF in DEFLATE stream".to_owned())?;
            self.byte_pos += 1;
            self.bit_buf |= u32::from(b) << self.bit_count;
            self.bit_count += 8;
        }
        Ok(())
    }

    fn read_bits(&mut self, n: u8) -> Result<u32, String> {
        if n == 0 {
            return Ok(0);
        }
        self.fill(n)?;
        let mask = (1u32 << n) - 1;
        let val = self.bit_buf & mask;
        self.bit_buf >>= n;
        self.bit_count -= n;
        Ok(val)
    }

    fn align_byte(&mut self) {
        let drop = self.bit_count % 8;
        self.bit_buf >>= drop;
        self.bit_count -= drop;
    }

    fn read_aligned_u16(&mut self) -> Result<u16, String> {
        let lo = self.read_bits(8)? as u8;
        let hi = self.read_bits(8)? as u8;
        Ok(u16::from_le_bytes([lo, hi]))
    }

    fn read_aligned_bytes(&mut self, len: usize, out: &mut Vec<u8>, max_out: usize) -> Result<(), String> {
        if out.len().saturating_add(len) > max_out {
            return Err("DEFLATE output exceeds maximum size limit".to_owned());
        }
        for _ in 0..len {
            let b = self.read_bits(8)? as u8;
            out.push(b);
        }
        Ok(())
    }
}

struct HuffmanTable {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl HuffmanTable {
    fn from_lengths(lengths: &[u8]) -> Result<Self, String> {
        let mut counts = [0u16; 16];
        for &len in lengths {
            if len > 15 {
                return Err("DEFLATE Huffman code length > 15".to_owned());
            }
            if len > 0 {
                counts[usize::from(len)] = counts[usize::from(len)]
                    .checked_add(1)
                    .ok_or_else(|| "Huffman code count overflow".to_owned())?;
            }
        }
        let mut offsets = [0u16; 16];
        let mut total = 0u16;
        for bits in 1..=15 {
            offsets[bits] = total;
            total = total.saturating_add(counts[bits]);
        }
        let mut symbols = vec![0u16; usize::from(total)];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let idx = usize::from(offsets[usize::from(len)]);
                symbols[idx] = u16::try_from(sym).unwrap_or(0);
                offsets[usize::from(len)] += 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16, String> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for bits in 1..=15 {
            code |= reader.read_bits(1)? as i32;
            let count = i32::from(self.counts[bits]);
            if code - count < first {
                let sym_idx = usize::try_from(index + (code - first))
                    .map_err(|_| "invalid Huffman symbol index".to_owned())?;
                return self
                    .symbols
                    .get(sym_idx)
                    .copied()
                    .ok_or_else(|| "corrupt DEFLATE Huffman code".to_owned());
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("invalid DEFLATE Huffman code".to_owned())
    }
}

fn zlib_decompress(data: &[u8], max_out: usize) -> Result<Vec<u8>, String> {
    if data.len() < 6 {
        return Err("truncated zlib stream".to_owned());
    }
    let cmf = data[0];
    let flg = data[1];
    if (cmf & 0x0F) != 8 || (cmf >> 4) > 7 {
        return Err("unsupported zlib compression method".to_owned());
    }
    if !((u16::from(cmf) << 8) | u16::from(flg)).is_multiple_of(31) {
        return Err("invalid zlib header checksum".to_owned());
    }
    if (flg & 0x20) != 0 {
        return Err("preset zlib dictionaries are not supported".to_owned());
    }
    inflate_deflate(&data[2..], max_out)
}

fn inflate_deflate(data: &[u8], max_out: usize) -> Result<Vec<u8>, String> {
    const LEN_BASE: [usize; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [usize; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    const CODE_LEN_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];

    let mut reader = BitReader::new(data);
    let mut out = Vec::new();

    loop {
        let bfinal = reader.read_bits(1)?;
        let btype = reader.read_bits(2)?;
        match btype {
            0 => {
                reader.align_byte();
                let len = reader.read_aligned_u16()?;
                let nlen = reader.read_aligned_u16()?;
                if len != !nlen {
                    return Err("DEFLATE stored block length mismatch".to_owned());
                }
                reader.read_aligned_bytes(usize::from(len), &mut out, max_out)?;
            }
            1 | 2 => {
                let (lit_table, dist_table) = if btype == 1 {
                    let mut lit_lens = [0u8; 288];
                    lit_lens[..=143].fill(8);
                    lit_lens[144..=255].fill(9);
                    lit_lens[256..=279].fill(7);
                    lit_lens[280..=287].fill(8);
                    let dist_lens = [5u8; 32];
                    (HuffmanTable::from_lengths(&lit_lens)?, HuffmanTable::from_lengths(&dist_lens)?)
                } else {
                    let hlit = reader.read_bits(5)? as usize + 257;
                    let hdist = reader.read_bits(5)? as usize + 1;
                    let hclen = reader.read_bits(4)? as usize + 4;
                    if hlit > 286 || hdist > 30 {
                        return Err("DEFLATE dynamic Huffman header out of range".to_owned());
                    }
                    let mut cl_lens = [0u8; 19];
                    for &slot in CODE_LEN_ORDER.iter().take(hclen) {
                        cl_lens[slot] = reader.read_bits(3)? as u8;
                    }
                    let cl_table = HuffmanTable::from_lengths(&cl_lens)?;
                    let total_codes = hlit + hdist;
                    let mut all_lens = Vec::with_capacity(total_codes);
                    while all_lens.len() < total_codes {
                        let sym = cl_table.decode(&mut reader)?;
                        match sym {
                            0..=15 => all_lens.push(sym as u8),
                            16 => {
                                let prev = *all_lens
                                    .last()
                                    .ok_or_else(|| "DEFLATE repeat code with no previous length".to_owned())?;
                                let rep = reader.read_bits(2)? as usize + 3;
                                for _ in 0..rep {
                                    all_lens.push(prev);
                                }
                            }
                            17 => {
                                let rep = reader.read_bits(3)? as usize + 3;
                                all_lens.resize(all_lens.len() + rep, 0);
                            }
                            18 => {
                                let rep = reader.read_bits(7)? as usize + 11;
                                all_lens.resize(all_lens.len() + rep, 0);
                            }
                            _ => return Err("invalid DEFLATE code-length symbol".to_owned()),
                        }
                    }
                    if all_lens.len() != total_codes {
                        return Err("DEFLATE code-length overrun".to_owned());
                    }
                    (
                        HuffmanTable::from_lengths(&all_lens[..hlit])?,
                        HuffmanTable::from_lengths(&all_lens[hlit..])?,
                    )
                };

                loop {
                    let sym = lit_table.decode(&mut reader)?;
                    if sym < 256 {
                        if out.len() >= max_out {
                            return Err("DEFLATE output exceeds maximum size limit".to_owned());
                        }
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else {
                        let len_idx = usize::from(sym - 257);
                        if len_idx >= LEN_BASE.len() {
                            return Err("invalid DEFLATE length symbol".to_owned());
                        }
                        let match_len = LEN_BASE[len_idx] + reader.read_bits(LEN_EXTRA[len_idx])? as usize;
                        let dist_sym = usize::from(dist_table.decode(&mut reader)?);
                        if dist_sym >= DIST_BASE.len() {
                            return Err("invalid DEFLATE distance symbol".to_owned());
                        }
                        let dist = DIST_BASE[dist_sym] + reader.read_bits(DIST_EXTRA[dist_sym])? as usize;
                        if dist == 0 || dist > out.len() {
                            return Err("DEFLATE back-reference before start of output".to_owned());
                        }
                        if out.len().saturating_add(match_len) > max_out {
                            return Err("DEFLATE output exceeds maximum size limit".to_owned());
                        }
                        for _ in 0..match_len {
                            let b = out[out.len() - dist];
                            out.push(b);
                        }
                    }
                }
            }
            _ => return Err("invalid DEFLATE block type 3".to_owned()),
        }
        if bfinal != 0 {
            break;
        }
    }

    Ok(out)
}

fn decode_fyre_rgba(bytes: &[u8]) -> Result<FyreImageBitmap, String> {
    if bytes.len() < 4 {
        return Err("truncated fyre+rgba header".to_owned());
    }
    let width = u32::from(u16::from_le_bytes([bytes[0], bytes[1]]));
    let height = u32::from(u16::from_le_bytes([bytes[2], bytes[3]]));
    if width == 0 || height == 0 || width > MAX_PNG_DIM || height > MAX_PNG_DIM {
        return Err("invalid fyre+rgba dimensions".to_owned());
    }
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if bytes.len() < 4usize.saturating_add(expected) {
        return Err("invalid fyre+rgba payload size".to_owned());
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

fn is_blocked_ssrf_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let oct = v4.octets();
            // Block cloud metadata & link-local (`169.254.0.0/16`), unspecified (`0.0.0.0/8`),
            // broadcast (`255.255.255.255`), and multicast (`224.0.0.0/4`).
            // Note: `127.0.0.0/8` loopback remains allowed for local mock hosts/tests.
            (oct[0] == 169 && oct[1] == 254)
                || oct[0] == 0
                || v4.is_broadcast()
                || v4.is_multicast()
        }
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            let is_link_local = (seg[0] & 0xffc0) == 0xfe80;
            let is_ipv4_mapped_blocked = v6
                .to_ipv4_mapped()
                .is_some_and(|v4| is_blocked_ssrf_ip(IpAddr::V4(v4)));
            v6.is_unspecified() || v6.is_multicast() || is_link_local || is_ipv4_mapped_blocked
        }
    }
}

fn validate_http_image_url_sync(url: &str) -> Result<(), String> {
    if url.bytes().any(|b| b <= 0x20 || b == 0x7F) {
        return Err("blocked HTTP URL containing whitespace or control bytes".to_owned());
    }
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| "only http:// supported in built-in std fetcher".to_owned())?;
    let (without_frag, _) = rest.split_once('#').unwrap_or((rest, ""));
    let host_port = without_frag.split('/').next().unwrap_or("");
    if host_port.is_empty() || host_port.contains('@') {
        return Err("blocked malformed HTTP host or userinfo".to_owned());
    }
    let host_only = if let Some(after_open) = host_port.strip_prefix('[') {
        let Some((ipv6, tail)) = after_open.split_once(']') else {
            return Err("blocked malformed IPv6 literal in image URL".to_owned());
        };
        if !tail.is_empty() {
            let Some(port_s) = tail.strip_prefix(':') else {
                return Err("blocked malformed IPv6 authority in image URL".to_owned());
            };
            if port_s.parse::<u16>().is_err() {
                return Err("blocked invalid port in image URL".to_owned());
            }
        }
        ipv6
    } else if let Some((h, port_s)) = host_port.rsplit_once(':') {
        if port_s.parse::<u16>().is_err() {
            return Err("blocked invalid port in image URL".to_owned());
        }
        h
    } else {
        host_port
    };
    if host_only.is_empty() {
        return Err("blocked empty HTTP host in image URL".to_owned());
    }
    if let Ok(ip) = host_only.parse::<IpAddr>()
        && is_blocked_ssrf_ip(ip)
    {
        return Err(format!("blocked SSRF/metadata target IP '{ip}'"));
    }
    Ok(())
}

fn http_get_bytes(url: &str, timeout: Duration) -> Result<Vec<u8>, String> {
    // Re-validate strict Image URL policy and reject any CRLF/control/whitespace injection.
    sanitize_url(url, UrlContext::Image).map_err(|err| format!("blocked unsafe HTTP URL: {err}"))?;
    if url.bytes().any(|b| b <= 0x20 || b == 0x7F) {
        return Err("blocked HTTP URL containing whitespace or control bytes".to_owned());
    }
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| "only http:// supported in built-in std fetcher".to_owned())?;
    let (without_frag, _) = rest.split_once('#').unwrap_or((rest, ""));
    let (host_port, path) = match without_frag.find('/') {
        Some(idx) => (&without_frag[..idx], &without_frag[idx..]),
        None => (without_frag, "/"),
    };
    if host_port.is_empty()
        || host_port.contains('@')
        || host_port.bytes().any(|b| b <= 0x20 || b == 0x7F)
        || path.bytes().any(|b| b <= 0x20 || b == 0x7F)
    {
        return Err("blocked malformed HTTP host or request-target".to_owned());
    }
    let addr_str = if host_port.starts_with('[') {
        if host_port.contains("]:") {
            host_port.to_owned()
        } else {
            format!("{host_port}:80")
        }
    } else if host_port.contains(':') {
        host_port.to_owned()
    } else {
        format!("{host_port}:80")
    };
    let addr = addr_str
        .to_socket_addrs()
        .map_err(|e| format!("DNS resolution failed: {e}"))?
        .next()
        .ok_or_else(|| "no socket address found".to_owned())?;
    if is_blocked_ssrf_ip(addr.ip()) {
        return Err(format!("blocked SSRF target IP {}", addr.ip()));
    }
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("HTTP connect failed: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\nUser-Agent: fyre-ratatui/0.3\r\n\r\n"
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
    let headers_str = std::str::from_utf8(&raw[..sep]).unwrap_or("");
    let status_line = headers_str.lines().next().unwrap_or("");
    let status_ok = status_line
        .split_whitespace()
        .nth(1)
        .is_some_and(|code| code == "200");
    if !status_ok {
        return Err(format!("HTTP error: {status_line}"));
    }
    let is_chunked = headers_str.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });
    let body = &raw[sep + 4..];
    if is_chunked {
        decode_chunked_body(body)
    } else {
        Ok(body.to_vec())
    }
}

fn decode_chunked_body(mut body: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while !body.is_empty() {
        let Some(crlf) = body.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_str = std::str::from_utf8(&body[..crlf])
            .map_err(|_| "invalid chunked size header".to_owned())?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_len = usize::from_str_radix(size_str, 16)
            .map_err(|_| "invalid hex chunk size".to_owned())?;
        body = &body[crlf + 2..];
        if chunk_len == 0 {
            break;
        }
        if body.len() < chunk_len {
            return Err("truncated HTTP chunked body".to_owned());
        }
        out.extend_from_slice(&body[..chunk_len]);
        body = &body[chunk_len..];
        if body.starts_with(b"\r\n") {
            body = &body[2..];
        }
    }
    Ok(out)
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

/// Renders an `<AsyncImage>` loading placeholder while a remote fetch is pending.
pub fn render_image_loading_placeholder(area: Rect, buf: &mut Buffer, alt: &str, style: Style) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let clean = sanitize_terminal_text(alt);
    let label = if clean.trim().is_empty() { "image" } else { clean.trim() };
    Paragraph::new(Line::from(Span::styled(
        format!("[IMG: Loading {label}...]"),
        style.add_modifier(Modifier::DIM),
    )))
    .render(Rect::new(area.x, area.y, area.width, 1), buf);
}

/// Renders an `<AsyncImage>` fallback box displaying `alt` text when loading fails.
pub fn render_image_alt_fallback(area: Rect, buf: &mut Buffer, alt: &str, style: Style) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let clean = sanitize_terminal_text(alt);
    let label = if clean.trim().is_empty() { "[image]" } else { clean.trim() };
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
