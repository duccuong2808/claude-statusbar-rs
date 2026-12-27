//! `csr` entry point: renders the status line from the JSON Claude Code sends on stdin.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process;

use serde::Deserialize;

use csr::config::{Config, config_path};
use csr::gitcache::Trigger;
use csr::payload::Payload;
use csr::render::{Env, render};
use csr::width::clip_lines;

/// `$HOME`, else the passwd entry (`std::env::home_dir`); `/` only when neither exists.
fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// `CSR_NOW=<unix seconds>` freezes the clock for the golden tests (see README).
fn now() -> f64 {
    if let Some(v) = std::env::var("CSR_NOW")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
    {
        return v;
    }
    csr::clock::unix_now()
}

/// Columns Claude Code's docs say to leave free of `COLUMNS`; a longer line may be cut or wrap.
const RIGHT_MARGIN: usize = 4;

/// Cells a line may take: the terminal width less [`RIGHT_MARGIN`].
fn columns(p: &Payload) -> Option<usize> {
    p.cs_env
        .as_ref()
        .and_then(|m| m.get("COLUMNS").cloned())
        .or_else(|| std::env::var("COLUMNS").ok())
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|c| *c > 0)
        .map(|c| c.saturating_sub(RIGHT_MARGIN).max(1))
}

const USAGE: &str = "usage: csr            render the status line from Claude Code's stdin JSON
       csr themes     preview every built-in theme
       csr theme      print the configured theme
       csr theme <name>   set the theme in the config file
       csr hook       PostToolUse hook: bring the git cache up to date for the hook's cwd
       csr git-refresh <toplevel> [cache_dir]   (internal) refresh the dirty cache";

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        None => render_stdin(),
        Some("hook") => hook_stdin(),
        Some("themes") => list_themes(),
        Some("theme") => match args.get(2) {
            None => println!("{}", Config::load(&config_path(&home())).theme_name),
            Some(name) => {
                let path = config_path(&home());
                if let Err(e) = csr::config::set_theme(&path, name) {
                    eprintln!("csr: {e}");
                    process::exit(2);
                }
                println!(
                    "theme set to {} in {}",
                    name.trim().to_ascii_lowercase(),
                    path.display()
                );
            }
        },
        Some("git-refresh") => {
            let Some(toplevel) = args.get(2) else {
                eprintln!("csr: git-refresh needs <toplevel>\n{USAGE}");
                process::exit(2);
            };
            let cache_dir = args
                .get(3)
                .map_or_else(|| csr::cachedir::resolve(&home()), PathBuf::from);
            csr::gitcache::refresh(&cache_dir, toplevel, Trigger::Render);
        }
        Some("--version" | "-V") => println!("csr {}", env!("CARGO_PKG_VERSION")),
        Some("--help" | "-h") => println!("{USAGE}"),
        Some(other) => {
            eprintln!("csr: unknown argument {other:?}\n{USAGE}");
            process::exit(2);
        }
    }
}

/// `csr themes`: each built-in theme's name, description and a two-line preview, drawn with the
/// rest of the user's config (bar glyph, spacing) so it looks as it would in place. The
/// preview shows the theme's own colours; `color_*` overrides are left out.
fn list_themes() {
    use std::fmt::Write as _;
    let cfg = Config::load(&config_path(&home()));
    let mut out = String::new();
    for t in csr::theme::THEMES {
        let mark = if t.name == cfg.theme_name {
            " (current)"
        } else if t.name == csr::theme::DEFAULT_THEME {
            " (default)"
        } else {
            ""
        };
        let preview = csr::render::theme_preview(&Config {
            theme_name: t.name,
            theme: t.theme,
            ..cfg.clone()
        });
        let _ = write!(out, "{}{mark}: {}\n{preview}\n\n", t.name, t.description);
    }
    out.push_str("set one with: csr theme <name>\n");
    let _ = std::io::stdout().lock().write_all(out.as_bytes());
}

/// The one field `csr hook` needs from the hook payload. Everything else (`tool_input`,
/// `tool_response`: a whole written file, a Bash command's output) is skipped while parsing
/// rather than built into a tree and copied.
#[derive(Deserialize)]
struct HookInput {
    cwd: PathBuf,
}

/// The hook path. A render only reads the git cache, so a tool call that dirties the tree would
/// otherwise show up one render late (the render that notices it spawns the refresh); running
/// the refresh here, right after the tool, normally lands before the next render. Same toplevel
/// as the render (`git_toplevel`), so both use one cache entry; `refresh` skips git when the
/// fingerprint still matches. Silent and exit 0 whatever the input: hook output would land in
/// the transcript.
fn hook_stdin() {
    // Streamed from stdin, so a multi-megabyte payload is never held in memory.
    let Ok(input) = serde_json::from_reader::<_, HookInput>(std::io::stdin().lock()) else {
        return;
    };
    if let Some(top) = csr::identity::git_toplevel(&input.cwd) {
        csr::gitcache::refresh(
            &csr::cachedir::resolve(&home()),
            &top.to_string_lossy(),
            Trigger::Hook,
        );
    }
}

/// The statusLine path. Always prints a line and exits 0: a failing command blanks the status
/// line, so unreadable or invalid stdin shows the Python tool's warning instead.
fn render_stdin() {
    let mut raw = String::new();
    // A read error (or non-UTF-8 input) leaves `raw` empty, which takes the warning branch below.
    let _ = std::io::stdin().read_to_string(&mut raw);
    let home = home();
    let cfg = Config::load(&config_path(&home));
    let out = match serde_json::from_str::<Payload>(&raw) {
        Ok(p) if !raw.trim().is_empty() => {
            let env = Env {
                now: now(),
                cache_dir: csr::cachedir::resolve(&home),
                login: csr::account::current(&home),
                columns: columns(&p),
            };
            render(&p, &cfg, &env)
        }
        // core.py no-stdin branch: model = display_name ("Unknown") → model_id ("unknown").
        _ => clip_lines(
            "⚠ Run inside Claude Code statusLine for rate-limit data | unknown",
            columns(&Payload::default()),
        ),
    };
    let mut lock = std::io::stdout().lock();
    let _ = lock.write_all(out.as_bytes());
    let _ = lock.write_all(b"\n");
    let _ = lock.flush();
}
