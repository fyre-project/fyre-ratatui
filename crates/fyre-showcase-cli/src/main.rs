//! Fyre Ratatui Interactive Showcase CLI (`fyre-ratatui` binary).
//!
//! Supports full interactive crossterm TUI mode as well as deterministic headless `--dump`
//! rendering via Ratatui's `TestBackend`.

use std::io::{self, Stdout};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use fyre_bridge::{FyreClientProfile, VML_MEDIA_TYPE, VSS_MEDIA_TYPE};
use fyre_showcase_kit::{ShowcaseApp, ShowcaseController, ShowcaseRoute, TargetPreset};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

#[derive(Debug)]
struct CliOptions {
    route: ShowcaseRoute,
    dump: bool,
    cols: Option<u16>,
    rows: Option<u16>,
    ansi: bool,
    target: Option<TargetPreset>,
    help: bool,
}

impl Default for CliOptions {
    fn default() -> Self {
        Self {
            route: ShowcaseRoute::Counter,
            dump: false,
            cols: None,
            rows: None,
            ansi: false,
            target: None,
            help: false,
        }
    }
}

fn parse_args() -> Result<CliOptions, String> {
    let mut opts = CliOptions::default();
    let mut args = std::env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                opts.help = true;
            }
            "--dump" => {
                opts.dump = true;
            }
            "--ansi" => {
                opts.ansi = true;
            }
            "--route" => {
                let raw = args
                    .next()
                    .ok_or_else(|| "--route requires a path (e.g. /vss or /charts)".to_owned())?;
                opts.route = ShowcaseRoute::from_path(&raw).ok_or_else(|| {
                    let valid: Vec<&str> = ShowcaseRoute::ALL.iter().map(|r| r.path()).collect();
                    format!("Unknown route '{raw}'. Valid routes: {}", valid.join(", "))
                })?;
            }
            "--cols" => {
                let raw = args
                    .next()
                    .ok_or_else(|| "--cols requires a positive integer".to_owned())?;
                let cols = raw
                    .parse::<u16>()
                    .map_err(|_| format!("Invalid --cols value '{raw}'"))?;
                if cols < 20 {
                    return Err("--cols must be at least 20".to_owned());
                }
                opts.cols = Some(cols);
            }
            "--rows" => {
                let raw = args
                    .next()
                    .ok_or_else(|| "--rows requires a positive integer".to_owned())?;
                let rows = raw
                    .parse::<u16>()
                    .map_err(|_| format!("Invalid --rows value '{raw}'"))?;
                if rows < 10 {
                    return Err("--rows must be at least 10".to_owned());
                }
                opts.rows = Some(rows);
            }
            "--target" => {
                let raw = args.next().ok_or_else(|| {
                    "--target requires one of: desktop, narrow, ssh, mono, light".to_owned()
                })?;
                opts.target = Some(TargetPreset::parse(&raw).ok_or_else(|| {
                    format!("Unknown --target '{raw}'. Expected: desktop|narrow|ssh|mono|light")
                })?);
            }
            other => {
                return Err(format!("Unknown argument '{other}'. Pass --help for usage."));
            }
        }
    }

    Ok(opts)
}

fn print_help() {
    println!("fyre-ratatui — Fyre VML 2.0 ({VML_MEDIA_TYPE}) & VSS 1.0 ({VSS_MEDIA_TYPE}) Showcase");
    println!();
    println!("USAGE:");
    println!("  fyre-ratatui [OPTIONS]");
    println!();
    println!("OPTIONS:");
    println!("  --route <path>    Start on a showcase route (default: /counter)");
    println!("  --dump            Render a deterministic headless TestBackend frame to stdout");
    println!("  --cols <N>        Viewport width for --dump mode (default: 120)");
    println!("  --rows <N>        Viewport height for --dump mode (default: 36)");
    println!("  --ansi            Emit ANSI TrueColor escape codes in --dump mode");
    println!("  --target <preset> Simulate target profile: desktop|narrow|ssh|mono|light");
    println!("  -h, --help        Print this help message");
    println!();
    println!("ROUTES:");
    for route in ShowcaseRoute::ALL {
        println!("  {:<18} {}", route.path(), route.title());
    }
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Terminal<CrosstermBackend<Stdout>>> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;
        terminal.clear()?;
        Ok(terminal)
    }

    fn restore() {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(stdout, LeaveAlternateScreen, DisableMouseCapture);
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        Self::restore();
    }
}

fn run_dump(opts: &CliOptions) {
    let mut profile = opts
        .target
        .map_or_else(|| TargetPreset::Desktop.to_profile(), TargetPreset::to_profile);
    let cols = opts.cols.unwrap_or(profile.cols);
    let rows = opts.rows.unwrap_or(profile.rows);
    profile.cols = cols;
    profile.rows = rows;

    let mut controller = ShowcaseController::with_route(profile, opts.route);
    if let Some(preset) = opts.target {
        if let Ok(mut st) = controller.state.lock() {
            st.active_preset = preset;
        }
        controller.engine.reload(controller.tab_id);
    }
    let mut app = ShowcaseApp::new(controller);
    let output = app.render_dump(cols, rows, opts.ansi);
    println!("{output}");
}

fn run_interactive(opts: &CliOptions) -> io::Result<()> {
    // Ensure terminal state is restored even if a panic occurs inside the loop.
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        TerminalGuard::restore();
        prev_hook(info);
    }));

    let _guard = TerminalGuard;
    let mut terminal = TerminalGuard::enter()?;
    let size = terminal.size()?;

    let mut profile = opts
        .target
        .map_or_else(|| FyreClientProfile::detect_from_env(size.width, size.height), TargetPreset::to_profile);
    profile.cols = size.width;
    profile.rows = size.height;

    let controller = ShowcaseController::with_route(profile, opts.route);
    if let Some(preset) = opts.target
        && let Ok(mut st) = controller.state.lock()
    {
        st.active_preset = preset;
    }
    let mut app = ShowcaseApp::new(controller);

    let tick_rate = Duration::from_millis(60);
    let mut last_tick = Instant::now();

    loop {
        terminal.draw(|frame| app.draw(frame))?;

        let timeout = tick_rate.saturating_sub(last_tick.elapsed());
        if event::poll(timeout)? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if app.controller.handle_key(key) {
                        break;
                    }
                }
                Event::Mouse(mouse) => {
                    app.controller.handle_mouse(mouse);
                }
                Event::Resize(cols, rows) => {
                    app.controller.resize(cols, rows);
                }
                _ => {}
            }
        }

        if last_tick.elapsed() >= tick_rate {
            app.controller.tick();
            last_tick = Instant::now();
        }
    }

    Ok(())
}

fn main() -> ExitCode {
    let opts = match parse_args() {
        Ok(o) => o,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::FAILURE;
        }
    };

    if opts.help {
        print_help();
        return ExitCode::SUCCESS;
    }

    if opts.dump {
        run_dump(&opts);
        return ExitCode::SUCCESS;
    }

    if let Err(err) = run_interactive(&opts) {
        TerminalGuard::restore();
        eprintln!("fyre-ratatui runtime error: {err}");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}
