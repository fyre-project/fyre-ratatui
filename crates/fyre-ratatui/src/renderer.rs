//! Native Ratatui 0.30.2 renderer for Fyre VML 2.1 (`text/ratatui+vml`) and VSS 1.1 (`text/ratatui+vss`),
//! featuring O(visible_rows) viewport windowing (zero 512-row cap, zero full-document offscreen
//! buffer clone), memoized O(N) layout measurement, O(1) focus deduplication, O(N) geometry sync,
//! and C0/C1/ANSI/OSC terminal escape sanitization.

use std::collections::{HashMap, HashSet};

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::{Marker, border};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::canvas::{
    Canvas, Circle, Line as CanvasLineShape, Points, Rectangle as CanvasRectShape,
};
use ratatui::widgets::{
    Bar, BarChart, BarGroup, Block, BorderType, Borders, Cell, Clear, Gauge, LineGauge, List,
    ListItem, ListState, Paragraph, Row, Sparkline, StatefulWidget, Table, TableState, Widget,
    Wrap,
};

use fyre_bridge::{
    FyreColorDepth, FyreColorScheme, FyreControlState, FyreDiagnostic, FyreDialogKind,
    FyreInteractionStates, FyreLifecyclePresentation, FyreLifecycleTemplateTier, FyreNodeId,
    FyreNodeKind, FyreRect, FyreScrollMetrics, FyreSubtreeNode, FyreViewportMetrics, diag_codes,
    vml_parser,
};

use crate::capabilities::{sanitize_terminal_multiline, sanitize_terminal_text};
use crate::engine::FyreTabSession;
use crate::media::{
    CachedImageEntry, render_image_alt_fallback, render_image_loading_placeholder,
    resolve_system_icon,
};
use crate::registry::{SafeAttributes, builtin_element_specs};
use crate::runtime::{profile_color_depth, profile_unicode};
use crate::store::{FyreAriaAttributes, FyreStore, StoredNode};
use crate::style::{
    RatatuiBorderSpec, RatatuiPadding, RatatuiResolvedStyle, RatatuiSize, adapt_color, parse_color,
};

/// Maximum recursion depth for rendering and layout measurement (prevents stack overflow on 2,000-depth trees even on 512 KiB stacks).
const MAX_RENDER_DEPTH: usize = 64;

/// Memoization cache mapping `(node_id, available_width)` -> measured intrinsic height in rows (`u32`).
type HeightCache = HashMap<(FyreNodeId, u16), u32>;

/// Active screen viewport window over a virtual vertical document (`view_top..view_top+screen_h`).
#[derive(Debug, Clone, Copy)]
struct ViewportWindow {
    screen_y: u16,
    screen_h: u16,
    view_top: u32,
}

impl ViewportWindow {
    #[inline]
    const fn view_bottom(self) -> u32 {
        self.view_top.saturating_add(self.screen_h as u32)
    }

    #[inline]
    fn screen_row(self, virt_y: u32) -> Option<u16> {
        if virt_y < self.view_top || virt_y >= self.view_bottom() {
            return None;
        }
        u16::try_from(virt_y - self.view_top)
            .ok()
            .map(|dy| self.screen_y.saturating_add(dy))
    }

    #[inline]
    fn clip_vertical(self, x: u16, width: u16, virt_y: u32, height: u32) -> Option<Rect> {
        let virt_bottom = virt_y.saturating_add(height);
        if virt_bottom <= self.view_top || virt_y >= self.view_bottom() || width == 0 {
            return None;
        }
        let top = virt_y.max(self.view_top);
        let bot = virt_bottom.min(self.view_bottom());
        let dy = u16::try_from(top - self.view_top).ok()?;
        let vis_h = u16::try_from(bot.saturating_sub(top)).ok()?;
        (vis_h > 0).then_some(Rect::new(x, self.screen_y.saturating_add(dy), width, vis_h))
    }
}

/// Node ID offset applied to VML §5 lifecycle overlay templates so overlay buttons
/// participate in keyboard focus traversal without colliding with main DOM node IDs.
pub const LIFECYCLE_NODE_ID_BASE: u64 = 0xFFFF_0000_0000_0000;

/// Computes the terminal column display width of `s` (accounting for wide Unicode glyphs).
#[must_use]
pub fn display_width(s: &str) -> u16 {
    u16::try_from(Line::from(s).width()).unwrap_or(u16::MAX)
}

/// Safely clamps `preferred` into `[min_pref, max_pref]` bounded above by `limit`,
/// guaranteeing `min <= max` even on tiny terminals (e.g. `20x6`).
#[must_use]
fn bounded_span(preferred: u16, min_pref: u16, max_pref: u16, limit: u16) -> u16 {
    if limit == 0 {
        return 0;
    }
    let hi = max_pref.min(limit).max(1);
    let lo = min_pref.min(hi);
    preferred.clamp(lo, hi)
}

/// ASCII fallback border set used when `client_profile.unicode == false`.
const ASCII_BORDER: border::Set = border::Set {
    top_left: "+",
    top_right: "+",
    bottom_left: "+",
    bottom_right: "+",
    vertical_left: "|",
    vertical_right: "|",
    horizontal_top: "-",
    horizontal_bottom: "-",
};

/// Resolves case-insensitive typo hints directly from the 1:1 `builtin_element_specs()` list
/// (plus envelope tags `"vml"`, `"head"`, `"body"`), guaranteeing zero manifest drift.
fn find_canonical_known_tag(tag: &str) -> Option<String> {
    for env_tag in ["vml", "head", "body"] {
        if env_tag.eq_ignore_ascii_case(tag) {
            return Some(env_tag.to_owned());
        }
    }
    builtin_element_specs()
        .into_iter()
        .find(|spec| spec.tag_name.eq_ignore_ascii_case(tag))
        .map(|spec| spec.tag_name)
}

/// Frame-local render telemetry, focus traversal order, mouse hit rectangles, and non-fatal diagnostics.
#[derive(Debug, Clone, Default)]
pub struct RenderContext {
    /// Ordered focusable interactive DOM node IDs encountered during rendering.
    pub focus_order: Vec<FyreNodeId>,
    /// O(1) deduplication set backing `focus_order` (eliminates O(N²) linear `.contains()` scans).
    focus_set: HashSet<FyreNodeId>,
    /// Clickable screen-space bounding boxes paired with their target [`FyreNodeId`].
    pub hit_rects: Vec<(Rect, FyreNodeId)>,
    /// Separate `[-]` (`-1`) and `[+]` (`+1`) button hit boxes for `<Stepper>` controls.
    pub stepper_hits: Vec<(Rect, FyreNodeId, i64)>,
    /// Screen-space bounding boxes for every rendered DOM element (synced into `GeometrySnapshot`).
    pub node_rects: Vec<(Rect, FyreNodeId)>,
    /// WAI-ARIA metadata captured from rendered elements in this frame.
    pub aria_nodes: Vec<(FyreNodeId, FyreAriaAttributes)>,
    /// WAI-ARIA `aria-live` (`polite`/`assertive`) announcements collected during this frame.
    pub aria_live_announcements: Vec<String>,
    /// Clickable local action buttons inside an active VML §5 lifecycle overlay (`retry`, `reload`, `back`).
    pub lifecycle_actions: Vec<(Rect, String)>,
    /// Keyboard-focusable lifecycle overlay button IDs paired with their local action names.
    pub lifecycle_focus_actions: Vec<(FyreNodeId, String)>,
    /// Screen-space hit rect for an active native dialog's OK/Submit button.
    pub dialog_ok_rect: Option<Rect>,
    /// Screen-space hit rect for an active native dialog's Cancel button.
    pub dialog_cancel_rect: Option<Rect>,
    /// Whether any blocking modal overlay (`Modal`, `Sheet`, `FullScreenCover`, `LifecycleOverlay`,
    /// `Dialog`, or `TuiFilePickerModal`) is active on top of the base document.
    pub modal_active: bool,
    /// Applied vertical scroll offset for the rendered frame (unbounded `u32`).
    pub scroll_offset: u32,
    /// Maximum valid vertical scroll offset for the rendered document (unbounded `u32`).
    pub max_scroll: u32,
    /// Total measured document content height in terminal rows (unbounded `u32`, zero 512 cap).
    pub content_height: u32,
    /// Animation tick used to render this frame.
    pub tick: u64,
    /// Non-fatal diagnostics collected during style parsing and widget rendering.
    pub diagnostics: Vec<FyreDiagnostic>,
}

impl RenderContext {
    /// Resets per-frame collections while keeping `scroll_offset` and `tick` ready to overwrite.
    pub fn clear(&mut self) {
        self.focus_order.clear();
        self.focus_set.clear();
        self.hit_rects.clear();
        self.stepper_hits.clear();
        self.node_rects.clear();
        self.aria_nodes.clear();
        self.aria_live_announcements.clear();
        self.lifecycle_actions.clear();
        self.lifecycle_focus_actions.clear();
        self.dialog_ok_rect = None;
        self.dialog_cancel_rect = None;
        self.modal_active = false;
        self.max_scroll = 0;
        self.content_height = 0;
        self.diagnostics.clear();
    }

    /// Inserts `node_id` into `focus_order` in O(1) amortized time.
    #[inline]
    pub(crate) fn push_focus_unique(&mut self, node_id: FyreNodeId) {
        if self.focus_set.insert(node_id) {
            self.focus_order.push(node_id);
        }
    }

    /// Clears background interactive hit-testing and focus order when a modal overlay takes over.
    fn suppress_background_interactions(&mut self) {
        self.hit_rects.clear();
        self.stepper_hits.clear();
        self.focus_order.clear();
        self.focus_set.clear();
        self.lifecycle_actions.clear();
        self.lifecycle_focus_actions.clear();
        self.dialog_ok_rect = None;
        self.dialog_cancel_rect = None;
        self.modal_active = true;
    }

    /// Returns `(node_id, delta)` if `(col, row)` hits a `<Stepper>` `[-]` (`-1`) or `[+]` (`+1`) button.
    #[must_use]
    pub fn hit_test_stepper(&self, col: u16, row: u16) -> Option<(FyreNodeId, i64)> {
        for &(rect, id, delta) in self.stepper_hits.iter().rev() {
            if rect_contains(rect, col, row) {
                return Some((id, delta));
            }
        }
        None
    }

    /// Returns the local lifecycle action (`"retry"`, `"reload"`, `"back"`) associated with a
    /// keyboard-focused lifecycle overlay button [`FyreNodeId`], if any.
    #[must_use]
    pub fn lifecycle_action_for_node(&self, node_id: FyreNodeId) -> Option<&str> {
        self.lifecycle_focus_actions
            .iter()
            .find(|(id, _)| *id == node_id)
            .map(|(_, action)| action.as_str())
    }

    /// Returns the most recently rendered screen-space [`Rect`] for `node_id`, if any.
    #[must_use]
    pub fn node_rect(&self, node_id: FyreNodeId) -> Option<Rect> {
        self.node_rects
            .iter()
            .rev()
            .find(|&&(_, id)| id == node_id)
            .map(|&(rect, _)| rect)
    }

    /// Returns the topmost interactive [`FyreNodeId`] whose bounding box contains `(col, row)`.
    #[must_use]
    pub fn hit_test(&self, col: u16, row: u16) -> Option<FyreNodeId> {
        for &(rect, id) in self.hit_rects.iter().rev() {
            if rect_contains(rect, col, row) {
                return Some(id);
            }
        }
        None
    }

    /// Returns the local lifecycle overlay action name if `(col, row)` hits a lifecycle action button.
    #[must_use]
    pub fn hit_test_lifecycle_action(&self, col: u16, row: u16) -> Option<&str> {
        for (rect, action) in self.lifecycle_actions.iter().rev() {
            if rect_contains(*rect, col, row) {
                return Some(action.as_str());
            }
        }
        None
    }
}

/// Checks whether `(col, row)` lies inside `rect`.
#[must_use]
pub const fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

/// Semantic color palette adapted to the negotiated dark/light scheme and terminal color depth.
#[derive(Debug, Clone, Copy)]
struct ThemePalette {
    fg: Color,
    fg_muted: Color,
    bg_surface: Color,
    bg_elevated: Color,
    border: Color,
    accent: Color,
    accent_2: Color,
    success: Color,
    warning: Color,
    danger: Color,
    focus_fg: Color,
    focus_bg: Color,
    depth: FyreColorDepth,
    unicode: bool,
    reduced_motion: bool,
}

impl ThemePalette {
    fn from_session(session: &FyreTabSession) -> Self {
        let depth = profile_color_depth(&session.client_profile);
        let unicode = profile_unicode(&session.client_profile);
        let reduced_motion = session.client_profile.reduced_motion;
        let c = |color: Color| adapt_color(color, depth);

        match session.client_profile.color_scheme {
            FyreColorScheme::Dark => Self {
                fg: c(Color::Rgb(226, 232, 240)),
                fg_muted: c(Color::Rgb(148, 163, 184)),
                bg_surface: c(Color::Reset),
                bg_elevated: c(Color::Rgb(30, 41, 59)),
                border: c(Color::Rgb(71, 85, 105)),
                accent: c(Color::Rgb(56, 189, 248)),
                accent_2: c(Color::Rgb(167, 139, 250)),
                success: c(Color::Rgb(74, 222, 128)),
                warning: c(Color::Rgb(251, 191, 36)),
                danger: c(Color::Rgb(248, 113, 113)),
                focus_fg: c(Color::Rgb(15, 23, 42)),
                focus_bg: c(Color::Rgb(56, 189, 248)),
                depth,
                unicode,
                reduced_motion,
            },
            FyreColorScheme::Light => Self {
                fg: c(Color::Rgb(15, 23, 42)),
                fg_muted: c(Color::Rgb(71, 85, 105)),
                bg_surface: c(Color::Rgb(248, 250, 252)),
                bg_elevated: c(Color::Rgb(226, 232, 240)),
                border: c(Color::Rgb(148, 163, 184)),
                accent: c(Color::Rgb(2, 132, 199)),
                accent_2: c(Color::Rgb(124, 58, 237)),
                success: c(Color::Rgb(22, 163, 74)),
                warning: c(Color::Rgb(217, 119, 6)),
                danger: c(Color::Rgb(220, 38, 38)),
                focus_fg: c(Color::Rgb(255, 255, 255)),
                focus_bg: c(Color::Rgb(2, 132, 199)),
                depth,
                unicode,
                reduced_motion,
            },
        }
    }

    fn text_style(&self) -> Style {
        let mut s = Style::default();
        if self.fg != Color::Reset {
            s = s.fg(self.fg);
        }
        s
    }

    fn muted_style(&self) -> Style {
        let mut s = Style::default();
        if self.fg_muted != Color::Reset {
            s = s.fg(self.fg_muted);
        } else {
            s = s.add_modifier(Modifier::DIM);
        }
        s
    }

    fn focus_style(&self) -> Style {
        if self.depth == FyreColorDepth::Mono {
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::default()
                .fg(self.focus_fg)
                .bg(self.focus_bg)
                .add_modifier(Modifier::BOLD)
        }
    }
}

/// Renders an entire [`FyreTabSession`] into a Ratatui [`Frame`] inside `area`, populating `ctx`
/// with focus traversal order, mouse hit rects, scroll bounds, and any non-fatal diagnostics.
pub fn render_session(
    frame: &mut Frame<'_>,
    area: Rect,
    session: &FyreTabSession,
    ctx: &mut RenderContext,
) {
    render_session_to_buffer(frame.buffer_mut(), area, session, ctx);
}

/// Renders a [`FyreTabSession`] directly into a Ratatui [`Buffer`] inside `area`.
pub fn render_session_to_buffer(
    buf: &mut Buffer,
    area: Rect,
    session: &FyreTabSession,
    ctx: &mut RenderContext,
) {
    ctx.clear();
    ctx.tick = session.tick;
    if area.width == 0 || area.height == 0 {
        return;
    }

    let palette = ThemePalette::from_session(session);
    if palette.bg_surface != Color::Reset {
        let fill_style = Style::default().bg(palette.bg_surface).fg(palette.fg);
        for y in area.y..area.y.saturating_add(area.height) {
            for x in area.x..area.x.saturating_add(area.width) {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.set_style(fill_style);
                }
            }
        }
    }

    let store = session.render_store();
    let mut deferred_modals = Vec::new();
    let mut deferred_sheets = Vec::new();
    let mut deferred_covers = Vec::new();
    let mut height_cache: HeightCache = HashMap::new();

    if let Some(root_id) = store.root_id() {
        let likely_overflows = area.width > 2
            && store
                .node(root_id)
                .is_some_and(|n| n.children.len() > usize::from(area.height));
        let (content_w, content_height) = if likely_overflows {
            let narrow_w = area.width - 1;
            let narrow_h =
                measure_node_height(store, root_id, narrow_w, session, &mut height_cache, 0).max(1);
            if narrow_h > u32::from(area.height) {
                (narrow_w, narrow_h)
            } else {
                let full_h =
                    measure_node_height(store, root_id, area.width, session, &mut height_cache, 0)
                        .max(1);
                (area.width, full_h)
            }
        } else {
            let initial_h =
                measure_node_height(store, root_id, area.width, session, &mut height_cache, 0)
                    .max(1);
            if initial_h > u32::from(area.height) && area.width > 2 {
                let narrow_w = area.width - 1;
                let narrow_h =
                    measure_node_height(store, root_id, narrow_w, session, &mut height_cache, 0)
                        .max(1);
                (narrow_w, narrow_h)
            } else {
                (area.width, initial_h)
            }
        };
        ctx.content_height = content_height;
        ctx.max_scroll = content_height.saturating_sub(u32::from(area.height));
        ctx.scroll_offset = session.scroll_offset.min(ctx.max_scroll);

        if content_height <= u32::from(area.height) && ctx.scroll_offset == 0 {
            let mut pass = RenderPass {
                store,
                session,
                palette,
                ctx,
                deferred_modals: &mut deferred_modals,
                deferred_sheets: &mut deferred_sheets,
                deferred_covers: &mut deferred_covers,
                height_cache: &mut height_cache,
            };
            pass.render_node(root_id, area, buf, 0);
        } else {
            // Direct O(visible_rows) viewport-windowed rendering — ZERO full-document offscreen
            // Buffer allocation and ZERO 512-row canvas cap!
            let win = ViewportWindow {
                screen_y: area.y,
                screen_h: area.height,
                view_top: ctx.scroll_offset,
            };
            {
                let mut pass = RenderPass {
                    store,
                    session,
                    palette,
                    ctx,
                    deferred_modals: &mut deferred_modals,
                    deferred_sheets: &mut deferred_sheets,
                    deferred_covers: &mut deferred_covers,
                    height_cache: &mut height_cache,
                };
                pass.render_node_windowed(
                    root_id,
                    area.x,
                    0,
                    content_w,
                    content_height.max(u32::from(area.height)),
                    win,
                    buf,
                    0,
                );
            }

            // Draw subtle scrollbar indicator on right edge when document overflows viewport.
            if ctx.max_scroll > 0 && area.width > 2 {
                render_scrollbar_indicator(
                    buf,
                    area,
                    ctx.scroll_offset,
                    ctx.max_scroll,
                    content_height,
                    palette,
                );
            }
        }
    } else {
        let empty = Paragraph::new(Line::from(Span::styled(
            "No VML document loaded.",
            palette.muted_style(),
        )))
        .alignment(Alignment::Center);
        let y = area.y + area.height / 2;
        empty.render(Rect::new(area.x, y, area.width, 1), buf);
    }

    // 1. Deferred <Sheet> presentations (bottom/floating sheet leaving parent header visible).
    for sheet_id in deferred_sheets {
        render_sheet_overlay(store, sheet_id, area, buf, session, palette, ctx);
    }
    if let Some(ref sheet_subtree) = session.active_sheet {
        render_subtree_presentation(sheet_subtree, false, area, buf, session, palette, ctx);
    }

    // 2. Deferred <FullScreenCover> presentations (full-bleed cover clearing entire viewport).
    for cover_id in deferred_covers {
        render_fullscreen_cover_overlay(store, cover_id, area, buf, session, palette, ctx);
    }
    if let Some(ref cover_subtree) = session.active_fullscreen_cover {
        render_subtree_presentation(cover_subtree, true, area, buf, session, palette, ctx);
    }

    // 3. Deferred <Modal> / <Popup> overlays (centered on top of viewport).
    for modal_id in deferred_modals {
        render_modal_overlay(store, modal_id, area, buf, session, palette, ctx);
    }

    // 4. VML §5 4-tier Lifecycle Overlay / Replacement (LiveHead -> PersistedHead -> AppBundled -> BuiltIn).
    if let Some((ref tpl, tier)) = session.active_lifecycle {
        if tpl.presentation == FyreLifecyclePresentation::Replace {
            Clear.render(area, buf);
            render_lifecycle_overlay(tpl, tier, area, buf, session, palette, ctx);
        } else {
            render_lifecycle_overlay(tpl, tier, area, buf, session, palette, ctx);
        }
    }

    // 5. Native Modal Dialog overlay (Alert / Confirm / Prompt).
    if let Some(ref dialog) = session.active_dialog {
        render_dialog_overlay(dialog, area, buf, session, palette, ctx);
    }

    // 5b. Interactive TUI File Picker modal (`fyre.filePicker`) — highest app modal z-order.
    if let Some(picker_modal) = session.capabilities.active_file_picker_modal()
        && picker_modal.open
    {
        ctx.suppress_background_interactions();
        picker_modal.render(area, buf, palette.unicode);
    }

    // 6. Sync live rendered geometry, renderedText, scroll metrics, and viewport into Zig GeometrySnapshot.
    sync_geometry_snapshot(session, store, area, ctx);

    // 7. DevTools TUI NodeHighlightOverlay (renders above everything when inspecting a node).
    if let Some(target_id) = session.highlighted_node {
        let rect = ctx.node_rect(target_id).or_else(|| {
            session.geometry.layout_box(target_id).map(|r| {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                Rect::new(
                    r.x.max(0.0) as u16,
                    r.y.max(0.0) as u16,
                    r.width.max(1.0) as u16,
                    r.height.max(1.0) as u16,
                )
            })
        });
        if let Some(target_rect) = rect {
            render_node_highlight_overlay(store, target_id, target_rect, area, buf, palette);
        }
    }
}

fn translate_strip_rect(
    rect: Rect,
    screen_x: u16,
    widget_virt_y: u32,
    win: ViewportWindow,
) -> Option<Rect> {
    let r_top = widget_virt_y.saturating_add(u32::from(rect.y));
    let r_bottom = r_top.saturating_add(u32::from(rect.height));
    if r_bottom <= win.view_top || r_top >= win.view_bottom() {
        return None;
    }
    let clipped_top = r_top.max(win.view_top);
    let clipped_bottom = r_bottom.min(win.view_bottom());
    let dy = u16::try_from(clipped_top - win.view_top).ok()?;
    let h = u16::try_from(clipped_bottom.saturating_sub(clipped_top)).ok()?;
    let screen_rect = Rect::new(
        screen_x.saturating_add(rect.x),
        win.screen_y.saturating_add(dy),
        rect.width,
        h,
    );
    (screen_rect.width > 0 && screen_rect.height > 0).then_some(screen_rect)
}

fn sync_geometry_snapshot(
    session: &FyreTabSession,
    store: &FyreStore,
    area: Rect,
    ctx: &RenderContext,
) {
    session.geometry.reset();
    session.geometry.update_viewport(FyreViewportMetrics {
        width: f64::from(area.width),
        height: f64::from(area.height),
        scale_factor: 1.0,
        refresh_rate_hz: 60.0,
    });
    let root_id = store.root_id();
    for (z_idx, &(rect, nid)) in ctx.node_rects.iter().enumerate() {
        let frame = FyreRect {
            x: f64::from(rect.x),
            y: f64::from(rect.y),
            width: f64::from(rect.width),
            height: f64::from(rect.height),
        };
        let (is_scrollable, text_owned) = if let Some(node) = store.node(nid) {
            let scrollable = Some(nid) == root_id
                || matches!(node.tag.as_str(), "ScrollView" | "List" | "LazyVStack" | "Table");
            // O(1) amortized direct text summary (kills O(N²) recursive text_content scans).
            let chosen = store.direct_text_summary(nid);
            (scrollable, chosen)
        } else {
            (false, None)
        };
        let scroll = is_scrollable.then_some(FyreScrollMetrics {
            offset_x: 0.0,
            offset_y: f64::from(ctx.scroll_offset),
            content_width: f64::from(area.width),
            content_height: f64::from(ctx.content_height.max(u32::from(area.height))),
            viewport_width: f64::from(area.width),
            viewport_height: f64::from(area.height),
        });
        let z_order = i64::try_from(z_idx).unwrap_or(i64::MAX);
        session
            .geometry
            .update_node(nid, frame, true, z_order, scroll, text_owned.as_deref());
    }
}

struct RenderPass<'a> {
    store: &'a FyreStore,
    session: &'a FyreTabSession,
    palette: ThemePalette,
    ctx: &'a mut RenderContext,
    deferred_modals: &'a mut Vec<FyreNodeId>,
    deferred_sheets: &'a mut Vec<FyreNodeId>,
    deferred_covers: &'a mut Vec<FyreNodeId>,
    height_cache: &'a mut HeightCache,
}

impl RenderPass<'_> {
    fn measure_cached(&mut self, node_id: FyreNodeId, width: u16, depth: usize) -> u32 {
        measure_node_height(
            self.store,
            node_id,
            width,
            self.session,
            self.height_cache,
            depth,
        )
    }

    fn is_focused(&self, node: &StoredNode) -> bool {
        self.session.focused_node == Some(node.id)
            || node
                .interaction_states
                .contains(FyreInteractionStates::FOCUS)
    }

    fn is_hovered(&self, node: &StoredNode) -> bool {
        self.session.hovered_node == Some(node.id)
            || node
                .interaction_states
                .contains(FyreInteractionStates::HOVER)
    }

    fn register_interactive(&mut self, node_id: FyreNodeId, rect: Rect) {
        if self
            .store
            .node(node_id)
            .is_some_and(|n| n.is_disabled() || n.is_aria_hidden())
        {
            return;
        }
        self.ctx.push_focus_unique(node_id);
        if rect.width > 0 && rect.height > 0 {
            self.ctx.hit_rects.push((rect, node_id));
        }
    }

    fn capture_aria_for_node(&mut self, node: &StoredNode) {
        let aria = node.aria_attributes();
        if aria.role.is_some()
            || aria.label.is_some()
            || aria.hidden
            || aria.disabled
            || aria.live.is_some()
            || aria.checked.is_some()
            || aria.expanded.is_some()
            || aria.selected.is_some()
            || aria.value_now.is_some()
            || aria.value_text.is_some()
        {
            if matches!(aria.live.as_deref(), Some("polite" | "assertive")) {
                let announcement = aria
                    .label
                    .clone()
                    .unwrap_or_else(|| self.store.text_content(node.id).trim().to_owned());
                let clean = sanitize_terminal_text(&announcement);
                if !clean.is_empty() && !self.ctx.aria_live_announcements.contains(&clean) {
                    self.ctx.aria_live_announcements.push(clean);
                }
            }
            self.ctx.aria_nodes.push((node.id, aria));
        }
    }

    fn queue_overlay_if_open(&mut self, node: &StoredNode) -> bool {
        if !matches!(
            node.tag.as_str(),
            "Modal" | "Popup" | "Sheet" | "FullScreenCover"
        ) {
            return false;
        }
        let open = node
            .attr("open")
            .map(vml_parser::parse_bool_attr)
            .unwrap_or(true);
        if open {
            match node.tag.as_str() {
                "Modal" | "Popup" => self.deferred_modals.push(node.id),
                "Sheet" => self.deferred_sheets.push(node.id),
                "FullScreenCover" => self.deferred_covers.push(node.id),
                _ => {}
            }
        }
        true
    }

    /// Viewport-windowed vertical render entry point — renders ONLY rows intersecting
    /// `[win.view_top, win.view_bottom())` directly into `buf` with zero full-document clone.
    #[allow(clippy::too_many_arguments)]
    fn render_node_windowed(
        &mut self,
        node_id: FyreNodeId,
        x: u16,
        virt_y: u32,
        width: u16,
        height: u32,
        win: ViewportWindow,
        buf: &mut Buffer,
        depth: usize,
    ) {
        if depth > MAX_RENDER_DEPTH || width == 0 || height == 0 {
            return;
        }
        let Some(node) = self.store.node(node_id).cloned() else {
            return;
        };
        if node.kind == FyreNodeKind::Element && self.queue_overlay_if_open(&node) {
            return;
        }
        let virt_bottom = virt_y.saturating_add(height);
        if virt_bottom <= win.view_top || virt_y >= win.view_bottom() {
            return;
        }

        match node.kind {
            FyreNodeKind::Fragment => {
                self.render_vstack_windowed(
                    &node,
                    x,
                    virt_y,
                    width,
                    height,
                    &RatatuiResolvedStyle::default(),
                    false,
                    win,
                    buf,
                    depth,
                );
                return;
            }
            FyreNodeKind::Element => {
                let is_windowed_vertical = matches!(
                    node.tag.as_str(),
                    "vml"
                        | "body"
                        | "VStack"
                        | "Column"
                        | "LazyVStack"
                        | "ScrollView"
                        | "Block"
                        | "Card"
                        | "Panel"
                        | "RadioGroup"
                );
                if is_windowed_vertical {
                    if let Some(vis_rect) = win.clip_vertical(x, width, virt_y, height) {
                        self.ctx.node_rects.push((vis_rect, node.id));
                    }
                    self.capture_aria_for_node(&node);
                    let style = self
                        .session
                        .modifier_registry
                        .resolve_node_style(&node, &mut self.ctx.diagnostics);
                    let default_bordered = matches!(node.tag.as_str(), "Block" | "Card" | "Panel");
                    self.render_vstack_windowed(
                        &node,
                        x,
                        virt_y,
                        width,
                        height,
                        &style,
                        default_bordered,
                        win,
                        buf,
                        depth,
                    );
                    return;
                }
                if node.tag == "List" {
                    if let Some(vis_rect) = win.clip_vertical(x, width, virt_y, height) {
                        self.ctx.node_rects.push((vis_rect, node.id));
                    }
                    self.capture_aria_for_node(&node);
                    let style = self
                        .session
                        .modifier_registry
                        .resolve_node_style(&node, &mut self.ctx.diagnostics);
                    self.render_list_windowed(&node, x, virt_y, width, height, &style, win, buf);
                    return;
                }
                if node.tag == "Table" {
                    if let Some(vis_rect) = win.clip_vertical(x, width, virt_y, height) {
                        self.ctx.node_rects.push((vis_rect, node.id));
                    }
                    self.capture_aria_for_node(&node);
                    let style = self
                        .session
                        .modifier_registry
                        .resolve_node_style(&node, &mut self.ctx.diagnostics);
                    self.render_table_windowed(&node, x, virt_y, width, height, &style, win, buf);
                    return;
                }
            }
            FyreNodeKind::Text => {}
        }

        // Leaf or horizontal/grid widget:
        // Fast path — widget lies completely inside viewport -> render directly into `buf`!
        if virt_y >= win.view_top && virt_bottom <= win.view_bottom() {
            if let (Ok(dy), Ok(h_u16)) =
                (u16::try_from(virt_y - win.view_top), u16::try_from(height))
            {
                let screen_rect = Rect::new(x, win.screen_y.saturating_add(dy), width, h_u16);
                self.render_node(node_id, screen_rect, buf, depth);
            }
            return;
        }

        // Single-widget partial-edge clip strip (only for a widget straddling top/bottom viewport edge).
        let strip_h = u16::try_from(
            height
                .min(u32::from(win.screen_h).saturating_mul(2).max(64))
                .min(512),
        )
        .unwrap_or(64)
        .max(1);
        let strip_rect = Rect::new(0, 0, width, strip_h);
        let mut strip_buf = Buffer::empty(strip_rect);
        if self.palette.bg_surface != Color::Reset {
            let bg_style = Style::default()
                .bg(self.palette.bg_surface)
                .fg(self.palette.fg);
            for sy in 0..strip_rect.height {
                for sx in 0..strip_rect.width {
                    if let Some(cell) = strip_buf.cell_mut((sx, sy)) {
                        cell.set_style(bg_style);
                    }
                }
            }
        }

        let mut local_ctx = RenderContext {
            tick: self.ctx.tick,
            ..RenderContext::default()
        };
        {
            let mut sub_pass = RenderPass {
                store: self.store,
                session: self.session,
                palette: self.palette,
                ctx: &mut local_ctx,
                deferred_modals: self.deferred_modals,
                deferred_sheets: self.deferred_sheets,
                deferred_covers: self.deferred_covers,
                height_cache: self.height_cache,
            };
            sub_pass.render_node(node_id, strip_rect, &mut strip_buf, depth);
        }

        for sy in 0..strip_rect.height {
            let row_virt_y = virt_y.saturating_add(u32::from(sy));
            if let Some(dst_y) = win.screen_row(row_virt_y) {
                for sx in 0..width {
                    if let (Some(src), Some(dst)) = (
                        strip_buf.cell((sx, sy)),
                        buf.cell_mut((x.saturating_add(sx), dst_y)),
                    ) {
                        *dst = src.clone();
                    }
                }
            }
        }

        for nid in local_ctx.focus_order {
            self.ctx.push_focus_unique(nid);
        }
        self.ctx.diagnostics.extend(local_ctx.diagnostics);
        self.ctx.aria_nodes.extend(local_ctx.aria_nodes);
        for ann in local_ctx.aria_live_announcements {
            if !self.ctx.aria_live_announcements.contains(&ann) {
                self.ctx.aria_live_announcements.push(ann);
            }
        }
        for (r, id) in local_ctx.hit_rects {
            if let Some(sr) = translate_strip_rect(r, x, virt_y, win) {
                self.ctx.hit_rects.push((sr, id));
            }
        }
        for (r, id, delta) in local_ctx.stepper_hits {
            if let Some(sr) = translate_strip_rect(r, x, virt_y, win) {
                self.ctx.stepper_hits.push((sr, id, delta));
            }
        }
        for (r, id) in local_ctx.node_rects {
            if let Some(sr) = translate_strip_rect(r, x, virt_y, win) {
                self.ctx.node_rects.push((sr, id));
            }
        }
    }

    /// Paints ONLY the visible rows of a container's background/borders/title directly into `buf`,
    /// returning `(inner_x, inner_virt_y, inner_w, inner_h)`.
    #[allow(clippy::too_many_arguments)]
    fn apply_windowed_container_chrome(
        &self,
        node: &StoredNode,
        x: u16,
        virt_y: u32,
        width: u16,
        height: u32,
        style: &RatatuiResolvedStyle,
        default_bordered: bool,
        win: ViewportWindow,
        buf: &mut Buffer,
    ) -> (u16, u32, u16, u32) {
        let focused = self.is_focused(node);
        let border_spec = style.border.unwrap_or(if default_bordered {
            RatatuiBorderSpec::Rounded
        } else {
            RatatuiBorderSpec::None
        });
        let has_border = border_spec != RatatuiBorderSpec::None;

        let base_style = style.to_ratatui_style(focused, self.palette.depth);
        if base_style.bg.is_some()
            && let Some(vis) = win.clip_vertical(x, width, virt_y, height)
        {
            for sy in vis.y..vis.y.saturating_add(vis.height) {
                for sx in vis.x..vis.x.saturating_add(vis.width) {
                    if let Some(cell) = buf.cell_mut((sx, sy)) {
                        cell.set_style(base_style);
                    }
                }
            }
        }

        if has_border && width >= 2 && height >= 2 {
            let mut border_style = style.to_border_style(focused, self.palette.depth);
            if border_style.fg.is_none() && self.palette.border != Color::Reset {
                border_style = border_style.fg(if focused {
                    self.palette.accent
                } else {
                    self.palette.border
                });
            }
            let bset = if !self.palette.unicode {
                ASCII_BORDER
            } else {
                match border_spec {
                    RatatuiBorderSpec::Rounded => border::ROUNDED,
                    RatatuiBorderSpec::Double => border::DOUBLE,
                    RatatuiBorderSpec::Thick => border::THICK,
                    RatatuiBorderSpec::Quadrant => border::QUADRANT_OUTSIDE,
                    RatatuiBorderSpec::QuadrantInside => border::QUADRANT_INSIDE,
                    RatatuiBorderSpec::Plain | RatatuiBorderSpec::None => border::PLAIN,
                }
            };
            let right_x = x.saturating_add(width - 1);
            let top_vy = virt_y;
            let bot_vy = virt_y.saturating_add(height - 1);

            // Top border row (only if visible)
            if let Some(sy) = win.screen_row(top_vy) {
                if let Some(c) = buf.cell_mut((x, sy)) {
                    c.set_symbol(bset.top_left).set_style(border_style);
                }
                for sx in x.saturating_add(1)..right_x {
                    if let Some(c) = buf.cell_mut((sx, sy)) {
                        c.set_symbol(bset.horizontal_top).set_style(border_style);
                    }
                }
                if let Some(c) = buf.cell_mut((right_x, sy)) {
                    c.set_symbol(bset.top_right).set_style(border_style);
                }
                if let Some(ref raw_title) = style.title {
                    let safe_title = sanitize_terminal_text(raw_title);
                    let title_text = format!(" {safe_title} ");
                    let title_fg = if focused {
                        self.palette.accent
                    } else {
                        style
                            .border_fg
                            .map(|c| adapt_color(c, self.palette.depth))
                            .unwrap_or(self.palette.accent)
                    };
                    let mut title_style = Style::default().add_modifier(Modifier::BOLD);
                    if title_fg != Color::Reset {
                        title_style = title_style.fg(title_fg);
                    }
                    let max_tw = width.saturating_sub(2);
                    let tw = display_width(&title_text).min(max_tw);
                    let tx = match style.title_alignment.unwrap_or(Alignment::Left) {
                        Alignment::Center => x.saturating_add(1).saturating_add(max_tw.saturating_sub(tw) / 2),
                        Alignment::Right => x.saturating_add(1).saturating_add(max_tw.saturating_sub(tw)),
                        Alignment::Left => x.saturating_add(1),
                    };
                    if tw > 0 {
                        Paragraph::new(Line::from(Span::styled(title_text, title_style)))
                            .render(Rect::new(tx, sy, tw, 1), buf);
                    }
                }
            }

            // Side vertical borders ONLY for visible interior rows
            let side_top = top_vy.saturating_add(1).max(win.view_top);
            let side_bot = bot_vy.min(win.view_bottom());
            for vy in side_top..side_bot {
                if let Some(sy) = win.screen_row(vy) {
                    if let Some(c) = buf.cell_mut((x, sy)) {
                        c.set_symbol(bset.vertical_left).set_style(border_style);
                    }
                    if let Some(c) = buf.cell_mut((right_x, sy)) {
                        c.set_symbol(bset.vertical_right).set_style(border_style);
                    }
                }
            }

            // Bottom border row (only if visible)
            if let Some(sy) = win.screen_row(bot_vy) {
                if let Some(c) = buf.cell_mut((x, sy)) {
                    c.set_symbol(bset.bottom_left).set_style(border_style);
                }
                for sx in x.saturating_add(1)..right_x {
                    if let Some(c) = buf.cell_mut((sx, sy)) {
                        c.set_symbol(bset.horizontal_bottom).set_style(border_style);
                    }
                }
                if let Some(c) = buf.cell_mut((right_x, sy)) {
                    c.set_symbol(bset.bottom_right).set_style(border_style);
                }
            }
        }

        let border_h: u16 = if has_border { 2 } else { 0 };
        let border_v: u32 = if has_border { 2 } else { 0 };
        let pad = style.padding.unwrap_or(if has_border && default_bordered {
            RatatuiPadding::symmetric(1, 0)
        } else {
            RatatuiPadding::default()
        });
        let inner_x = x
            .saturating_add(if has_border { 1 } else { 0 })
            .saturating_add(pad.left);
        let inner_w = width
            .saturating_sub(border_h)
            .saturating_sub(pad.horizontal_total());
        let inner_y = virt_y
            .saturating_add(if has_border { 1 } else { 0 })
            .saturating_add(u32::from(pad.top));
        let inner_h = height
            .saturating_sub(border_v)
            .saturating_sub(u32::from(pad.vertical_total()));
        (inner_x, inner_y, inner_w, inner_h)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_vstack_windowed(
        &mut self,
        node: &StoredNode,
        x: u16,
        virt_y: u32,
        width: u16,
        height: u32,
        style: &RatatuiResolvedStyle,
        default_bordered: bool,
        win: ViewportWindow,
        buf: &mut Buffer,
        depth: usize,
    ) {
        let (inner_x, inner_y, inner_w, inner_h) = self.apply_windowed_container_chrome(
            node,
            x,
            virt_y,
            width,
            height,
            style,
            default_bordered,
            win,
            buf,
        );
        let children = self.layout_children(node);
        if children.is_empty() || inner_w == 0 || inner_h == 0 {
            return;
        }
        let gap = u32::from(style.gap.unwrap_or(0));

        // O(visible_rows) direct index jump for `<LazyVStack>` when uniform `itemHeight` is set
        // (or when all items are uniform height — skips 9,970+ offscreen rows in O(1)!).
        if node.tag == "LazyVStack" {
            let uniform_h = node
                .attr("itemHeight")
                .or_else(|| node.attr("item-height"))
                .and_then(|s| s.trim().parse::<u32>().ok())
                .filter(|&h| h > 0);
            if let Some(item_h) = uniform_h {
                let stride = item_h.saturating_add(gap).max(1);
                let start_idx = if win.view_top > inner_y {
                    usize::try_from((win.view_top - inner_y) / stride).unwrap_or(children.len())
                } else {
                    0
                };
                for (idx, &cid) in children.iter().enumerate().skip(start_idx) {
                    let cy = inner_y.saturating_add((idx as u32).saturating_mul(stride));
                    if cy >= win.view_bottom() {
                        break;
                    }
                    self.render_node_windowed(cid, inner_x, cy, inner_w, item_h, win, buf, depth + 1);
                }
                return;
            }
        }

        let mut cur_y = inner_y;
        let mut visible_seen = 0u32;
        for &cid in &children {
            let is_overlay_tag = match self.store.node(cid) {
                None => continue,
                Some(c) => {
                    c.kind == FyreNodeKind::Element
                        && matches!(
                            c.tag.as_str(),
                            "Modal" | "Popup" | "Sheet" | "FullScreenCover"
                        )
                }
            };
            if is_overlay_tag {
                if let Some(c) = self.store.node(cid).cloned() {
                    let _ = self.queue_overlay_if_open(&c);
                }
                continue;
            }
            let h = self.measure_cached(cid, inner_w, depth + 1);
            if h == 0 {
                continue;
            }
            if visible_seen > 0 {
                cur_y = cur_y.saturating_add(gap);
            }
            visible_seen = visible_seen.saturating_add(1);
            let child_bottom = cur_y.saturating_add(h);
            if child_bottom > win.view_top && cur_y < win.view_bottom() {
                self.render_node_windowed(cid, inner_x, cur_y, inner_w, h, win, buf, depth + 1);
            } else if cur_y >= win.view_bottom() && node.tag == "LazyVStack" {
                // LazyVStack guarantees early exit once past the bottom of the viewport.
                break;
            }
            cur_y = child_bottom;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_list_windowed(
        &mut self,
        node: &StoredNode,
        x: u16,
        virt_y: u32,
        width: u16,
        height: u32,
        style: &RatatuiResolvedStyle,
        win: ViewportWindow,
        buf: &mut Buffer,
    ) {
        let (inner_x, inner_y, inner_w, inner_h) = self.apply_windowed_container_chrome(
            node, x, virt_y, width, height, style, true, win, buf,
        );
        if inner_w == 0 || inner_h == 0 {
            return;
        }
        let vis_top = inner_y.max(win.view_top);
        let vis_bot = inner_y.saturating_add(inner_h).min(win.view_bottom());
        if vis_top >= vis_bot {
            return;
        }
        let start_row = usize::try_from(vis_top - inner_y).unwrap_or(0);
        let max_rows = usize::try_from(vis_bot - vis_top).unwrap_or(0);
        if max_rows == 0 {
            return;
        }

        let selected_attr = node.attr("selected").unwrap_or("");
        let hi_sym = style
            .highlight_symbol
            .as_deref()
            .unwrap_or(if self.palette.unicode { "▸ " } else { "> " });
        let hi_sym_w = display_width(hi_sym);
        let hi_style = if let Some(fg) = style.highlight_fg {
            let mut s = Style::default()
                .fg(adapt_color(fg, self.palette.depth))
                .add_modifier(Modifier::BOLD);
            if let Some(bg) = style.highlight_bg {
                s = s.bg(adapt_color(bg, self.palette.depth));
            }
            s
        } else {
            self.palette.focus_style()
        };

        // Iterate element children, jumping cleanly over `start_row` and stopping after `max_rows`
        // (strictly O(visible_rows) allocations and style resolutions even for 10,000+ rows!).
        let mut elem_idx = 0usize;
        let mut rendered = 0usize;
        for &cid in &node.children {
            let Some(child_kind) = self.store.node(cid).map(|c| c.kind) else {
                continue;
            };
            if child_kind != FyreNodeKind::Element {
                continue;
            }
            if elem_idx < start_row {
                elem_idx += 1;
                continue;
            }
            if rendered >= max_rows {
                break;
            }
            let Some(child) = self.store.node(cid).cloned() else {
                elem_idx += 1;
                continue;
            };
            let row_vy = inner_y.saturating_add(u32::try_from(elem_idx).unwrap_or(u32::MAX));
            if let Some(sy) = win.screen_row(row_vy) {
                let row_rect = Rect::new(inner_x, sy, inner_w, 1);
                self.register_interactive(child.id, row_rect);
                let focused = self.is_focused(&child);
                let is_sel = focused
                    || child.attr("selected").is_some_and(vml_parser::parse_bool_attr)
                    || (!selected_attr.is_empty()
                        && (child.attr("value") == Some(selected_attr)
                            || child.id_attr() == Some(selected_attr)
                            || selected_attr == elem_idx.to_string()));
                let text = sanitize_terminal_text(self.store.text_content(child.id).trim());
                let line = if is_sel {
                    Line::from(vec![
                        Span::styled(hi_sym.to_owned(), hi_style),
                        Span::styled(text, hi_style),
                    ])
                } else {
                    let cstyle = self
                        .session
                        .modifier_registry
                        .resolve_node_style(&child, &mut self.ctx.diagnostics);
                    let mut item_style = cstyle.to_ratatui_style(false, self.palette.depth);
                    if item_style.fg.is_none() && self.palette.fg != Color::Reset {
                        item_style = item_style.fg(self.palette.fg);
                    }
                    let pad_prefix = " ".repeat(usize::from(hi_sym_w));
                    Line::from(Span::styled(format!("{pad_prefix}{text}"), item_style))
                };
                Paragraph::new(line).render(row_rect, buf);
            }
            elem_idx += 1;
            rendered += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_table_windowed(
        &mut self,
        node: &StoredNode,
        x: u16,
        virt_y: u32,
        width: u16,
        height: u32,
        style: &RatatuiResolvedStyle,
        win: ViewportWindow,
        buf: &mut Buffer,
    ) {
        let (inner_x, inner_y, inner_w, inner_h) = self.apply_windowed_container_chrome(
            node, x, virt_y, width, height, style, true, win, buf,
        );
        if inner_w == 0 || inner_h == 0 {
            return;
        }

        let selected_attr = node.attr("selected").unwrap_or("");
        let mut header_cells: Option<Vec<String>> = node
            .attr("headers")
            .map(|h| h.split(',').map(|s| sanitize_terminal_text(s.trim())).collect());
        if header_cells.is_none() {
            for &cid in &node.children {
                if let Some(rn) = self.store.node(cid)
                    && rn.kind == FyreNodeKind::Element
                    && rn.tag == "Row"
                    && rn.attr("header").is_some_and(vml_parser::parse_bool_attr)
                {
                    let cells: Vec<String> = rn
                        .children
                        .iter()
                        .filter_map(|&cell_id| self.store.node(cell_id))
                        .filter(|c| c.kind == FyreNodeKind::Element && c.tag == "Cell")
                        .map(|c| sanitize_terminal_text(self.store.text_content(c.id).trim()))
                        .collect();
                    header_cells = Some(cells);
                    break;
                }
            }
        }

        // Determine column count from header or first body row (O(1)).
        let col_count = header_cells
            .as_ref()
            .map(Vec::len)
            .or_else(|| {
                node.children.iter().find_map(|&cid| {
                    let rn = self.store.node(cid)?;
                    if rn.kind == FyreNodeKind::Element
                        && rn.tag == "Row"
                        && !rn.attr("header").is_some_and(vml_parser::parse_bool_attr)
                    {
                        Some(
                            rn.children
                                .iter()
                                .filter(|&&cell_id| {
                                    self.store.node(cell_id).is_some_and(|c| {
                                        c.kind == FyreNodeKind::Element && c.tag == "Cell"
                                    })
                                })
                                .count(),
                        )
                    } else {
                        None
                    }
                })
            })
            .unwrap_or(1)
            .max(1);

        let widths: Vec<Constraint> = if let Some(w_attr) = node.attr("widths") {
            w_attr
                .split(',')
                .map(|part| {
                    crate::style::parse_size(part)
                        .map_or(Constraint::Fill(1), RatatuiSize::to_constraint)
                })
                .collect()
        } else {
            vec![Constraint::Fill(1); col_count]
        };

        let hi_sym = style
            .highlight_symbol
            .as_deref()
            .unwrap_or(if self.palette.unicode { "▸ " } else { "> " });
        let hi_w = display_width(hi_sym).min(inner_w);
        let col_area_w = inner_w.saturating_sub(hi_w);
        let col_rects = Layout::default()
            .direction(Direction::Horizontal)
            .spacing(1)
            .constraints(widths)
            .split(Rect::new(inner_x.saturating_add(hi_w), 0, col_area_w, 1));

        // Render header row if visible in viewport.
        let header_h: u32 = if let Some(ref hdrs) = header_cells {
            if let Some(sy) = win.screen_row(inner_y) {
                let hdr_style = Style::default()
                    .fg(self.palette.accent)
                    .add_modifier(Modifier::BOLD);
                for (c_idx, h_txt) in hdrs.iter().enumerate() {
                    if let Some(&cr) = col_rects.get(c_idx) {
                        Paragraph::new(Line::from(Span::styled(h_txt.clone(), hdr_style)))
                            .render(Rect::new(cr.x, sy, cr.width, 1), buf);
                    }
                }
            }
            2
        } else {
            0
        };

        // Window body rows strictly to visible viewport rows (O(visible_rows)).
        let body_top = inner_y.saturating_add(header_h);
        let vis_top = body_top.max(win.view_top);
        let vis_bot = inner_y.saturating_add(inner_h).min(win.view_bottom());
        if vis_top >= vis_bot {
            return;
        }
        let start_row = usize::try_from(vis_top - body_top).unwrap_or(0);
        let max_rows = usize::try_from(vis_bot - vis_top).unwrap_or(0);
        if max_rows == 0 {
            return;
        }

        let mut body_idx = 0usize;
        let mut rendered = 0usize;
        for &cid in &node.children {
            let Some((is_body_row, is_hdr)) = self.store.node(cid).map(|rn| {
                (
                    rn.kind == FyreNodeKind::Element && rn.tag == "Row",
                    rn.attr("header").is_some_and(vml_parser::parse_bool_attr),
                )
            }) else {
                continue;
            };
            if !is_body_row || is_hdr {
                continue;
            }
            if body_idx < start_row {
                body_idx += 1;
                continue;
            }
            if rendered >= max_rows {
                break;
            }
            let Some(row_node) = self.store.node(cid).cloned() else {
                body_idx += 1;
                continue;
            };
            let row_vy = body_top.saturating_add(u32::try_from(body_idx).unwrap_or(u32::MAX));
            if let Some(sy) = win.screen_row(row_vy) {
                let row_rect = Rect::new(inner_x, sy, inner_w, 1);
                self.register_interactive(row_node.id, row_rect);
                let is_sel = self.is_focused(&row_node)
                    || row_node.attr("selected").is_some_and(vml_parser::parse_bool_attr)
                    || (!selected_attr.is_empty()
                        && (row_node.attr("value") == Some(selected_attr)
                            || row_node.id_attr() == Some(selected_attr)
                            || selected_attr == body_idx.to_string()));
                let cell_style = if is_sel {
                    self.palette.focus_style()
                } else {
                    self.palette.text_style()
                };
                if is_sel && hi_w > 0 {
                    Paragraph::new(Line::from(Span::styled(hi_sym.to_owned(), cell_style)))
                        .render(Rect::new(inner_x, sy, hi_w, 1), buf);
                }
                let mut c_idx = 0usize;
                for &cell_id in &row_node.children {
                    if let Some(cell_node) = self.store.node(cell_id)
                        && cell_node.kind == FyreNodeKind::Element
                        && cell_node.tag == "Cell"
                    {
                        if let Some(&cr) = col_rects.get(c_idx) {
                            let txt = sanitize_terminal_text(
                                self.store.text_content(cell_node.id).trim(),
                            );
                            Paragraph::new(Line::from(Span::styled(txt, cell_style)))
                                .render(Rect::new(cr.x, sy, cr.width, 1), buf);
                        }
                        c_idx += 1;
                    }
                }
            }
            body_idx += 1;
            rendered += 1;
        }
    }

    fn render_node(&mut self, node_id: FyreNodeId, area: Rect, buf: &mut Buffer, depth: usize) {
        if depth > MAX_RENDER_DEPTH || area.width == 0 || area.height == 0 {
            return;
        }
        let Some(node) = self.store.node(node_id).cloned() else {
            return;
        };

        match node.kind {
            FyreNodeKind::Text => {
                let text = sanitize_terminal_multiline(node.text.trim());
                if !text.is_empty() {
                    Paragraph::new(text)
                        .style(self.palette.text_style())
                        .wrap(Wrap { trim: false })
                        .render(area, buf);
                }
                return;
            }
            FyreNodeKind::Fragment => {
                self.render_vstack(&node, area, buf, &RatatuiResolvedStyle::default(), depth);
                return;
            }
            FyreNodeKind::Element => {}
        }

        self.ctx.node_rects.push((area, node.id));
        self.capture_aria_for_node(&node);

        let style = self
            .session
            .modifier_registry
            .resolve_node_style(&node, &mut self.ctx.diagnostics);

        match node.tag.as_str() {
            // Layouts & containers
            "vml" | "body" | "VStack" | "Column" | "LazyVStack" => {
                self.render_vstack(&node, area, buf, &style, depth);
            }
            "HStack" | "Row" => {
                self.render_hstack(&node, area, buf, &style, depth);
            }
            "ZStack" | "Overlay" => {
                self.render_zstack(&node, area, buf, &style, depth);
            }
            "Grid" => {
                self.render_grid(&node, area, buf, &style, depth);
            }
            "Spacer" => {}
            "Divider" | "Rule" => {
                self.render_divider(&node, area, buf, &style);
            }
            "ScrollView" => {
                self.render_vstack(&node, area, buf, &style, depth);
            }
            "Center" => {
                self.render_center(&node, area, buf, &style, depth);
            }
            "Block" | "Card" | "Panel" => {
                self.render_block_container(&node, area, buf, &style, depth);
            }

            // Typography & Media
            "Text" | "Paragraph" | "Heading" | "Label" | "Line" | "Span" => {
                self.render_text_widget(&node, area, buf, &style);
            }
            "Markdown" => {
                self.render_markdown(&node, area, buf, &style);
            }
            "Badge" | "Tag" => {
                self.render_badge(&node, area, buf, &style);
            }
            "StatusBadge" => {
                self.render_status_badge(&node, area, buf, &style);
            }
            "Code" => {
                self.render_code(&node, area, buf, &style);
            }
            "AsyncImage" => {
                self.render_async_image(&node, area, buf, &style);
            }
            "Image" => {
                self.render_icon_image(&node, area, buf, &style);
            }

            // Interactive controls
            "Button" => {
                self.render_button(&node, area, buf, &style);
            }
            "TextInput" | "Input" | "TextField" | "SearchBar" => {
                self.render_text_input(&node, area, buf, &style);
            }
            "TextArea" => {
                self.render_text_area(&node, area, buf, &style);
            }
            "Select" => {
                self.render_select(&node, area, buf, &style);
            }
            "Checkbox" | "Toggle" | "Switch" => {
                self.render_checkbox_toggle(&node, area, buf, &style);
            }
            "RadioGroup" => {
                self.render_vstack(&node, area, buf, &style, depth);
            }
            "RadioItem" => {
                self.render_radio_item(&node, area, buf, &style);
            }
            "Slider" => {
                self.render_slider(&node, area, buf, &style);
            }
            "Stepper" => {
                self.render_stepper(&node, area, buf, &style);
            }
            "Tabs" => {
                self.render_tabs(&node, area, buf, &style);
            }
            "Tab" => {
                self.render_single_tab(&node, area, buf, &style);
            }
            "Link" => {
                self.render_link(&node, area, buf, &style);
            }

            // Data visualization, indicators & motion
            "List" => {
                self.render_list(&node, area, buf, &style);
            }
            "ListItem" => {
                self.render_text_widget(&node, area, buf, &style);
            }
            "Table" => {
                self.render_table(&node, area, buf, &style);
            }
            "Gauge" => {
                self.render_gauge(&node, area, buf, &style);
            }
            "LineGauge" => {
                self.render_line_gauge(&node, area, buf, &style);
            }
            "ProgressBar" | "ProgressView" => {
                self.render_progress_bar(&node, area, buf, &style);
            }
            "Sparkline" => {
                self.render_sparkline(&node, area, buf, &style);
            }
            "BarChart" => {
                self.render_bar_chart(&node, area, buf, &style);
            }
            "Canvas" => {
                self.render_canvas(&node, area, buf, &style);
            }
            "Spinner" => {
                self.render_spinner(&node, area, buf, &style);
            }
            "PhaseAnimator" => {
                self.render_phase_animator(&node, area, buf, &style);
            }
            "AnimatedCounter" => {
                self.render_animated_counter(&node, area, buf, &style);
            }

            // Overlays & presentations
            "Modal" | "Popup" => {
                let open = node
                    .attr("open")
                    .map(vml_parser::parse_bool_attr)
                    .unwrap_or(true);
                if open {
                    self.deferred_modals.push(node.id);
                }
            }
            "Sheet" => {
                let open = node
                    .attr("open")
                    .map(vml_parser::parse_bool_attr)
                    .unwrap_or(true);
                if open {
                    self.deferred_sheets.push(node.id);
                }
            }
            "FullScreenCover" => {
                let open = node
                    .attr("open")
                    .map(vml_parser::parse_bool_attr)
                    .unwrap_or(true);
                if open {
                    self.deferred_covers.push(node.id);
                }
            }
            "Clear" => {
                Clear.render(area, buf);
            }
            "head" | "Cell" | "Bar" | "Option" | "CanvasLine" | "CanvasRect" | "CanvasCircle"
            | "CanvasWave" | "CanvasOrbit" => {}

            // Custom widget registry (panic + Result fault-isolated -> FYRE-VIEW-001) or unknown fallback
            other => {
                if self.session.element_registry.try_render_custom(
                    &node,
                    self.store,
                    area,
                    buf,
                    &style,
                    &mut self.ctx.diagnostics,
                ) {
                    return;
                }
                self.record_unknown_tag_diagnostic(&node, other);
                self.render_unknown_fallback(&node, other, area, buf);
            }
        }
    }

    fn apply_container_chrome(
        &self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
        default_bordered: bool,
    ) -> Rect {
        let focused = self.is_focused(node);
        let border_spec = style.border.unwrap_or(if default_bordered {
            RatatuiBorderSpec::Rounded
        } else {
            RatatuiBorderSpec::None
        });
        let has_border = border_spec != RatatuiBorderSpec::None;

        // Paint container background if explicitly requested.
        let base_style = style.to_ratatui_style(focused, self.palette.depth);
        if base_style.bg.is_some() {
            for y in area.y..area.y.saturating_add(area.height) {
                for x in area.x..area.x.saturating_add(area.width) {
                    if let Some(cell) = buf.cell_mut((x, y)) {
                        cell.set_style(base_style);
                    }
                }
            }
        }

        if has_border || style.title.is_some() || style.padding.is_some() {
            let mut block = Block::default().style(base_style);
            if has_border {
                block = block.borders(Borders::ALL);
                if !self.palette.unicode {
                    block = block.border_set(ASCII_BORDER);
                } else if let Some(bt) = border_spec.to_border_type() {
                    block = block.border_type(bt);
                }
                let mut border_style = style.to_border_style(focused, self.palette.depth);
                if border_style.fg.is_none() && self.palette.border != Color::Reset {
                    border_style = border_style.fg(if focused {
                        self.palette.accent
                    } else {
                        self.palette.border
                    });
                }
                block = block.border_style(border_style);
            }
            if let Some(ref raw_title) = style.title {
                let title = sanitize_terminal_text(raw_title);
                let title_fg = if focused {
                    self.palette.accent
                } else {
                    style
                        .border_fg
                        .map(|c| adapt_color(c, self.palette.depth))
                        .unwrap_or(self.palette.accent)
                };
                let mut title_style = Style::default().add_modifier(Modifier::BOLD);
                if title_fg != Color::Reset {
                    title_style = title_style.fg(title_fg);
                }
                let title_line = Line::from(Span::styled(format!(" {title} "), title_style));
                block = block.title(title_line);
                if let Some(align) = style.title_alignment {
                    block = block.title_alignment(align);
                }
            }
            if let Some(pad) = style.padding {
                block = block.padding(pad.to_ratatui());
            } else if has_border && default_bordered {
                block = block.padding(RatatuiPadding::symmetric(1, 0).to_ratatui());
            }
            let inner = block.inner(area);
            block.render(area, buf);
            inner
        } else {
            area
        }
    }

    fn render_block_container(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
        depth: usize,
    ) {
        let inner = self.apply_container_chrome(node, area, buf, style, true);
        let children = self.layout_children(node);
        let gap = style.gap.unwrap_or(0);
        self.layout_vertical_children(&children, inner, buf, gap, depth);
    }

    fn render_vstack(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
        depth: usize,
    ) {
        let inner = self.apply_container_chrome(node, area, buf, style, false);
        let children = self.layout_children(node);
        let gap = style.gap.unwrap_or(0);
        self.layout_vertical_children(&children, inner, buf, gap, depth);
    }

    fn layout_vertical_children(
        &mut self,
        children: &[FyreNodeId],
        inner: Rect,
        buf: &mut Buffer,
        gap: u16,
        depth: usize,
    ) {
        if children.is_empty() || inner.width == 0 || inner.height == 0 {
            return;
        }

        let mut constraints = Vec::with_capacity(children.len());
        for &cid in children {
            let Some(child) = self.store.node(cid) else {
                constraints.push(Constraint::Length(0));
                continue;
            };
            if child.kind == FyreNodeKind::Element && child.tag == "Spacer" {
                constraints.push(Constraint::Fill(1));
                continue;
            }
            if child.kind == FyreNodeKind::Element
                && matches!(child.tag.as_str(), "Modal" | "Popup" | "Sheet" | "FullScreenCover")
            {
                constraints.push(Constraint::Length(0));
                continue;
            }
            let mut dummy_diags = Vec::new();
            let cstyle = self
                .session
                .modifier_registry
                .resolve_node_style(child, &mut dummy_diags);
            if let Some(h) = cstyle.height {
                constraints.push(h.to_constraint());
            } else {
                let h = self.measure_cached(cid, inner.width, depth + 1);
                constraints.push(Constraint::Length(u16::try_from(h).unwrap_or(u16::MAX)));
            }
        }

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .spacing(gap)
            .constraints(constraints)
            .split(inner);

        for (&cid, &chunk) in children.iter().zip(chunks.iter()) {
            // Still visit zero-height Modal/Popup/Sheet/FullScreenCover nodes so they queue overlays!
            if chunk.height == 0 {
                if let Some(c) = self.store.node(cid).cloned() {
                    let _ = self.queue_overlay_if_open(&c);
                }
                continue;
            }
            self.render_node(cid, chunk, buf, depth + 1);
        }
    }

    fn render_hstack(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
        depth: usize,
    ) {
        let inner = self.apply_container_chrome(node, area, buf, style, false);
        let children = self.layout_children(node);
        if children.is_empty() || inner.width == 0 || inner.height == 0 {
            return;
        }
        let gap = style.gap.unwrap_or(1);
        let mut constraints = Vec::with_capacity(children.len());
        let has_inline_controls = children.iter().any(|&cid| {
            self.store.node(cid).is_some_and(|n| {
                matches!(
                    n.tag.as_str(),
                    "Button" | "Badge" | "Tag" | "StatusBadge" | "Image" | "Link" | "Spinner" | "Spacer"
                )
            })
        });

        for &cid in &children {
            let Some(child) = self.store.node(cid) else {
                constraints.push(Constraint::Length(0));
                continue;
            };
            if child.kind == FyreNodeKind::Element && child.tag == "Spacer" {
                constraints.push(Constraint::Fill(1));
                continue;
            }
            let mut dummy = Vec::new();
            let cstyle = self
                .session
                .modifier_registry
                .resolve_node_style(child, &mut dummy);
            if let Some(w) = cstyle.width {
                constraints.push(w.to_constraint());
            } else if has_inline_controls {
                let w = measure_inline_width(self.store, cid, &cstyle);
                if matches!(
                    child.tag.as_str(),
                    "Button"
                        | "Badge"
                        | "Tag"
                        | "StatusBadge"
                        | "Image"
                        | "Link"
                        | "Spinner"
                        | "Checkbox"
                        | "Toggle"
                        | "Switch"
                ) {
                    constraints.push(Constraint::Length(w));
                } else {
                    constraints.push(Constraint::Min(w.min(inner.width)));
                }
            } else {
                constraints.push(Constraint::Fill(1));
            }
        }

        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .spacing(gap)
            .constraints(constraints)
            .split(inner);

        for (&cid, &chunk) in children.iter().zip(chunks.iter()) {
            self.render_node(cid, chunk, buf, depth + 1);
        }
    }

    fn render_zstack(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
        depth: usize,
    ) {
        let inner = self.apply_container_chrome(node, area, buf, style, false);
        let children = self.layout_children(node);
        for cid in children {
            self.render_node(cid, inner, buf, depth + 1);
        }
    }

    fn render_grid(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
        depth: usize,
    ) {
        let inner = self.apply_container_chrome(node, area, buf, style, false);
        let children = self.layout_children(node);
        if children.is_empty() || inner.width == 0 || inner.height == 0 {
            return;
        }
        let gap = style.gap.unwrap_or(1);
        let col_constraints = parse_grid_columns(node.attr("columns"), inner.width);
        let num_cols = col_constraints.len().max(1);

        let rows: Vec<&[FyreNodeId]> = children.chunks(num_cols).collect();
        let col_widths = Layout::default()
            .direction(Direction::Horizontal)
            .spacing(gap)
            .constraints(col_constraints.clone())
            .split(Rect::new(0, 0, inner.width, 1));

        let mut row_constraints = Vec::with_capacity(rows.len());
        for row_items in &rows {
            let mut max_h = 1u32;
            for (idx, &cid) in row_items.iter().enumerate() {
                let cw = col_widths.get(idx).map_or(inner.width, |r| r.width);
                let h = self.measure_cached(cid, cw, depth + 1);
                max_h = max_h.max(h);
            }
            row_constraints.push(Constraint::Length(u16::try_from(max_h).unwrap_or(u16::MAX)));
        }

        let row_rects = Layout::default()
            .direction(Direction::Vertical)
            .spacing(gap)
            .constraints(row_constraints)
            .split(inner);

        for (row_items, &row_rect) in rows.iter().zip(row_rects.iter()) {
            let cell_rects = Layout::default()
                .direction(Direction::Horizontal)
                .spacing(gap)
                .constraints(col_constraints.clone())
                .split(row_rect);
            for (&cid, &cell_rect) in row_items.iter().zip(cell_rects.iter()) {
                self.render_node(cid, cell_rect, buf, depth + 1);
            }
        }
    }

    fn render_center(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
        depth: usize,
    ) {
        let inner = self.apply_container_chrome(node, area, buf, style, false);
        let children = self.layout_children(node);
        if children.is_empty() || inner.width == 0 || inner.height == 0 {
            return;
        }
        let cid = children[0];
        let child_h = u16::try_from(self.measure_cached(cid, inner.width, depth + 1))
            .unwrap_or(inner.height)
            .min(inner.height);
        let y = inner.y + inner.height.saturating_sub(child_h) / 2;
        let target = Rect::new(inner.x, y, inner.width, child_h);
        self.render_node(cid, target, buf, depth + 1);
    }

    fn render_divider(
        &self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let ch = if self.palette.unicode { '─' } else { '-' };
        let fg = style
            .fg
            .or(style.border_fg)
            .map(|c| adapt_color(c, self.palette.depth))
            .unwrap_or(self.palette.border);
        let mut line_style = Style::default();
        if fg != Color::Reset {
            line_style = line_style.fg(fg);
        }
        let raw_label = node
            .attr("label")
            .or_else(|| node.attr("title"))
            .map(str::to_owned)
            .unwrap_or_else(|| self.store.text_content(node.id).trim().to_owned());
        let label = sanitize_terminal_text(&raw_label);

        let width = usize::from(area.width);
        let label_w = usize::from(display_width(&label));
        let rendered = if label.is_empty() || width < label_w + 6 {
            std::iter::repeat_n(ch, width).collect::<String>()
        } else {
            let side = (width.saturating_sub(label_w + 2)) / 2;
            let right = width.saturating_sub(side + label_w + 2);
            format!(
                "{} {} {}",
                std::iter::repeat_n(ch, side).collect::<String>(),
                label,
                std::iter::repeat_n(ch, right).collect::<String>()
            )
        };
        Paragraph::new(Line::from(Span::styled(rendered, line_style)))
            .render(Rect::new(area.x, area.y, area.width, 1), buf);
    }

    fn render_text_widget(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let inner = self.apply_container_chrome(node, area, buf, style, false);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let focused = self.is_focused(node);
        let mut base = style.to_ratatui_style(focused, self.palette.depth);
        if base.fg.is_none() && self.palette.fg != Color::Reset {
            base = base.fg(self.palette.fg);
        }
        if node.tag == "Heading" {
            base = base.add_modifier(Modifier::BOLD);
            if style.fg.is_none() && self.palette.accent != Color::Reset {
                base = base.fg(self.palette.accent);
            }
        }

        let lines = self.build_rich_lines(node, base);
        let mut para = Paragraph::new(Text::from(lines)).style(base);
        if style.wrap.unwrap_or(true) {
            para = para.wrap(Wrap { trim: false });
        }
        if let Some(align) = style.align {
            para = para.alignment(align);
        }
        para.render(inner, buf);
    }

    fn build_rich_lines(&mut self, node: &StoredNode, parent_style: Style) -> Vec<Line<'static>> {
        // Lifecycle context attribute substitution (<Text context="errorMessage|statusCode|failedURL" />).
        if let Some(ctx_key) = node.attr("context") {
            let value = self
                .session
                .context_value(ctx_key)
                .unwrap_or_else(|| self.store.text_content(node.id));
            let formatted = sanitize_terminal_multiline(&apply_text_formatter(node, &value));
            return formatted
                .lines()
                .map(|l| Line::from(Span::styled(l.to_owned(), parent_style)))
                .collect();
        }

        // Direct text override (e.g. from atomic RenderOp::SetText on an element).
        if !node.text.is_empty() {
            let formatted = sanitize_terminal_multiline(&apply_text_formatter(node, &node.text));
            return formatted
                .lines()
                .map(|l| Line::from(Span::styled(l.to_owned(), parent_style)))
                .collect();
        }

        let has_rich_children = node.children.iter().any(|&cid| {
            self.store.node(cid).is_some_and(|c| {
                c.kind == FyreNodeKind::Element
                    && matches!(
                        c.tag.as_str(),
                        "Span" | "Line" | "Badge" | "Tag" | "Code" | "Text"
                    )
            })
        });

        if !has_rich_children {
            let raw = self.store.text_content(node.id);
            let formatted = sanitize_terminal_multiline(&apply_text_formatter(node, &raw));
            let lines: Vec<Line<'static>> = formatted
                .split('\n')
                .map(|l| Line::from(Span::styled(l.to_owned(), parent_style)))
                .collect();
            return if lines.is_empty() {
                vec![Line::from("")]
            } else {
                lines
            };
        }

        let mut lines: Vec<Line<'static>> = Vec::new();
        let mut current_spans: Vec<Span<'static>> = Vec::new();

        for &cid in &node.children {
            let Some(child) = self.store.node(cid).cloned() else {
                continue;
            };
            match child.kind {
                FyreNodeKind::Text => {
                    if !child.text.is_empty() {
                        current_spans.push(Span::styled(
                            sanitize_terminal_text(&child.text),
                            parent_style,
                        ));
                    }
                }
                FyreNodeKind::Element if child.tag == "Line" => {
                    if !current_spans.is_empty() {
                        lines.push(Line::from(std::mem::take(&mut current_spans)));
                    }
                    let cstyle = self
                        .session
                        .modifier_registry
                        .resolve_node_style(&child, &mut self.ctx.diagnostics);
                    let lstyle = parent_style.patch(cstyle.to_ratatui_style(false, self.palette.depth));
                    let sub_lines = self.build_rich_lines(&child, lstyle);
                    lines.extend(sub_lines);
                }
                FyreNodeKind::Element if matches!(child.tag.as_str(), "Span" | "Text") => {
                    let cstyle = self
                        .session
                        .modifier_registry
                        .resolve_node_style(&child, &mut self.ctx.diagnostics);
                    let sstyle = parent_style.patch(cstyle.to_ratatui_style(false, self.palette.depth));
                    let raw = if let Some(ctx_key) = child.attr("context") {
                        self.session
                            .context_value(ctx_key)
                            .unwrap_or_else(|| self.store.text_content(child.id))
                    } else {
                        self.store.text_content(child.id)
                    };
                    let formatted = sanitize_terminal_text(&apply_text_formatter(&child, &raw));
                    current_spans.push(Span::styled(formatted, sstyle));
                }
                FyreNodeKind::Element if matches!(child.tag.as_str(), "Badge" | "Tag") => {
                    let cstyle = self
                        .session
                        .modifier_registry
                        .resolve_node_style(&child, &mut self.ctx.diagnostics);
                    let bstyle = self.badge_style(&child, &cstyle);
                    let txt = sanitize_terminal_text(self.store.text_content(child.id).trim());
                    current_spans.push(Span::styled(format!(" {txt} "), bstyle));
                }
                FyreNodeKind::Element if child.tag == "Code" => {
                    let txt = sanitize_terminal_text(&self.store.text_content(child.id));
                    let mut code_style = parent_style;
                    if self.palette.accent_2 != Color::Reset {
                        code_style = code_style.fg(self.palette.accent_2);
                    }
                    if self.palette.bg_elevated != Color::Reset {
                        code_style = code_style.bg(self.palette.bg_elevated);
                    }
                    current_spans.push(Span::styled(format!(" {txt} "), code_style));
                }
                _ => {
                    let raw = sanitize_terminal_text(&self.store.text_content(child.id));
                    if !raw.is_empty() {
                        current_spans.push(Span::styled(raw, parent_style));
                    }
                }
            }
        }

        if !current_spans.is_empty() || lines.is_empty() {
            lines.push(Line::from(current_spans));
        }
        lines
    }

    fn render_markdown(
        &self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let inner = self.apply_container_chrome(node, area, buf, style, false);
        let raw = sanitize_terminal_multiline(&self.store.text_content(node.id));
        let lines = parse_markdown_lines(&raw, self.palette);
        Paragraph::new(Text::from(lines))
            .wrap(Wrap { trim: false })
            .render(inner, buf);
    }

    fn badge_style(&self, node: &StoredNode, style: &RatatuiResolvedStyle) -> Style {
        let mut s = style.to_ratatui_style(false, self.palette.depth);
        if style.fg.is_none() && style.bg.is_none() {
            let variant = node.attr("variant").unwrap_or("info");
            let (fg, bg) = match variant {
                "success" => (Color::Rgb(15, 23, 42), self.palette.success),
                "warning" => (Color::Rgb(15, 23, 42), self.palette.warning),
                "danger" | "error" => (Color::Rgb(255, 255, 255), self.palette.danger),
                "accent" => (Color::Rgb(15, 23, 42), self.palette.accent_2),
                "neutral" | "muted" => (self.palette.fg, self.palette.bg_elevated),
                _ => (Color::Rgb(15, 23, 42), self.palette.accent),
            };
            if self.palette.depth == FyreColorDepth::Mono {
                s = Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD);
            } else {
                s = Style::default()
                    .fg(adapt_color(fg, self.palette.depth))
                    .bg(bg)
                    .add_modifier(Modifier::BOLD);
            }
        }
        s
    }

    fn render_badge(
        &self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let label = sanitize_terminal_text(self.store.text_content(node.id).trim());
        let pill = format!(" {label} ");
        let bstyle = self.badge_style(node, style);
        Paragraph::new(Line::from(Span::styled(pill, bstyle)))
            .render(Rect::new(area.x, area.y, area.width, 1), buf);
    }

    fn render_status_badge(
        &self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let status = node
            .attr("status")
            .or_else(|| node.attr("variant"))
            .unwrap_or("info")
            .trim()
            .to_ascii_lowercase();
        let raw_label = node
            .attr("label")
            .map(str::to_owned)
            .unwrap_or_else(|| {
                let text = self.store.text_content(node.id).trim().to_owned();
                if text.is_empty() { status.to_ascii_uppercase() } else { text }
            });
        let label = sanitize_terminal_text(&raw_label);
        let (dot_uni, dot_ascii, color) = match status.as_str() {
            "ok" | "online" | "success" | "healthy" => ("●", "*", self.palette.success),
            "warn" | "warning" | "degraded" => ("▲", "!", self.palette.warning),
            "error" | "critical" | "danger" | "failed" => ("✖", "X", self.palette.danger),
            "offline" | "disconnected" => ("○", "o", self.palette.fg_muted),
            "syncing" | "loading" | "connecting" => ("◌", "~", self.palette.accent_2),
            _ => ("◈", "i", self.palette.accent),
        };
        let dot = if self.palette.unicode { dot_uni } else { dot_ascii };
        let fg = style
            .fg
            .map(|c| adapt_color(c, self.palette.depth))
            .unwrap_or(color);
        let dot_style = if self.palette.depth == FyreColorDepth::Mono {
            Style::default().add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(fg).add_modifier(Modifier::BOLD)
        };
        let pill_bg = style
            .bg
            .map(|c| adapt_color(c, self.palette.depth))
            .unwrap_or(self.palette.bg_elevated);
        let mut lbl_style = self.palette.text_style().add_modifier(Modifier::BOLD);
        if pill_bg != Color::Reset && self.palette.depth != FyreColorDepth::Mono {
            lbl_style = lbl_style.bg(pill_bg);
        }
        let line = Line::from(vec![
            Span::styled(format!(" {dot} "), dot_style.bg(pill_bg)),
            Span::styled(format!("{label} "), lbl_style),
        ]);
        Paragraph::new(line).render(Rect::new(area.x, area.y, area.width, 1), buf);
    }

    fn render_async_image(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let inner = self.apply_container_chrome(node, area, buf, style, style.title.is_some());
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let alt = node
            .attr("alt")
            .or_else(|| node.attr("aria-label"))
            .unwrap_or("image");
        let Some(src) = SafeAttributes::safe_url(node, "src", true, &mut self.ctx.diagnostics) else {
            render_image_alt_fallback(inner, buf, alt, self.palette.muted_style());
            return;
        };
        match self.session.image_cache.resolve(src) {
            CachedImageEntry::Pending => {
                render_image_loading_placeholder(inner, buf, alt, self.palette.muted_style());
            }
            CachedImageEntry::Ready(bitmap) => {
                bitmap.render_into(inner, buf, self.palette.depth, self.palette.unicode);
            }
            CachedImageEntry::Failed(_) => {
                render_image_alt_fallback(inner, buf, alt, self.palette.muted_style());
            }
        }
    }

    fn render_icon_image(
        &self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let system_name = node
            .attr("systemName")
            .or_else(|| node.attr("system-name"))
            .or_else(|| node.attr("name"))
            .unwrap_or("circle.fill");
        let glyph = resolve_system_icon(system_name, self.palette.unicode);
        let label = node
            .attr("label")
            .or_else(|| node.attr("aria-label"))
            .map(str::to_owned)
            .unwrap_or_else(|| self.store.text_content(node.id).trim().to_owned());
        let mut icon_style = style.to_ratatui_style(false, self.palette.depth);
        if icon_style.fg.is_none() && self.palette.accent != Color::Reset {
            icon_style = icon_style.fg(self.palette.accent);
        }
        let line = if label.is_empty() {
            Line::from(Span::styled(glyph, icon_style))
        } else {
            Line::from(vec![
                Span::styled(glyph, icon_style),
                Span::raw(" "),
                Span::styled(label, self.palette.text_style()),
            ])
        };
        Paragraph::new(line).render(Rect::new(area.x, area.y, area.width, 1), buf);
    }

    fn render_code(
        &self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let mut cstyle = style.to_ratatui_style(false, self.palette.depth);
        if style.fg.is_none() && self.palette.accent_2 != Color::Reset {
            cstyle = cstyle.fg(self.palette.accent_2);
        }
        if style.bg.is_none() && self.palette.bg_elevated != Color::Reset {
            cstyle = cstyle.bg(self.palette.bg_elevated);
        }
        let inner = self.apply_container_chrome(node, area, buf, style, false);
        let raw = sanitize_terminal_multiline(&self.store.text_content(node.id));
        let lines: Vec<Line<'static>> = raw
            .lines()
            .map(|l| Line::from(Span::styled(format!(" {l} "), cstyle)))
            .collect();
        Paragraph::new(Text::from(lines))
            .wrap(Wrap { trim: false })
            .render(inner, buf);
    }

    fn render_button(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let disabled = node.is_disabled();
        let focused = !disabled && self.is_focused(node);
        let hovered = !disabled && self.is_hovered(node);
        let aria = node.aria_attributes();
        let mut label = sanitize_terminal_text(
            &node
                .attr("label")
                .map(str::to_owned)
                .unwrap_or_else(|| self.store.text_content(node.id).trim().to_owned()),
        );
        if label.is_empty()
            && let Some(al) = aria.label
        {
            label = sanitize_terminal_text(&al);
        }
        if let Some(expanded) = aria.expanded {
            let exp_sym = match (expanded, self.palette.unicode) {
                (true, true) => "▾ ",
                (false, true) => "▸ ",
                (true, false) => "v ",
                (false, false) => "> ",
            };
            label = format!("{exp_sym}{label}");
        }

        let variant = node.attr("variant").unwrap_or("secondary");
        let mut btn_style = if disabled {
            self.palette.muted_style().add_modifier(Modifier::DIM)
        } else if focused {
            if style.focus_fg.is_some() || style.focus_bg.is_some() {
                style
                    .to_ratatui_style(true, self.palette.depth)
                    .add_modifier(Modifier::BOLD)
            } else {
                self.palette.focus_style()
            }
        } else if style.fg.is_some() || style.bg.is_some() {
            style.to_ratatui_style(false, self.palette.depth)
        } else if self.palette.depth == FyreColorDepth::Mono {
            match variant {
                "primary" | "danger" => Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                _ => Style::default(),
            }
        } else {
            match variant {
                "primary" => Style::default()
                    .fg(adapt_color(Color::Rgb(15, 23, 42), self.palette.depth))
                    .bg(self.palette.accent)
                    .add_modifier(Modifier::BOLD),
                "tonal" => Style::default()
                    .fg(self.palette.accent)
                    .bg(self.palette.bg_elevated)
                    .add_modifier(Modifier::BOLD),
                "warning" => Style::default()
                    .fg(adapt_color(Color::Rgb(15, 23, 42), self.palette.depth))
                    .bg(self.palette.warning)
                    .add_modifier(Modifier::BOLD),
                "danger" => Style::default()
                    .fg(adapt_color(Color::Rgb(255, 255, 255), self.palette.depth))
                    .bg(self.palette.danger)
                    .add_modifier(Modifier::BOLD),
                "outlined" => Style::default()
                    .fg(self.palette.fg)
                    .add_modifier(Modifier::BOLD),
                "ghost" => Style::default().fg(self.palette.accent),
                _ => Style::default()
                    .fg(self.palette.fg)
                    .bg(self.palette.bg_elevated),
            }
        };
        if hovered && !focused {
            btn_style = btn_style.add_modifier(Modifier::UNDERLINED);
        }

        let prefix = if focused {
            if self.palette.unicode { "▶ " } else { "> " }
        } else {
            "  "
        };
        let pill = match variant {
            "outlined" => format!("[{prefix}{label} ]"),
            "ghost" => format!("{prefix}{label}"),
            _ => format!("{prefix}{label}  "),
        };

        let bordered = style.border.is_some_and(|b| b != RatatuiBorderSpec::None) && area.height >= 3;
        let pill_w = display_width(&pill).min(area.width).max(1);
        let draw_area = if bordered {
            let box_w = match style.width {
                Some(RatatuiSize::Fixed(w)) => w.min(area.width).max(1),
                Some(RatatuiSize::Max(w)) => area.width.min(w).max(1),
                _ => area.width,
            };
            let box_x = match style.align.unwrap_or(Alignment::Left) {
                Alignment::Center => area.x.saturating_add(area.width.saturating_sub(box_w) / 2),
                Alignment::Right => area.x.saturating_add(area.width.saturating_sub(box_w)),
                Alignment::Left => area.x,
            };
            Rect::new(box_x, area.y, box_w, area.height)
        } else {
            area
        };
        let hit_rect = if bordered {
            draw_area
        } else {
            let hit_x = match style.align.unwrap_or(Alignment::Left) {
                Alignment::Center => area.x.saturating_add(area.width.saturating_sub(pill_w) / 2),
                Alignment::Right => area.x.saturating_add(area.width.saturating_sub(pill_w)),
                Alignment::Left => area.x,
            };
            Rect::new(hit_x, area.y, pill_w, 1)
        };

        if !disabled {
            self.register_interactive(node.id, hit_rect);
        }

        if bordered {
            let inner = self.apply_container_chrome(node, draw_area, buf, style, true);
            Paragraph::new(Line::from(Span::styled(pill, btn_style)))
                .alignment(style.align.unwrap_or(Alignment::Center))
                .render(inner, buf);
        } else {
            Paragraph::new(Line::from(Span::styled(pill, btn_style)))
                .alignment(style.align.unwrap_or(Alignment::Left))
                .render(Rect::new(area.x, area.y, area.width, 1), buf);
        }
    }

    fn render_text_input(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let disabled = node.is_disabled();
        let focused = !disabled && self.is_focused(node);
        if !disabled {
            self.register_interactive(node.id, area);
        }

        let value = sanitize_terminal_text(
            &self
                .session
                .active_text_value(node.id)
                .unwrap_or_default(),
        );
        let placeholder = sanitize_terminal_text(
            node.attr("placeholder")
                .or_else(|| node.attr("aria-label"))
                .unwrap_or(""),
        );
        let is_password = node
            .attr("type")
            .is_some_and(|t| t.eq_ignore_ascii_case("password"))
            || node
                .attr("secure")
                .is_some_and(vml_parser::parse_bool_attr);

        let display_val = if is_password {
            let mask = if self.palette.unicode { '•' } else { '*' };
            std::iter::repeat_n(mask, value.chars().count()).collect::<String>()
        } else {
            value.clone()
        };

        let mut field_style = style.clone();
        if field_style.title.is_none()
            && let Some(lbl) = node.attr("label")
        {
            field_style.title = Some(lbl.to_owned());
        }
        if focused {
            field_style.border_fg = Some(style.focus_border.unwrap_or(self.palette.accent));
        }

        let bordered = field_style.border != Some(RatatuiBorderSpec::None) && area.height >= 3;
        let inner = if bordered {
            self.apply_container_chrome(node, area, buf, &field_style, true)
        } else {
            area
        };

        let cursor_glyph = if self.palette.unicode { "▏" } else { "_" };
        let cursor_style = Style::default()
            .fg(self.palette.accent)
            .add_modifier(Modifier::BOLD);
        let search_prefix = if node.tag == "SearchBar" {
            Some(if self.palette.unicode { "🔍 " } else { "[?] " })
        } else {
            None
        };
        let line = if display_val.is_empty() {
            let mut spans = Vec::new();
            if let Some(pfx) = search_prefix {
                spans.push(Span::styled(pfx, self.palette.muted_style()));
            }
            if focused {
                spans.push(Span::styled(cursor_glyph, cursor_style));
            }
            spans.push(Span::styled(placeholder.to_owned(), self.palette.muted_style()));
            Line::from(spans)
        } else {
            let text_style = if disabled {
                self.palette.muted_style()
            } else {
                self.palette.text_style()
            };
            let mut spans = Vec::new();
            if let Some(pfx) = search_prefix {
                spans.push(Span::styled(pfx, self.palette.muted_style()));
            }
            if focused {
                let chars: Vec<char> = display_val.chars().collect();
                let cursor_idx = self.session.text_cursor_for(node.id, chars.len());
                let before: String = chars[..cursor_idx].iter().collect();
                let after: String = chars[cursor_idx..].iter().collect();
                if !before.is_empty() {
                    spans.push(Span::styled(before, text_style));
                }
                spans.push(Span::styled(cursor_glyph, cursor_style));
                if !after.is_empty() {
                    spans.push(Span::styled(after, text_style));
                }
            } else {
                spans.push(Span::styled(display_val, text_style));
            }
            Line::from(spans)
        };

        Paragraph::new(line).render(inner, buf);
    }

    fn render_text_area(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let disabled = node.is_disabled();
        let focused = !disabled && self.is_focused(node);
        if !disabled {
            self.register_interactive(node.id, area);
        }

        let value = sanitize_terminal_multiline(
            &self
                .session
                .active_text_value(node.id)
                .unwrap_or_else(|| self.store.text_content(node.id)),
        );
        let placeholder = sanitize_terminal_text(
            node.attr("placeholder")
                .or_else(|| node.attr("aria-label"))
                .unwrap_or(""),
        );

        let mut field_style = style.clone();
        if field_style.title.is_none()
            && let Some(lbl) = node.attr("label")
        {
            field_style.title = Some(lbl.to_owned());
        }
        if focused {
            field_style.border_fg = Some(style.focus_border.unwrap_or(self.palette.accent));
        }

        let bordered = field_style.border != Some(RatatuiBorderSpec::None) && area.height >= 3;
        let inner = if bordered {
            self.apply_container_chrome(node, area, buf, &field_style, true)
        } else {
            area
        };
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        let cursor_glyph = if self.palette.unicode { "▏" } else { "_" };
        let cursor_style = Style::default()
            .fg(self.palette.accent)
            .add_modifier(Modifier::BOLD);
        let text_style = if disabled {
            self.palette.muted_style()
        } else {
            self.palette.text_style()
        };

        let lines: Vec<Line<'static>> = if value.is_empty() {
            let mut spans = Vec::new();
            if focused {
                spans.push(Span::styled(cursor_glyph, cursor_style));
            }
            spans.push(Span::styled(placeholder.to_owned(), self.palette.muted_style()));
            vec![Line::from(spans)]
        } else if focused {
            let chars: Vec<char> = value.chars().collect();
            let cursor_idx = self.session.text_cursor_for(node.id, chars.len());
            let mut out_lines = Vec::new();
            let mut cur_spans: Vec<Span<'static>> = Vec::new();
            let mut seg = String::new();
            for (idx, &ch) in chars.iter().enumerate() {
                if idx == cursor_idx {
                    if !seg.is_empty() {
                        cur_spans.push(Span::styled(std::mem::take(&mut seg), text_style));
                    }
                    cur_spans.push(Span::styled(cursor_glyph, cursor_style));
                }
                if ch == '\n' {
                    if !seg.is_empty() {
                        cur_spans.push(Span::styled(std::mem::take(&mut seg), text_style));
                    }
                    out_lines.push(Line::from(std::mem::take(&mut cur_spans)));
                } else {
                    seg.push(ch);
                }
            }
            if !seg.is_empty() {
                cur_spans.push(Span::styled(seg, text_style));
            }
            if cursor_idx == chars.len() {
                cur_spans.push(Span::styled(cursor_glyph, cursor_style));
            }
            out_lines.push(Line::from(cur_spans));
            out_lines
        } else {
            value
                .split('\n')
                .map(|l| Line::from(Span::styled(l.to_owned(), text_style)))
                .collect()
        };

        Paragraph::new(Text::from(lines))
            .wrap(Wrap { trim: false })
            .render(inner, buf);
    }

    fn render_select(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let disabled = node.is_disabled();
        let focused = !disabled && self.is_focused(node);
        let aria = node.aria_attributes();

        let mut options: Vec<(String, String)> = Vec::new();
        for &cid in &node.children {
            if let Some(child) = self.store.node(cid)
                && child.kind == FyreNodeKind::Element
                && child.tag == "Option"
            {
                let text = self.store.text_content(child.id).trim().to_owned();
                let val = child
                    .attr("value")
                    .map(str::to_owned)
                    .unwrap_or_else(|| text.clone());
                let lbl = if text.is_empty() { val.clone() } else { text };
                options.push((val, lbl));
            }
        }
        if options.is_empty()
            && let Some(raw_opts) = node.attr("options")
        {
            for item in raw_opts.split(',') {
                let t = item.trim();
                if !t.is_empty() {
                    options.push((t.to_owned(), t.to_owned()));
                }
            }
        }

        let selected_val = node
            .control_state
            .as_ref()
            .and_then(FyreControlState::as_selection)
            .filter(|s| !s.is_empty())
            .or_else(|| node.attr("selected"))
            .or_else(|| node.attr("value"))
            .unwrap_or("");
        let current_label = options
            .iter()
            .find(|(v, _)| v == selected_val)
            .or_else(|| options.first())
            .map(|(_, lbl)| lbl.as_str())
            .unwrap_or("(none)");

        let label = node.attr("label").or(aria.label.as_deref());
        let chevron = if self.palette.unicode { "▾" } else { "v" };
        let box_text = format!("[ {chevron} {current_label} ]");
        let box_style = if disabled {
            self.palette.muted_style()
        } else if focused {
            self.palette.focus_style()
        } else {
            let s = style.to_ratatui_style(false, self.palette.depth);
            if s.fg.is_none() {
                Style::default()
                    .fg(self.palette.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                s
            }
        };

        let mut spans = Vec::new();
        let mut total_w = 0u16;
        if let Some(lbl) = label {
            let pfx = format!("{lbl}: ");
            total_w = total_w.saturating_add(display_width(&pfx));
            spans.push(Span::styled(pfx, self.palette.text_style()));
        }
        total_w = total_w.saturating_add(display_width(&box_text));
        spans.push(Span::styled(box_text, box_style));

        let hit_rect = Rect::new(area.x, area.y, total_w.min(area.width).max(1), 1);
        if !disabled {
            self.register_interactive(node.id, hit_rect);
        }
        Paragraph::new(Line::from(spans)).render(Rect::new(area.x, area.y, area.width, 1), buf);
    }

    fn render_checkbox_toggle(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let disabled = node.is_disabled();
        let focused = !disabled && self.is_focused(node);
        let aria = node.aria_attributes();
        let checked = if node.attr("checked").is_none()
            && node.attr("isOn").is_none()
            && matches!(node.control_state, None | Some(FyreControlState::Checked(false)))
            && let Some(aria_chk) = aria.checked
        {
            aria_chk
        } else {
            node.control_state
                .as_ref()
                .and_then(FyreControlState::as_bool)
                .or(aria.checked)
                .unwrap_or_else(|| {
                    node.interaction_states
                        .contains(FyreInteractionStates::CHECKED)
                        || node.attr("checked").is_some_and(vml_parser::parse_bool_attr)
                })
        };
        let label = sanitize_terminal_text(
            &node
                .attr("label")
                .map(str::to_owned)
                .or(aria.label)
                .unwrap_or_else(|| self.store.text_content(node.id).trim().to_owned()),
        );

        let is_toggle = matches!(node.tag.as_str(), "Toggle" | "Switch");
        let indicator = if is_toggle {
            match (checked, self.palette.unicode) {
                (true, true) => "● ON ",
                (false, true) => "○ OFF",
                (true, false) => "[ON] ",
                (false, false) => "[OFF]",
            }
        } else {
            match (checked, self.palette.unicode) {
                (true, true) => "[✓]",
                (false, true) => "[ ]",
                (true, false) => "[x]",
                (false, false) => "[ ]",
            }
        };

        let ind_style = if focused {
            self.palette.focus_style()
        } else if checked {
            Style::default()
                .fg(self.palette.success)
                .add_modifier(Modifier::BOLD)
        } else {
            self.palette.muted_style()
        };

        let lbl_style = if focused {
            Style::default()
                .fg(self.palette.accent)
                .add_modifier(Modifier::BOLD)
        } else if disabled {
            self.palette.muted_style()
        } else {
            let s = style.to_ratatui_style(false, self.palette.depth);
            if s.fg.is_none() {
                self.palette.text_style()
            } else {
                s
            }
        };

        let hit_rect = Rect::new(area.x, area.y, area.width, 1);
        if !disabled {
            self.register_interactive(node.id, hit_rect);
        }

        let line = Line::from(vec![
            Span::styled(indicator, ind_style),
            Span::raw(" "),
            Span::styled(label, lbl_style),
        ]);
        Paragraph::new(line).render(hit_rect, buf);
    }

    fn render_radio_item(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let disabled = node.is_disabled();
        let focused = !disabled && self.is_focused(node);
        let aria = node.aria_attributes();
        let selected = aria
            .selected
            .or(aria.checked)
            .unwrap_or_else(|| {
                node.attr("selected")
                    .or_else(|| node.attr("checked"))
                    .is_some_and(vml_parser::parse_bool_attr)
                    || node
                        .interaction_states
                        .contains(FyreInteractionStates::CHECKED)
            });

        let label = node
            .attr("label")
            .map(str::to_owned)
            .or(aria.label)
            .unwrap_or_else(|| self.store.text_content(node.id).trim().to_owned());
        let glyph = match (selected, self.palette.unicode) {
            (true, true) => "(●)",
            (false, true) => "(○)",
            (true, false) => "(*)",
            (false, false) => "( )",
        };
        let gstyle = if focused {
            self.palette.focus_style()
        } else if selected {
            Style::default()
                .fg(self.palette.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            self.palette.muted_style()
        };
        let lstyle = if focused {
            Style::default()
                .fg(self.palette.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            let s = style.to_ratatui_style(false, self.palette.depth);
            if s.fg.is_none() {
                self.palette.text_style()
            } else {
                s
            }
        };

        let hit_rect = Rect::new(area.x, area.y, area.width, 1);
        if !disabled {
            self.register_interactive(node.id, hit_rect);
        }
        let line = Line::from(vec![
            Span::styled(glyph, gstyle),
            Span::raw(" "),
            Span::styled(label, lstyle),
        ]);
        Paragraph::new(line).render(hit_rect, buf);
    }

    fn render_slider(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        _style: &RatatuiResolvedStyle,
    ) {
        let disabled = node.is_disabled();
        let focused = !disabled && self.is_focused(node);
        let aria = node.aria_attributes();
        let min = node
            .control_state
            .as_ref()
            .and_then(FyreControlState::min)
            .or(aria.value_min)
            .unwrap_or_else(|| {
                SafeAttributes::finite_f64(node, "min", 0.0, &mut self.ctx.diagnostics)
            });
        let max = node
            .control_state
            .as_ref()
            .and_then(FyreControlState::max)
            .or(aria.value_max)
            .unwrap_or_else(|| {
                SafeAttributes::finite_f64(node, "max", 100.0, &mut self.ctx.diagnostics)
            });
        let raw_value = node
            .control_state
            .as_ref()
            .and_then(FyreControlState::as_number)
            .or(aria.value_now)
            .unwrap_or_else(|| {
                SafeAttributes::finite_f64(node, "value", min, &mut self.ctx.diagnostics)
            });
        let value = self.session.smoothed_value(node.id, raw_value);
        let ratio = if (max - min).abs() > f64::EPSILON {
            ((value - min) / (max - min)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let label = node
            .attr("label")
            .or(aria.label.as_deref())
            .unwrap_or("Slider");
        let track_len: usize = 16;
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let knob = ((ratio * (track_len.saturating_sub(1)) as f64).round() as usize).min(track_len - 1);
        let (fill_ch, empty_ch, knob_ch) = if self.palette.unicode {
            ('━', '─', '●')
        } else {
            ('=', '-', 'O')
        };
        let left: String = std::iter::repeat_n(fill_ch, knob).collect();
        let right: String = std::iter::repeat_n(empty_ch, track_len.saturating_sub(knob + 1)).collect();

        let hit_rect = Rect::new(area.x, area.y, area.width, 1);
        if !disabled {
            self.register_interactive(node.id, hit_rect);
        }

        let lbl_style = if focused {
            self.palette.focus_style()
        } else {
            self.palette.text_style()
        };
        let line = Line::from(vec![
            Span::styled(format!(" {label} "), lbl_style),
            Span::raw(" ["),
            Span::styled(left, Style::default().fg(self.palette.accent)),
            Span::styled(
                knob_ch.to_string(),
                Style::default()
                    .fg(self.palette.warning)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(right, self.palette.muted_style()),
            Span::raw("] "),
            Span::styled(
                format!("{value:.0}"),
                Style::default()
                    .fg(self.palette.accent)
                    .add_modifier(Modifier::BOLD),
            ),
        ]);
        Paragraph::new(line).render(hit_rect, buf);
    }

    fn render_stepper(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        _style: &RatatuiResolvedStyle,
    ) {
        let disabled = node.is_disabled();
        let focused = !disabled && self.is_focused(node);
        let value = node
            .control_state
            .as_ref()
            .and_then(FyreControlState::as_number)
            .unwrap_or_else(|| {
                SafeAttributes::finite_f64(node, "value", 1.0, &mut self.ctx.diagnostics)
            });
        let label = node.attr("label").unwrap_or("Stepper");
        let dec_btn = "[-]";
        let val_seg = format!("  {value:.0}  ");
        let inc_btn = "[+]";

        let dec_w = display_width(dec_btn);
        let val_w = display_width(&val_seg);
        let inc_w = display_width(inc_btn);
        let controls_w = dec_w.saturating_add(val_w).saturating_add(inc_w);

        // Ensure `[-] <value> [+]` always fits inside narrow containers by truncating the label if needed.
        let raw_prefix = format!("{label}: ");
        let max_prefix_w = area.width.saturating_sub(controls_w);
        let prefix = if display_width(&raw_prefix) <= max_prefix_w {
            raw_prefix
        } else if max_prefix_w >= 3 {
            let mut acc = String::new();
            let budget = max_prefix_w.saturating_sub(2);
            for ch in label.chars() {
                let mut probe = acc.clone();
                probe.push(ch);
                if display_width(&probe) > budget {
                    break;
                }
                acc.push(ch);
            }
            format!("{acc}: ")
        } else {
            String::new()
        };

        let prefix_w = display_width(&prefix);
        let total_w = prefix_w.saturating_add(controls_w);

        let hit_rect = Rect::new(area.x, area.y, total_w.min(area.width).max(1), 1);
        if !disabled {
            self.register_interactive(node.id, hit_rect);
            let max_x = area.x.saturating_add(area.width);
            let dec_x = area.x.saturating_add(prefix_w);
            if dec_x < max_x {
                let w = dec_w.min(max_x.saturating_sub(dec_x));
                self.ctx
                    .stepper_hits
                    .push((Rect::new(dec_x, area.y, w, 1), node.id, -1));
            }
            let inc_x = dec_x.saturating_add(dec_w).saturating_add(val_w);
            if inc_x < max_x {
                let w = inc_w.min(max_x.saturating_sub(inc_x));
                self.ctx
                    .stepper_hits
                    .push((Rect::new(inc_x, area.y, w, 1), node.id, 1));
            }
        }
        let ctrl_style = if focused {
            self.palette.focus_style()
        } else {
            Style::default()
                .fg(self.palette.accent)
                .add_modifier(Modifier::BOLD)
        };
        let line = Line::from(vec![
            Span::styled(prefix, self.palette.text_style()),
            Span::styled(dec_btn, ctrl_style),
            Span::styled(
                val_seg,
                Style::default()
                    .fg(self.palette.fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(inc_btn, ctrl_style),
        ]);
        Paragraph::new(line).render(Rect::new(area.x, area.y, area.width, 1), buf);
    }

    fn render_tabs(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let inner = self.apply_container_chrome(node, area, buf, style, false);
        let selected_id = node
            .control_state
            .as_ref()
            .and_then(FyreControlState::as_selection)
            .map(str::to_owned)
            .unwrap_or_else(|| node.attr("selected").unwrap_or("").to_owned());

        let mut x = inner.x;
        let max_x = inner.x.saturating_add(inner.width);

        let tab_children: Vec<StoredNode> = node
            .children
            .iter()
            .filter_map(|&cid| self.store.node(cid).cloned())
            .filter(|c| c.kind == FyreNodeKind::Element && c.tag == "Tab")
            .collect();

        for (idx, tab) in tab_children.iter().enumerate() {
            let tab_key = tab
                .attr("value")
                .or_else(|| tab.attr("id"))
                .unwrap_or("")
                .to_owned();
            let active = (!selected_id.is_empty() && tab_key == selected_id)
                || tab.attr("active").is_some_and(vml_parser::parse_bool_attr)
                || (selected_id.is_empty() && idx == 0);
            let focused = self.is_focused(tab);
            let title = tab
                .attr("label")
                .map(str::to_owned)
                .unwrap_or_else(|| self.store.text_content(tab.id).trim().to_owned());

            let text = format!(" {title} ");
            let w = display_width(&text);
            if x >= max_x {
                break;
            }
            let draw_w = w.min(max_x.saturating_sub(x));
            let rect = Rect::new(x, inner.y, draw_w, 1);
            self.register_interactive(tab.id, rect);

            let tstyle = if focused {
                self.palette.focus_style()
            } else if active {
                Style::default()
                    .fg(self.palette.accent)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                self.palette.muted_style()
            };
            Paragraph::new(Line::from(Span::styled(text, tstyle))).render(rect, buf);
            x = x.saturating_add(draw_w);

            if idx + 1 < tab_children.len() && x + 1 < max_x {
                let sep = if self.palette.unicode { "│" } else { "|" };
                Paragraph::new(Line::from(Span::styled(sep, self.palette.muted_style())))
                    .render(Rect::new(x, inner.y, 1, 1), buf);
                x = x.saturating_add(1);
            }
        }
    }

    fn render_single_tab(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let focused = self.is_focused(node);
        let rect = Rect::new(area.x, area.y, area.width, 1);
        self.register_interactive(node.id, rect);
        let label = self.store.text_content(node.id).trim().to_owned();
        let tstyle = if focused {
            self.palette.focus_style()
        } else {
            style.to_ratatui_style(false, self.palette.depth)
        };
        Paragraph::new(Line::from(Span::styled(format!(" {label} "), tstyle))).render(rect, buf);
    }

    fn render_link(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let _safe_href = SafeAttributes::safe_url(node, "href", false, &mut self.ctx.diagnostics);
        let focused = self.is_focused(node);
        let hovered = self.is_hovered(node);
        let label = sanitize_terminal_text(
            &node
                .attr("label")
                .or_else(|| node.attr("aria-label"))
                .map(str::to_owned)
                .unwrap_or_else(|| self.store.text_content(node.id).trim().to_owned()),
        );
        let icon = if self.palette.unicode { "↗ " } else { "-> " };
        let text = format!("{icon}{label}");
        let w = display_width(&text).min(area.width);
        let rect = Rect::new(area.x, area.y, w.max(1), 1);
        self.register_interactive(node.id, rect);

        let mut lstyle = if focused {
            self.palette.focus_style()
        } else {
            let mut s = style.to_ratatui_style(false, self.palette.depth);
            if s.fg.is_none() && self.palette.accent != Color::Reset {
                s = s.fg(self.palette.accent);
            }
            s.add_modifier(Modifier::UNDERLINED)
        };
        if hovered && !focused {
            lstyle = lstyle.add_modifier(Modifier::BOLD);
        }
        Paragraph::new(Line::from(Span::styled(text, lstyle))).render(rect, buf);
    }

    fn render_list(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let inner = self.apply_container_chrome(node, area, buf, style, true);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let visible_rows = usize::from(inner.height);
        let selected_attr = node.attr("selected").unwrap_or("");

        // Locate selected row index in O(N) lightweight scan (no text/style work for offscreen rows).
        let mut selected_global_idx: Option<usize> = None;
        let mut elem_idx = 0usize;
        for &cid in &node.children {
            let Some(child) = self.store.node(cid) else {
                continue;
            };
            if child.kind != FyreNodeKind::Element {
                continue;
            }
            let is_sel = self.is_focused(child)
                || child.attr("selected").is_some_and(vml_parser::parse_bool_attr)
                || (!selected_attr.is_empty()
                    && (child.attr("value") == Some(selected_attr)
                        || child.id_attr() == Some(selected_attr)
                        || selected_attr == elem_idx.to_string()));
            if is_sel {
                selected_global_idx = Some(elem_idx);
            }
            elem_idx += 1;
        }

        let start_row = selected_global_idx
            .map(|sel| {
                if sel >= visible_rows {
                    sel + 1 - visible_rows
                } else {
                    0
                }
            })
            .unwrap_or(0);

        // Build ONLY `O(visible_rows)` `ListItem`s for the active window!
        let mut items = Vec::with_capacity(visible_rows.min(elem_idx));
        let mut cur_idx = 0usize;
        for &cid in &node.children {
            let Some(child_kind) = self.store.node(cid).map(|c| c.kind) else {
                continue;
            };
            if child_kind != FyreNodeKind::Element {
                continue;
            }
            if cur_idx < start_row {
                cur_idx += 1;
                continue;
            }
            if items.len() >= visible_rows {
                break;
            }
            let Some(child) = self.store.node(cid).cloned() else {
                cur_idx += 1;
                continue;
            };
            let local_row = items.len();
            let row_y = inner.y.saturating_add(u16::try_from(local_row).unwrap_or(u16::MAX));
            if row_y < inner.y.saturating_add(inner.height) {
                self.register_interactive(child.id, Rect::new(inner.x, row_y, inner.width, 1));
            }
            let text = sanitize_terminal_text(self.store.text_content(child.id).trim());
            let cstyle = self
                .session
                .modifier_registry
                .resolve_node_style(&child, &mut self.ctx.diagnostics);
            let mut item_style = cstyle.to_ratatui_style(false, self.palette.depth);
            if item_style.fg.is_none() && self.palette.fg != Color::Reset {
                item_style = item_style.fg(self.palette.fg);
            }
            items.push(ListItem::new(Line::from(Span::styled(text, item_style))));
            cur_idx += 1;
        }

        let hi_sym = style
            .highlight_symbol
            .as_deref()
            .unwrap_or(if self.palette.unicode { "▸ " } else { "> " });
        let hi_style = if let Some(fg) = style.highlight_fg {
            let mut s = Style::default()
                .fg(adapt_color(fg, self.palette.depth))
                .add_modifier(Modifier::BOLD);
            if let Some(bg) = style.highlight_bg {
                s = s.bg(adapt_color(bg, self.palette.depth));
            }
            s
        } else {
            self.palette.focus_style()
        };

        let list = List::new(items)
            .highlight_symbol(hi_sym)
            .highlight_style(hi_style);
        let mut state = ListState::default();
        state.select(selected_global_idx.and_then(|sel| sel.checked_sub(start_row)));
        StatefulWidget::render(list, inner, buf, &mut state);
    }

    fn render_table(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let inner = self.apply_container_chrome(node, area, buf, style, true);
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        let selected_attr = node.attr("selected").unwrap_or("");
        let mut header_cells: Option<Vec<String>> = node
            .attr("headers")
            .map(|h| h.split(',').map(|s| sanitize_terminal_text(s.trim())).collect());
        let mut selected_global_idx: Option<usize> = None;
        let mut first_body_cols: Option<usize> = None;
        let mut body_count = 0usize;

        for &cid in &node.children {
            let Some(row_node) = self.store.node(cid) else {
                continue;
            };
            if row_node.kind != FyreNodeKind::Element || row_node.tag != "Row" {
                continue;
            }
            if row_node.attr("header").is_some_and(vml_parser::parse_bool_attr) {
                header_cells = Some(
                    row_node
                        .children
                        .iter()
                        .filter_map(|&cell_id| self.store.node(cell_id))
                        .filter(|c| c.kind == FyreNodeKind::Element && c.tag == "Cell")
                        .map(|c| sanitize_terminal_text(self.store.text_content(c.id).trim()))
                        .collect(),
                );
            } else {
                if first_body_cols.is_none() {
                    first_body_cols = Some(
                        row_node
                            .children
                            .iter()
                            .filter(|&&cell_id| {
                                self.store.node(cell_id).is_some_and(|c| {
                                    c.kind == FyreNodeKind::Element && c.tag == "Cell"
                                })
                            })
                            .count(),
                    );
                }
                let is_sel = self.is_focused(row_node)
                    || row_node.attr("selected").is_some_and(vml_parser::parse_bool_attr)
                    || (!selected_attr.is_empty()
                        && (row_node.attr("value") == Some(selected_attr)
                            || row_node.id_attr() == Some(selected_attr)
                            || selected_attr == body_count.to_string()));
                if is_sel {
                    selected_global_idx = Some(body_count);
                }
                body_count += 1;
            }
        }

        let col_count = header_cells
            .as_ref()
            .map(Vec::len)
            .or(first_body_cols)
            .unwrap_or(1)
            .max(1);

        let widths: Vec<Constraint> = if let Some(w_attr) = node.attr("widths") {
            w_attr
                .split(',')
                .map(|part| {
                    crate::style::parse_size(part)
                        .map_or(Constraint::Fill(1), RatatuiSize::to_constraint)
                })
                .collect()
        } else {
            vec![Constraint::Fill(1); col_count]
        };

        let header_offset: u16 = if header_cells.is_some() { 2 } else { 0 };
        let visible_body_rows = usize::from(inner.height.saturating_sub(header_offset));
        let start_row = selected_global_idx
            .map(|sel| {
                if visible_body_rows > 0 && sel >= visible_body_rows {
                    sel + 1 - visible_body_rows
                } else {
                    0
                }
            })
            .unwrap_or(0);

        // Materialize ONLY `O(visible_body_rows)` table `Row`s!
        let mut rows: Vec<Row<'static>> = Vec::with_capacity(visible_body_rows.min(body_count));
        let mut cur_body = 0usize;
        for &cid in &node.children {
            let Some((is_body_row, is_hdr)) = self.store.node(cid).map(|rn| {
                (
                    rn.kind == FyreNodeKind::Element && rn.tag == "Row",
                    rn.attr("header").is_some_and(vml_parser::parse_bool_attr),
                )
            }) else {
                continue;
            };
            if !is_body_row || is_hdr {
                continue;
            }
            if cur_body < start_row {
                cur_body += 1;
                continue;
            }
            if rows.len() >= visible_body_rows {
                break;
            }
            let Some(row_node) = self.store.node(cid).cloned() else {
                cur_body += 1;
                continue;
            };
            let local_idx = rows.len();
            let ry = inner
                .y
                .saturating_add(header_offset)
                .saturating_add(u16::try_from(local_idx).unwrap_or(u16::MAX));
            if ry < inner.y.saturating_add(inner.height) {
                self.register_interactive(row_node.id, Rect::new(inner.x, ry, inner.width, 1));
            }
            let cells: Vec<Cell<'static>> = row_node
                .children
                .iter()
                .filter_map(|&cell_id| self.store.node(cell_id))
                .filter(|c| c.kind == FyreNodeKind::Element && c.tag == "Cell")
                .map(|c| {
                    Cell::from(sanitize_terminal_text(self.store.text_content(c.id).trim()))
                        .style(self.palette.text_style())
                })
                .collect();
            rows.push(Row::new(cells));
            cur_body += 1;
        }

        let hi_sym = style
            .highlight_symbol
            .as_deref()
            .unwrap_or(if self.palette.unicode { "▸ " } else { "> " });

        let mut table = Table::new(rows, widths)
            .row_highlight_style(self.palette.focus_style())
            .highlight_symbol(hi_sym)
            .column_spacing(1);

        if let Some(hdrs) = header_cells {
            let hdr_style = Style::default()
                .fg(self.palette.accent)
                .add_modifier(Modifier::BOLD);
            table = table.header(
                Row::new(hdrs.into_iter().map(Cell::from).collect::<Vec<_>>())
                    .style(hdr_style)
                    .bottom_margin(1),
            );
        }

        let mut state = TableState::default();
        state.select(selected_global_idx.and_then(|sel| sel.checked_sub(start_row)));
        StatefulWidget::render(table, inner, buf, &mut state);
    }

    fn render_gauge(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let raw_ratio = parse_ratio_attr(node, &mut self.ctx.diagnostics);
        let ratio = self.session.smoothed_value(node.id, raw_ratio).clamp(0.0, 1.0);
        let aria = node.aria_attributes();
        let label = node
            .attr("label")
            .map(str::to_owned)
            .or(aria.value_text)
            .unwrap_or_else(|| format!("{:.0}%", ratio * 100.0));
        let fill_color = style
            .gauge_fg
            .or(style.fg)
            .map(|c| adapt_color(c, self.palette.depth))
            .unwrap_or(self.palette.accent);
        let track_color = style
            .gauge_bg
            .or(style.bg)
            .map(|c| adapt_color(c, self.palette.depth))
            .unwrap_or(self.palette.bg_elevated);

        let mut gstyle = Style::default();
        if fill_color != Color::Reset {
            gstyle = gstyle.fg(fill_color);
        }
        if track_color != Color::Reset {
            gstyle = gstyle.bg(track_color);
        }
        if self.palette.depth == FyreColorDepth::Mono {
            gstyle = Style::default().add_modifier(Modifier::REVERSED);
        }

        let inner = self.apply_container_chrome(node, area, buf, style, false);
        Gauge::default()
            .ratio(ratio)
            .label(label)
            .gauge_style(gstyle)
            .use_unicode(self.palette.unicode)
            .render(inner, buf);
    }

    fn render_line_gauge(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let raw_ratio = parse_ratio_attr(node, &mut self.ctx.diagnostics);
        let ratio = self.session.smoothed_value(node.id, raw_ratio).clamp(0.0, 1.0);
        let aria = node.aria_attributes();
        let label = node
            .attr("label")
            .map(str::to_owned)
            .or(aria.value_text)
            .unwrap_or_else(|| format!("{:.0}%", ratio * 100.0));
        let fill_color = style
            .gauge_fg
            .or(style.fg)
            .map(|c| adapt_color(c, self.palette.depth))
            .unwrap_or(self.palette.success);
        let unfilled_color = style
            .gauge_bg
            .map(|c| adapt_color(c, self.palette.depth))
            .unwrap_or(self.palette.border);

        let mut filled = Style::default().add_modifier(Modifier::BOLD);
        if fill_color != Color::Reset {
            filled = filled.fg(fill_color);
        }
        let mut unfilled = Style::default();
        if unfilled_color != Color::Reset {
            unfilled = unfilled.fg(unfilled_color);
        }

        let inner = self.apply_container_chrome(node, area, buf, style, false);
        let (filled_sym, unfilled_sym) = if self.palette.unicode {
            ("━", "─")
        } else {
            ("=", "-")
        };
        LineGauge::default()
            .ratio(ratio)
            .label(label)
            .filled_style(filled)
            .unfilled_style(unfilled)
            .filled_symbol(filled_sym)
            .unfilled_symbol(unfilled_sym)
            .render(inner, buf);
    }

    fn render_progress_bar(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let indeterminate = node
            .attr("indeterminate")
            .is_some_and(vml_parser::parse_bool_attr)
            || (node.attr("ratio").is_none()
                && node.attr("percent").is_none()
                && node.attr("value").is_none()
                && node.control_state.is_none()
                && node.attr("aria-valuenow").is_none());
        let inner = self.apply_container_chrome(node, area, buf, style, false);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let aria = node.aria_attributes();
        let fill_color = style
            .gauge_fg
            .or(style.fg)
            .map(|c| adapt_color(c, self.palette.depth))
            .unwrap_or(self.palette.accent);
        let fill_style = if self.palette.depth == FyreColorDepth::Mono {
            Style::default().add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(fill_color).add_modifier(Modifier::BOLD)
        };

        if indeterminate {
            let label = node
                .attr("label")
                .or(aria.label.as_deref())
                .unwrap_or("Working...");
            let track_w = usize::from(inner.width)
                .saturating_sub(usize::from(display_width(label)) + 4)
                .clamp(6, 28);
            let seg = (track_w / 3).max(2);
            let pos = if self.palette.reduced_motion {
                0
            } else {
                #[allow(clippy::cast_possible_truncation)]
                let p = (self.ctx.tick as usize) % track_w.max(1);
                p
            };
            let (fill_ch, empty_ch) = if self.palette.unicode { ('█', '░') } else { ('#', '-') };
            let mut bar = String::with_capacity(track_w);
            for i in 0..track_w {
                let in_seg = (i >= pos && i < pos + seg)
                    || (pos + seg > track_w && i < (pos + seg) % track_w);
                bar.push(if in_seg { fill_ch } else { empty_ch });
            }
            let line = Line::from(vec![
                Span::styled(format!("{label} "), self.palette.text_style()),
                Span::raw("["),
                Span::styled(bar, fill_style),
                Span::raw("]"),
            ]);
            Paragraph::new(line).render(Rect::new(inner.x, inner.y, inner.width, 1), buf);
            return;
        }

        let raw_ratio = parse_ratio_attr(node, &mut self.ctx.diagnostics);
        let ratio = self.session.smoothed_value(node.id, raw_ratio).clamp(0.0, 1.0);
        let label = node
            .attr("label")
            .map(str::to_owned)
            .or(aria.value_text)
            .unwrap_or_else(|| format!("{:.0}%", ratio * 100.0));
        let track_w = usize::from(inner.width)
            .saturating_sub(usize::from(display_width(&label)) + 10)
            .clamp(8, 36);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let filled = ((ratio * track_w as f64).round() as usize).min(track_w);
        let (fill_ch, empty_ch) = if self.palette.unicode { ('█', '░') } else { ('#', '.') };
        let left: String = std::iter::repeat_n(fill_ch, filled).collect();
        let right: String = std::iter::repeat_n(empty_ch, track_w.saturating_sub(filled)).collect();
        let line = Line::from(vec![
            Span::styled(format!("{label} "), self.palette.text_style()),
            Span::raw("["),
            Span::styled(left, fill_style),
            Span::styled(right, self.palette.muted_style()),
            Span::raw("] "),
            Span::styled(format!("{:.0}%", ratio * 100.0), fill_style),
        ]);
        Paragraph::new(line).render(Rect::new(inner.x, inner.y, inner.width, 1), buf);
    }

    fn render_sparkline(
        &self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let data: Vec<u64> = node
            .attr("data")
            .unwrap_or("")
            .split(',')
            .filter_map(|s| s.trim().parse::<u64>().ok())
            .collect();
        let inner = self.apply_container_chrome(node, area, buf, style, style.title.is_some());
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let color = style
            .fg
            .or(style.gauge_fg)
            .map(|c| adapt_color(c, self.palette.depth))
            .unwrap_or(self.palette.accent);
        let mut sstyle = Style::default();
        if color != Color::Reset {
            sstyle = sstyle.fg(color);
        }
        let mut spark = Sparkline::default().data(&data).style(sstyle);
        if let Some(max) = node.attr("max").and_then(|s| s.parse::<u64>().ok()) {
            spark = spark.max(max);
        }
        spark.render(inner, buf);
    }

    fn render_bar_chart(
        &self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let mut bars: Vec<Bar<'static>> = Vec::new();
        let bar_color = style
            .fg
            .or(style.gauge_fg)
            .map(|c| adapt_color(c, self.palette.depth))
            .unwrap_or(self.palette.accent);

        // Support either data="Mon:14,Tue:28,..." attribute or <Bar label="..." value="..." color="..." /> children.
        if let Some(data_attr) = node.attr("data") {
            for item in data_attr.split(',') {
                let Some((lbl, val_str)) = item.trim().split_once(':') else {
                    continue;
                };
                if let Ok(val) = val_str.trim().parse::<u64>() {
                    let mut bar = Bar::default()
                        .label(Line::from(lbl.trim().to_owned()))
                        .value(val);
                    if bar_color != Color::Reset {
                        bar = bar.style(Style::default().fg(bar_color));
                    }
                    bars.push(bar);
                }
            }
        }

        for &cid in &node.children {
            let Some(child) = self.store.node(cid) else {
                continue;
            };
            if child.kind == FyreNodeKind::Element && child.tag == "Bar" {
                let lbl = child.attr("label").unwrap_or("").to_owned();
                let val = child
                    .attr("value")
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                let c = child
                    .attr("color")
                    .and_then(parse_color)
                    .map(|col| adapt_color(col, self.palette.depth))
                    .unwrap_or(bar_color);
                let mut bar = Bar::default().label(Line::from(lbl)).value(val);
                if c != Color::Reset {
                    bar = bar.style(Style::default().fg(c));
                }
                bars.push(bar);
            }
        }

        let inner = self.apply_container_chrome(node, area, buf, style, style.title.is_some());
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let bar_width = node
            .attr("barWidth")
            .or_else(|| node.attr("bar-width"))
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(5);
        let bar_gap = node
            .attr("barGap")
            .or_else(|| node.attr("bar-gap"))
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(2);

        let chart = BarChart::default()
            .data(BarGroup::default().bars(&bars))
            .bar_width(bar_width)
            .bar_gap(bar_gap)
            .label_style(self.palette.muted_style())
            .value_style(
                Style::default()
                    .fg(self.palette.fg)
                    .add_modifier(Modifier::BOLD),
            );
        chart.render(inner, buf);
    }

    fn render_canvas(
        &mut self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let inner = self.apply_container_chrome(node, area, buf, style, style.title.is_some());
        if inner.width < 2 || inner.height < 2 {
            return;
        }

        let x_bounds = parse_bounds(node, "xBounds", "x-bounds", [-100.0, 100.0], &mut self.ctx.diagnostics);
        let y_bounds = parse_bounds(node, "yBounds", "y-bounds", [-50.0, 50.0], &mut self.ctx.diagnostics);

        let marker = if !self.palette.unicode {
            Marker::Dot
        } else {
            match node
                .attr("marker")
                .unwrap_or("braille")
                .to_ascii_lowercase()
                .as_str()
            {
                "dot" => Marker::Dot,
                "block" => Marker::Block,
                "halfblock" | "half-block" => Marker::HalfBlock,
                _ => Marker::Braille,
            }
        };

        let shape_nodes: Vec<StoredNode> = node
            .children
            .iter()
            .filter_map(|&cid| self.store.node(cid).cloned())
            .filter(|c| c.kind == FyreNodeKind::Element)
            .collect();
        let shapes: Vec<CanvasSpec> = shape_nodes
            .iter()
            .filter_map(|c| {
                parse_canvas_shape(
                    c,
                    self.palette,
                    self.ctx.tick,
                    x_bounds,
                    &mut self.ctx.diagnostics,
                )
            })
            .collect();

        let canvas = Canvas::default()
            .marker(marker)
            .x_bounds(x_bounds)
            .y_bounds(y_bounds)
            .paint(move |painter| {
                for spec in &shapes {
                    match spec {
                        CanvasSpec::Line {
                            x1,
                            y1,
                            x2,
                            y2,
                            color,
                        } => {
                            painter.draw(&CanvasLineShape {
                                x1: *x1,
                                y1: *y1,
                                x2: *x2,
                                y2: *y2,
                                color: *color,
                            });
                        }
                        CanvasSpec::Rect {
                            x,
                            y,
                            width,
                            height,
                            color,
                        } => {
                            painter.draw(&CanvasRectShape {
                                x: *x,
                                y: *y,
                                width: *width,
                                height: *height,
                                color: *color,
                            });
                        }
                        CanvasSpec::Circle {
                            x,
                            y,
                            radius,
                            color,
                        } => {
                            painter.draw(&Circle {
                                x: *x,
                                y: *y,
                                radius: *radius,
                                color: *color,
                            });
                        }
                        CanvasSpec::Points { coords, color } => {
                            painter.draw(&Points {
                                coords,
                                color: *color,
                            });
                        }
                    }
                }
            });
        canvas.render(inner, buf);
    }

    fn render_spinner(
        &self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let frames: &[&str] = if self.palette.reduced_motion {
            &["●"]
        } else if self.palette.unicode {
            &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]
        } else {
            &["|", "/", "-", "\\"]
        };
        #[allow(clippy::cast_possible_truncation)]
        let idx = (self.ctx.tick as usize) % frames.len();
        let glyph = frames[idx];
        let label = node
            .attr("label")
            .map(str::to_owned)
            .unwrap_or_else(|| self.store.text_content(node.id).trim().to_owned());
        let color = style
            .fg
            .map(|c| adapt_color(c, self.palette.depth))
            .unwrap_or(self.palette.accent);
        let mut gstyle = Style::default().add_modifier(Modifier::BOLD);
        if color != Color::Reset {
            gstyle = gstyle.fg(color);
        }
        let line = if label.is_empty() {
            Line::from(Span::styled(glyph, gstyle))
        } else {
            Line::from(vec![
                Span::styled(glyph, gstyle),
                Span::raw(" "),
                Span::styled(label, self.palette.text_style()),
            ])
        };
        Paragraph::new(line).render(Rect::new(area.x, area.y, area.width, 1), buf);
    }

    fn render_phase_animator(
        &self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let phases: Vec<&str> = node
            .attr("phases")
            .unwrap_or("Idle,Parse,Cascade,Diff,Commit")
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let speed = node
            .attr("speed")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(8)
            .max(1);
        let active_idx = if self.palette.reduced_motion || phases.is_empty() {
            0
        } else {
            #[allow(clippy::cast_possible_truncation)]
            {
                ((self.ctx.tick / speed) as usize) % phases.len()
            }
        };
        let label = node.attr("label").unwrap_or("Phase");
        let mut spans = vec![Span::styled(format!("{label}: "), self.palette.muted_style())];
        for (i, phase) in phases.iter().enumerate() {
            let pstyle = if i == active_idx {
                let accent = style
                    .fg
                    .map(|c| adapt_color(c, self.palette.depth))
                    .unwrap_or(self.palette.accent);
                if self.palette.depth == FyreColorDepth::Mono {
                    Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
                } else {
                    Style::default()
                        .fg(adapt_color(Color::Rgb(15, 23, 42), self.palette.depth))
                        .bg(accent)
                        .add_modifier(Modifier::BOLD)
                }
            } else {
                self.palette.muted_style()
            };
            spans.push(Span::styled(format!(" {phase} "), pstyle));
            if i + 1 < phases.len() {
                spans.push(Span::styled(
                    if self.palette.unicode { "→" } else { ">" },
                    self.palette.muted_style(),
                ));
            }
        }
        Paragraph::new(Line::from(spans)).render(Rect::new(area.x, area.y, area.width, 1), buf);
    }

    fn render_animated_counter(
        &self,
        node: &StoredNode,
        area: Rect,
        buf: &mut Buffer,
        style: &RatatuiResolvedStyle,
    ) {
        let base = node
            .attr("value")
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        let rate = node
            .attr("rate")
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        #[allow(clippy::cast_possible_wrap)]
        let current = if self.palette.reduced_motion {
            base
        } else {
            base.saturating_add((self.ctx.tick as i64).saturating_mul(rate))
        };
        let prefix = node.attr("prefix").unwrap_or("");
        let suffix = node.attr("suffix").unwrap_or("");
        let formatted = format!("{prefix}{}{suffix}", format_int_grouped(current));
        let mut s = style.to_ratatui_style(false, self.palette.depth);
        if s.fg.is_none() && self.palette.accent != Color::Reset {
            s = s.fg(self.palette.accent);
        }
        s = s.add_modifier(Modifier::BOLD);
        Paragraph::new(Line::from(Span::styled(formatted, s)))
            .alignment(style.align.unwrap_or(Alignment::Left))
            .render(Rect::new(area.x, area.y, area.width, 1), buf);
    }

    fn record_unknown_tag_diagnostic(&mut self, node: &StoredNode, tag: &str) {
        if let Some(canonical) = find_canonical_known_tag(tag) {
            self.ctx.diagnostics.push(
                FyreDiagnostic::warning(
                    diag_codes::TAG_CASING,
                    format!(
                        "Unknown VML tag <{tag}> — VML tags are case-sensitive; did you mean <{canonical}>?"
                    ),
                )
                .with_node(node.id),
            );
        } else {
            self.ctx.diagnostics.push(
                FyreDiagnostic::warning(
                    diag_codes::TAG_UNKNOWN,
                    format!("Unknown Ratatui VML tag <{tag}>; isolated with safe fallback."),
                )
                .with_node(node.id),
            );
        }
    }

    fn render_unknown_fallback(
        &mut self,
        node: &StoredNode,
        tag: &str,
        area: Rect,
        buf: &mut Buffer,
    ) {
        let safe_tag = sanitize_terminal_text(tag);
        let text = sanitize_terminal_text(self.store.text_content(node.id).trim());
        let summary = if text.is_empty() {
            format!("[? <{safe_tag}>]")
        } else {
            format!("[? <{safe_tag}>: {text}]")
        };
        let warn_style = Style::default()
            .fg(self.palette.warning)
            .add_modifier(Modifier::BOLD);
        Paragraph::new(Line::from(Span::styled(summary, warn_style)))
            .wrap(Wrap { trim: false })
            .render(area, buf);
    }

    fn layout_children(&self, node: &StoredNode) -> Vec<FyreNodeId> {
        node.children
            .iter()
            .copied()
            .filter(|&cid| {
                self.store.node(cid).is_some_and(|c| match c.kind {
                    FyreNodeKind::Text => !c.text.trim().is_empty(),
                    FyreNodeKind::Element => c.tag != "head",
                    FyreNodeKind::Fragment => true,
                })
            })
            .collect()
    }
}

fn render_modal_overlay(
    store: &FyreStore,
    modal_id: FyreNodeId,
    viewport: Rect,
    buf: &mut Buffer,
    session: &FyreTabSession,
    palette: ThemePalette,
    ctx: &mut RenderContext,
) {
    let Some(node) = store.node(modal_id).cloned() else {
        return;
    };
    let mut style = session
        .modifier_registry
        .resolve_node_style(&node, &mut ctx.diagnostics);
    if style.border.is_none() {
        style.border = Some(RatatuiBorderSpec::Double);
    }
    if style.border_fg.is_none() {
        style.border_fg = Some(palette.accent);
    }
    if style.bg.is_none() && palette.bg_elevated != Color::Reset {
        style.bg = Some(palette.bg_elevated);
    }

    let modal_w = bounded_span(viewport.width.saturating_sub(6), 24, 64, viewport.width);
    let inner_w = modal_w.saturating_sub(4).max(1);
    let mut height_cache: HeightCache = HashMap::new();
    let mut content_h = 0u32;
    for &cid in &node.children {
        content_h = content_h.saturating_add(measure_node_height(
            store,
            cid,
            inner_w,
            session,
            &mut height_cache,
            0,
        ));
    }
    let gap = style.gap.unwrap_or(1);
    let child_count = u32::try_from(node.children.len()).unwrap_or(0);
    let max_h = viewport.height.saturating_sub(2).max(1);
    let min_h = 6u16.min(max_h);
    let total_h = u16::try_from(
        content_h
            .saturating_add(u32::from(gap).saturating_mul(child_count.saturating_sub(1)))
            .saturating_add(4),
    )
    .unwrap_or(max_h)
    .clamp(min_h, max_h);

    let modal_rect = centered_rect(viewport, modal_w, total_h);
    Clear.render(modal_rect, buf);
    ctx.suppress_background_interactions();
    ctx.node_rects.push((modal_rect, modal_id));

    let mut nested_modals = Vec::new();
    let mut nested_sheets = Vec::new();
    let mut nested_covers = Vec::new();
    let mut pass = RenderPass {
        store,
        session,
        palette,
        ctx,
        deferred_modals: &mut nested_modals,
        deferred_sheets: &mut nested_sheets,
        deferred_covers: &mut nested_covers,
        height_cache: &mut height_cache,
    };
    let inner = pass.apply_container_chrome(&node, modal_rect, buf, &style, true);
    let children = pass.layout_children(&node);
    pass.layout_vertical_children(&children, inner, buf, gap, 0);
}

fn render_sheet_overlay(
    store: &FyreStore,
    sheet_id: FyreNodeId,
    viewport: Rect,
    buf: &mut Buffer,
    session: &FyreTabSession,
    palette: ThemePalette,
    ctx: &mut RenderContext,
) {
    let Some(node) = store.node(sheet_id).cloned() else {
        return;
    };
    let mut style = session
        .modifier_registry
        .resolve_node_style(&node, &mut ctx.diagnostics);
    if style.border.is_none() {
        style.border = Some(RatatuiBorderSpec::Rounded);
    }
    if style.border_fg.is_none() {
        style.border_fg = Some(palette.accent_2);
    }
    if style.bg.is_none() && palette.bg_elevated != Color::Reset {
        style.bg = Some(palette.bg_elevated);
    }
    if style.title.is_none() {
        let handle = if palette.unicode { "─── Sheet ───" } else { "--- Sheet ---" };
        style.title = Some(node.attr("title").unwrap_or(handle).to_owned());
    }

    // Distinct bottom-anchored floating sheet (~65% height, inset horizontally, leaving parent header visible).
    let sheet_w = bounded_span(viewport.width.saturating_sub(4), 20, viewport.width, viewport.width);
    let max_h = viewport.height.saturating_sub(2).max(1);
    let min_h = 6u16.min(max_h);
    let pref_h = u16::try_from((u32::from(viewport.height) * 65) / 100).unwrap_or(max_h);
    let sheet_h = pref_h.clamp(min_h, max_h);
    let x = viewport.x + viewport.width.saturating_sub(sheet_w) / 2;
    let y = viewport.y + viewport.height.saturating_sub(sheet_h);
    let sheet_rect = Rect::new(x, y, sheet_w, sheet_h);

    Clear.render(sheet_rect, buf);
    ctx.suppress_background_interactions();
    ctx.node_rects.push((sheet_rect, sheet_id));

    let gap = style.gap.unwrap_or(1);
    let mut nested_modals = Vec::new();
    let mut nested_sheets = Vec::new();
    let mut nested_covers = Vec::new();
    let mut height_cache: HeightCache = HashMap::new();
    let mut pass = RenderPass {
        store,
        session,
        palette,
        ctx,
        deferred_modals: &mut nested_modals,
        deferred_sheets: &mut nested_sheets,
        deferred_covers: &mut nested_covers,
        height_cache: &mut height_cache,
    };
    let inner = pass.apply_container_chrome(&node, sheet_rect, buf, &style, true);
    let children = pass.layout_children(&node);
    pass.layout_vertical_children(&children, inner, buf, gap, 0);
}

fn render_fullscreen_cover_overlay(
    store: &FyreStore,
    cover_id: FyreNodeId,
    viewport: Rect,
    buf: &mut Buffer,
    session: &FyreTabSession,
    palette: ThemePalette,
    ctx: &mut RenderContext,
) {
    let Some(node) = store.node(cover_id).cloned() else {
        return;
    };
    let mut style = session
        .modifier_registry
        .resolve_node_style(&node, &mut ctx.diagnostics);
    if style.bg.is_none() && palette.bg_surface != Color::Reset {
        style.bg = Some(palette.bg_surface);
    }
    if style.border.is_none() {
        style.border = Some(RatatuiBorderSpec::Thick);
    }
    if style.border_fg.is_none() {
        style.border_fg = Some(palette.accent);
    }
    if style.title.is_none() {
        style.title = Some(
            node.attr("title")
                .unwrap_or("Full Screen Cover")
                .to_owned(),
        );
    }

    // Full-bleed cover clears and occupies the entire viewport.
    Clear.render(viewport, buf);
    ctx.suppress_background_interactions();
    ctx.node_rects.push((viewport, cover_id));

    let gap = style.gap.unwrap_or(1);
    let mut nested_modals = Vec::new();
    let mut nested_sheets = Vec::new();
    let mut nested_covers = Vec::new();
    let mut height_cache: HeightCache = HashMap::new();
    let mut pass = RenderPass {
        store,
        session,
        palette,
        ctx,
        deferred_modals: &mut nested_modals,
        deferred_sheets: &mut nested_sheets,
        deferred_covers: &mut nested_covers,
        height_cache: &mut height_cache,
    };
    let inner = pass.apply_container_chrome(&node, viewport, buf, &style, true);
    let children = pass.layout_children(&node);
    pass.layout_vertical_children(&children, inner, buf, gap, 0);
}

fn render_subtree_presentation(
    subtree: &FyreSubtreeNode,
    fullscreen: bool,
    viewport: Rect,
    buf: &mut Buffer,
    session: &FyreTabSession,
    palette: ThemePalette,
    ctx: &mut RenderContext,
) {
    let mut sub_store = FyreStore::new();
    sub_store.load_subtree(subtree);
    let Some(rid) = sub_store.root_id() else {
        return;
    };
    if fullscreen {
        render_fullscreen_cover_overlay(&sub_store, rid, viewport, buf, session, palette, ctx);
    } else {
        render_sheet_overlay(&sub_store, rid, viewport, buf, session, palette, ctx);
    }
}

fn render_node_highlight_overlay(
    store: &FyreStore,
    node_id: FyreNodeId,
    target: Rect,
    viewport: Rect,
    buf: &mut Buffer,
    palette: ThemePalette,
) {
    if target.width == 0 || target.height == 0 {
        return;
    }
    let hi_color = adapt_color(Color::Rgb(236, 72, 153), palette.depth);
    let hi_style = if palette.depth == FyreColorDepth::Mono {
        Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
    } else {
        Style::default().fg(Color::White).bg(hi_color).add_modifier(Modifier::BOLD)
    };
    let border_style = Style::default().fg(hi_color).add_modifier(Modifier::BOLD);

    let x_end = target.x.saturating_add(target.width).min(viewport.x.saturating_add(viewport.width));
    let y_end = target.y.saturating_add(target.height).min(viewport.y.saturating_add(viewport.height));
    for y in target.y..y_end {
        for x in target.x..x_end {
            let on_edge = x == target.x || x + 1 == x_end || y == target.y || y + 1 == y_end;
            if on_edge && let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_style(border_style);
            }
        }
    }

    let tag = store.node(node_id).map_or("Node", |n| n.tag.as_str());
    let id_suffix = store
        .node(node_id)
        .and_then(StoredNode::id_attr)
        .map_or_else(String::new, |id| format!("#{id}"));
    let badge = format!(" <{tag}{id_suffix}> {}x{} @({},{}) ", target.width, target.height, target.x, target.y);
    let badge_w = display_width(&badge).min(viewport.width);
    let badge_y = if target.y > viewport.y {
        target.y - 1
    } else if target.y.saturating_add(target.height) < viewport.y.saturating_add(viewport.height) {
        target.y.saturating_add(target.height)
    } else {
        target.y
    };
    let badge_x = target.x.min(viewport.x + viewport.width.saturating_sub(badge_w));
    Paragraph::new(Line::from(Span::styled(badge, hi_style)))
        .render(Rect::new(badge_x, badge_y, badge_w, 1), buf);
}

fn render_lifecycle_overlay(
    tpl: &fyre_bridge::FyreLifecycleTemplate,
    tier: FyreLifecycleTemplateTier,
    viewport: Rect,
    buf: &mut Buffer,
    session: &FyreTabSession,
    palette: ThemePalette,
    ctx: &mut RenderContext,
) {
    let mut tpl_store = FyreStore::new();
    tpl_store.load_subtree_with_id_offset(&tpl.root, LIFECYCLE_NODE_ID_BASE);

    let tier_badge = match tier {
        FyreLifecycleTemplateTier::LiveHead => "Tier 1 · Live <head>",
        FyreLifecycleTemplateTier::PersistedHead => "Tier 2 · Persisted <head>",
        FyreLifecycleTemplateTier::AppBundled => "Tier 3 · App-Bundled",
        FyreLifecycleTemplateTier::BuiltIn => "Tier 4 · Built-In",
    };

    let overlay_w = bounded_span(viewport.width.saturating_sub(4), 28, 66, viewport.width);
    let inner_w = overlay_w.saturating_sub(4).max(1);
    let mut height_cache: HeightCache = HashMap::new();
    let body_h = tpl_store.root_id().map_or(4, |rid| {
        measure_node_height(&tpl_store, rid, inner_w, session, &mut height_cache, 0)
    });
    let max_h = viewport.height.saturating_sub(2).max(1);
    let min_h = 7u16.min(max_h);
    let overlay_h = u16::try_from(body_h.saturating_add(4))
        .unwrap_or(max_h)
        .clamp(min_h, max_h);
    let rect = centered_rect(viewport, overlay_w, overlay_h);

    Clear.render(rect, buf);
    ctx.suppress_background_interactions();

    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(if palette.unicode {
            BorderType::Double
        } else {
            BorderType::Plain
        })
        .border_style(Style::default().fg(palette.warning).add_modifier(Modifier::BOLD))
        .title(Line::from(Span::styled(
            format!(" Lifecycle Overlay ({tier_badge}) "),
            Style::default()
                .fg(palette.warning)
                .add_modifier(Modifier::BOLD),
        )));
    if !palette.unicode {
        block = block.border_set(ASCII_BORDER);
    }
    if palette.bg_elevated != Color::Reset {
        block = block.style(Style::default().bg(palette.bg_elevated).fg(palette.fg));
    }
    let inner = block.inner(rect);
    block.render(rect, buf);

    let mut local_ctx = RenderContext {
        tick: session.tick,
        ..RenderContext::default()
    };
    let mut nested = Vec::new();
    let mut nested_sheets = Vec::new();
    let mut nested_covers = Vec::new();
    if let Some(rid) = tpl_store.root_id() {
        let mut pass = RenderPass {
            store: &tpl_store,
            session,
            palette,
            ctx: &mut local_ctx,
            deferred_modals: &mut nested,
            deferred_sheets: &mut nested_sheets,
            deferred_covers: &mut nested_covers,
            height_cache: &mut height_cache,
        };
        pass.render_node(rid, inner, buf, 0);
    }

    // Expose lifecycle overlay buttons for BOTH keyboard focus (Tab + Enter) and mouse clicks!
    for id in local_ctx.focus_order {
        ctx.push_focus_unique(id);
        if let Some(action) = tpl_store.node(id).and_then(|n| n.attr("action")) {
            ctx.lifecycle_focus_actions.push((id, action.to_owned()));
        }
    }
    for (hit_rect, id) in local_ctx.hit_rects {
        ctx.hit_rects.push((hit_rect, id));
        if let Some(action) = tpl_store.node(id).and_then(|n| n.attr("action")) {
            ctx.lifecycle_actions.push((hit_rect, action.to_owned()));
        }
    }
}

fn render_dialog_overlay(
    dialog: &fyre_bridge::FyreDialogRequest,
    viewport: Rect,
    buf: &mut Buffer,
    session: &FyreTabSession,
    palette: ThemePalette,
    ctx: &mut RenderContext,
) {
    let (title, message, has_cancel, has_input) = match &dialog.kind {
        FyreDialogKind::Alert(msg) => ("Alert", msg.as_str(), false, false),
        FyreDialogKind::Confirm(msg) => ("Confirm", msg.as_str(), true, false),
        FyreDialogKind::Prompt { message, .. } => ("Prompt", message.as_str(), true, true),
    };

    let dlg_w = bounded_span(viewport.width.saturating_sub(6), 28, 58, viewport.width);
    let dlg_h = if has_input { 10 } else { 8 }.min(viewport.height).max(1);
    let rect = centered_rect(viewport, dlg_w, dlg_h);

    Clear.render(rect, buf);
    ctx.suppress_background_interactions();

    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(palette.accent).add_modifier(Modifier::BOLD))
        .title(Line::from(Span::styled(
            format!(" {title} "),
            Style::default()
                .fg(palette.accent)
                .add_modifier(Modifier::BOLD),
        )));
    if !palette.unicode {
        block = block.border_set(ASCII_BORDER);
    }
    if palette.bg_elevated != Color::Reset {
        block = block.style(Style::default().bg(palette.bg_elevated).fg(palette.fg));
    }
    let inner = block.inner(rect);
    block.render(rect, buf);

    if inner.width < 4 || inner.height < 3 {
        return;
    }

    let chunks = if has_input {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(2),
                Constraint::Length(3),
                Constraint::Length(1),
            ])
            .split(inner)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(2), Constraint::Length(1)])
            .split(inner)
    };

    Paragraph::new(sanitize_terminal_multiline(message))
        .style(palette.text_style())
        .wrap(Wrap { trim: false })
        .render(chunks[0], buf);

    let btn_row = if has_input {
        let cursor = if palette.unicode { "▏" } else { "_" };
        let mut input_block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(palette.accent));
        if !palette.unicode {
            input_block = input_block.border_set(ASCII_BORDER);
        }
        let input_inner = input_block.inner(chunks[1]);
        input_block.render(chunks[1], buf);
        Paragraph::new(Line::from(vec![
            Span::styled(session.dialog_prompt_buffer.clone(), palette.text_style()),
            Span::styled(
                cursor,
                Style::default()
                    .fg(palette.accent)
                    .add_modifier(Modifier::BOLD),
            ),
        ]))
        .render(input_inner, buf);
        chunks[2]
    } else {
        chunks[1]
    };

    let ok_label = if has_input { "  Submit  " } else { "  OK  " };
    let cancel_label = "  Cancel  ";
    let ok_style = if session.dialog_selected_confirm || !has_cancel {
        palette.focus_style()
    } else {
        palette.muted_style()
    };
    let cancel_style = if !session.dialog_selected_confirm && has_cancel {
        palette.focus_style()
    } else {
        palette.muted_style()
    };

    let ok_w = u16::try_from(ok_label.len()).unwrap_or(8);
    let cancel_w = u16::try_from(cancel_label.len()).unwrap_or(10);
    let total_w = if has_cancel {
        ok_w + 2 + cancel_w
    } else {
        ok_w
    };
    let start_x = btn_row.x + btn_row.width.saturating_sub(total_w) / 2;

    let ok_rect = Rect::new(start_x, btn_row.y, ok_w.min(btn_row.width), 1);
    Paragraph::new(Line::from(Span::styled(ok_label, ok_style))).render(ok_rect, buf);
    ctx.dialog_ok_rect = Some(ok_rect);

    if has_cancel {
        let cx = start_x.saturating_add(ok_w).saturating_add(2);
        if cx < btn_row.x.saturating_add(btn_row.width) {
            let cancel_rect = Rect::new(
                cx,
                btn_row.y,
                cancel_w.min(btn_row.x.saturating_add(btn_row.width).saturating_sub(cx)),
                1,
            );
            Paragraph::new(Line::from(Span::styled(cancel_label, cancel_style)))
                .render(cancel_rect, buf);
            ctx.dialog_cancel_rect = Some(cancel_rect);
        }
    }
}

fn render_scrollbar_indicator(
    buf: &mut Buffer,
    area: Rect,
    scroll: u32,
    max_scroll: u32,
    content_height: u32,
    palette: ThemePalette,
) {
    let x = area.x + area.width - 1;
    let track_h = u64::from(area.height);
    if track_h == 0 || content_height == 0 {
        return;
    }
    let thumb_h = ((track_h * track_h) / u64::from(content_height))
        .max(1)
        .min(track_h);
    let max_offset = track_h.saturating_sub(thumb_h);
    let thumb_pos = if max_scroll == 0 {
        0
    } else {
        (u64::from(scroll) * max_offset) / u64::from(max_scroll)
    };
    let (track_sym, thumb_sym) = if palette.unicode {
        ("│", "┃")
    } else {
        ("|", "#")
    };
    for i in 0..track_h {
        let y = area.y + u16::try_from(i).unwrap_or(0);
        if let Some(cell) = buf.cell_mut((x, y)) {
            if i >= thumb_pos && i < thumb_pos + thumb_h {
                cell.set_symbol(thumb_sym).set_style(Style::default().fg(palette.accent));
            } else {
                cell.set_symbol(track_sym).set_style(palette.muted_style());
            }
        }
    }
}

/// Computes a centered sub-rectangle inside `area`.
#[must_use]
pub fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

/// Memoized, depth-bounded intrinsic height estimator returning unbounded `u32` row counts
/// (eliminating the 512-row ceiling and O(2^D) recursive re-measurement).
fn measure_node_height(
    store: &FyreStore,
    node_id: FyreNodeId,
    width: u16,
    session: &FyreTabSession,
    cache: &mut HeightCache,
    depth: usize,
) -> u32 {
    if width == 0 || depth > MAX_RENDER_DEPTH {
        return 0;
    }
    let Some(node) = store.node(node_id) else {
        return 0;
    };
    // Only memoize recursive container nodes; O(1) leaf widgets are faster to evaluate directly
    // than probing/inserting into a SipHash table for 10,000+ rows.
    let should_cache = node.kind == FyreNodeKind::Fragment
        || (node.kind == FyreNodeKind::Element
            && matches!(
                node.tag.as_str(),
                "vml"
                    | "body"
                    | "VStack"
                    | "LazyVStack"
                    | "Column"
                    | "ScrollView"
                    | "Block"
                    | "Card"
                    | "Panel"
                    | "RadioGroup"
                    | "HStack"
                    | "Row"
                    | "ZStack"
                    | "Overlay"
                    | "Center"
                    | "Grid"
                    | "Markdown"
                    | "Code"
            ));
    if should_cache && let Some(&cached) = cache.get(&(node_id, width)) {
        return cached;
    }
    let result = match node.kind {
        FyreNodeKind::Text => {
            let trimmed = node.text.trim();
            if trimmed.is_empty() {
                0
            } else {
                wrapped_line_count(trimmed, width)
            }
        }
        FyreNodeKind::Fragment => {
            measure_vertical_children(store, &node.children, width, 0, session, cache, depth + 1)
        }
        FyreNodeKind::Element => {
            // Instant O(1) fast path for unstyled single-line leaf text/list-item elements.
            if node.attributes.is_empty()
                && node.resolved_styles.is_empty()
                && node.inline_style.is_none()
            {
                match node.tag.as_str() {
                    "Text" | "Paragraph" | "Heading" | "Label" | "Line" | "Span" => {
                        let simple_str = if !node.text.is_empty() {
                            Some(node.text.as_str())
                        } else if node.children.len() == 1 {
                            store
                                .node(node.children[0])
                                .filter(|c| c.kind == FyreNodeKind::Text)
                                .map(|c| c.text.as_str())
                        } else {
                            None
                        };
                        if let Some(s) = simple_str
                            && s.is_ascii()
                            && s.len() <= usize::from(width)
                            && !s.contains('\n')
                        {
                            return 1;
                        }
                    }
                    "head" | "Modal" | "Popup" | "Sheet" | "FullScreenCover" => return 0,
                    "Spacer" | "Divider" | "Rule" | "Badge" | "Tag" | "StatusBadge" | "Image"
                    | "Button" | "Select" | "Option" | "Checkbox" | "Toggle" | "Switch"
                    | "RadioItem" | "Slider" | "Stepper" | "Tabs" | "Tab" | "Link" | "Gauge"
                    | "LineGauge" | "ProgressBar" | "ProgressView" | "Spinner"
                    | "PhaseAnimator" | "AnimatedCounter" | "Clear" | "ListItem" => return 1,
                    _ => {}
                }
            }

            let mut dummy = Vec::new();
            let style = session.modifier_registry.resolve_node_style(node, &mut dummy);
            if let Some(RatatuiSize::Fixed(h)) = style.height {
                let res = u32::from(h);
                if should_cache {
                    cache.insert((node_id, width), res);
                }
                return res;
            }
            if matches!(
                node.tag.as_str(),
                "head" | "Modal" | "Popup" | "Sheet" | "FullScreenCover"
            ) {
                if should_cache {
                    cache.insert((node_id, width), 0);
                }
                return 0;
            }

            let default_bordered = matches!(
                node.tag.as_str(),
                "Block" | "Card" | "Panel" | "List" | "Table"
            ) || (matches!(
                node.tag.as_str(),
                "TextInput" | "Input" | "TextField" | "TextArea" | "SearchBar"
            ) && style.border != Some(RatatuiBorderSpec::None));

            let border_spec = style.border.unwrap_or(if default_bordered {
                RatatuiBorderSpec::Rounded
            } else {
                RatatuiBorderSpec::None
            });
            let has_border = border_spec != RatatuiBorderSpec::None;
            let border_v: u32 = if has_border { 2 } else { 0 };
            let border_h: u16 = if has_border { 2 } else { 0 };
            let pad = style.padding.unwrap_or(if has_border && default_bordered {
                RatatuiPadding::symmetric(1, 0)
            } else {
                RatatuiPadding::default()
            });
            let inner_w = width
                .saturating_sub(border_h)
                .saturating_sub(pad.horizontal_total())
                .max(1);
            let chrome_v = border_v.saturating_add(u32::from(pad.vertical_total()));

            let content_h: u32 = match node.tag.as_str() {
                "LazyVStack" => {
                    let gap = u32::from(style.gap.unwrap_or(0));
                    if let Some(item_h) = node
                        .attr("itemHeight")
                        .or_else(|| node.attr("item-height"))
                        .and_then(|s| s.trim().parse::<u32>().ok())
                        .filter(|&h| h > 0)
                    {
                        let count = u32::try_from(
                            node.children
                                .iter()
                                .filter(|&&cid| {
                                    store.node(cid).is_some_and(|c| match c.kind {
                                        FyreNodeKind::Text => !c.text.trim().is_empty(),
                                        FyreNodeKind::Element => c.tag != "head",
                                        FyreNodeKind::Fragment => true,
                                    })
                                })
                                .count(),
                        )
                        .unwrap_or(0);
                        if count == 0 {
                            1
                        } else {
                            count
                                .saturating_mul(item_h)
                                .saturating_add(count.saturating_sub(1).saturating_mul(gap))
                        }
                    } else {
                        measure_vertical_children(
                            store,
                            &node.children,
                            inner_w,
                            gap,
                            session,
                            cache,
                            depth + 1,
                        )
                    }
                }
                "vml" | "body" | "VStack" | "Column" | "ScrollView" | "Block" | "Card" | "Panel"
                | "RadioGroup" => {
                    let gap = u32::from(style.gap.unwrap_or(0));
                    measure_vertical_children(
                        store,
                        &node.children,
                        inner_w,
                        gap,
                        session,
                        cache,
                        depth + 1,
                    )
                }
                "HStack" | "Row" => {
                    let visible: Vec<FyreNodeId> = node
                        .children
                        .iter()
                        .copied()
                        .filter(|&cid| {
                            store.node(cid).is_some_and(|c| match c.kind {
                                FyreNodeKind::Text => !c.text.trim().is_empty(),
                                FyreNodeKind::Element => c.tag != "head",
                                FyreNodeKind::Fragment => true,
                            })
                        })
                        .collect();
                    let count = u16::try_from(visible.len()).unwrap_or(1).max(1);
                    let gap = style.gap.unwrap_or(1);
                    let per_w = inner_w
                        .saturating_sub(gap.saturating_mul(count.saturating_sub(1)))
                        / count;
                    visible
                        .iter()
                        .map(|&cid| {
                            measure_node_height(
                                store,
                                cid,
                                per_w.max(1),
                                session,
                                cache,
                                depth + 1,
                            )
                        })
                        .max()
                        .unwrap_or(1)
                }
                "ZStack" | "Overlay" | "Center" => node
                    .children
                    .iter()
                    .map(|&cid| {
                        measure_node_height(store, cid, inner_w, session, cache, depth + 1)
                    })
                    .max()
                    .unwrap_or(1),
                "Grid" => {
                    let gap = style.gap.unwrap_or(1);
                    let cols = parse_grid_columns(node.attr("columns"), inner_w);
                    let num_cols = cols.len().max(1);
                    let col_rects = Layout::default()
                        .direction(Direction::Horizontal)
                        .spacing(gap)
                        .constraints(cols)
                        .split(Rect::new(0, 0, inner_w, 1));
                    let visible: Vec<FyreNodeId> = node
                        .children
                        .iter()
                        .copied()
                        .filter(|&cid| {
                            store
                                .node(cid)
                                .is_some_and(|c| c.kind == FyreNodeKind::Element && c.tag != "head")
                        })
                        .collect();
                    let mut total = 0u32;
                    let row_chunks: Vec<&[FyreNodeId]> = visible.chunks(num_cols).collect();
                    for (r_idx, row) in row_chunks.iter().enumerate() {
                        let mut rh = 1u32;
                        for (c_idx, &cid) in row.iter().enumerate() {
                            let cw = col_rects.get(c_idx).map_or(inner_w, |r| r.width);
                            rh = rh.max(measure_node_height(
                                store,
                                cid,
                                cw,
                                session,
                                cache,
                                depth + 1,
                            ));
                        }
                        total = total.saturating_add(rh);
                        if r_idx + 1 < row_chunks.len() {
                            total = total.saturating_add(u32::from(gap));
                        }
                    }
                    total
                }
                "Text" | "Paragraph" | "Heading" | "Label" | "Line" | "Span" => {
                    // Zero-allocation fast path for simple single-line text elements (O(1) per row
                    // in 10,000+ row LazyVStack / VStack feeds).
                    if node.attributes.is_empty() {
                        let simple_str = if !node.text.is_empty() {
                            Some(node.text.as_str())
                        } else if node.children.len() == 1 {
                            store
                                .node(node.children[0])
                                .filter(|c| c.kind == FyreNodeKind::Text)
                                .map(|c| c.text.as_str())
                        } else {
                            None
                        };
                        if let Some(s) = simple_str
                            && s.is_ascii()
                            && s.len() <= usize::from(inner_w)
                            && !s.contains('\n')
                        {
                            1
                        } else {
                            let txt = if !node.text.is_empty() {
                                node.text.clone()
                            } else {
                                store.text_content(node.id)
                            };
                            wrapped_line_count(&txt, inner_w)
                        }
                    } else {
                        let txt = if let Some(ctx_key) = node.attr("context") {
                            session
                                .context_value(ctx_key)
                                .unwrap_or_else(|| store.text_content(node.id))
                        } else if !node.text.is_empty() {
                            node.text.clone()
                        } else {
                            store.text_content(node.id)
                        };
                        let formatted = apply_text_formatter(node, &txt);
                        wrapped_line_count(&formatted, inner_w)
                    }
                }
                "Markdown" => {
                    let raw = store.text_content(node.id);
                    let lines = parse_markdown_lines(&raw, ThemePalette::from_session(session));
                    let mut total = 0u32;
                    for line in lines {
                        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
                        total = total.saturating_add(wrapped_line_count(&text, inner_w));
                    }
                    total.max(1)
                }
                "Code" => {
                    let raw = store.text_content(node.id);
                    let mut total: u32 = 0;
                    for line in raw.lines() {
                        total = total.saturating_add(wrapped_line_count(
                            &format!(" {line} "),
                            inner_w,
                        ));
                    }
                    total.max(1)
                }
                "List" => {
                    let count = node
                        .children
                        .iter()
                        .filter(|&&cid| {
                            store
                                .node(cid)
                                .is_some_and(|c| c.kind == FyreNodeKind::Element)
                        })
                        .count();
                    u32::try_from(count.max(1)).unwrap_or(u32::MAX)
                }
                "Table" => {
                    let mut has_header = node.attr("headers").is_some();
                    let mut rows = 0usize;
                    for &cid in &node.children {
                        if let Some(c) = store.node(cid)
                            && c.kind == FyreNodeKind::Element
                            && c.tag == "Row"
                        {
                            if c.attr("header").is_some_and(vml_parser::parse_bool_attr) {
                                has_header = true;
                            } else {
                                rows += 1;
                            }
                        }
                    }
                    let hdr_h: u32 = if has_header { 2 } else { 0 };
                    hdr_h.saturating_add(u32::try_from(rows.max(1)).unwrap_or(u32::MAX))
                }
                "TextArea" => u32::from(
                    node.attr("rows")
                        .and_then(|s| s.trim().parse::<u16>().ok())
                        .unwrap_or(4)
                        .clamp(2, 24),
                ),
                "AsyncImage" => 6,
                "Sparkline" => 3,
                "BarChart" => 7,
                "Canvas" => 10,
                "Spacer" | "Divider" | "Rule" | "Badge" | "Tag" | "StatusBadge" | "Image"
                | "Button" | "TextInput" | "Input" | "TextField" | "SearchBar" | "Select"
                | "Option" | "Checkbox" | "Toggle" | "Switch" | "RadioItem" | "Slider"
                | "Stepper" | "Tabs" | "Tab" | "Link" | "Gauge" | "LineGauge" | "ProgressBar"
                | "ProgressView" | "Spinner" | "PhaseAnimator" | "AnimatedCounter" | "Clear"
                | "ListItem" => 1,
                _ => 1,
            };

            let computed = content_h.saturating_add(chrome_v).max(1);
            match style.height {
                Some(RatatuiSize::Min(m)) => computed.max(u32::from(m)),
                Some(RatatuiSize::Max(m)) => computed.min(u32::from(m)),
                _ => computed,
            }
        }
    };
    if should_cache {
        cache.insert((node_id, width), result);
    }
    result
}

fn measure_vertical_children(
    store: &FyreStore,
    children: &[FyreNodeId],
    width: u16,
    gap: u32,
    session: &FyreTabSession,
    cache: &mut HeightCache,
    depth: usize,
) -> u32 {
    let mut total = 0u32;
    let mut visible_count = 0u32;
    for &cid in children {
        let h = measure_node_height(store, cid, width, session, cache, depth);
        if h > 0 {
            if visible_count > 0 {
                total = total.saturating_add(gap);
            }
            total = total.saturating_add(h);
            visible_count = visible_count.saturating_add(1);
        }
    }
    total.max(1)
}

fn measure_inline_width(
    store: &FyreStore,
    node_id: FyreNodeId,
    style: &RatatuiResolvedStyle,
) -> u16 {
    if let Some(RatatuiSize::Fixed(w)) = style.width {
        return w;
    }
    let Some(node) = store.node(node_id) else {
        return 1;
    };
    let raw = node
        .attr("label")
        .map(str::to_owned)
        .unwrap_or_else(|| store.text_content(node_id).trim().to_owned());
    let base = display_width(&raw);
    match node.tag.as_str() {
        "Button" => base.saturating_add(5),
        "Badge" | "Tag" => base.saturating_add(2),
        "StatusBadge" => base.saturating_add(5),
        "Image" => base.saturating_add(4),
        "Link" => base.saturating_add(3),
        "Checkbox" | "RadioItem" => base.saturating_add(5),
        "Toggle" | "Switch" => base.saturating_add(7),
        "Select" => base.saturating_add(8),
        "Spinner" => base.saturating_add(3),
        _ => base.max(4),
    }
}

fn wrapped_line_count(text: &str, width: u16) -> u32 {
    let w = usize::from(width.max(1));
    let mut lines = 0usize;
    for raw_line in text.split('\n') {
        let cols = usize::from(display_width(raw_line));
        if cols == 0 {
            lines += 1;
        } else {
            lines += cols.div_ceil(w);
        }
    }
    u32::try_from(lines.max(1)).unwrap_or(u32::MAX)
}

fn parse_grid_columns(raw: Option<&str>, width: u16) -> Vec<Constraint> {
    let Some(spec) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return if width < 64 {
            vec![Constraint::Fill(1)]
        } else {
            vec![Constraint::Fill(1), Constraint::Fill(1)]
        };
    };

    if let Ok(n) = spec.parse::<usize>() {
        let cols = if width < 66 && n > 1 {
            1
        } else if width < 82 && n > 2 {
            2
        } else {
            n.clamp(1, 6)
        };
        return vec![Constraint::Fill(1); cols];
    }

    let parsed: Vec<Constraint> = spec
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|s| !s.is_empty())
        .map(|tok| {
            crate::style::parse_size(tok)
                .map_or(Constraint::Fill(1), RatatuiSize::to_constraint)
        })
        .collect();

    if parsed.is_empty() || (width < 66 && parsed.len() > 1) {
        vec![Constraint::Fill(1)]
    } else {
        parsed
    }
}

fn parse_ratio_attr(node: &StoredNode, diagnostics: &mut Vec<FyreDiagnostic>) -> f64 {
    let has_explicit_numeric = node.attr("ratio").is_some()
        || node.attr("percent").is_some()
        || node.attr("value").is_some();
    let aria = node.aria_attributes();
    if !has_explicit_numeric
        && let Some(now) = aria.value_now
    {
        let min = aria.value_min.unwrap_or(0.0);
        let max = aria.value_max.unwrap_or(if now > 1.0 { 100.0 } else { 1.0 });
        if (max - min).abs() > f64::EPSILON {
            return ((now - min) / (max - min)).clamp(0.0, 1.0);
        }
    }
    if let Some(n) = node.control_state.as_ref().and_then(FyreControlState::as_number) {
        let min = node
            .control_state
            .as_ref()
            .and_then(FyreControlState::min)
            .unwrap_or(0.0);
        let max = node
            .control_state
            .as_ref()
            .and_then(FyreControlState::max)
            .unwrap_or(if n > 1.0 { 100.0 } else { 1.0 });
        if (max - min).abs() > f64::EPSILON {
            return ((n - min) / (max - min)).clamp(0.0, 1.0);
        }
        return n.clamp(0.0, 1.0);
    }
    if node.attr("ratio").is_some() {
        return SafeAttributes::clamped_f64(node, "ratio", 0.0, 1.0, 0.0, diagnostics);
    }
    if node.attr("percent").is_some() {
        let p = SafeAttributes::clamped_f64(node, "percent", 0.0, 100.0, 0.0, diagnostics);
        return (p / 100.0).clamp(0.0, 1.0);
    }
    if node.attr("value").is_some() {
        let v = SafeAttributes::finite_f64(node, "value", 0.0, diagnostics);
        let max = if node.attr("max").is_some() {
            SafeAttributes::non_negative_f64(node, "max", 100.0, diagnostics).max(f64::EPSILON)
        } else if v > 1.0 {
            100.0
        } else {
            1.0
        };
        return (v / max).clamp(0.0, 1.0);
    }
    0.0
}

fn apply_text_formatter(node: &StoredNode, raw: &str) -> String {
    let Some(fmt) = node.attr("format") else {
        return raw.to_owned();
    };
    let Ok(val) = raw.trim().parse::<f64>() else {
        return raw.to_owned();
    };
    let decimals = node
        .attr("decimals")
        .and_then(|s| s.parse::<usize>().ok());

    match fmt.trim().to_ascii_lowercase().as_str() {
        "currency" => {
            let symbol = match node.attr("currency").unwrap_or("USD").to_ascii_uppercase().as_str() {
                "EUR" => "€",
                "GBP" => "£",
                "JPY" => "¥",
                _ => "$",
            };
            let dec = decimals.unwrap_or(if symbol == "¥" { 0 } else { 2 });
            format!("{symbol}{}", format_float_grouped(val, dec))
        }
        "percent" => {
            let pct = if val.abs() <= 1.0 { val * 100.0 } else { val };
            let dec = decimals.unwrap_or(1);
            format!("{:.dec$}%", pct)
        }
        "number" => {
            let dec = decimals.unwrap_or(0);
            format_float_grouped(val, dec)
        }
        _ => raw.to_owned(),
    }
}

fn format_float_grouped(val: f64, decimals: usize) -> String {
    let formatted = format!("{val:.decimals$}");
    let (sign, rest) = formatted
        .strip_prefix('-')
        .map_or(("", formatted.as_str()), |r| ("-", r));
    let (int_part, frac_part) = rest.split_once('.').map_or((rest, None), |(i, f)| (i, Some(f)));
    let grouped = group_digits(int_part);
    match frac_part {
        Some(f) => format!("{sign}{grouped}.{f}"),
        None => format!("{sign}{grouped}"),
    }
}

fn format_int_grouped(val: i64) -> String {
    let s = val.to_string();
    let (sign, digits) = s.strip_prefix('-').map_or(("", s.as_str()), |r| ("-", r));
    format!("{sign}{}", group_digits(digits))
}

fn group_digits(digits: &str) -> String {
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    let len = digits.len();
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn parse_markdown_lines(raw: &str, palette: ThemePalette) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut in_code_fence = false;

    for raw_line in raw.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence {
            let mut style = Style::default();
            if palette.accent_2 != Color::Reset {
                style = style.fg(palette.accent_2);
            }
            if palette.bg_elevated != Color::Reset {
                style = style.bg(palette.bg_elevated);
            }
            lines.push(Line::from(Span::styled(format!("  {raw_line}"), style)));
            continue;
        }
        if let Some(h1) = trimmed.strip_prefix("# ") {
            lines.push(Line::from(Span::styled(
                h1.to_owned(),
                Style::default()
                    .fg(palette.accent)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            )));
        } else if let Some(h2) = trimmed.strip_prefix("## ") {
            lines.push(Line::from(Span::styled(
                h2.to_owned(),
                Style::default()
                    .fg(palette.accent_2)
                    .add_modifier(Modifier::BOLD),
            )));
        } else if let Some(h3) = trimmed.strip_prefix("### ") {
            lines.push(Line::from(Span::styled(
                h3.to_owned(),
                Style::default()
                    .fg(palette.fg)
                    .add_modifier(Modifier::BOLD),
            )));
        } else if let Some(quote) = trimmed.strip_prefix("> ") {
            let bar = if palette.unicode { "▎ " } else { "| " };
            lines.push(Line::from(vec![
                Span::styled(bar, Style::default().fg(palette.accent)),
                Span::styled(
                    quote.to_owned(),
                    palette.muted_style().add_modifier(Modifier::ITALIC),
                ),
            ]));
        } else if let Some(bullet) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            let glyph = if palette.unicode { " • " } else { " * " };
            let mut spans = vec![Span::styled(glyph, Style::default().fg(palette.accent))];
            spans.extend(parse_inline_markdown(bullet, palette));
            lines.push(Line::from(spans));
        } else {
            lines.push(Line::from(parse_inline_markdown(trimmed, palette)));
        }
    }

    if lines.is_empty() {
        lines.push(Line::from(""));
    }
    lines
}

fn parse_inline_markdown(input: &str, palette: ThemePalette) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut rest = input;
    while !rest.is_empty() {
        let next_bold = rest.find("**");
        let next_code = rest.find('`');
        let next_italic = find_single_asterisk(rest);

        let earliest = [
            next_bold.map(|i| (i, 0u8)),
            next_code.map(|i| (i, 1u8)),
            next_italic.map(|i| (i, 2u8)),
        ]
        .into_iter()
        .flatten()
        .min_by_key(|&(i, _)| i);

        let Some((pos, kind)) = earliest else {
            spans.push(Span::styled(rest.to_owned(), palette.text_style()));
            break;
        };

        if pos > 0 {
            spans.push(Span::styled(rest[..pos].to_owned(), palette.text_style()));
        }

        match kind {
            0 => {
                let after = &rest[pos + 2..];
                if let Some(end) = after.find("**") {
                    spans.push(Span::styled(
                        after[..end].to_owned(),
                        palette.text_style().add_modifier(Modifier::BOLD),
                    ));
                    rest = &after[end + 2..];
                } else {
                    spans.push(Span::styled("**", palette.text_style()));
                    rest = after;
                }
            }
            1 => {
                let after = &rest[pos + 1..];
                if let Some(end) = after.find('`') {
                    let mut cstyle = Style::default();
                    if palette.accent_2 != Color::Reset {
                        cstyle = cstyle.fg(palette.accent_2);
                    }
                    if palette.bg_elevated != Color::Reset {
                        cstyle = cstyle.bg(palette.bg_elevated);
                    }
                    spans.push(Span::styled(format!(" {} ", &after[..end]), cstyle));
                    rest = &after[end + 1..];
                } else {
                    spans.push(Span::styled("`", palette.text_style()));
                    rest = after;
                }
            }
            _ => {
                let after = &rest[pos + 1..];
                if let Some(end) = after.find('*') {
                    spans.push(Span::styled(
                        after[..end].to_owned(),
                        palette.text_style().add_modifier(Modifier::ITALIC),
                    ));
                    rest = &after[end + 1..];
                } else {
                    spans.push(Span::styled("*", palette.text_style()));
                    rest = after;
                }
            }
        }
    }
    spans
}

fn find_single_asterisk(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'*' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                i += 2;
                continue;
            }
            return Some(i);
        }
        i += 1;
    }
    None
}

enum CanvasSpec {
    Line {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        color: Color,
    },
    Rect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        color: Color,
    },
    Circle {
        x: f64,
        y: f64,
        radius: f64,
        color: Color,
    },
    Points {
        coords: Vec<(f64, f64)>,
        color: Color,
    },
}

fn parse_bounds(
    node: &StoredNode,
    primary_attr: &str,
    alt_attr: &str,
    default: [f64; 2],
    diagnostics: &mut Vec<FyreDiagnostic>,
) -> [f64; 2] {
    let Some((attr_name, raw)) = node
        .attr(primary_attr)
        .map(|v| (primary_attr, v))
        .or_else(|| node.attr(alt_attr).map(|v| (alt_attr, v)))
    else {
        return default;
    };
    if let Some((a, b)) = raw.split_once(',')
        && let (Ok(min), Ok(max)) = (a.trim().parse::<f64>(), b.trim().parse::<f64>())
        && min.is_finite()
        && max.is_finite()
        && min < max
    {
        return [min, max];
    }
    diagnostics.push(
        FyreDiagnostic::warning(
            diag_codes::ATTR_SANITIZED,
            format!(
                "Sanitized invalid canvas bounds {attr_name}=\"{raw}\" on <{}> (using {:?}).",
                node.tag, default
            ),
        )
        .with_node(node.id),
    );
    default
}

fn parse_canvas_shape(
    node: &StoredNode,
    palette: ThemePalette,
    tick: u64,
    x_bounds: [f64; 2],
    diagnostics: &mut Vec<FyreDiagnostic>,
) -> Option<CanvasSpec> {
    let color = node
        .attr("color")
        .and_then(parse_color)
        .map(|c| adapt_color(c, palette.depth))
        .unwrap_or(palette.accent);

    match node.tag.as_str() {
        "CanvasLine" => Some(CanvasSpec::Line {
            x1: SafeAttributes::finite_f64(node, "x1", -50.0, diagnostics),
            y1: SafeAttributes::finite_f64(node, "y1", 0.0, diagnostics),
            x2: SafeAttributes::finite_f64(node, "x2", 50.0, diagnostics),
            y2: SafeAttributes::finite_f64(node, "y2", 0.0, diagnostics),
            color,
        }),
        "CanvasRect" => Some(CanvasSpec::Rect {
            x: SafeAttributes::finite_f64(node, "x", -20.0, diagnostics),
            y: SafeAttributes::finite_f64(node, "y", -15.0, diagnostics),
            width: SafeAttributes::non_negative_f64(node, "width", 40.0, diagnostics),
            height: SafeAttributes::non_negative_f64(node, "height", 30.0, diagnostics),
            color,
        }),
        "CanvasCircle" => Some(CanvasSpec::Circle {
            x: SafeAttributes::finite_f64(node, "x", 0.0, diagnostics),
            y: SafeAttributes::finite_f64(node, "y", 0.0, diagnostics),
            radius: SafeAttributes::non_negative_f64(node, "radius", 25.0, diagnostics),
            color,
        }),
        "CanvasWave" => {
            let amp = SafeAttributes::finite_f64(node, "amplitude", 32.0, diagnostics);
            let freq = SafeAttributes::finite_f64(node, "frequency", 0.06, diagnostics);
            let base_phase = SafeAttributes::finite_f64(node, "phase", 0.0, diagnostics);
            let animate = node
                .attr("animate")
                .is_some_and(vml_parser::parse_bool_attr)
                && !palette.reduced_motion;
            #[allow(clippy::cast_precision_loss)]
            let phase = if animate {
                base_phase + (tick as f64) * 0.25
            } else {
                base_phase
            };
            let steps = 160usize;
            let span = x_bounds[1] - x_bounds[0];
            let mut coords = Vec::with_capacity(steps + 1);
            for i in 0..=steps {
                #[allow(clippy::cast_precision_loss)]
                let t = i as f64 / steps as f64;
                let x = x_bounds[0] + t * span;
                let y = amp * (x * freq + phase).sin();
                if x.is_finite() && y.is_finite() {
                    coords.push((x, y));
                }
            }
            Some(CanvasSpec::Points { coords, color })
        }
        "CanvasOrbit" => {
            let cx = SafeAttributes::finite_f64(node, "cx", 0.0, diagnostics);
            let cy = SafeAttributes::finite_f64(node, "cy", 0.0, diagnostics);
            let rx = SafeAttributes::non_negative_f64(node, "rx", 55.0, diagnostics);
            let ry = SafeAttributes::non_negative_f64(node, "ry", 32.0, diagnostics);
            let animate = node
                .attr("animate")
                .map(vml_parser::parse_bool_attr)
                .unwrap_or(true)
                && !palette.reduced_motion;
            #[allow(clippy::cast_precision_loss)]
            let head = if animate { (tick as f64) * 0.22 } else { 0.0 };
            let mut coords = Vec::with_capacity(24);
            for i in 0..24 {
                #[allow(clippy::cast_precision_loss)]
                let angle = head - (i as f64) * 0.14;
                let x = cx + rx * angle.cos();
                let y = cy + ry * angle.sin();
                if x.is_finite() && y.is_finite() {
                    coords.push((x, y));
                }
            }
            Some(CanvasSpec::Points { coords, color })
        }
        _ => None,
    }
}
