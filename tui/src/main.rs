//! `lp_diff` — LP/MPS model explorer and diff viewer.
//!
//! With two files it parses both, computes a structural diff (variables,
//! constraints, objectives), and launches a TUI for exploring the changes. With
//! a single file it opens an inspect view: a single-model explorer over the same
//! sections. With `--summary` it prints a structured summary to stdout and exits
//! without the TUI.
//!
//! # Exit codes
//!
//! - `0` — success (including `--summary` mode).
//! - `1` — runtime error: missing input file, invalid tolerance or rename
//!   pattern, parse failure, or a terminal/IO error.
//! - `2` — command-line usage error (reported by clap).

mod app;
mod cli_output;
mod clipboard;
mod detail_model;
mod detail_text;
mod diagnostics;
mod diff_model;
#[cfg(feature = "editor")]
mod editor;
#[cfg(feature = "editor")]
mod editor_mps;
mod event;
mod export;
mod format;
mod glyphs;
mod highs_presolve;
mod highs_query;
mod input;
mod inspect_model;
mod parse;
mod presolve;
mod profile;
mod search;
#[cfg(test)]
mod snapshot_tests;
mod solver;
mod state;
mod theme;
mod ui;
mod watch;
mod widgets;

use std::io::{self, IsTerminal as _, Write as _, stderr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::Parser;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    supports_keyboard_enhancement,
};
use ratatui::Terminal;
use ratatui::prelude::CrosstermBackend;

use crate::app::App;
use crate::diff_model::{DiffInput, DiffOptions, build_diff_report};
use crate::event::{Event, EventHandler};
use crate::parse::parse_file;

/// LP/MPS model explorer and diff viewer
///
/// With one file it opens a single-model explorer; with two files it diffs them.
#[derive(Parser)]
#[command(name = "lp_diff", version, about)]
#[allow(clippy::struct_excessive_bools)] // independent command-line flags
struct Cli {
    /// Model file to inspect, or the base file when comparing two
    file1: PathBuf,
    /// Optional second file: when given, the two files are compared (diff mode)
    file2: Option<PathBuf>,
    /// Print a structured summary to stdout and exit without launching the TUI
    #[arg(long)]
    summary: bool,

    /// Reload automatically when an input file changes on disk
    #[arg(long)]
    watch: bool,

    /// Absolute tolerance for numeric comparisons (RHS & coefficients).
    /// Two values compare equal when |a - b| <= `abs_tol`. A tiny epsilon floor
    /// is always applied so ordinary float noise never registers as a change.
    /// Default 0, or `[diff] abs_tol` from a configuration file.
    #[arg(long)]
    abs_tol: Option<f64>,

    /// Relative tolerance for numeric comparisons, scaled by magnitude.
    /// Two values compare equal when |a - b| <= `rel_tol` * max(|a|, |b|).
    /// Default 0, or `[diff] rel_tol` from a configuration file.
    #[arg(long)]
    rel_tol: Option<f64>,

    /// Regex rewrite applied to names in BOTH files before matching.
    /// Takes two values: PATTERN REPLACEMENT. May be repeated; rules apply in order.
    /// Example: `--rename '\[\d+\]' '[i]'` rewrites `x[1]` and `x[2]` to `x[i]`,
    /// so index-shifted entries are matched as the same name.
    /// Given at all, replaces the rules from a configuration file.
    #[arg(long, num_args = 2, value_names = ["PATTERN", "REPLACEMENT"], action = clap::ArgAction::Append)]
    rename: Vec<String>,

    /// Colour palette: `auto` (detect the terminal background, then apply the
    /// theme file in the config directory), a built-in (dark, light, mono,
    /// flat-dark, flat-light, high-contrast, colour-blind), or the path of a
    /// theme file. Default `auto`, or `[tui] theme` from a configuration file
    #[arg(long, value_name = "NAME|PATH")]
    theme: Option<String>,

    /// Draw with ASCII only (no box-drawing, braille or arrow glyphs). On by default under a non-UTF-8 locale
    #[arg(long)]
    ascii: bool,

    /// Replace the spinner with a static marker
    #[arg(long)]
    reduce_motion: bool,

    /// Read no configuration file (`.lp.toml`, the user file and `LP_CONFIG` are all skipped)
    #[arg(long)]
    no_config: bool,
}

/// Resolve `--theme` to a palette reduced to the terminal's colour depth.
///
/// `auto` starts from the detected light/dark palette (`NO_COLOR` selects
/// monochrome) and applies the user's theme file when one exists. An explicit
/// name or path wins over `NO_COLOR`, as the explicit light/dark choice always
/// did. Without `COLORFGBG`, the terminal is asked for its background colour
/// (OSC 11) when `query_terminal` allows — not for `--summary`, which draws
/// nothing and may be piped.
fn resolve_theme(arg: &str, query_terminal: bool) -> Result<theme::Theme, String> {
    let detected = || {
        if std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()) {
            return theme::ThemeMode::Mono;
        }
        std::env::var("COLORFGBG")
            .ok()
            .and_then(|value| theme::detect_mode_from_colorfgbg(&value))
            .or_else(|| query_terminal.then(|| theme::query_background_mode(BACKGROUND_QUERY_TIMEOUT)).flatten())
            .unwrap_or(theme::ThemeMode::Dark)
    };
    let read = |path: &std::path::Path, base: theme::Theme| {
        let text = std::fs::read_to_string(path).map_err(|error| format!("cannot read theme file {}: {error}", path.display()))?;
        theme::parse_theme_file(&text, base).map_err(|error| format!("{}: {error}", path.display()))
    };
    let palette = if arg == "auto" {
        let base = theme::Theme::for_mode(detected());
        match theme::config_path().filter(|path| path.is_file()) {
            Some(path) => read(&path, base)?,
            None => base,
        }
    } else if let Some(builtin) = theme::builtin(arg) {
        builtin
    } else {
        let path = std::path::Path::new(arg);
        if !path.is_file() {
            return Err(format!("unknown theme `{arg}`: not a built-in name or a theme file"));
        }
        read(path, theme::Theme::for_mode(detected()))?
    };
    let depth = theme::detect_depth(std::env::var("COLORTERM").ok().as_deref(), std::env::var("TERM").ok().as_deref());
    Ok(palette.degraded(depth))
}

/// How long to wait for the terminal to report its background colour. A
/// terminal that answers at all answers within a few milliseconds; one that
/// does not must not hold up the start.
const BACKGROUND_QUERY_TIMEOUT: Duration = Duration::from_millis(100);

/// Compile the `--rename` pairs into a list of `(Regex, replacement)` tuples.
///
/// Fails on an odd number of values or an invalid regex — both are surfaced to the
/// user before any expensive parsing happens.
fn build_rename_rules(raw: &[String]) -> Result<Vec<(regex::Regex, String)>, Box<dyn std::error::Error + Send + Sync>> {
    if !raw.len().is_multiple_of(2) {
        return Err("--rename requires pairs of PATTERN REPLACEMENT".into());
    }
    let mut rules = Vec::with_capacity(raw.len() / 2);
    for [pattern, replacement] in raw.as_chunks::<2>().0 {
        let re = regex::Regex::new(pattern).map_err(|e| format!("invalid --rename pattern '{pattern}': {e}"))?;
        rules.push((re, replacement.clone()));
    }
    Ok(rules)
}

/// Whether the terminal accepted the kitty keyboard-enhancement flags at startup.
///
/// Needed by suspend/resume and the panic hook, both of which must mirror the
/// push/pop; a global saves threading it through the event loop.
static KEYBOARD_ENHANCED: AtomicBool = AtomicBool::new(false);

/// The most recent panic on a background thread, recorded by the panic hook.
///
/// A worker's panic must not touch the terminal the main loop is still drawing
/// on, so the hook parks the message here instead of printing it, and the
/// channel-disconnect handlers fold it into the error they show.
static WORKER_PANIC: Mutex<Option<String>> = Mutex::new(None);

/// The error to show when `what`'s worker thread hung up without a result,
/// naming the panic that killed it when the hook recorded one.
pub(crate) fn disconnected(what: &str) -> String {
    debug_assert!(!what.is_empty(), "a disconnected worker must be named");
    // A poisoned lock only means another thread panicked while holding it; the
    // message it guards is still a plain `Option<String>`.
    let panic = WORKER_PANIC.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    match panic {
        Some(message) => format!("{what} thread panicked: {message}"),
        None => format!("{what} thread disconnected"),
    }
}

/// Describe a panic as `message (at file:line)` for [`WORKER_PANIC`].
fn describe_panic(info: &std::panic::PanicHookInfo<'_>) -> String {
    let payload = info.payload();
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload");
    match info.location() {
        Some(location) => format!("{message} (at {}:{})", location.file(), location.line()),
        None => message.to_owned(),
    }
}

/// Suspend the process (Ctrl+Z) and resume cleanly.
///
/// Leaves raw mode and the alternate screen so the parent shell is intact while
/// stopped, raises `SIGTSTP`, and — once the shell foregrounds us again — re-enters
/// the alternate screen and forces a full redraw. Execution resumes right after the
/// `raise` call, so no separate `SIGCONT` handler is needed.
#[cfg(unix)]
fn suspend<W: io::Write>(terminal: &mut Terminal<CrosstermBackend<W>>) -> io::Result<()> {
    if KEYBOARD_ENHANCED.load(Ordering::Relaxed) {
        execute!(io::stderr(), PopKeyboardEnhancementFlags)?;
    }
    disable_raw_mode()?;
    execute!(io::stderr(), LeaveAlternateScreen, DisableMouseCapture, DisableBracketedPaste, crossterm::cursor::Show)?;

    // SAFETY: raise() is async-signal-safe and SIGTSTP is a valid signal number;
    // it merely stops this process until a SIGCONT is delivered.
    unsafe {
        libc::raise(libc::SIGTSTP);
    }

    enable_raw_mode()?;
    execute!(io::stderr(), EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste)?;
    if KEYBOARD_ENHANCED.load(Ordering::Relaxed) {
        execute!(io::stderr(), PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES))?;
    }
    terminal.clear()?;
    Ok(())
}

/// Most frames put off in a row while input is queued.
const MAX_DEFERRED_FRAMES: u8 = 8;

/// Draw/event loop, running until the user quits.
///
/// Redraws only for input, resize, or active animation — `Event::Tick` fires
/// every 50 ms and would otherwise repaint an idle UI at 20 fps for nothing.
fn run_event_loop<W: io::Write>(
    terminal: &mut Terminal<CrosstermBackend<W>>,
    app: &mut App,
    events: &EventHandler,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut needs_redraw = true;
    // An event read ahead while deciding whether a frame is worth drawing, and
    // how many frames have been put off in a row (capped so a flood still paints).
    let mut pending: Option<Event> = None;
    let mut deferred = 0_u8;
    // The capture state the terminal is in, so a toggle is applied once.
    let mut mouse_captured = true;
    while !app.should_quit {
        if app.mouse_capture != mouse_captured {
            if app.mouse_capture {
                execute!(terminal.backend_mut(), EnableMouseCapture)?;
            } else {
                execute!(terminal.backend_mut(), DisableMouseCapture)?;
            }
            mouse_captured = app.mouse_capture;
        }
        // With input already queued (key repeat on a slow frame), handle it
        // first: only the last state before a lull needs painting.
        if needs_redraw && pending.is_none() && deferred < MAX_DEFERRED_FRAMES {
            pending = events.try_next();
        }
        if needs_redraw && (pending.is_none() || deferred >= MAX_DEFERRED_FRAMES) {
            draw_synchronised(terminal, app)?;
            needs_redraw = false;
            deferred = 0;
        } else if needs_redraw {
            deferred += 1;
        }

        let event = match pending.take() {
            Some(event) => event,
            None => events.next()?,
        };
        match event {
            Event::Key(key) => {
                // Ctrl+Z: in raw mode the terminal does not generate SIGTSTP, so
                // suspend ourselves explicitly, restoring the terminal first.
                #[cfg(unix)]
                if key.modifiers.contains(crossterm::event::KeyModifiers::CONTROL) && key.code == crossterm::event::KeyCode::Char('z') {
                    suspend(terminal)?;
                    // Resuming turns capture back on; the check at the top of
                    // the loop turns it off again if the user had it off.
                    mouse_captured = true;
                    needs_redraw = true;
                    continue;
                }
                app.handle_key(key);
                needs_redraw = true;
            }
            // Any-motion tracking reports every pointer move; repainting for
            // events nothing reacts to would redraw the whole UI per pixel.
            Event::Mouse(mouse) => {
                if crate::input::mouse_event_is_actionable(mouse.kind) {
                    app.handle_mouse(mouse);
                    needs_redraw = true;
                }
            }
            Event::Paste(text) => {
                app.handle_paste(&text);
                needs_redraw = true;
            }
            Event::Resize => needs_redraw = true,
            Event::Tick => {
                // Capture the animation state before mutating it so the frame
                // that ends an animation (flash expiry, solve completion) is
                // still painted.
                let was_animating = app.is_animating();

                // Clear the flash once it is old enough — unless it reports an
                // error, which stays until the next key press.
                let flash_expired = app.yank.expire(Instant::now());

                app.poll_solve();
                app.poll_watch();
                needs_redraw |= tick_needs_redraw(was_animating, app.is_animating(), flash_expired);
            }
            Event::Error(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Start-up progress on stderr.
///
/// With `--summary` every step is a permanent line. Before the viewer opens it
/// is a single line rewritten in place and erased by [`Progress::finish`], so
/// nothing is left in the scrollback after the alternate screen closes.
struct Progress {
    permanent: bool,
}

impl Progress {
    fn new(permanent: bool) -> Self {
        Self { permanent }
    }

    /// Announce the step now under way.
    fn step(&self, message: &str) -> io::Result<()> {
        if self.permanent {
            eprintln!("{message}");
        } else if stderr().is_terminal() {
            eprint!("\r\x1b[2K{message}");
        }
        stderr().flush()
    }

    /// A result worth keeping, shown only with `--summary`.
    fn note(&self, message: &str) {
        if self.permanent {
            eprintln!("{message}");
        }
    }

    /// Erase the transient line.
    fn finish(&self) -> io::Result<()> {
        if !self.permanent && stderr().is_terminal() {
            eprint!("\r\x1b[2K");
            stderr().flush()?;
        }
        Ok(())
    }
}

impl Drop for Progress {
    /// An early error return must not leave the line in front of the message.
    fn drop(&mut self) {
        if let Err(error) = self.finish() {
            eprintln!("cannot clear the progress line: {error}");
        }
    }
}

/// Report a failure the way command-line tools do: `error: <message>` on
/// stderr (the `Display` form, so a parse error keeps its real line breaks and
/// caret) and exit status 1.
/// Whether an idle tick repaints: while something animates, on the frame that
/// ends the animation, and once when a flash expires. A flash on its own does
/// not repaint on every tick in between.
const fn tick_needs_redraw(was_animating: bool, is_animating: bool, flash_expired: bool) -> bool {
    was_animating || is_animating || flash_expired
}

/// Paint one frame inside a synchronised update (DEC mode 2026): the terminal
/// holds the output until the frame is complete, so a slow link or terminal
/// never shows a half-painted screen or a cursor mid-move. Terminals without
/// support ignore the sequences.
fn draw_synchronised<W: io::Write>(terminal: &mut Terminal<CrosstermBackend<W>>, app: &mut App) -> io::Result<()> {
    execute!(terminal.backend_mut(), BeginSynchronizedUpdate)?;
    let drawn = terminal.draw(|frame| ui::draw(frame, app)).map(|_| ());
    let ended = execute!(terminal.backend_mut(), EndSynchronizedUpdate);
    // The draw error is the informative one; the terminal must be released either way.
    drawn?;
    ended
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let args = Cli::parse();

    // Validate file existence at the CLI boundary before doing any work.
    if !args.file1.exists() {
        return Err(format!("file not found: '{}'", args.file1.display()).into());
    }

    // Files first, then flags on top: a flag always wins over a configuration file.
    let start = lp_parser_rs::config::model_dir(&args.file1);
    let loaded = lp_parser_rs::config::load(&lp_parser_rs::config::LoadOptions::from_process(Some(&start), args.no_config))?;
    for warning in &loaded.warnings {
        eprintln!("Warning: {warning}");
    }
    let tui = loaded.config.tui();
    let diff = loaded.config.diff();
    cli_output::set_diagnostics(loaded.config.diagnostics());

    // Fix the palette before any cached lines are built against it.
    let theme_name = args.theme.clone().unwrap_or(tui.theme);
    theme::set_theme(resolve_theme(&theme_name, !args.summary).map_err(|error| match (&args.theme, loaded.sources.get("tui.theme")) {
        (None, source) if source.path().is_some() => format!("{error} (`tui.theme` from {source})"),
        _ => error,
    })?);
    let env = |name: &str| std::env::var(name).ok();
    glyphs::set_ascii(
        args.ascii || tui.ascii || glyphs::locale_is_not_utf8(env("LC_ALL").as_deref(), env("LC_CTYPE").as_deref(), env("LANG").as_deref()),
    );
    glyphs::set_reduce_motion(args.reduce_motion || tui.reduce_motion);

    // Validate + compile comparison options before parsing (fails fast on bad regex).
    // These only affect diff mode, but validating unconditionally keeps the error
    // messages consistent regardless of how many files were supplied.
    let abs_tol = args.abs_tol.unwrap_or(diff.abs_tol);
    let rel_tol = args.rel_tol.unwrap_or(diff.rel_tol);
    if !abs_tol.is_finite() || abs_tol < 0.0 {
        return Err(format!("--abs-tol must be a finite non-negative number, got {abs_tol}").into());
    }
    if !rel_tol.is_finite() || rel_tol < 0.0 {
        return Err(format!("--rel-tol must be a finite non-negative number, got {rel_tol}").into());
    }
    let rename_rules = if args.rename.is_empty() {
        build_rename_rules(
            &diff.rename.iter().flat_map(|(pattern, replacement)| [pattern.clone(), replacement.clone()]).collect::<Vec<_>>(),
        )?
    } else {
        build_rename_rules(&args.rename)?
    };
    let diff_options = DiffOptions { abs_tol, rel_tol, rename_rules };

    // One file → inspect (single-model explorer); two files → diff.
    match args.file2.clone() {
        Some(file2) => run_diff(&args, file2, diff_options),
        None => run_inspect(&args),
    }
}

/// Diff mode: parse both files, build the diff report, and launch (or summarise).
fn run_diff(args: &Cli, file2: PathBuf, diff_options: DiffOptions) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if !file2.exists() {
        return Err(format!("file not found: '{}'", file2.display()).into());
    }

    // Parse both files in parallel using scoped threads.
    let start = Instant::now();
    let progress = Progress::new(args.summary);
    progress.step("Parsing both files in parallel...")?;

    let (result1, result2) = std::thread::scope(|s| {
        let h1 = s.spawn(|| parse_file(&args.file1));
        let h2 = s.spawn(|| parse_file(&file2));
        (h1.join(), h2.join())
    });

    let (owned1, analysis1, line_map1, raw_text1) = result1.expect("file1 parse thread panicked")?;
    let (owned2, analysis2, line_map2, raw_text2) = result2.expect("file2 parse thread panicked")?;

    progress.note(&format!(
        "Parsed {} ({} vars, {} cons) and {} ({} vars, {} cons) in {:.1}s",
        args.file1.display(),
        owned1.variable_count(),
        owned1.constraint_count(),
        file2.display(),
        owned2.variable_count(),
        owned2.constraint_count(),
        start.elapsed().as_secs_f64(),
    ));

    let diff_start = Instant::now();
    progress.step("Computing diff...")?;
    let file1_str = args.file1.display().to_string();
    let file2_str = file2.display().to_string();
    let report = build_diff_report(&DiffInput {
        file1: &file1_str,
        file2: &file2_str,
        p1: &owned1,
        p2: &owned2,
        line_map1: &line_map1,
        line_map2: &line_map2,
        analysis1,
        analysis2,
        // Cloned so the original options stay available for live rebuilds in the TUI.
        options: diff_options.clone(),
    });
    progress.note(&format!("Diff done ({:.1}s, {} changes found)", diff_start.elapsed().as_secs_f64(), report.summary().total_changes()));

    // Non-interactive summary mode: print and exit.
    if args.summary {
        cli_output::print_summary(&report, &owned1, &owned2);
        return Ok(());
    }

    // Wrap parsed problems in Arc for sharing with solver threads.
    let problem1 = Arc::new(owned1);
    let problem2 = Arc::new(owned2);
    let raw_text1: Arc<str> = raw_text1.into();
    let raw_text2: Arc<str> = raw_text2.into();
    let app = App::new(report, args.file1.clone(), file2, problem1, problem2, raw_text1, raw_text2, diff_options, line_map1, line_map2);

    progress.finish()?;
    launch_tui(app, args.watch)
}

/// Inspect mode: parse the single file, build the inspect model, and launch (or summarise).
fn run_inspect(args: &Cli) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let start = Instant::now();
    let progress = Progress::new(args.summary);
    progress.step("Parsing file...")?;

    let (owned, analysis, line_map, raw_text) = parse_file(&args.file1)?;

    progress.note(&format!(
        "Parsed {} ({} vars, {} cons) in {:.1}s",
        args.file1.display(),
        owned.variable_count(),
        owned.constraint_count(),
        start.elapsed().as_secs_f64(),
    ));

    let file_str = args.file1.display().to_string();
    let report = inspect_model::build_inspect_report(&file_str, &owned, &line_map, analysis);

    // Non-interactive summary mode: print and exit.
    if args.summary {
        cli_output::print_inspect_summary(&file_str, &owned, &report.analysis1);
        return Ok(());
    }

    let problem = Arc::new(owned);
    let raw_text: Arc<str> = raw_text.into();
    let app = App::new_inspect(report, args.file1.clone(), problem, raw_text, line_map);

    progress.finish()?;
    launch_tui(app, args.watch)
}

/// Shared TUI lifecycle: set up the terminal, run the event loop, and restore.
/// Whether to ask the terminal about the kitty keyboard protocol. The probe
/// waits two seconds for a reply, which a terminal with no such protocol (a
/// serial console, `TERM=dumb`, a bare pty) never sends: the screen stays blank
/// that long. Windows has no `TERM`, and its terminals do answer.
fn should_probe_keyboard(term: Option<&str>) -> bool {
    if !cfg!(unix) {
        return true;
    }
    !matches!(term, None | Some("" | "dumb" | "linux"))
}

fn launch_tui(mut app: App, watch: bool) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // Set up terminal — enable_raw_mode() must happen before EventHandler::new()
    // because the event thread immediately starts polling for key events.
    enable_raw_mode()?;

    // Probe for the kitty keyboard protocol before the event thread starts (the
    // probe reads the terminal's reply itself). With the flags pushed, keys like
    // Ctrl+i are disambiguated from Tab on supporting terminals (kitty, WezTerm,
    // Ghostty, iTerm2, foot, Windows Terminal); legacy terminals keep the old
    // encoding.
    let keyboard_enhanced =
        should_probe_keyboard(std::env::var("TERM").ok().as_deref()) && supports_keyboard_enhancement().unwrap_or(false);
    KEYBOARD_ENHANCED.store(keyboard_enhanced, Ordering::Relaxed);

    let mut stderr_handle = stderr();
    execute!(stderr_handle, EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste)?;
    if keyboard_enhanced {
        execute!(stderr_handle, PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES))?;
    }
    let backend = CrosstermBackend::new(stderr_handle);
    let mut terminal = Terminal::new(backend)?;

    // Set up panic hook to restore terminal before printing the panic message.
    // Errors are deliberately ignored here: we are already panicking and must not
    // double-panic, so each restoration step is attempted independently to ensure
    // one failure cannot skip the rest.
    //
    // The hook is process-global, but only the main thread owns the terminal: a
    // background worker's panic is recorded for the UI to report (its channel
    // disconnects) rather than tearing the screen down under a live main loop.
    let original_hook = std::panic::take_hook();
    let main_thread = std::thread::current().id();
    std::panic::set_hook(Box::new(move |panic_info| {
        if std::thread::current().id() != main_thread {
            let message = describe_panic(panic_info);
            *WORKER_PANIC.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(message);
            return;
        }
        if KEYBOARD_ENHANCED.load(Ordering::Relaxed) {
            let _ = execute!(io::stderr(), PopKeyboardEnhancementFlags);
        }
        let _ = disable_raw_mode();
        let _ = execute!(io::stderr(), LeaveAlternateScreen);
        let _ = execute!(io::stderr(), DisableMouseCapture);
        let _ = execute!(io::stderr(), DisableBracketedPaste);
        let _ = execute!(io::stderr(), crossterm::cursor::Show);
        original_hook(panic_info);
    }));

    if watch {
        app.enable_watch();
    }
    let events = EventHandler::new(Duration::from_millis(50));

    let result = run_event_loop(&mut terminal, &mut app, &events);

    let popped = if keyboard_enhanced { execute!(terminal.backend_mut(), PopKeyboardEnhancementFlags) } else { Ok(()) };
    let raw = disable_raw_mode();
    let left_alt_screen = execute!(terminal.backend_mut(), LeaveAlternateScreen);
    let mouse = execute!(terminal.backend_mut(), DisableMouseCapture);
    let paste = execute!(terminal.backend_mut(), DisableBracketedPaste);
    let cursor = terminal.show_cursor();

    // The event loop's error is the informative one, so it is reported first;
    // a restoration failure only surfaces when the loop itself succeeded.
    result?;
    popped?;
    raw?;
    left_alt_screen?;
    mouse?;
    paste?;
    cursor?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn a_terminal_that_cannot_answer_is_not_asked_about_the_keyboard() {
        assert!(!should_probe_keyboard(None), "no TERM: a pty or a cron job");
        assert!(!should_probe_keyboard(Some("")));
        assert!(!should_probe_keyboard(Some("dumb")));
        assert!(!should_probe_keyboard(Some("linux")), "the kernel console has no such protocol");
        assert!(should_probe_keyboard(Some("xterm-kitty")));
        assert!(should_probe_keyboard(Some("tmux-256color")));
    }

    /// A writer the test can read back after the terminal took ownership.
    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);
    impl io::Write for Shared {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("test lock").write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_frame_is_wrapped_in_a_synchronised_update() {
        use ratatui::layout::Rect;
        use ratatui::{TerminalOptions, Viewport};

        let mut app = crate::snapshot_tests::inspect_app_from(crate::snapshot_tests::BASE_LP);
        let shared = Shared::default();
        let backend = CrosstermBackend::new(shared.clone());
        let options = TerminalOptions { viewport: Viewport::Fixed(Rect::new(0, 0, 80, 24)) };
        let mut terminal = Terminal::with_options(backend, options).expect("test terminal must build");
        draw_synchronised(&mut terminal, &mut app).expect("draw must succeed");
        let output = String::from_utf8_lossy(&shared.0.lock().expect("test lock")).into_owned();
        assert!(output.starts_with("\u{1b}[?2026h"), "begins by holding the output: {output:?}");
        assert!(output.ends_with("\u{1b}[?2026l"), "ends by releasing it: {output:?}");
    }

    #[test]
    fn a_flash_forces_one_repaint_when_it_expires_and_none_before() {
        let mut app = crate::snapshot_tests::inspect_app_from(crate::snapshot_tests::BASE_LP);
        app.flash_ok("Yanked: x");
        let was = app.is_animating();
        assert!(
            !tick_needs_redraw(was, app.is_animating(), app.yank.expire(Instant::now())),
            "a fresh flash repaints nothing on later ticks"
        );

        let later = Instant::now() + Duration::from_secs(3);
        let expired = app.yank.expire(later);
        assert!(expired, "an old flash is cleared");
        assert!(tick_needs_redraw(false, false, expired), "and its removal is painted once");
        assert!(!tick_needs_redraw(false, false, app.yank.expire(later)), "then nothing more");
    }

    #[test]
    fn a_standing_error_flash_never_expires() {
        let mut app = crate::snapshot_tests::inspect_app_from(crate::snapshot_tests::BASE_LP);
        app.flash_error("CSV export failed");
        assert!(!app.yank.expire(Instant::now() + Duration::from_secs(60)));
    }

    #[test]
    fn a_recorded_worker_panic_is_reported_once_by_the_disconnect_error() {
        // Regression: a worker panic used to run the process-global hook, which
        // restored the terminal while the main loop kept drawing. The hook now
        // parks the message for the channel-disconnect error to report instead.
        *WORKER_PANIC.lock().expect("test lock") = Some("boom (at x.rs:1)".to_owned());
        assert_eq!(disconnected("Solver"), "Solver thread panicked: boom (at x.rs:1)");
        assert_eq!(disconnected("Solver"), "Solver thread disconnected", "the message is consumed by the first report");
    }
}
