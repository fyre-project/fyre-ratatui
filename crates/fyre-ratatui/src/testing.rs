//! Deterministic `TestBackend` rendering helpers for snapshot tests and headless CLI dumps.

use std::fmt::Write as _;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

use crate::engine::FyreTabSession;
use crate::renderer::{RenderContext, render_session};

/// Renders `session` into an offscreen Ratatui [`TestBackend`] buffer of `width × height`.
#[must_use]
pub fn render_to_buffer(
    session: &FyreTabSession,
    width: u16,
    height: u16,
) -> (Buffer, RenderContext) {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("TestBackend terminal init cannot fail");
    let mut ctx = RenderContext::default();
    terminal
        .draw(|frame| {
            let area = frame.area();
            render_session(frame, area, session, &mut ctx);
        })
        .expect("TestBackend draw cannot fail");
    (terminal.backend().buffer().clone(), ctx)
}

/// Renders `session` to a clean plain-text string using Ratatui's [`TestBackend`].
#[must_use]
pub fn render_to_string(session: &FyreTabSession, width: u16, height: u16) -> String {
    let (buf, _) = render_to_buffer(session, width, height);
    buffer_to_string(&buf)
}

/// Renders `session` to an ANSI TrueColor escape-coded string using Ratatui's [`TestBackend`].
#[must_use]
pub fn render_to_ansi(session: &FyreTabSession, width: u16, height: u16) -> String {
    let (buf, _) = render_to_buffer(session, width, height);
    buffer_to_ansi(&buf)
}

/// Converts any Ratatui [`Buffer`] to a plain-text multi-line string (trimming trailing spaces).
#[must_use]
pub fn buffer_to_string(buf: &Buffer) -> String {
    let area = buf.area;
    let mut out = String::with_capacity(usize::from(area.width) * usize::from(area.height));
    for y in area.y..area.y.saturating_add(area.height) {
        let mut line = String::with_capacity(usize::from(area.width));
        for x in area.x..area.x.saturating_add(area.width) {
            if let Some(cell) = buf.cell((x, y)) {
                line.push_str(cell.symbol());
            }
        }
        out.push_str(line.trim_end());
        if y + 1 < area.y.saturating_add(area.height) {
            out.push('\n');
        }
    }
    out
}

/// Converts any Ratatui [`Buffer`] into a full ANSI SGR TrueColor / 256-color / 16-color string.
#[must_use]
pub fn buffer_to_ansi(buf: &Buffer) -> String {
    let area = buf.area;
    let mut out = String::with_capacity(usize::from(area.width) * usize::from(area.height) * 4);
    for y in area.y..area.y.saturating_add(area.height) {
        let mut last_style: Option<(Color, Color, Modifier)> = None;
        for x in area.x..area.x.saturating_add(area.width) {
            let Some(cell) = buf.cell((x, y)) else {
                continue;
            };
            let cur = (cell.fg, cell.bg, cell.modifier);
            if last_style != Some(cur) {
                write_sgr(&mut out, cell.fg, cell.bg, cell.modifier);
                last_style = Some(cur);
            }
            out.push_str(cell.symbol());
        }
        out.push_str("\x1b[0m");
        if y + 1 < area.y.saturating_add(area.height) {
            out.push('\n');
        }
    }
    out
}

fn write_sgr(out: &mut String, fg: Color, bg: Color, mods: Modifier) {
    out.push_str("\x1b[0");
    if mods.contains(Modifier::BOLD) {
        out.push_str(";1");
    }
    if mods.contains(Modifier::DIM) {
        out.push_str(";2");
    }
    if mods.contains(Modifier::ITALIC) {
        out.push_str(";3");
    }
    if mods.contains(Modifier::UNDERLINED) {
        out.push_str(";4");
    }
    if mods.contains(Modifier::SLOW_BLINK) {
        out.push_str(";5");
    }
    if mods.contains(Modifier::REVERSED) {
        out.push_str(";7");
    }
    if mods.contains(Modifier::CROSSED_OUT) {
        out.push_str(";9");
    }
    write_color_code(out, fg, false);
    write_color_code(out, bg, true);
    out.push('m');
}

fn write_color_code(out: &mut String, color: Color, is_bg: bool) {
    let base = if is_bg { 40 } else { 30 };
    let bright = if is_bg { 100 } else { 90 };
    let ext = if is_bg { 48 } else { 38 };
    match color {
        Color::Reset => {}
        Color::Black => {
            let _ = write!(out, ";{base}");
        }
        Color::Red => {
            let _ = write!(out, ";{}", base + 1);
        }
        Color::Green => {
            let _ = write!(out, ";{}", base + 2);
        }
        Color::Yellow => {
            let _ = write!(out, ";{}", base + 3);
        }
        Color::Blue => {
            let _ = write!(out, ";{}", base + 4);
        }
        Color::Magenta => {
            let _ = write!(out, ";{}", base + 5);
        }
        Color::Cyan => {
            let _ = write!(out, ";{}", base + 6);
        }
        Color::Gray => {
            let _ = write!(out, ";{}", base + 7);
        }
        Color::DarkGray => {
            let _ = write!(out, ";{bright}");
        }
        Color::LightRed => {
            let _ = write!(out, ";{}", bright + 1);
        }
        Color::LightGreen => {
            let _ = write!(out, ";{}", bright + 2);
        }
        Color::LightYellow => {
            let _ = write!(out, ";{}", bright + 3);
        }
        Color::LightBlue => {
            let _ = write!(out, ";{}", bright + 4);
        }
        Color::LightMagenta => {
            let _ = write!(out, ";{}", bright + 5);
        }
        Color::LightCyan => {
            let _ = write!(out, ";{}", bright + 6);
        }
        Color::White => {
            let _ = write!(out, ";{}", bright + 7);
        }
        Color::Indexed(idx) => {
            let _ = write!(out, ";{ext};5;{idx}");
        }
        Color::Rgb(r, g, b) => {
            let _ = write!(out, ";{ext};2;{r};{g};{b}");
        }
    }
}
