//! Responsive Ratatui 0.30.2 interactive Showcase shell (`ShowcaseApp`) with adaptive sidebar,
//! compact narrow route strip, live telemetry header, Source Inspector modal, and headless dumps.

use fyre_bridge::{FyreColorDepth, FyreColorScheme};
use fyre_ratatui::{
    VML_MEDIA_TYPE, adapt_color, buffer_to_ansi, buffer_to_string, centered_rect, display_width,
    profile_color_depth, profile_cols, profile_rows, profile_unicode, render_session,
};
use ratatui::backend::TestBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::border;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use ratatui::{Frame, Terminal};

use crate::controller::{InspectorTab, ShellFocus, ShowcaseController};
use crate::routes::ShowcaseRoute;

/// Terminal width threshold below which the 28-col left sidebar collapses into a sleek top bar.
pub const SIDEBAR_BREAKPOINT_COLS: u16 = 90;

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

/// Top-level Ratatui TUI Showcase application wrapper around [`ShowcaseController`].
pub struct ShowcaseApp {
    /// Stateful route, host, focus, and input controller.
    pub controller: ShowcaseController,
}

impl ShowcaseApp {
    /// Wraps a [`ShowcaseController`] into a [`ShowcaseApp`].
    #[must_use]
    pub const fn new(controller: ShowcaseController) -> Self {
        Self { controller }
    }

    /// Renders the complete Showcase shell (sidebar or compact top bar + header + live VML canvas +
    /// footer + optional Source Inspector modal) into a Ratatui [`Frame`].
    pub fn draw(&mut self, frame: &mut Frame<'_>) {
        let area = frame.area();
        if area.width < 10 || area.height < 6 {
            return;
        }

        let profile = self.controller.session().client_profile.clone();
        let theme = ShellTheme::from_profile(
            profile.color_scheme,
            profile_color_depth(&profile),
            profile_unicode(&profile),
        );

        // Paint shell background in Light mode for clean high contrast.
        if theme.bg != Color::Reset {
            let fill = Style::default().bg(theme.bg).fg(theme.fg);
            let buf = frame.buffer_mut();
            for y in area.y..area.y.saturating_add(area.height) {
                for x in area.x..area.x.saturating_add(area.width) {
                    if let Some(cell) = buf.cell_mut((x, y)) {
                        cell.set_style(fill);
                    }
                }
            }
        }

        self.controller.sidebar_hits.clear();
        self.controller.header_inspector_hit = None;
        self.controller.header_preset_hit = None;
        self.controller.compact_prev_hit = None;
        self.controller.compact_next_hit = None;
        self.controller.scroll_cue_hit = None;
        self.controller.inspector_tab_hits.clear();
        self.controller.inspector_copy_hit = None;
        self.controller.inspector_close_hit = None;

        let is_wide = area.width >= SIDEBAR_BREAKPOINT_COLS;
        if is_wide {
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(28), Constraint::Min(30)])
                .split(area);

            self.draw_sidebar(frame, cols[0], theme);
            self.draw_main_column(frame, cols[1], theme, true);
        } else {
            let rows = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(2),
                    Constraint::Length(2),
                    Constraint::Min(3),
                    Constraint::Length(1),
                ])
                .split(area);

            self.draw_compact_route_bar(frame, rows[0], theme);
            self.draw_header_bar(frame, rows[1], theme, false);
            self.draw_vml_canvas(frame, rows[2], theme);
            self.draw_footer_bar(frame, rows[3], theme, false);
        }

        // Persist render diagnostics & ARIA live announcements back to the session store.
        self.controller.commit_render_diagnostics();

        // Source Inspector modal (`i` key or header `[i]` click).
        if self.controller.inspector_open {
            self.draw_source_inspector(frame, area, theme);
        }
    }

    /// Renders a deterministic headless frame via Ratatui's [`TestBackend`] and returns either
    /// plain text (`ansi == false`) or ANSI TrueColor escapes (`ansi == true`).
    #[must_use]
    pub fn render_dump(&mut self, width: u16, height: u16, ansi: bool) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("TestBackend init cannot fail");
        terminal
            .draw(|frame| self.draw(frame))
            .expect("TestBackend draw cannot fail");
        let buf = terminal.backend().buffer();
        if ansi {
            buffer_to_ansi(buf)
        } else {
            buffer_to_string(buf)
        }
    }

    fn draw_main_column(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        theme: ShellTheme,
        wide: bool,
    ) {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(3),
                Constraint::Length(1),
            ])
            .split(area);

        self.draw_header_bar(frame, rows[0], theme, wide);
        self.draw_vml_canvas(frame, rows[1], theme);
        self.draw_footer_bar(frame, rows[2], theme, wide);
    }

    fn draw_sidebar(&mut self, frame: &mut Frame<'_>, area: Rect, theme: ShellTheme) {
        let focused = self.controller.focus_area == ShellFocus::Sidebar;
        let border_fg = if focused { theme.accent } else { theme.border };
        let title_line = if theme.unicode && theme.depth != FyreColorDepth::Mono {
            Line::from(vec![
                Span::raw(" "),
                Span::styled("◆", Style::default().fg(theme.ember_crimson)),
                Span::styled("▲", Style::default().fg(theme.ember_coral)),
                Span::styled("▴", Style::default().fg(theme.ember_amber)),
                Span::styled(
                    " fyre ",
                    Style::default()
                        .fg(theme.brand_fg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("· ratatui ", Style::default().fg(theme.fg_muted)),
            ])
        } else {
            Line::from(vec![
                Span::styled(
                    " * fyre ",
                    Style::default()
                        .fg(theme.brand_fg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("· ratatui ", Style::default().fg(theme.fg_muted)),
            ])
        };

        let mut block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(border_fg))
            .title(title_line);
        if !theme.unicode {
            block = block.border_set(ASCII_BORDER);
        }
        let inner = block.inner(area);
        frame.render_widget(block, area);

        if inner.width < 4 || inner.height < 3 {
            return;
        }

        let sections = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(2)])
            .split(inner);

        let routes_area = sections[0];
        let active_idx = self.controller.current_route.index();
        let visible_rows = usize::from(routes_area.height);
        let scroll_start = if active_idx >= visible_rows {
            active_idx + 1 - visible_rows
        } else {
            0
        };

        for (offset, &route) in ShowcaseRoute::ALL
            .iter()
            .skip(scroll_start)
            .take(visible_rows)
            .enumerate()
        {
            let y = routes_area
                .y
                .saturating_add(u16::try_from(offset).unwrap_or(0));
            let row_rect = Rect::new(routes_area.x, y, routes_area.width, 1);
            self.controller.sidebar_hits.push((row_rect, route));

            let is_active = route == self.controller.current_route;
            let prefix = if is_active {
                if theme.unicode { "▸ " } else { "> " }
            } else {
                "  "
            };
            let style = if is_active {
                theme.active_pill_style()
            } else {
                Style::default().fg(theme.fg)
            };
            let label = format!("{prefix}{}", route.sidebar_label());
            frame.render_widget(Paragraph::new(Line::from(Span::styled(label, style))), row_rect);
        }

        // Bottom sidebar media-type badge.
        let badge_area = sections[1];
        let sep = if theme.unicode {
            "─".repeat(usize::from(badge_area.width))
        } else {
            "-".repeat(usize::from(badge_area.width))
        };
        let footer = Text::from(vec![
            Line::from(Span::styled(sep, Style::default().fg(theme.border))),
            Line::from(Span::styled(
                format!(" {VML_MEDIA_TYPE}"),
                Style::default()
                    .fg(theme.accent_2)
                    .add_modifier(Modifier::BOLD),
            )),
        ]);
        frame.render_widget(Paragraph::new(footer), badge_area);
    }

    fn draw_compact_route_bar(&mut self, frame: &mut Frame<'_>, area: Rect, theme: ShellTheme) {
        let route = self.controller.current_route;
        let idx = route.index() + 1;
        let total = ShowcaseRoute::ALL.len();
        let focused = self.controller.focus_area == ShellFocus::Sidebar;

        let brand_style = Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD);
        let active_style = theme.active_pill_style();
        let muted = Style::default().fg(theme.fg_muted);

        let top_rect = Rect::new(area.x, area.y, area.width, 1);
        let left_arrow = if theme.unicode { "◀ " } else { "< " };
        let right_arrow = if theme.unicode { " ▶" } else { " >" };
        let prev_route = route.prev();
        let next_route = route.next();
        let brand = "FYRE ";
        let counter_str = format!("[{idx:02}/{total:02}] ");
        let active_str = format!(" {} ", route.short_label());

        let prev_x = area
            .x
            .saturating_add(display_width(brand))
            .saturating_add(display_width(&counter_str));
        let left_w = display_width(left_arrow);
        let active_w = display_width(&active_str);
        let next_x = prev_x.saturating_add(left_w).saturating_add(active_w);
        let right_w = display_width(right_arrow);

        if prev_x < area.x.saturating_add(area.width) {
            self.controller.compact_prev_hit = Some(Rect::new(
                prev_x,
                area.y,
                left_w.min(area.x.saturating_add(area.width).saturating_sub(prev_x)),
                1,
            ));
        }
        if next_x < area.x.saturating_add(area.width) {
            self.controller.compact_next_hit = Some(Rect::new(
                next_x,
                area.y,
                right_w.min(area.x.saturating_add(area.width).saturating_sub(next_x)),
                1,
            ));
        }

        let line = Line::from(vec![
            Span::styled(brand, brand_style),
            Span::styled(
                counter_str,
                if focused {
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD)
                } else {
                    muted
                },
            ),
            Span::styled(left_arrow, Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)),
            Span::styled(active_str, active_style),
            Span::styled(right_arrow, Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)),
            Span::styled(
                format!("  [{} / {}]", prev_route.short_label(), next_route.short_label()),
                muted,
            ),
        ]);
        frame.render_widget(Paragraph::new(line), top_rect);

        if area.height >= 2 {
            let sep_rect = Rect::new(area.x, area.y + 1, area.width, 1);
            let rule = if theme.unicode {
                "─".repeat(usize::from(area.width))
            } else {
                "-".repeat(usize::from(area.width))
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(rule, Style::default().fg(theme.border)))),
                sep_rect,
            );
        }
    }

    fn draw_header_bar(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        theme: ShellTheme,
        wide: bool,
    ) {
        let session = self.controller.session();
        let route = self.controller.current_route;
        let nodes = session.store.node_count();
        let rev = session.store.revision();
        let diff_ms = session.last_commit_ms();
        let diags = session.store.all_diagnostics().len();
        let scheme = session.client_profile.color_scheme.as_str();
        let current_url = session.current_url.clone();
        let cols_w = profile_cols(&session.client_profile);
        let rows_h = profile_rows(&session.client_profile);
        let preset_short = self
            .controller
            .state
            .lock()
            .map(|s| s.active_preset.short_label())
            .unwrap_or("Desktop");
        let diag_style = if diags > 0 {
            Style::default()
                .fg(theme.warning)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.success)
        };

        let preset_pill = format!(" [{preset_short}] ");
        let insp_pill = if self.controller.inspector_open { " [i*] " } else { " [i] " };
        let preset_w = display_width(&preset_pill);
        let insp_w = display_width(insp_pill);
        let pills_w = preset_w.saturating_add(1).saturating_add(insp_w);

        let pill_style = Style::default()
            .fg(theme.accent_2)
            .add_modifier(Modifier::BOLD);
        let insp_style = if self.controller.inspector_open {
            theme.active_pill_style()
        } else {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        };

        if wide && area.height >= 3 {
            let mut block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(theme.border));
            if !theme.unicode {
                block = block.border_set(ASCII_BORDER);
            }
            let inner = block.inner(area);
            frame.render_widget(block, area);

            let line = Line::from(vec![
                Span::styled(
                    format!(" {} ", route.title()),
                    Style::default()
                        .fg(theme.fg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(current_url, Style::default().fg(theme.accent)),
                Span::styled(" │ ", Style::default().fg(theme.border)),
                Span::styled(
                    format!("N:{nodes} R:{rev} {diff_ms:.2}ms "),
                    Style::default().fg(theme.fg_muted),
                ),
                Span::styled(format!("Diags:{diags}"), diag_style),
                Span::styled(
                    format!(" · {scheme} {cols_w}×{rows_h}"),
                    Style::default().fg(theme.fg_muted),
                ),
            ]);

            if inner.width > pills_w + 8 {
                let left_rect = Rect::new(inner.x, inner.y, inner.width - pills_w, 1);
                let preset_rect = Rect::new(inner.x + inner.width - pills_w, inner.y, preset_w, 1);
                let insp_rect = Rect::new(inner.x + inner.width - insp_w, inner.y, insp_w, 1);
                frame.render_widget(Paragraph::new(line), left_rect);
                frame.render_widget(Paragraph::new(Line::from(Span::styled(preset_pill, pill_style))), preset_rect);
                frame.render_widget(Paragraph::new(Line::from(Span::styled(insp_pill, insp_style))), insp_rect);
                self.controller.header_preset_hit = Some(preset_rect);
                self.controller.header_inspector_hit = Some(insp_rect);
            } else {
                frame.render_widget(Paragraph::new(line), inner);
            }
        } else {
            let compact_line = Line::from(vec![
                Span::styled(
                    format!("{} ", route.title()),
                    Style::default()
                        .fg(theme.fg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("({current_url} · N:{nodes} · D:{diags})"),
                    if diags > 0 { diag_style } else { Style::default().fg(theme.fg_muted) },
                ),
            ]);
            if area.width > pills_w + 6 {
                let left_rect = Rect::new(area.x, area.y, area.width - pills_w, 1);
                let preset_rect = Rect::new(area.x + area.width - pills_w, area.y, preset_w, 1);
                let insp_rect = Rect::new(area.x + area.width - insp_w, area.y, insp_w, 1);
                frame.render_widget(Paragraph::new(compact_line), left_rect);
                frame.render_widget(Paragraph::new(Line::from(Span::styled(preset_pill, pill_style))), preset_rect);
                frame.render_widget(Paragraph::new(Line::from(Span::styled(insp_pill, insp_style))), insp_rect);
                self.controller.header_preset_hit = Some(preset_rect);
                self.controller.header_inspector_hit = Some(insp_rect);
            } else {
                frame.render_widget(Paragraph::new(compact_line), Rect::new(area.x, area.y, area.width, 1));
            }
            if area.height >= 2 {
                let rule = if theme.unicode {
                    "─".repeat(usize::from(area.width))
                } else {
                    "-".repeat(usize::from(area.width))
                };
                frame.render_widget(
                    Paragraph::new(Line::from(Span::styled(rule, Style::default().fg(theme.border)))),
                    Rect::new(area.x, area.y + 1, area.width, 1),
                );
            }
        }
    }

    fn draw_vml_canvas(&mut self, frame: &mut Frame<'_>, area: Rect, theme: ShellTheme) {
        self.controller.content_area = area;
        let inner = if area.width > 4 {
            Rect::new(area.x + 1, area.y, area.width - 2, area.height)
        } else {
            area
        };
        let tab_id = self.controller.tab_id;
        let session = self
            .controller
            .engine
            .session(tab_id)
            .expect("showcase tab exists");
        render_session(frame, inner, session, &mut self.controller.render_ctx);
        // If a modal/sheet/lifecycle overlay became active, prevent stale background focus.
        if self.controller.render_ctx.modal_active {
            let order = &self.controller.render_ctx.focus_order;
            let cur_focus = self.controller.session().focused_node;
            if cur_focus.is_none_or(|fid| !order.contains(&fid)) {
                let first = order.first().copied();
                self.controller.session_mut().focused_node = first;
            }
        }
        // Sync ARIA live region announcement immediately so footer displays it on frame 1.
        self.controller.session_mut().aria_live_announcement = self
            .controller
            .render_ctx
            .aria_live_announcements
            .last()
            .cloned();

        // Render clickable bottom `"↓ N more lines"` scroll cue whenever content extends below viewport.
        let remaining = self
            .controller
            .render_ctx
            .max_scroll
            .saturating_sub(self.controller.render_ctx.scroll_offset);
        if remaining > 0 && !self.controller.render_ctx.modal_active && area.height >= 2 && area.width >= 20 {
            let arrow = if theme.unicode { "↓" } else { "v" };
            let cue = format!(" {arrow} {remaining} more lines ");
            let cue_w = display_width(&cue).min(area.width.saturating_sub(2));
            let cue_rect = Rect::new(
                area.x + area.width.saturating_sub(cue_w + 2),
                area.y + area.height - 1,
                cue_w,
                1,
            );
            let cue_style = if theme.depth == FyreColorDepth::Mono {
                Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
            } else {
                Style::default()
                    .fg(adapt_color(Color::Rgb(15, 23, 42), theme.depth))
                    .bg(theme.warning)
                    .add_modifier(Modifier::BOLD)
            };
            frame.render_widget(Paragraph::new(Line::from(Span::styled(cue, cue_style))), cue_rect);
            self.controller.scroll_cue_hit = Some(cue_rect);
        }
    }

    fn draw_footer_bar(&self, frame: &mut Frame<'_>, area: Rect, theme: ShellTheme, wide: bool) {
        let key_style = Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD);
        let lbl_style = Style::default().fg(theme.fg_muted);
        let dot = if theme.unicode { " · " } else { " | " };

        let aria_msg = self.controller.session().aria_live_announcement.as_deref();
        let spans = if let Some(announcement) = aria_msg {
            vec![
                Span::raw(" "),
                Span::styled(
                    format!("ARIA: {announcement}"),
                    Style::default().fg(theme.success).add_modifier(Modifier::BOLD),
                ),
                Span::styled(dot, lbl_style),
                Span::styled("Tab", key_style),
                Span::styled(" Focus", lbl_style),
                Span::styled(dot, lbl_style),
                Span::styled("[/]", key_style),
                Span::styled(" Nav", lbl_style),
                Span::styled(dot, lbl_style),
                Span::styled("i", key_style),
                Span::styled(" Src", lbl_style),
                Span::styled(dot, lbl_style),
                Span::styled("q", key_style),
                Span::styled(" Quit", lbl_style),
            ]
        } else if wide {
            vec![
                Span::raw(" "),
                Span::styled("↑/↓", key_style),
                Span::styled(" Nav/Scroll", lbl_style),
                Span::styled(dot, lbl_style),
                Span::styled("Tab", key_style),
                Span::styled(" Focus", lbl_style),
                Span::styled(dot, lbl_style),
                Span::styled("Enter", key_style),
                Span::styled(" Activate", lbl_style),
                Span::styled(dot, lbl_style),
                Span::styled("[/]", key_style),
                Span::styled(" Prev/Next", lbl_style),
                Span::styled(dot, lbl_style),
                Span::styled("i", key_style),
                Span::styled(" Source", lbl_style),
                Span::styled(dot, lbl_style),
                Span::styled("r", key_style),
                Span::styled(" Reload", lbl_style),
                Span::styled(dot, lbl_style),
                Span::styled("q", key_style),
                Span::styled(" Quit", lbl_style),
            ]
        } else {
            vec![
                Span::styled("[/] ", key_style),
                Span::styled("Nav  ", lbl_style),
                Span::styled("Tab ", key_style),
                Span::styled("Focus  ", lbl_style),
                Span::styled("Enter ", key_style),
                Span::styled("Act  ", lbl_style),
                Span::styled("i ", key_style),
                Span::styled("Src  ", lbl_style),
                Span::styled("r ", key_style),
                Span::styled("Rld  ", lbl_style),
                Span::styled("q ", key_style),
                Span::styled("Quit", lbl_style),
            ]
        };
        let mut footer_style = Style::default();
        let line = if self.controller.haptics_flash_ticks > 0 {
            let flash_style = if theme.depth == FyreColorDepth::Mono {
                Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
            } else {
                Style::default()
                    .fg(adapt_color(Color::Rgb(15, 23, 42), theme.depth))
                    .bg(theme.warning)
                    .add_modifier(Modifier::BOLD)
            };
            footer_style = flash_style;
            let mut flash_spans = vec![Span::styled(" [BELL] ", flash_style)];
            flash_spans.extend(spans);
            Line::from(flash_spans)
        } else {
            if theme.bg_bar != Color::Reset {
                footer_style = footer_style.bg(theme.bg_bar);
            }
            Line::from(spans)
        };
        frame.render_widget(Paragraph::new(line).style(footer_style), area);
    }

    fn draw_source_inspector(&mut self, frame: &mut Frame<'_>, viewport: Rect, theme: ShellTheme) {
        let max_w = viewport.width.saturating_sub(2).clamp(1, 98);
        let min_w = 24u16.min(max_w);
        let w = viewport
            .width
            .saturating_sub(6)
            .clamp(min_w, max_w)
            .min(viewport.width);
        let max_h = viewport.height.saturating_sub(2).clamp(1, 30);
        let min_h = 8u16.min(max_h);
        let h = viewport
            .height
            .saturating_sub(4)
            .clamp(min_h, max_h)
            .min(viewport.height);
        let rect = centered_rect(viewport, w, h);

        frame.render_widget(Clear, rect);

        let mut block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Double)
            .border_style(Style::default().fg(theme.accent).add_modifier(Modifier::BOLD))
            .title(Line::from(Span::styled(
                " Source Inspector (Tab/1-3/Click · c Copy · ↑/↓ Scroll · Esc/i Close) ",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            )));
        if !theme.unicode {
            block = block.border_set(ASCII_BORDER);
        }
        if theme.bg_bar != Color::Reset {
            block = block.style(Style::default().bg(theme.bg_bar).fg(theme.fg));
        }
        let inner = block.inner(rect);
        frame.render_widget(block, rect);

        if inner.width < 8 || inner.height < 4 {
            return;
        }

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(2), Constraint::Min(1)])
            .split(inner);

        let copy_label = if self.controller.inspector_copied_ticks > 0 {
            " [Copied!] "
        } else {
            " [Copy] "
        };
        let close_label = if theme.unicode { " [×] " } else { " [X] " };
        let copy_w = display_width(copy_label);
        let close_w = display_width(close_label);
        let right_needed = copy_w.saturating_add(1).saturating_add(close_w);

        let full_tabs: [(InspectorTab, &str); 3] = [
            (InspectorTab::Vml, " [1] VML "),
            (InspectorTab::RatatuiVss, " [2] ratatui.vss "),
            (InspectorTab::TokensVss, " [3] tokens.vss "),
        ];
        let compact_tabs: [(InspectorTab, &str); 3] = [
            (InspectorTab::Vml, " [1] VML "),
            (InspectorTab::RatatuiVss, " [2] VSS "),
            (InspectorTab::TokensVss, " [3] Tok "),
        ];
        let tabs_width = |list: &[(InspectorTab, &str); 3]| -> u16 {
            list.iter()
                .map(|(_, l)| display_width(l))
                .sum::<u16>()
                .saturating_add(2)
        };
        let full_w = tabs_width(&full_tabs);
        let compact_w = tabs_width(&compact_tabs);

        let (tabs, actions_on_second_row) =
            if chunks[0].width >= full_w.saturating_add(1).saturating_add(right_needed) {
                (full_tabs, false)
            } else if chunks[0].width >= compact_w.saturating_add(1).saturating_add(right_needed) {
                (compact_tabs, false)
            } else {
                (compact_tabs, chunks[0].height >= 2)
            };

        let max_x = chunks[0].x.saturating_add(chunks[0].width);
        let tabs_limit_x = if !actions_on_second_row && chunks[0].width >= right_needed {
            max_x.saturating_sub(right_needed.saturating_add(1))
        } else {
            max_x
        };

        // Render clickable Inspector tab pills without overlapping right-aligned actions.
        let mut cursor_x = chunks[0].x;
        for (tab, label) in tabs {
            let tw = display_width(label);
            if cursor_x >= tabs_limit_x {
                break;
            }
            let draw_w = tw.min(tabs_limit_x.saturating_sub(cursor_x));
            let pill_rect = Rect::new(cursor_x, chunks[0].y, draw_w, 1);
            let style = if self.controller.inspector_tab == tab {
                theme.active_pill_style()
            } else {
                Style::default().fg(theme.fg_muted)
            };
            frame.render_widget(Paragraph::new(Line::from(Span::styled(label, style))), pill_rect);
            self.controller.inspector_tab_hits.push((pill_rect, tab));
            cursor_x = cursor_x.saturating_add(draw_w).saturating_add(1);
        }

        let actions_y = if actions_on_second_row {
            chunks[0].y.saturating_add(1)
        } else {
            chunks[0].y
        };
        if chunks[0].width >= right_needed {
            let copy_x = max_x.saturating_sub(right_needed);
            let close_x = max_x.saturating_sub(close_w);
            let copy_rect = Rect::new(copy_x, actions_y, copy_w, 1);
            let close_rect = Rect::new(close_x, actions_y, close_w, 1);
            let copy_style = if self.controller.inspector_copied_ticks > 0 {
                Style::default().fg(theme.success).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.warning).add_modifier(Modifier::BOLD)
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(copy_label, copy_style))),
                copy_rect,
            );
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    close_label,
                    Style::default().fg(theme.fg_muted).add_modifier(Modifier::BOLD),
                ))),
                close_rect,
            );
            self.controller.inspector_copy_hit = Some(copy_rect);
            self.controller.inspector_close_hit = Some(close_rect);
        }

        let is_vml = self.controller.inspector_tab == InspectorTab::Vml;
        let (_label, source) = self.controller.inspector_source();
        let all_lines: Vec<Line<'static>> = source
            .lines()
            .enumerate()
            .map(|(i, content)| {
                let mut spans = vec![Span::styled(
                    format!("{:>3} │ ", i + 1),
                    Style::default().fg(theme.fg_muted),
                )];
                if is_vml {
                    spans.extend(highlight_vml_line(content, theme));
                } else {
                    spans.extend(highlight_vss_line(content, theme));
                }
                Line::from(spans)
            })
            .collect();

        let scroll = self
            .controller
            .inspector_scroll
            .min(u16::try_from(all_lines.len().saturating_sub(1)).unwrap_or(0));
        let para = Paragraph::new(Text::from(all_lines)).scroll((scroll, 0));
        frame.render_widget(para, chunks[1]);
    }
}

/// Tokenized VML 2.0 syntax highlighter for the Source Inspector.
fn highlight_vml_line(line: &str, theme: ShellTheme) -> Vec<Span<'static>> {
    let trimmed = line.trim_start();
    if trimmed.starts_with("<!--") {
        return vec![Span::styled(
            line.to_owned(),
            Style::default().fg(theme.fg_muted).add_modifier(Modifier::ITALIC),
        )];
    }
    if trimmed.starts_with("<!doctype") || trimmed.starts_with("<!DOCTYPE") {
        return vec![Span::styled(
            line.to_owned(),
            Style::default().fg(theme.accent_2).add_modifier(Modifier::BOLD),
        )];
    }

    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut in_tag = false;
    let mut expecting_tag_name = false;

    while i < bytes.len() {
        if !in_tag {
            if bytes[i] == b'<' {
                in_tag = true;
                expecting_tag_name = true;
                let start = i;
                i += 1;
                if i < bytes.len() && (bytes[i] == b'/' || bytes[i] == b'!') {
                    i += 1;
                }
                spans.push(Span::styled(
                    line[start..i].to_owned(),
                    Style::default().fg(theme.border),
                ));
            } else {
                let start = i;
                while i < bytes.len() && bytes[i] != b'<' {
                    i += 1;
                }
                spans.push(Span::styled(line[start..i].to_owned(), Style::default().fg(theme.fg)));
            }
        } else if bytes[i] == b'>' || (bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'>') {
            let start = i;
            i += if bytes[i] == b'/' { 2 } else { 1 };
            in_tag = false;
            expecting_tag_name = false;
            spans.push(Span::styled(
                line[start..i].to_owned(),
                Style::default().fg(theme.border),
            ));
        } else if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != q {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            spans.push(Span::styled(
                line[start..i].to_owned(),
                Style::default().fg(theme.success),
            ));
        } else if bytes[i].is_ascii_whitespace() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            spans.push(Span::raw(line[start..i].to_owned()));
        } else if bytes[i] == b'=' {
            spans.push(Span::styled("=".to_owned(), Style::default().fg(theme.fg_muted)));
            i += 1;
        } else {
            let start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'=' | b'>' | b'/' | b'"' | b'\'')
            {
                i += 1;
            }
            let style = if expecting_tag_name {
                expecting_tag_name = false;
                Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.warning)
            };
            spans.push(Span::styled(line[start..i].to_owned(), style));
        }
    }
    spans
}

/// Tokenized VSS 1.0 syntax highlighter for the Source Inspector.
fn highlight_vss_line(line: &str, theme: ShellTheme) -> Vec<Span<'static>> {
    let trimmed = line.trim_start();
    if trimmed.starts_with("/*") || trimmed.starts_with('*') || trimmed.starts_with("//") {
        return vec![Span::styled(
            line.to_owned(),
            Style::default().fg(theme.fg_muted).add_modifier(Modifier::ITALIC),
        )];
    }

    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != b {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            spans.push(Span::styled(
                line[start..i].to_owned(),
                Style::default().fg(theme.success),
            ));
        } else if b == b'@' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
                i += 1;
            }
            spans.push(Span::styled(
                line[start..i].to_owned(),
                Style::default().fg(theme.accent_2).add_modifier(Modifier::BOLD),
            ));
        } else if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            let start = i;
            i += 2;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_') {
                i += 1;
            }
            spans.push(Span::styled(
                line[start..i].to_owned(),
                Style::default().fg(theme.warning),
            ));
        } else if b == b'#' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_') {
                i += 1;
            }
            spans.push(Span::styled(
                line[start..i].to_owned(),
                Style::default().fg(theme.ember_coral).add_modifier(Modifier::BOLD),
            ));
        } else if matches!(b, b'{' | b'}' | b'(' | b')' | b';' | b':') {
            spans.push(Span::styled(
                line[i..=i].to_owned(),
                Style::default().fg(theme.fg_muted),
            ));
            i += 1;
        } else if b.is_ascii_alphabetic() || b == b'.' || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_' | b'.'))
            {
                i += 1;
            }
            let tok = &line[start..i];
            let next_is_paren = i < bytes.len() && bytes[i] == b'(';
            let style = if tok.starts_with('.') {
                Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)
            } else if next_is_paren {
                Style::default().fg(theme.accent)
            } else {
                Style::default().fg(theme.fg)
            };
            spans.push(Span::styled(tok.to_owned(), style));
        } else {
            let start = i;
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                let is_special = matches!(
                    c,
                    b'"' | b'\'' | b'@' | b'#' | b'{' | b'}' | b'(' | b')' | b';' | b':' | b'.' | b'_'
                ) || c.is_ascii_alphabetic()
                    || (c == b'-' && bytes.get(i + 1) == Some(&b'-'));
                if is_special {
                    break;
                }
                i += 1;
            }
            spans.push(Span::styled(line[start..i].to_owned(), Style::default().fg(theme.fg)));
        }
    }
    spans
}

#[derive(Debug, Clone, Copy)]
struct ShellTheme {
    fg: Color,
    fg_muted: Color,
    brand_fg: Color,
    ember_crimson: Color,
    ember_coral: Color,
    ember_amber: Color,
    bg: Color,
    bg_bar: Color,
    border: Color,
    accent: Color,
    accent_2: Color,
    success: Color,
    warning: Color,
    depth: FyreColorDepth,
    unicode: bool,
}

impl ShellTheme {
    fn from_profile(scheme: FyreColorScheme, depth: FyreColorDepth, unicode: bool) -> Self {
        let c = |color: Color| adapt_color(color, depth);
        let ember_crimson = c(Color::Rgb(217, 38, 78));
        let ember_coral = c(Color::Rgb(255, 90, 31));
        let ember_amber = c(Color::Rgb(255, 183, 3));
        match scheme {
            FyreColorScheme::Dark => Self {
                fg: c(Color::Rgb(226, 232, 240)),
                fg_muted: c(Color::Rgb(148, 163, 184)),
                brand_fg: c(Color::Rgb(248, 250, 252)),
                ember_crimson,
                ember_coral,
                ember_amber,
                bg: Color::Reset,
                bg_bar: c(Color::Rgb(15, 23, 42)),
                border: c(Color::Rgb(71, 85, 105)),
                accent: c(Color::Rgb(56, 189, 248)),
                accent_2: c(Color::Rgb(167, 139, 250)),
                success: c(Color::Rgb(74, 222, 128)),
                warning: c(Color::Rgb(251, 191, 36)),
                depth,
                unicode,
            },
            FyreColorScheme::Light => Self {
                fg: c(Color::Rgb(15, 23, 42)),
                fg_muted: c(Color::Rgb(71, 85, 105)),
                brand_fg: c(Color::Rgb(15, 17, 23)),
                ember_crimson,
                ember_coral,
                ember_amber,
                bg: c(Color::Rgb(248, 250, 252)),
                bg_bar: c(Color::Rgb(226, 232, 240)),
                border: c(Color::Rgb(148, 163, 184)),
                accent: c(Color::Rgb(2, 132, 199)),
                accent_2: c(Color::Rgb(124, 58, 237)),
                success: c(Color::Rgb(22, 163, 74)),
                warning: c(Color::Rgb(217, 119, 6)),
                depth,
                unicode,
            },
        }
    }

    fn active_pill_style(&self) -> Style {
        if self.depth == FyreColorDepth::Mono {
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::default()
                .fg(adapt_color(Color::Rgb(15, 23, 42), self.depth))
                .bg(self.accent)
                .add_modifier(Modifier::BOLD)
        }
    }
}
