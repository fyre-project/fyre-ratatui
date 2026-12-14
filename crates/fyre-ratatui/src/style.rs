//! Authentic Ratatui VSS modifier parser, color-depth adapter, and style resolver.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use fyre_bridge::{FyreColorDepth, FyreDiagnostic, FyreNodeId, diag_codes};
use ratatui::layout::{Alignment, Constraint};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{BorderType, Padding};

use crate::store::StoredNode;

/// Maximum UTF-8 byte length permitted for an inline `style="..."` attribute (32 KiB).
pub const MAX_INLINE_STYLE_BYTES: usize = 32 * 1024;
/// Maximum number of VSS modifier statements applied per node before capping (`FYRE-MOD-004`).
pub const MAX_MODIFIERS_PER_NODE: usize = 128;
/// Maximum entries in the generation-invalidated LRU modifier resolution cache.
pub const MODIFIER_CACHE_CAPACITY: usize = 512;

/// Canonical built-in Ratatui VSS modifier names (1:1 source of truth shared with
/// [`crate::dialect_capabilities`] and `DialectManifest`).
pub const BUILTIN_MODIFIERS: &[&str] = &[
    "fg",
    "bg",
    "bold",
    "italic",
    "underlined",
    "underline",
    "dim",
    "reversed",
    "reverse",
    "crossed_out",
    "crossed-out",
    "strikethrough",
    "slow_blink",
    "slow-blink",
    "rapid_blink",
    "rapid-blink",
    "hidden",
    "border",
    "borders",
    "border_type",
    "border_fg",
    "border-fg",
    "border_bg",
    "border-bg",
    "border_style",
    "title",
    "title_alignment",
    "title-alignment",
    "padding",
    "width",
    "height",
    "min_width",
    "max_width",
    "min_height",
    "max_height",
    "flex",
    "align",
    "alignment",
    "gap",
    "focus_fg",
    "focus-fg",
    "focus_bg",
    "focus-bg",
    "focus_border",
    "focus-border",
    "highlight_fg",
    "highlight-fg",
    "highlight_bg",
    "highlight-bg",
    "highlight_style",
    "highlight_symbol",
    "highlight-symbol",
    "gauge_fg",
    "gauge-fg",
    "gauge_bg",
    "gauge-bg",
    "gauge_style",
    "wrap",
    "reset",
];

/// Callback invoked for custom VSS modifiers registered on [`ModifierRegistry`].
pub type CustomModifierFn =
    Arc<dyn Fn(&str, &mut RatatuiResolvedStyle) -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
struct RegisteredModifier {
    allowed_tags: Option<Vec<String>>,
    handler: CustomModifierFn,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct StyleCacheKey {
    generation: u64,
    tag: String,
    statements: Vec<String>,
}

#[derive(Debug, Clone)]
struct StyleCacheEntry {
    style: RatatuiResolvedStyle,
    diagnostics: Vec<FyreDiagnostic>,
}

struct LruStyleCache {
    capacity: usize,
    generation: u64,
    map: HashMap<StyleCacheKey, StyleCacheEntry>,
    order: VecDeque<StyleCacheKey>,
    hits: u64,
    misses: u64,
}

impl LruStyleCache {
    fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            generation: 0,
            map: HashMap::with_capacity(capacity.min(512)),
            order: VecDeque::with_capacity(capacity.min(512)),
            hits: 0,
            misses: 0,
        }
    }

    fn ensure_generation(&mut self, gen_id: u64) {
        if self.generation != gen_id {
            self.map.clear();
            self.order.clear();
            self.generation = gen_id;
        }
    }

    fn get(&mut self, key: &StyleCacheKey) -> Option<StyleCacheEntry> {
        self.ensure_generation(key.generation);
        if let Some(entry) = self.map.get(key).cloned() {
            self.hits = self.hits.saturating_add(1);
            if let Some(pos) = self.order.iter().position(|k| k == key) {
                self.order.remove(pos);
            }
            self.order.push_back(key.clone());
            Some(entry)
        } else {
            self.misses = self.misses.saturating_add(1);
            None
        }
    }

    fn insert(&mut self, key: StyleCacheKey, value: StyleCacheEntry) {
        self.ensure_generation(key.generation);
        if self.map.contains_key(&key) {
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
        } else if self.order.len() >= self.capacity
            && let Some(oldest) = self.order.pop_front()
        {
            self.map.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.map.insert(key, value);
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }
}

/// Public custom VSS modifier registry paired with a 512-entry generation-invalidated LRU cache.
#[derive(Clone)]
pub struct ModifierRegistry {
    custom: Arc<RwLock<BTreeMap<String, RegisteredModifier>>>,
    generation: Arc<AtomicU64>,
    cache: Arc<Mutex<LruStyleCache>>,
}

impl std::fmt::Debug for ModifierRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModifierRegistry")
            .field("generation", &self.generation())
            .field("custom_modifiers", &self.custom_modifier_names())
            .field("cache_len", &self.cache_len())
            .finish()
    }
}

impl Default for ModifierRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ModifierRegistry {
    /// Creates a new [`ModifierRegistry`] with a 512-entry generation-invalidated LRU cache.
    #[must_use]
    pub fn new() -> Self {
        Self {
            custom: Arc::new(RwLock::new(BTreeMap::new())),
            generation: Arc::new(AtomicU64::new(1)),
            cache: Arc::new(Mutex::new(LruStyleCache::new(MODIFIER_CACHE_CAPACITY))),
        }
    }

    /// Registers a global custom VSS modifier (invalidating cached style generations).
    pub fn register_modifier<F>(&self, name: impl Into<String>, handler: F)
    where
        F: Fn(&str, &mut RatatuiResolvedStyle) -> Result<(), String> + Send + Sync + 'static,
    {
        let key = name.into().trim().to_ascii_lowercase();
        if let Ok(mut guard) = self.custom.write() {
            guard.insert(key, RegisteredModifier { allowed_tags: None, handler: Arc::new(handler) });
        }
        self.invalidate_cache();
    }

    /// Registers a context-restricted custom VSS modifier that emits `FYRE-MOD-003` when used
    /// on an element tag outside `allowed_tags`.
    pub fn register_context_modifier<F>(
        &self,
        name: impl Into<String>,
        allowed_tags: &[&str],
        handler: F,
    ) where
        F: Fn(&str, &mut RatatuiResolvedStyle) -> Result<(), String> + Send + Sync + 'static,
    {
        let key = name.into().trim().to_ascii_lowercase();
        let tags: Vec<String> = allowed_tags.iter().copied().map(str::to_owned).collect();
        if let Ok(mut guard) = self.custom.write() {
            guard.insert(
                key,
                RegisteredModifier { allowed_tags: Some(tags), handler: Arc::new(handler) },
            );
        }
        self.invalidate_cache();
    }

    /// Unregisters a custom VSS modifier and bumps the cache generation.
    pub fn unregister_modifier(&self, name: &str) -> bool {
        let key = name.trim().to_ascii_lowercase();
        let removed = self
            .custom
            .write()
            .map(|mut g| g.remove(&key).is_some())
            .unwrap_or(false);
        if removed {
            self.invalidate_cache();
        }
        removed
    }

    /// Returns all registered custom modifier names.
    #[must_use]
    pub fn custom_modifier_names(&self) -> Vec<String> {
        self.custom
            .read()
            .map(|g| g.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Returns the current cache invalidation generation.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Increments the cache generation and clears the LRU cache.
    pub fn invalidate_cache(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut c) = self.cache.lock() {
            c.clear();
        }
    }

    /// Returns the current number of entries held in the 512-entry LRU cache.
    #[must_use]
    pub fn cache_len(&self) -> usize {
        self.cache.lock().map(|c| c.map.len()).unwrap_or(0)
    }

    /// Returns `(hits, misses)` telemetry counters for the LRU modifier cache.
    #[must_use]
    pub fn cache_stats(&self) -> (u64, u64) {
        self.cache.lock().map(|c| (c.hits, c.misses)).unwrap_or((0, 0))
    }

    /// Probes whether `query` is a valid built-in or custom modifier signature.
    #[must_use]
    pub fn probe_signature(&self, query: &str) -> bool {
        let mut dummy = RatatuiResolvedStyle::default();
        let mut diags = Vec::new();
        let stmts = split_modifier_statements(query);
        if stmts.is_empty() {
            return false;
        }
        self.apply_modifiers(&stmts, None, &mut dummy, None, &mut diags);
        diags.is_empty()
    }

    /// Resolves complete styles for `node` using the 512-entry generation-invalidated LRU cache,
    /// enforcing the 32 KiB inline style cap and 128-modifier cap (`FYRE-MOD-004`).
    #[must_use]
    pub fn resolve_node_style(
        &self,
        node: &StoredNode,
        diagnostics: &mut Vec<FyreDiagnostic>,
    ) -> RatatuiResolvedStyle {
        if node.attributes.is_empty()
            && node.resolved_styles.is_empty()
            && node.inline_style.is_none()
        {
            return RatatuiResolvedStyle::default();
        }
        let mut resolved = RatatuiResolvedStyle::default();
        if !node.attributes.is_empty() {
            apply_element_attributes(node, &mut resolved, diagnostics);
        }

        let statements: Vec<String> = if !node.resolved_styles.is_empty() {
            node.resolved_styles.clone()
        } else if let Some(ref inline) = node.inline_style {
            if inline.len() > MAX_INLINE_STYLE_BYTES {
                diagnostics.push(
                    FyreDiagnostic::warning(
                        diag_codes::MOD_LIMIT_EXCEEDED,
                        format!(
                            "Inline style on <{}> exceeded 32 KiB limit ({} bytes > {} bytes); ignoring inline style.",
                            node.tag,
                            inline.len(),
                            MAX_INLINE_STYLE_BYTES
                        ),
                    )
                    .with_node(node.id),
                );
                return resolved;
            }
            split_modifier_statements(inline)
        } else {
            return resolved;
        };

        if statements.is_empty() {
            return resolved;
        }

        let key = StyleCacheKey {
            generation: self.generation(),
            tag: node.tag.clone(),
            statements: statements.clone(),
        };
        if let Ok(mut cache) = self.cache.lock()
            && let Some(hit) = cache.get(&key)
        {
            resolved.merge_from(&hit.style);
            for d in hit.diagnostics {
                diagnostics.push(d.with_node(node.id));
            }
            return resolved;
        }

        let mut mod_style = RatatuiResolvedStyle::default();
        let mut mod_diags = Vec::new();
        self.apply_modifiers(&statements, Some(&node.tag), &mut mod_style, None, &mut mod_diags);

        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(
                key,
                StyleCacheEntry { style: mod_style.clone(), diagnostics: mod_diags.clone() },
            );
        }

        resolved.merge_from(&mod_style);
        for d in mod_diags {
            diagnostics.push(d.with_node(node.id));
        }
        resolved
    }

    /// Parses and applies modifier statements using built-in + custom modifiers with context and
    /// 128-modifier cap enforcement.
    pub fn apply_modifiers(
        &self,
        statements: &[String],
        node_tag: Option<&str>,
        target: &mut RatatuiResolvedStyle,
        node_id: Option<FyreNodeId>,
        diagnostics: &mut Vec<FyreDiagnostic>,
    ) {
        let mut applied = 0usize;
        for raw_stmt in statements {
            if raw_stmt.len() > MAX_INLINE_STYLE_BYTES {
                push_warn(
                    diagnostics,
                    node_id,
                    diag_codes::MOD_LIMIT_EXCEEDED,
                    format!(
                        "Modifier payload exceeded 32 KiB cap ({} bytes > {}).",
                        raw_stmt.len(),
                        MAX_INLINE_STYLE_BYTES
                    ),
                );
                continue;
            }
            for stmt in split_modifier_statements(raw_stmt) {
                if applied >= MAX_MODIFIERS_PER_NODE {
                    push_warn(
                        diagnostics,
                        node_id,
                        diag_codes::MOD_LIMIT_EXCEEDED,
                        format!(
                            "Node exceeded maximum of {MAX_MODIFIERS_PER_NODE} VSS modifiers; ignoring trailing modifiers."
                        ),
                    );
                    return;
                }
                applied += 1;
                apply_single_modifier_with_registry(
                    &stmt,
                    node_tag,
                    target,
                    node_id,
                    Some(self),
                    diagnostics,
                );
            }
        }
    }
}

/// Dimension sizing mode parsed from `width(...)` / `height(...)` modifiers or attributes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RatatuiSize {
    /// Fixed number of terminal cells.
    Fixed(u16),
    /// Percentage of parent dimension (`0..=100`).
    Percent(u16),
    /// Expand to fill available space with flex weight `1`.
    Fill(u16),
    /// Minimum cell dimension.
    Min(u16),
    /// Maximum cell dimension.
    Max(u16),
}

impl RatatuiSize {
    /// Converts this sizing spec into a native Ratatui [`Constraint`].
    #[must_use]
    pub const fn to_constraint(self) -> Constraint {
        match self {
            Self::Fixed(n) => Constraint::Length(n),
            Self::Percent(p) => Constraint::Percentage(p),
            Self::Fill(w) => Constraint::Fill(w),
            Self::Min(n) => Constraint::Min(n),
            Self::Max(n) => Constraint::Max(n),
        }
    }
}

/// Inner padding around a container or block widget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RatatuiPadding {
    /// Top padding in rows.
    pub top: u16,
    /// Right padding in columns.
    pub right: u16,
    /// Bottom padding in rows.
    pub bottom: u16,
    /// Left padding in columns.
    pub left: u16,
}

impl RatatuiPadding {
    /// Creates uniform padding on all four sides.
    #[must_use]
    pub const fn uniform(n: u16) -> Self {
        Self {
            top: n,
            right: n,
            bottom: n,
            left: n,
        }
    }

    /// Creates symmetric horizontal and vertical padding.
    #[must_use]
    pub const fn symmetric(horizontal: u16, vertical: u16) -> Self {
        Self {
            top: vertical,
            right: horizontal,
            bottom: vertical,
            left: horizontal,
        }
    }

    /// Converts to Ratatui's native [`Padding`].
    #[must_use]
    pub const fn to_ratatui(self) -> Padding {
        Padding::new(self.left, self.right, self.top, self.bottom)
    }

    /// Returns total horizontal padding (`left + right`).
    #[must_use]
    pub const fn horizontal_total(self) -> u16 {
        self.left.saturating_add(self.right)
    }

    /// Returns total vertical padding (`top + bottom`).
    #[must_use]
    pub const fn vertical_total(self) -> u16 {
        self.top.saturating_add(self.bottom)
    }
}

/// Border style parsed from `border(...)` or `borderType="..."`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RatatuiBorderSpec {
    /// No border.
    None,
    /// Single-line plain border (`┌─┐`).
    Plain,
    /// Rounded corner border (`╭─╮`).
    Rounded,
    /// Double-line border (`╔═╗`).
    Double,
    /// Thick border (`┏━┓`).
    Thick,
    /// Quadrant outer half-block border (`▛▀▜`).
    Quadrant,
    /// Quadrant inner half-block border (`▗▄▖`).
    QuadrantInside,
}

impl RatatuiBorderSpec {
    /// Converts to Ratatui's [`BorderType`], returning `None` for [`Self::None`].
    #[must_use]
    pub const fn to_border_type(self) -> Option<BorderType> {
        match self {
            Self::None => None,
            Self::Plain => Some(BorderType::Plain),
            Self::Rounded => Some(BorderType::Rounded),
            Self::Double => Some(BorderType::Double),
            Self::Thick => Some(BorderType::Thick),
            Self::Quadrant => Some(BorderType::QuadrantOutside),
            Self::QuadrantInside => Some(BorderType::QuadrantInside),
        }
    }

    /// Parses a border token (case-insensitive).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().trim_matches('"').trim_matches('\'').to_ascii_lowercase().as_str() {
            "none" | "false" | "off" => Some(Self::None),
            "plain" | "single" | "solid" | "all" | "true" => Some(Self::Plain),
            "rounded" | "round" => Some(Self::Rounded),
            "double" => Some(Self::Double),
            "thick" | "heavy" => Some(Self::Thick),
            "quadrant" | "quadrant-outside" | "quadrantoutside" => Some(Self::Quadrant),
            "quadrant-inside" | "quadrantinside" => Some(Self::QuadrantInside),
            _ => None,
        }
    }
}

/// Fully resolved Ratatui visual & layout style produced from element attributes and VSS modifiers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RatatuiResolvedStyle {
    /// Foreground text color.
    pub fg: Option<Color>,
    /// Background fill color.
    pub bg: Option<Color>,
    /// Text modifiers to enable (`BOLD`, `ITALIC`, `UNDERLINED`, etc.).
    pub add_modifiers: Modifier,
    /// Text modifiers explicitly cleared via `bold(false)` etc.
    pub sub_modifiers: Modifier,
    /// Optional border specification.
    pub border: Option<RatatuiBorderSpec>,
    /// Optional border foreground color.
    pub border_fg: Option<Color>,
    /// Optional border background color.
    pub border_bg: Option<Color>,
    /// Optional block title override.
    pub title: Option<String>,
    /// Optional block title horizontal alignment.
    pub title_alignment: Option<Alignment>,
    /// Optional inner padding.
    pub padding: Option<RatatuiPadding>,
    /// Optional explicit width sizing.
    pub width: Option<RatatuiSize>,
    /// Optional explicit height sizing.
    pub height: Option<RatatuiSize>,
    /// Optional horizontal text/content alignment.
    pub align: Option<Alignment>,
    /// Foreground color applied when focused.
    pub focus_fg: Option<Color>,
    /// Background color applied when focused.
    pub focus_bg: Option<Color>,
    /// Border foreground color applied when focused.
    pub focus_border: Option<Color>,
    /// Layout child spacing in cells.
    pub gap: Option<u16>,
    /// Optional highlight foreground color for lists/tables.
    pub highlight_fg: Option<Color>,
    /// Optional highlight background color for lists/tables.
    pub highlight_bg: Option<Color>,
    /// Optional highlight symbol for lists/tables.
    pub highlight_symbol: Option<String>,
    /// Optional gauge/chart accent foreground color.
    pub gauge_fg: Option<Color>,
    /// Optional gauge/chart track background color.
    pub gauge_bg: Option<Color>,
    /// Optional wrap setting for paragraphs.
    pub wrap: Option<bool>,
}

impl RatatuiResolvedStyle {
    /// Overlays non-`None` fields and modifier flags from `other` onto `self`.
    pub fn merge_from(&mut self, other: &Self) {
        if other.fg.is_some() { self.fg = other.fg; }
        if other.bg.is_some() { self.bg = other.bg; }
        if !other.add_modifiers.is_empty() {
            self.add_modifiers.insert(other.add_modifiers);
            self.sub_modifiers.remove(other.add_modifiers);
        }
        if !other.sub_modifiers.is_empty() {
            self.sub_modifiers.insert(other.sub_modifiers);
            self.add_modifiers.remove(other.sub_modifiers);
        }
        if other.border.is_some() { self.border = other.border; }
        if other.border_fg.is_some() { self.border_fg = other.border_fg; }
        if other.border_bg.is_some() { self.border_bg = other.border_bg; }
        if other.title.is_some() { self.title.clone_from(&other.title); }
        if other.title_alignment.is_some() { self.title_alignment = other.title_alignment; }
        if other.padding.is_some() { self.padding = other.padding; }
        if other.width.is_some() { self.width = other.width; }
        if other.height.is_some() { self.height = other.height; }
        if other.align.is_some() { self.align = other.align; }
        if other.focus_fg.is_some() { self.focus_fg = other.focus_fg; }
        if other.focus_bg.is_some() { self.focus_bg = other.focus_bg; }
        if other.focus_border.is_some() { self.focus_border = other.focus_border; }
        if other.gap.is_some() { self.gap = other.gap; }
        if other.highlight_fg.is_some() { self.highlight_fg = other.highlight_fg; }
        if other.highlight_bg.is_some() { self.highlight_bg = other.highlight_bg; }
        if other.highlight_symbol.is_some() {
            self.highlight_symbol.clone_from(&other.highlight_symbol);
        }
        if other.gauge_fg.is_some() { self.gauge_fg = other.gauge_fg; }
        if other.gauge_bg.is_some() { self.gauge_bg = other.gauge_bg; }
        if other.wrap.is_some() { self.wrap = other.wrap; }
    }

    /// Builds a native Ratatui [`Style`] adapted for focus state and terminal [`FyreColorDepth`].
    #[must_use]
    pub fn to_ratatui_style(&self, focused: bool, depth: FyreColorDepth) -> Style {
        let mut style = Style::default();
        let fg = if focused {
            self.focus_fg.or(self.fg)
        } else {
            self.fg
        };
        let bg = if focused {
            self.focus_bg.or(self.bg)
        } else {
            self.bg
        };

        if let Some(c) = fg {
            let adapted = adapt_color(c, depth);
            if adapted != Color::Reset {
                style = style.fg(adapted);
            }
        }
        if let Some(c) = bg {
            let adapted = adapt_color(c, depth);
            if adapted != Color::Reset {
                style = style.bg(adapted);
            }
        }
        if !self.add_modifiers.is_empty() {
            style = style.add_modifier(self.add_modifiers);
        }
        if !self.sub_modifiers.is_empty() {
            style = style.remove_modifier(self.sub_modifiers);
        }
        if focused && depth == FyreColorDepth::Mono {
            style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
        }
        style
    }

    /// Builds the border [`Style`] adapted for focus state and terminal [`FyreColorDepth`].
    #[must_use]
    pub fn to_border_style(&self, focused: bool, depth: FyreColorDepth) -> Style {
        let mut style = Style::default();
        let fg = if focused {
            self.focus_border
                .or(self.focus_fg)
                .or(self.border_fg)
                .or(self.fg)
        } else {
            self.border_fg.or(self.fg)
        };
        let bg = self.border_bg.or(self.bg);
        if let Some(c) = fg {
            let adapted = adapt_color(c, depth);
            if adapted != Color::Reset {
                style = style.fg(adapted);
            }
        }
        if let Some(c) = bg {
            let adapted = adapt_color(c, depth);
            if adapted != Color::Reset {
                style = style.bg(adapted);
            }
        }
        if focused {
            style = style.add_modifier(Modifier::BOLD);
        }
        style
    }
}

/// Adapts a Ratatui [`Color`] to the negotiated terminal [`FyreColorDepth`].
#[must_use]
pub fn adapt_color(color: Color, depth: FyreColorDepth) -> Color {
    match depth {
        FyreColorDepth::TrueColor => color,
        FyreColorDepth::Mono => Color::Reset,
        FyreColorDepth::Ansi256 => match color {
            Color::Rgb(r, g, b) => Color::Indexed(rgb_to_ansi256(r, g, b)),
            other => other,
        },
        FyreColorDepth::Ansi16 => match color {
            Color::Rgb(r, g, b) => rgb_to_ansi16(r, g, b),
            Color::Indexed(idx) => indexed_to_ansi16(idx),
            other => other,
        },
    }
}

fn rgb_to_ansi256(r: u8, g: u8, b: u8) -> u8 {
    if r == g && g == b {
        if r < 8 {
            return 16;
        }
        if r > 248 {
            return 231;
        }
        let step = ((u16::from(r) - 8) * 24) / 247;
        #[allow(clippy::cast_possible_truncation)]
        return 232 + step.min(23) as u8;
    }
    let r6 = (u16::from(r) * 5) / 255;
    let g6 = (u16::from(g) * 5) / 255;
    let b6 = (u16::from(b) * 5) / 255;
    #[allow(clippy::cast_possible_truncation)]
    let idx = 16 + 36 * r6 + 6 * g6 + b6;
    idx as u8
}

fn rgb_to_ansi16(r: u8, g: u8, b: u8) -> Color {
    let bright = r > 170 || g > 170 || b > 170;
    let hr = r > 110;
    let hg = g > 110;
    let hb = b > 110;
    match (hr, hg, hb, bright) {
        (false, false, false, _) => {
            if r > 55 || g > 55 || b > 55 {
                Color::DarkGray
            } else {
                Color::Black
            }
        }
        (true, false, false, true) => Color::LightRed,
        (true, false, false, false) => Color::Red,
        (false, true, false, true) => Color::LightGreen,
        (false, true, false, false) => Color::Green,
        (true, true, false, true) => Color::LightYellow,
        (true, true, false, false) => Color::Yellow,
        (false, false, true, true) => Color::LightBlue,
        (false, false, true, false) => Color::Blue,
        (true, false, true, true) => Color::LightMagenta,
        (true, false, true, false) => Color::Magenta,
        (false, true, true, true) => Color::LightCyan,
        (false, true, true, false) => Color::Cyan,
        (true, true, true, true) => Color::White,
        (true, true, true, false) => Color::Gray,
    }
}

fn indexed_to_ansi16(idx: u8) -> Color {
    match idx {
        0 => Color::Black,
        1 => Color::Red,
        2 => Color::Green,
        3 => Color::Yellow,
        4 => Color::Blue,
        5 => Color::Magenta,
        6 => Color::Cyan,
        7 => Color::Gray,
        8 => Color::DarkGray,
        9 => Color::LightRed,
        10 => Color::LightGreen,
        11 => Color::LightYellow,
        12 => Color::LightBlue,
        13 => Color::LightMagenta,
        14 => Color::LightCyan,
        15 => Color::White,
        16..=231 => {
            let v = idx - 16;
            let r = (v / 36) * 51;
            let g = ((v / 6) % 6) * 51;
            let b = (v % 6) * 51;
            rgb_to_ansi16(r, g, b)
        }
        232..=243 => Color::DarkGray,
        244..=251 => Color::Gray,
        252..=255 => Color::White,
    }
}

/// Parses a Ratatui color specification: `#rgb`, `#rrggbb`, `rgb(r,g,b)`, `Indexed(n)`, or named color.
#[must_use]
pub fn parse_color(raw: &str) -> Option<Color> {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'').trim();
    if trimmed.is_empty() {
        return None;
    }

    // Hex colors: #rgb or #rrggbb (strictly ASCII hex digits to prevent UTF-8 boundary panics on e.g. `#☃`).
    if let Some(hex) = trimmed.strip_prefix('#') {
        if !hex.is_ascii() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        if hex.len() == 3 {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            return Some(Color::Rgb(r, g, b));
        }
        if hex.len() == 6 {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            return Some(Color::Rgb(r, g, b));
        }
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();

    // Indexed(n)
    if let Some(inner) = lower
        .strip_prefix("indexed(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let idx = inner.trim().parse::<u8>().ok()?;
        return Some(Color::Indexed(idx));
    }

    // rgb(r, g, b)
    if let Some(inner) = lower.strip_prefix("rgb(").and_then(|s| s.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() == 3 {
            let r = parts[0].trim().parse::<u8>().ok()?;
            let g = parts[1].trim().parse::<u8>().ok()?;
            let b = parts[2].trim().parse::<u8>().ok()?;
            return Some(Color::Rgb(r, g, b));
        }
        return None;
    }

    match lower.as_str() {
        "black" => Some(Color::Black),
        "red" => Some(Color::Red),
        "green" => Some(Color::Green),
        "yellow" => Some(Color::Yellow),
        "blue" => Some(Color::Blue),
        "magenta" | "purple" => Some(Color::Magenta),
        "cyan" | "teal" => Some(Color::Cyan),
        "gray" | "grey" => Some(Color::Gray),
        "darkgray" | "darkgrey" | "dark_gray" | "dark-gray" | "slate" => Some(Color::DarkGray),
        "lightred" | "light_red" | "light-red" => Some(Color::LightRed),
        "lightgreen" | "light_green" | "light-green" => Some(Color::LightGreen),
        "lightyellow" | "light_yellow" | "light-yellow" => Some(Color::LightYellow),
        "lightblue" | "light_blue" | "light-blue" => Some(Color::LightBlue),
        "lightmagenta" | "light_magenta" | "light-magenta" => Some(Color::LightMagenta),
        "lightcyan" | "light_cyan" | "light-cyan" => Some(Color::LightCyan),
        "white" => Some(Color::White),
        "orange" => Some(Color::Rgb(255, 165, 0)),
        "amber" => Some(Color::Rgb(245, 158, 11)),
        "reset" | "none" | "transparent" => Some(Color::Reset),
        _ => None,
    }
}

/// Parses an alignment value (`left`, `center`, `right`).
#[must_use]
pub fn parse_alignment(raw: &str) -> Option<Alignment> {
    match raw.trim().trim_matches('"').trim_matches('\'').to_ascii_lowercase().as_str() {
        "left" | "start" | "leading" => Some(Alignment::Left),
        "center" | "middle" => Some(Alignment::Center),
        "right" | "end" | "trailing" => Some(Alignment::Right),
        _ => None,
    }
}

/// Parses a dimension value (`n`, `n%`, `fill`, `fill(w)`, `min(n)`, `max(n)`).
#[must_use]
pub fn parse_size(raw: &str) -> Option<RatatuiSize> {
    let cleaned = raw.trim().trim_matches('"').trim_matches('\'').trim();
    if cleaned.is_empty() {
        return None;
    }
    let lower = cleaned.to_ascii_lowercase();
    if lower == "fill" || lower == "1fr" || lower == "flex" {
        return Some(RatatuiSize::Fill(1));
    }
    if let Some(inner) = lower.strip_prefix("fill(").and_then(|s| s.strip_suffix(')')) {
        let w = inner.trim().parse::<u16>().ok()?.max(1);
        return Some(RatatuiSize::Fill(w));
    }
    if let Some(inner) = lower.strip_prefix("min(").and_then(|s| s.strip_suffix(')')) {
        let n = inner.trim().parse::<u16>().ok()?;
        return Some(RatatuiSize::Min(n));
    }
    if let Some(inner) = lower.strip_prefix("max(").and_then(|s| s.strip_suffix(')')) {
        let n = inner.trim().parse::<u16>().ok()?;
        return Some(RatatuiSize::Max(n));
    }
    if let Some(pct) = lower.strip_suffix('%') {
        let p = pct.trim().parse::<u16>().ok()?.min(100);
        return Some(RatatuiSize::Percent(p));
    }
    if let Some(fr) = lower.strip_suffix("fr") {
        let w = fr.trim().parse::<u16>().ok()?.max(1);
        return Some(RatatuiSize::Fill(w));
    }
    cleaned.parse::<u16>().ok().map(RatatuiSize::Fixed)
}

/// Parses a padding expression:
/// - `padding(n)`
/// - `padding(horizontal=2, vertical=1)`
/// - `padding(top=1, right=2, bottom=1, left=2)`
/// - `padding(2, 1)` (horizontal, vertical)
/// - `padding(1, 2, 1, 2)` (top, right, bottom, left)
#[must_use]
pub fn parse_padding(raw: &str) -> Option<RatatuiPadding> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.contains('=') {
        let mut pad = RatatuiPadding::default();
        let mut saw_any = false;
        for part in split_args(trimmed) {
            let (k, v) = part.split_once('=')?;
            let n = v.trim().parse::<u16>().ok()?;
            match k.trim().to_ascii_lowercase().as_str() {
                "all" | "uniform" => {
                    pad = RatatuiPadding::uniform(n);
                }
                "horizontal" | "h" | "x" => {
                    pad.left = n;
                    pad.right = n;
                }
                "vertical" | "v" | "y" => {
                    pad.top = n;
                    pad.bottom = n;
                }
                "top" | "t" => pad.top = n,
                "right" | "r" => pad.right = n,
                "bottom" | "b" => pad.bottom = n,
                "left" | "l" => pad.left = n,
                _ => return None,
            }
            saw_any = true;
        }
        return saw_any.then_some(pad);
    }

    let parts = split_args(trimmed);
    match parts.len() {
        1 => parts[0].trim().parse::<u16>().ok().map(RatatuiPadding::uniform),
        2 => {
            let h = parts[0].trim().parse::<u16>().ok()?;
            let v = parts[1].trim().parse::<u16>().ok()?;
            Some(RatatuiPadding::symmetric(h, v))
        }
        4 => {
            let top = parts[0].trim().parse::<u16>().ok()?;
            let right = parts[1].trim().parse::<u16>().ok()?;
            let bottom = parts[2].trim().parse::<u16>().ok()?;
            let left = parts[3].trim().parse::<u16>().ok()?;
            Some(RatatuiPadding {
                top,
                right,
                bottom,
                left,
            })
        }
        _ => None,
    }
}

/// Splits a raw style string supporting BOTH `.dot().chaining()` and `semicolon; separated`
/// statements while respecting quotes and nested parentheses.
#[must_use]
pub fn split_modifier_statements(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut in_quote: Option<char> = None;
    let mut escaped = false;

    for ch in raw.chars() {
        if let Some(q) = in_quote {
            current.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
            continue;
        }

        match ch {
            '"' | '\'' => {
                in_quote = Some(ch);
                current.push(ch);
            }
            '(' => {
                depth += 1;
                current.push(ch);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                current.push(ch);
            }
            ';' if depth == 0 => {
                let stmt = current.trim().trim_start_matches('.').trim();
                if !stmt.is_empty() {
                    out.push(stmt.to_owned());
                }
                current.clear();
            }
            '.' if depth == 0 => {
                let stmt = current.trim().trim_start_matches('.').trim();
                if !stmt.is_empty() {
                    out.push(stmt.to_owned());
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }

    let tail = current.trim().trim_start_matches('.').trim();
    if !tail.is_empty() {
        out.push(tail.to_owned());
    }
    out
}

/// Resolves complete Ratatui styles for a [`StoredNode`] from attributes and VSS resolved styles.
#[must_use]
pub fn resolve_node_style(
    node: &StoredNode,
    diagnostics: &mut Vec<FyreDiagnostic>,
) -> RatatuiResolvedStyle {
    if node.attributes.is_empty()
        && node.resolved_styles.is_empty()
        && node.inline_style.is_none()
    {
        return RatatuiResolvedStyle::default();
    }
    let mut resolved = RatatuiResolvedStyle::default();
    if !node.attributes.is_empty() {
        apply_element_attributes(node, &mut resolved, diagnostics);
    }

    if !node.resolved_styles.is_empty() {
        parse_and_apply_modifiers_for_tag(
            &node.resolved_styles,
            Some(&node.tag),
            &mut resolved,
            Some(node.id),
            diagnostics,
        );
    } else if let Some(ref inline) = node.inline_style {
        if inline.len() > MAX_INLINE_STYLE_BYTES {
            diagnostics.push(
                FyreDiagnostic::warning(
                    diag_codes::MOD_LIMIT_EXCEEDED,
                    format!(
                        "Inline style on <{}> exceeded 32 KiB limit ({} bytes > {} bytes); ignoring inline style.",
                        node.tag,
                        inline.len(),
                        MAX_INLINE_STYLE_BYTES
                    ),
                )
                .with_node(node.id),
            );
            return resolved;
        }
        let stmts = split_modifier_statements(inline);
        parse_and_apply_modifiers_for_tag(
            &stmts,
            Some(&node.tag),
            &mut resolved,
            Some(node.id),
            diagnostics,
        );
    }

    resolved
}

/// Applies direct VML styling/layout attributes (`fg`, `bg`, `border`, `borderType`, `title`,
/// `padding`, `width`, `height`, `align`, `gap`, `bold`, `italic`, `dim`, etc.) onto `target`.
pub fn apply_element_attributes(
    node: &StoredNode,
    target: &mut RatatuiResolvedStyle,
    diagnostics: &mut Vec<FyreDiagnostic>,
) {
    if let Some(fg) = node.attr("fg") {
        if let Some(c) = parse_color(fg) {
            target.fg = Some(c);
        } else {
            diagnostics.push(
                FyreDiagnostic::warning(
                    diag_codes::ATTR_SANITIZED,
                    format!("Invalid foreground color attribute fg=\"{fg}\"."),
                )
                .with_node(node.id),
            );
        }
    }
    if let Some(bg) = node.attr("bg") {
        if let Some(c) = parse_color(bg) {
            target.bg = Some(c);
        } else {
            diagnostics.push(
                FyreDiagnostic::warning(
                    diag_codes::ATTR_SANITIZED,
                    format!("Invalid background color attribute bg=\"{bg}\"."),
                )
                .with_node(node.id),
            );
        }
    }
    if let Some(bfg) = node.attr("borderFg").or_else(|| node.attr("border-fg")) {
        if let Some(c) = parse_color(bfg) {
            target.border_fg = Some(c);
        } else {
            diagnostics.push(
                FyreDiagnostic::warning(
                    diag_codes::ATTR_SANITIZED,
                    format!("Invalid border color attribute \"{bfg}\"."),
                )
                .with_node(node.id),
            );
        }
    }
    if let Some(border) = node
        .attr("border")
        .or_else(|| node.attr("borderType"))
        .or_else(|| node.attr("borders"))
    {
        if let Some(spec) = RatatuiBorderSpec::parse(border) {
            target.border = Some(spec);
        } else {
            diagnostics.push(
                FyreDiagnostic::warning(
                    diag_codes::ATTR_SANITIZED,
                    format!("Invalid border attribute value \"{border}\"."),
                )
                .with_node(node.id),
            );
        }
    }
    if let Some(title) = node.attr("title") {
        target.title = Some(title.to_owned());
    }
    if let Some(ta) = node
        .attr("titleAlignment")
        .or_else(|| node.attr("title-alignment"))
        && let Some(a) = parse_alignment(ta)
    {
        target.title_alignment = Some(a);
    }
    if let Some(pad) = node.attr("padding")
        && let Some(p) = parse_padding(pad)
    {
        target.padding = Some(p);
    }
    if let Some(w) = node.attr("width")
        && let Some(sz) = parse_size(w)
    {
        target.width = Some(sz);
    }
    if let Some(h) = node.attr("height")
        && let Some(sz) = parse_size(h)
    {
        target.height = Some(sz);
    }
    if let Some(align) = node.attr("align").or_else(|| node.attr("alignment"))
        && let Some(a) = parse_alignment(align)
    {
        target.align = Some(a);
    }
    if let Some(gap) = node.attr("gap")
        && let Ok(g) = gap.trim().parse::<u16>()
    {
        target.gap = Some(g);
    }
    if let Some(wrap) = node.attr("wrap") {
        target.wrap = Some(fyre_bridge::vml_parser::parse_bool_attr(wrap));
    }
    if let Some(sym) = node
        .attr("highlightSymbol")
        .or_else(|| node.attr("highlight-symbol"))
    {
        target.highlight_symbol = Some(sym.to_owned());
    }
    if let Some(bold) = node.attr("bold") {
        apply_flag_modifier(target, Modifier::BOLD, fyre_bridge::vml_parser::parse_bool_attr(bold));
    }
    if let Some(italic) = node.attr("italic") {
        apply_flag_modifier(
            target,
            Modifier::ITALIC,
            fyre_bridge::vml_parser::parse_bool_attr(italic),
        );
    }
    if let Some(dim) = node.attr("dim") {
        apply_flag_modifier(target, Modifier::DIM, fyre_bridge::vml_parser::parse_bool_attr(dim));
    }
    if let Some(underlined) = node.attr("underlined").or_else(|| node.attr("underline")) {
        apply_flag_modifier(
            target,
            Modifier::UNDERLINED,
            fyre_bridge::vml_parser::parse_bool_attr(underlined),
        );
    }
}

/// Parses and applies a list of VSS modifier statements (each potentially containing `.dot()` chains
/// or `;` separators) onto `target`. Records non-fatal [`FyreDiagnostic`] warnings (`FYRE-MOD-*`)
/// for any unknown modifier, invalid argument, context mismatch, or cap violation and never panics.
pub fn parse_and_apply_modifiers(
    statements: &[String],
    target: &mut RatatuiResolvedStyle,
    node_id: Option<FyreNodeId>,
    diagnostics: &mut Vec<FyreDiagnostic>,
) {
    parse_and_apply_modifiers_for_tag(statements, None, target, node_id, diagnostics);
}

fn parse_and_apply_modifiers_for_tag(
    statements: &[String],
    node_tag: Option<&str>,
    target: &mut RatatuiResolvedStyle,
    node_id: Option<FyreNodeId>,
    diagnostics: &mut Vec<FyreDiagnostic>,
) {
    let mut applied = 0usize;
    for raw_stmt in statements {
        if raw_stmt.len() > MAX_INLINE_STYLE_BYTES {
            push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_LIMIT_EXCEEDED,
                format!(
                    "Modifier payload exceeded 32 KiB cap ({} bytes > {}).",
                    raw_stmt.len(),
                    MAX_INLINE_STYLE_BYTES
                ),
            );
            continue;
        }
        for stmt in split_modifier_statements(raw_stmt) {
            if applied >= MAX_MODIFIERS_PER_NODE {
                push_warn(
                    diagnostics,
                    node_id,
                    diag_codes::MOD_LIMIT_EXCEEDED,
                    format!(
                        "Node exceeded maximum of {MAX_MODIFIERS_PER_NODE} VSS modifiers; ignoring trailing modifiers."
                    ),
                );
                return;
            }
            applied += 1;
            apply_single_modifier_with_registry(&stmt, node_tag, target, node_id, None, diagnostics);
        }
    }
}

/// Probes whether a modifier signature string is valid for `@supports (...)` evaluation.
#[must_use]
pub fn probe_modifier_signature(query: &str) -> bool {
    let mut dummy = RatatuiResolvedStyle::default();
    let mut diags = Vec::new();
    let stmts = split_modifier_statements(query);
    if stmts.is_empty() {
        return false;
    }
    parse_and_apply_modifiers(&stmts, &mut dummy, None, &mut diags);
    diags.is_empty()
}

fn check_builtin_modifier_context(
    mod_name: &str,
    node_tag: Option<&str>,
    node_id: Option<FyreNodeId>,
    diagnostics: &mut Vec<FyreDiagnostic>,
) {
    let Some(tag) = node_tag else { return };
    let mismatch_expected: Option<&str> = match mod_name {
        "gauge_fg" | "gauge-fg" | "gauge_bg" | "gauge-bg" | "gauge_style" => {
            let ok = matches!(
                tag,
                "Gauge" | "LineGauge" | "ProgressBar" | "ProgressView" | "Sparkline" | "BarChart"
            );
            (!ok).then_some("Gauge/LineGauge/ProgressBar/Sparkline/BarChart")
        }
        "highlight_fg" | "highlight-fg" | "highlight_bg" | "highlight-bg" | "highlight_style"
        | "highlight_symbol" | "highlight-symbol" => {
            let ok = matches!(tag, "List" | "Table" | "Tabs");
            (!ok).then_some("List/Table/Tabs")
        }
        _ => None,
    };
    if let Some(expected) = mismatch_expected {
        push_warn(
            diagnostics,
            node_id,
            diag_codes::MOD_CONTEXT_MISMATCH,
            format!("Modifier '{mod_name}()' is context-specific to {expected}, not <{tag}>."),
        );
    }
}

fn apply_single_modifier_with_registry(
    stmt: &str,
    node_tag: Option<&str>,
    target: &mut RatatuiResolvedStyle,
    node_id: Option<FyreNodeId>,
    registry: Option<&ModifierRegistry>,
    diagnostics: &mut Vec<FyreDiagnostic>,
) {
    let trimmed = stmt.trim();
    if trimmed.is_empty() {
        return;
    }

    if trimmed.eq_ignore_ascii_case("reset") || trimmed.eq_ignore_ascii_case("reset()") {
        *target = RatatuiResolvedStyle::default();
        return;
    }

    let (name_raw, args_raw) = if let Some(open_idx) = trimmed.find('(') {
        if !trimmed.ends_with(')') {
            push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Unclosed modifier parenthesis in '{trimmed}'."),
            );
            return;
        }
        (&trimmed[..open_idx], Some(&trimmed[open_idx + 1..trimmed.len() - 1]))
    } else {
        (trimmed, None)
    };

    let name = name_raw.trim().to_ascii_lowercase();
    let args = args_raw.map(str::trim).unwrap_or("");

    // Check registered custom modifiers first so apps can extend or override modifiers cleanly.
    if let Some(reg) = registry
        && let Ok(guard) = reg.custom.read()
        && let Some(custom) = guard.get(&name).cloned()
    {
        drop(guard);
        if let Some(ref allowed) = custom.allowed_tags
            && let Some(tag) = node_tag
            && !allowed.iter().any(|t| t == tag)
        {
            push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_CONTEXT_MISMATCH,
                format!(
                    "Custom modifier '{name}()' is restricted to {:?}, not <{tag}>.",
                    allowed
                ),
            );
            return;
        }
        if let Err(err) = (custom.handler)(args, target) {
            push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Custom modifier '{name}({args})' failed: {err}"),
            );
        }
        return;
    }

    check_builtin_modifier_context(&name, node_tag, node_id, diagnostics);

    match name.as_str() {
        "fg" => match parse_color(args) {
            Some(c) => target.fg = Some(c),
            None => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid fg() color argument '{args}'."),
            ),
        },
        "bg" => match parse_color(args) {
            Some(c) => target.bg = Some(c),
            None => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid bg() color argument '{args}'."),
            ),
        },
        "bold" => apply_optional_bool_mod(target, Modifier::BOLD, args, "bold", node_id, diagnostics),
        "italic" => {
            apply_optional_bool_mod(target, Modifier::ITALIC, args, "italic", node_id, diagnostics);
        }
        "underlined" | "underline" => {
            apply_optional_bool_mod(
                target,
                Modifier::UNDERLINED,
                args,
                "underlined",
                node_id,
                diagnostics,
            );
        }
        "dim" => apply_optional_bool_mod(target, Modifier::DIM, args, "dim", node_id, diagnostics),
        "reversed" | "reverse" => {
            apply_optional_bool_mod(
                target,
                Modifier::REVERSED,
                args,
                "reversed",
                node_id,
                diagnostics,
            );
        }
        "crossed_out" | "crossed-out" | "strikethrough" => {
            apply_optional_bool_mod(
                target,
                Modifier::CROSSED_OUT,
                args,
                "crossed_out",
                node_id,
                diagnostics,
            );
        }
        "slow_blink" | "slow-blink" => {
            apply_optional_bool_mod(
                target,
                Modifier::SLOW_BLINK,
                args,
                "slow_blink",
                node_id,
                diagnostics,
            );
        }
        "rapid_blink" | "rapid-blink" => {
            apply_optional_bool_mod(
                target,
                Modifier::RAPID_BLINK,
                args,
                "rapid_blink",
                node_id,
                diagnostics,
            );
        }
        "hidden" => {
            apply_optional_bool_mod(target, Modifier::HIDDEN, args, "hidden", node_id, diagnostics);
        }
        "border" | "border_type" | "borders" => match RatatuiBorderSpec::parse(args) {
            Some(spec) => target.border = Some(spec),
            None => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid border() argument '{args}'."),
            ),
        },
        "border_fg" | "border-fg" | "border_style" => match parse_color(args) {
            Some(c) => target.border_fg = Some(c),
            None => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid border_fg() color argument '{args}'."),
            ),
        },
        "border_bg" | "border-bg" => match parse_color(args) {
            Some(c) => target.border_bg = Some(c),
            None => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid border_bg() color argument '{args}'."),
            ),
        },
        "title" => {
            target.title = Some(unquote(args));
        }
        "title_alignment" | "title-alignment" => match parse_alignment(args) {
            Some(a) => target.title_alignment = Some(a),
            None => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid title_alignment() argument '{args}'."),
            ),
        },
        "padding" => match parse_padding(args) {
            Some(p) => target.padding = Some(p),
            None => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid padding() argument '{args}'."),
            ),
        },
        "width" => match parse_size(args) {
            Some(sz) => target.width = Some(sz),
            None => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid width() argument '{args}'."),
            ),
        },
        "height" => match parse_size(args) {
            Some(sz) => target.height = Some(sz),
            None => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid height() argument '{args}'."),
            ),
        },
        "min_width" => match args.parse::<u16>() {
            Ok(n) => target.width = Some(RatatuiSize::Min(n)),
            Err(_) => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid min_width() argument '{args}'."),
            ),
        },
        "max_width" => match args.parse::<u16>() {
            Ok(n) => target.width = Some(RatatuiSize::Max(n)),
            Err(_) => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid max_width() argument '{args}'."),
            ),
        },
        "min_height" => match args.parse::<u16>() {
            Ok(n) => target.height = Some(RatatuiSize::Min(n)),
            Err(_) => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid min_height() argument '{args}'."),
            ),
        },
        "max_height" => match args.parse::<u16>() {
            Ok(n) => target.height = Some(RatatuiSize::Max(n)),
            Err(_) => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid max_height() argument '{args}'."),
            ),
        },
        "flex" => match args.parse::<u16>() {
            Ok(n) if n > 0 => target.width = Some(RatatuiSize::Fill(n)),
            _ if args.is_empty() => target.width = Some(RatatuiSize::Fill(1)),
            _ => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid flex() argument '{args}'."),
            ),
        },
        "align" | "alignment" => match parse_alignment(args) {
            Some(a) => target.align = Some(a),
            None => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid align() argument '{args}'."),
            ),
        },
        "gap" => match args.parse::<u16>() {
            Ok(g) => target.gap = Some(g),
            Err(_) => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid gap() argument '{args}'."),
            ),
        },
        "focus_fg" | "focus-fg" => match parse_color(args) {
            Some(c) => target.focus_fg = Some(c),
            None => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid focus_fg() color argument '{args}'."),
            ),
        },
        "focus_bg" | "focus-bg" => match parse_color(args) {
            Some(c) => target.focus_bg = Some(c),
            None => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid focus_bg() color argument '{args}'."),
            ),
        },
        "focus_border" | "focus-border" => match parse_color(args) {
            Some(c) => target.focus_border = Some(c),
            None => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid focus_border() color argument '{args}'."),
            ),
        },
        "highlight_fg" | "highlight-fg" | "highlight_style" => match parse_color(args) {
            Some(c) => target.highlight_fg = Some(c),
            None => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid highlight_fg() color argument '{args}'."),
            ),
        },
        "highlight_bg" | "highlight-bg" => match parse_color(args) {
            Some(c) => target.highlight_bg = Some(c),
            None => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid highlight_bg() color argument '{args}'."),
            ),
        },
        "highlight_symbol" | "highlight-symbol" => {
            target.highlight_symbol = Some(unquote(args));
        }
        "gauge_fg" | "gauge-fg" | "gauge_style" => match parse_color(args) {
            Some(c) => target.gauge_fg = Some(c),
            None => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid gauge_fg() color argument '{args}'."),
            ),
        },
        "gauge_bg" | "gauge-bg" => match parse_color(args) {
            Some(c) => target.gauge_bg = Some(c),
            None => push_warn(
                diagnostics,
                node_id,
                diag_codes::MOD_INVALID_ARG,
                format!("Invalid gauge_bg() color argument '{args}'."),
            ),
        },
        "wrap" => {
            let enabled = if args.is_empty() {
                true
            } else {
                fyre_bridge::vml_parser::parse_bool_attr(args)
            };
            target.wrap = Some(enabled);
        }
        _ => push_warn(
            diagnostics,
            node_id,
            diag_codes::MOD_UNKNOWN,
            format!("Unknown Ratatui VSS modifier '{trimmed}'."),
        ),
    }
}

fn apply_optional_bool_mod(
    target: &mut RatatuiResolvedStyle,
    modifier: Modifier,
    args: &str,
    mod_name: &str,
    node_id: Option<FyreNodeId>,
    diagnostics: &mut Vec<FyreDiagnostic>,
) {
    if args.is_empty() {
        apply_flag_modifier(target, modifier, true);
        return;
    }
    match args.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => apply_flag_modifier(target, modifier, true),
        "false" | "0" | "no" | "off" => apply_flag_modifier(target, modifier, false),
        _ => push_warn(
            diagnostics,
            node_id,
            diag_codes::MOD_INVALID_ARG,
            format!("Invalid boolean argument '{args}' for {mod_name}()."),
        ),
    }
}

fn apply_flag_modifier(target: &mut RatatuiResolvedStyle, modifier: Modifier, enabled: bool) {
    if enabled {
        target.add_modifiers.insert(modifier);
        target.sub_modifiers.remove(modifier);
    } else {
        target.add_modifiers.remove(modifier);
        target.sub_modifiers.insert(modifier);
    }
}

fn push_warn(
    diagnostics: &mut Vec<FyreDiagnostic>,
    node_id: Option<FyreNodeId>,
    code: &str,
    message: String,
) {
    let mut diag = FyreDiagnostic::warning(code, message);
    if let Some(id) = node_id {
        diag = diag.with_node(id);
    }
    diagnostics.push(diag);
}

fn unquote(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\'", "'")
            .replace("\\\\", "\\")
    } else {
        t.to_owned()
    }
}

fn split_args(raw: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut in_quote: Option<char> = None;

    for (idx, ch) in raw.char_indices() {
        if let Some(q) = in_quote {
            if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_quote = Some(ch),
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(raw[start..idx].trim());
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = raw[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}
