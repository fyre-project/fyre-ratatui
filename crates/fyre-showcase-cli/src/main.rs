//! Fyre Ratatui Interactive Showcase CLI (`fyre-ratatui` binary).
//!
//! Supports full interactive crossterm TUI mode as well as deterministic headless `--dump`
//! rendering via Ratatui's `TestBackend`.

use std::io::{self, Stdout};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
#[cfg(debug_assertions)]
use fyre_bridge::FyreDevToolsOptions;
use fyre_ratatui::{
    VML_MEDIA_TYPE, VSS_MEDIA_TYPE, detect_terminal_profile, profile_cols, profile_rows,
};
use fyre_showcase_kit::{ShowcaseApp, ShowcaseController, ShowcaseRoute, TargetPreset};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

#[cfg(unix)]
static SHUTDOWN_REQUESTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn handle_termination_signal(_sig: libc::c_int) {
    SHUTDOWN_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(unix)]
fn install_signal_handlers() {
    SHUTDOWN_REQUESTED.store(false, std::sync::atomic::Ordering::SeqCst);
    // SAFETY: `handle_termination_signal` only sets an `AtomicBool`, which is async-signal-safe.
    unsafe {
        let handler = handle_termination_signal as *const () as libc::sighandler_t;
        libc::signal(libc::SIGTERM, handler);
        libc::signal(libc::SIGHUP, handler);
    }
}

#[cfg(not(unix))]
fn install_signal_handlers() {}

fn shutdown_requested() -> bool {
    #[cfg(unix)]
    {
        SHUTDOWN_REQUESTED.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

const DEFAULT_DEVTOOLS_PORT: u16 = 9229;

#[derive(Debug)]
struct CliOptions {
    route: ShowcaseRoute,
    dump: bool,
    bench: bool,
    devtools: bool,
    devtools_port: u16,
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
            bench: false,
            devtools: false,
            devtools_port: DEFAULT_DEVTOOLS_PORT,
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
            "--bench" => {
                opts.bench = true;
            }
            "--ansi" => {
                opts.ansi = true;
            }
            "--devtools" => {
                opts.devtools = true;
            }
            "--devtools-port" => {
                let raw = args
                    .next()
                    .ok_or_else(|| "--devtools-port requires a TCP port (0..65535)".to_owned())?;
                opts.devtools_port = raw
                    .parse::<u16>()
                    .map_err(|_| format!("Invalid --devtools-port value '{raw}'"))?;
                opts.devtools = true;
            }
            other if other.starts_with("--devtools=") => {
                let raw = other.trim_start_matches("--devtools=");
                opts.devtools_port = raw
                    .parse::<u16>()
                    .map_err(|_| format!("Invalid --devtools port value '{raw}'"))?;
                opts.devtools = true;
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
    println!("  --bench           Run Release performance budget benchmark (200-op burst + 16 routes)");
    println!("  --cols <N>        Viewport width for --dump mode (default: 120)");
    println!("  --rows <N>        Viewport height for --dump mode (default: 36)");
    println!("  --ansi            Emit ANSI TrueColor escape codes in --dump mode");
    #[cfg(debug_assertions)]
    {
        println!("  --devtools        Start local authenticated DevTools server on 127.0.0.1:9229 (debug only)");
        println!("  --devtools-port N Start DevTools server on a specific port (0 for ephemeral, debug only)");
    }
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
        execute!(
            stdout,
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste
        )?;
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;
        terminal.clear()?;
        Ok(terminal)
    }

    fn restore() {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(
            stdout,
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen
        );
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
    let cols = opts.cols.unwrap_or_else(|| profile_cols(&profile));
    let rows = opts.rows.unwrap_or_else(|| profile_rows(&profile));
    profile.cols = Some(cols);
    profile.rows = Some(rows);
    profile.width = u32::from(cols);
    profile.height = u32::from(rows);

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
    #[cfg(not(debug_assertions))]
    if opts.devtools {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "DevTools server is compiled out of Release builds (client-spec §11).",
        ));
    }

    install_signal_handlers();

    // Ensure terminal state is restored even if a panic occurs inside the loop.
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        TerminalGuard::restore();
        prev_hook(info);
    }));

    // Probe terminal background via OSC-11 BEFORE entering alternate screen or enabling
    // mouse capture so mouse movement or early input can never deadlock startup.
    let (init_cols, init_rows) = crossterm::terminal::size().unwrap_or((120, 36));
    let mut profile = opts.target.map_or_else(
        || detect_terminal_profile(init_cols, init_rows, Duration::from_millis(50)),
        TargetPreset::to_profile,
    );

    let _guard = TerminalGuard;
    let mut terminal = TerminalGuard::enter()?;
    let size = terminal.size()?;
    profile.cols = Some(size.width);
    profile.rows = Some(size.height);
    profile.width = u32::from(size.width);
    profile.height = u32::from(size.height);

    #[cfg_attr(not(debug_assertions), allow(unused_mut))]
    let mut controller = ShowcaseController::with_route(profile, opts.route);
    // Enable live terminal escape emission for OSC-52 clipboard, BEL haptics, and OSC-9/777/99 notifications.
    controller.engine.capabilities().set_live_stdout_emission(true);

    #[cfg(debug_assertions)]
    if opts.devtools {
        let dt_opts = FyreDevToolsOptions {
            enabled: true,
            host: "127.0.0.1".to_owned(),
            port: opts.devtools_port,
            enable_mcp: true,
            mcp_port: 0,
        };
        let _ = controller.engine.start_devtools(&dt_opts);
    }

    if let Some(preset) = opts.target
        && let Ok(mut st) = controller.state.lock()
    {
        st.active_preset = preset;
    }
    let mut app = ShowcaseApp::new(controller);

    let tick_rate = Duration::from_millis(60);
    let mut last_tick = Instant::now();

    loop {
        if shutdown_requested() {
            break;
        }
        terminal.draw(|frame| app.draw(frame))?;

        // Clear cached OSC-52 sequence (already emitted live to stdout by Osc52ClipboardCapability).
        let _ = app.controller.last_clipboard_osc52.take();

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
                Event::Paste(text) => {
                    app.controller.handle_paste(&text);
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

    #[cfg(debug_assertions)]
    app.controller.engine.stop_devtools();
    Ok(())
}

fn run_benchmark() -> ExitCode {
    let profile = TargetPreset::Desktop.to_profile();
    let mut controller = ShowcaseController::with_route(profile, ShowcaseRoute::Benchmark);
    controller.run_200_op_benchmark();

    let (bench_ops, bench_total_us, bench_p50_us, bench_p95_us, bench_max_us) = controller
        .state
        .lock()
        .map(|s| {
            (
                s.bench_ops,
                s.bench_total_us,
                s.bench_p50_us,
                s.bench_p95_us,
                s.bench_max_us,
            )
        })
        .unwrap_or((0, 0, 0, 0, 0));

    let mut app = ShowcaseApp::new(controller);
    let mut route_times_us = Vec::with_capacity(ShowcaseRoute::ALL.len());
    let routes_start = Instant::now();
    for route in ShowcaseRoute::ALL {
        let t0 = Instant::now();
        app.controller.select_route(route);
        let _frame = app.render_dump(120, 36, false);
        #[allow(clippy::cast_possible_truncation)]
        route_times_us.push(t0.elapsed().as_micros() as u64);
    }
    #[allow(clippy::cast_possible_truncation)]
    let routes_total_us = routes_start.elapsed().as_micros() as u64;
    route_times_us.sort_unstable();
    let route_p50_us = route_times_us[route_times_us.len() / 2];
    let route_max_us = *route_times_us.last().unwrap_or(&0);

    #[allow(clippy::cast_precision_loss)]
    let bench_total_ms = bench_total_us as f64 / 1000.0;
    #[allow(clippy::cast_precision_loss)]
    let routes_total_ms = routes_total_us as f64 / 1000.0;
    println!("Fyre Ratatui Performance Benchmark");
    println!(
        "  200-op RenderCommit burst : ops={bench_ops} total={bench_total_ms:.2}ms p50={bench_p50_us}µs p95={bench_p95_us}µs max={bench_max_us}µs"
    );
    println!(
        "  16-route full render sweep: routes={} total={routes_total_ms:.2}ms p50={route_p50_us}µs max={route_max_us}µs",
        ShowcaseRoute::ALL.len()
    );

    // Performance budgets: 200-op burst < 250ms, 16-route render sweep < 500ms.
    if bench_ops != 200 || bench_total_us > 250_000 || routes_total_us > 500_000 {
        eprintln!("FAIL: performance budget exceeded!");
        return ExitCode::FAILURE;
    }
    println!("  Budget status             : PASS");
    ExitCode::SUCCESS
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

    if opts.bench {
        return run_benchmark();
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
