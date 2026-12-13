//! Responsive Ratatui 0.30.2 interactive Showcase shell (`ShowcaseApp`) with adaptive sidebar,
//! compact narrow route strip, live telemetry header, Source Inspector modal, and headless dumps.

use fyre_bridge::{FyreColorDepth, FyreColorScheme, VML_MEDIA_TYPE};
use fyre_ratatui::{
    adapt_color, buffer_to_ansi, buffer_to_string, centered_rect, render_session,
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
        let theme = ShellTheme::from_profile(profile.color_scheme, profile.color_depth, profile.unicode);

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
            self.draw_vml_canvas(frame, rows[2]);
            self.draw_footer_bar(frame, rows[3], theme, false);
        }

        // Persist render diagnostics back to the session store & resiliency screen.
        self.controller.commit_render_diagnostics();

        // Source Inspector modal (`i` key).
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
        self.draw_vml_canvas(frame, rows[1]);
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

        let line = Line::from(vec![
            Span::styled("FYRE ", brand_style),
            Span::styled(
                format!("[{idx:02}/{total:02}] "),
                if focused {
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD)
                } else {
                    muted
                },
            ),
            Span::styled(left_arrow, muted),
            Span::styled(format!(" {} ", route.short_label()), active_style),
            Span::styled(right_arrow, muted),
            Span::styled(
                format!("  [{} / {}]  ([ / ] switch)", prev_route.short_label(), next_route.short_label()),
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
        &self,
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
        let diag_style = if diags > 0 {
            Style::default()
                .fg(theme.warning)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.success)
        };

        let line = Line::from(vec![
            Span::styled(
                format!(" {} ", route.title()),
                Style::default()
                    .fg(theme.fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                session.current_url.clone(),
                Style::default().fg(theme.accent),
            ),
            Span::styled(" │ ", Style::default().fg(theme.border)),
            Span::styled(
                format!("N:{nodes} R:{rev} {diff_ms:.2}ms "),
                Style::default().fg(theme.fg_muted),
            ),
            Span::styled(format!("Diags:{diags}"), diag_style),
            Span::styled(
                format!(" · {scheme} {}×{}", session.client_profile.cols, session.client_profile.rows),
                Style::default().fg(theme.fg_muted),
            ),
        ]);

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
            frame.render_widget(Paragraph::new(line), inner);
        } else {
            let compact_line = Line::from(vec![
                Span::styled(
                    format!("{} ", route.title()),
                    Style::default()
                        .fg(theme.fg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("({} · N:{nodes} · D:{diags})", session.current_url),
                    if diags > 0 { diag_style } else { Style::default().fg(theme.fg_muted) },
                ),
            ]);
            frame.render_widget(Paragraph::new(compact_line), Rect::new(area.x, area.y, area.width, 1));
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

    fn draw_vml_canvas(&mut self, frame: &mut Frame<'_>, area: Rect) {
        self.controller.content_area = area;
        let inner = if area.width > 4 {
            Rect::new(area.x + 1, area.y, area.width - 2, area.height)
        } else {
            area
        };
        let session = self
            .controller
            .engine
            .session(self.controller.tab_id)
            .expect("showcase tab exists")
            .clone();
        render_session(frame, inner, &session, &mut self.controller.render_ctx);
    }

    fn draw_footer_bar(&self, frame: &mut Frame<'_>, area: Rect, theme: ShellTheme, wide: bool) {
        let key_style = Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD);
        let lbl_style = Style::default().fg(theme.fg_muted);
        let dot = if theme.unicode { " · " } else { " | " };

        let line = if wide {
            Line::from(vec![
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
            ])
        } else {
            Line::from(vec![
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
            ])
        };

        let mut footer_style = Style::default();
        if theme.bg_bar != Color::Reset {
            footer_style = footer_style.bg(theme.bg_bar);
        }
        frame.render_widget(Paragraph::new(line).style(footer_style), area);
    }

    fn draw_source_inspector(&self, frame: &mut Frame<'_>, viewport: Rect, theme: ShellTheme) {
        let w = viewport.width.saturating_sub(6).clamp(32, 98).min(viewport.width);
        let h = viewport.height.saturating_sub(4).clamp(10, 30).min(viewport.height);
        let rect = centered_rect(viewport, w, h);

        frame.render_widget(Clear, rect);

        let mut block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Double)
            .border_style(Style::default().fg(theme.accent).add_modifier(Modifier::BOLD))
            .title(Line::from(Span::styled(
                " Source Inspector (Tab/1-3 switch · ↑/↓ scroll · Esc/i close) ",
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

        let tab_pill = |tab: InspectorTab, label: &str| {
            if self.controller.inspector_tab == tab {
                Span::styled(format!(" {label} "), theme.active_pill_style())
            } else {
                Span::styled(format!(" {label} "), Style::default().fg(theme.fg_muted))
            }
        };
        let tabs_line = Line::from(vec![
            tab_pill(InspectorTab::Vml, "[1] VML"),
            Span::raw("  "),
            tab_pill(InspectorTab::RatatuiVss, "[2] ratatui.vss"),
            Span::raw("  "),
            tab_pill(InspectorTab::TokensVss, "[3] tokens.vss"),
        ]);
        frame.render_widget(Paragraph::new(tabs_line), chunks[0]);

        let (_label, source) = self.controller.inspector_source();
        let all_lines: Vec<Line<'static>> = source
            .lines()
            .enumerate()
            .map(|(i, content)| {
                let num = Span::styled(
                    format!("{:>3} │ ", i + 1),
                    Style::default().fg(theme.fg_muted),
                );
                let code_color = if content.trim_start().starts_with('<')
                    || content.trim_start().starts_with('@')
                {
                    theme.accent
                } else if content.trim_start().starts_with("/*")
                    || content.trim_start().starts_with("<!--")
                {
                    theme.fg_muted
                } else {
                    theme.fg
                };
                Line::from(vec![num, Span::styled(content.to_owned(), Style::default().fg(code_color))])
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
