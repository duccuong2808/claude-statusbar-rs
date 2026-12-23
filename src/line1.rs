//! Aurora first line: `5h ■■■ 1% ⏰4h40m →12% │ 7d … │ Model xhigh ■■■■■■ 8% │ ❄ 49m` (port of
//! styles.render_aurora; the effort level is csr's own).

use crate::config::Config;
use crate::format::{projection_color, round_even, window_severity_rgb};
use crate::theme::{blend, fg, severity, Rgb, Theme, BOLD, RESET};

/// The session's prompt-cache record, drawn after the `❄` countdown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CacheStats<'a> {
    /// Cache reads as a percentage of all input tokens, 0–100.
    pub hit_pct: f64,
    pub misses: u64,
    pub requests: u64,
    /// Likely causes of the last miss, as Claude Code names them; empty when unknown.
    pub causes: &'a [String],
}

/// Bar widths in cells; 0 leaves the bar out. Shrunk when the terminal is narrow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bars {
    /// Each quota window's bar.
    pub quota: usize,
    pub ctx: usize,
}

impl Bars {
    pub const FULL: Bars = Bars { quota: 12, ctx: 6 };

    /// The next narrower layout: half-width quota bars, none, then no context bar either.
    /// `None` when there is no bar left.
    pub fn narrower(self) -> Option<Bars> {
        match self {
            Bars { quota: 7.., .. } => Some(Bars { quota: 6, ..self }),
            Bars { quota: 1.., .. } => Some(Bars { quota: 0, ..self }),
            Bars { ctx: 1.., .. } => Some(Bars { ctx: 0, ..self }),
            _ => None,
        }
    }
}

/// Everything line 1 shows, already formatted by [`crate::render`].
#[derive(Debug, Clone, Copy)]
pub struct Line1Input<'a> {
    pub msgs_pct: Option<f64>,
    pub weekly_pct: Option<f64>,
    pub reset_5h: &'a str,
    pub reset_7d: &'a str,
    pub countdown_emoji: &'a str,
    pub projection_5h: &'a str,
    pub projection_7d: &'a str,
    pub model: &'a str,
    /// Reasoning effort level (`xhigh`); empty → not shown.
    pub effort: &'a str,
    /// Fast mode is on: `↯` after the model name.
    pub fast: bool,
    pub ctx_pct: Option<f64>,
    pub cost_text: &'a str,
    pub cache_text: &'a str,
    /// What letting the cache go cold costs (`80k`), shown with the countdown; empty → not shown.
    pub recache_text: &'a str,
    /// Shown only with the cache countdown; `None` → not shown.
    pub cache_stats: Option<CacheStats<'a>>,
    pub bars: Bars,
}

/// Gradient bar: each filled cell's hue is fixed by position (ok→warn over the first half,
/// warn→hot over the second); empty cells are edge grey. `None` → all edge.
pub fn bar(cfg: &Config, p: Option<f64>, width: usize) -> String {
    let t = &cfg.theme;
    let cell = if cfg.thin { "━" } else { "■" };
    let edge = fg(t.edge);
    let Some(p) = p else {
        return format!("{edge}{}{RESET}", cell.repeat(width));
    };
    let clamped = p.clamp(0.0, 100.0);
    let mut filled = (clamped / 100.0 * width as f64 + 0.5) as usize;
    if p > 0.0 && filled == 0 {
        filled = 1;
    }
    let mut out = String::new();
    for i in 0..width {
        if i < filled {
            let tt = if width > 1 {
                i as f64 / (width - 1) as f64
            } else {
                0.0
            };
            let rgb = if tt < 0.5 {
                blend(t.s_ok, t.s_warn, tt * 2.0)
            } else {
                blend(t.s_warn, t.s_hot, (tt - 0.5) * 2.0)
            };
            out.push_str(&fg(rgb));
        } else {
            out.push_str(&edge);
        }
        out.push_str(cell);
    }
    out.push_str(RESET);
    out
}

fn pct_text(t: &Theme, p: Option<f64>, rgb: Option<Rgb>) -> String {
    match p {
        None => format!("{}--%{RESET}", fg(t.mute)),
        Some(p) => format!(
            "{}{BOLD}{:>2}%{RESET}",
            fg(rgb.unwrap_or(t.ink)),
            round_even(p)
        ),
    }
}

/// ` ■■■`: a bar with its leading space, or nothing at width 0.
fn spaced_bar(cfg: &Config, p: Option<f64>, width: usize) -> String {
    if width == 0 {
        String::new()
    } else {
        format!(" {}", bar(cfg, p, width))
    }
}

/// One quota window segment: label, bar, percent, ⏰reset(+emoji), optional projection chip.
pub fn window(
    cfg: &Config,
    label: &str,
    bar_width: usize,
    p: Option<f64>,
    chip: &str,
    reset: &str,
    emoji: &str,
) -> String {
    let t = &cfg.theme;
    let rgb = window_severity_rgb(t, p, chip, cfg.warning, cfg.critical);
    let reset = if reset.is_empty() { "--" } else { reset };
    let mut out = format!(
        "{mute}{label}{RESET}{} {} {edge}⏰{mute}{reset}{emoji}{RESET}",
        spaced_bar(cfg, p, bar_width),
        pct_text(t, p, rgb),
        mute = fg(t.mute),
        edge = fg(t.edge),
    );
    if !chip.is_empty() {
        out.push(' ');
        out.push_str(&fg(projection_color(t, chip)));
        out.push_str(chip);
        out.push_str(RESET);
    }
    out
}

/// COLD → hot; the last minute (`<1m`) → warn; anything longer → ok.
pub fn cache_color(t: &Theme, text: &str) -> Rgb {
    match text {
        "COLD" => t.s_hot,
        "<1m" => t.s_warn,
        _ => t.s_ok,
    }
}

/// Short name of a miss cause; a name this table does not know is shown as sent.
fn miss_cause_label(cause: &str) -> &str {
    match cause {
        "tools_changed" => "tools",
        "system_prompt_changed" => "system",
        "likely_server_side" => "server",
        c if c.starts_with("ttl_expired") => "ttl",
        c => c,
    }
}

/// ` 98%` (ok from 90 %, warn from 70 %, else hot), then ` ✗2` when there were misses (warn,
/// or hot once they exceed a tenth of the requests) and the last miss's cause, ` tools`.
pub fn cache_stats_text(t: &Theme, s: CacheStats) -> String {
    let hit = if s.hit_pct >= 90.0 {
        t.s_ok
    } else if s.hit_pct >= 70.0 {
        t.s_warn
    } else {
        t.s_hot
    };
    let misses = if s.misses == 0 {
        String::new()
    } else {
        let rgb = if s.misses.saturating_mul(10) > s.requests {
            t.s_hot
        } else {
            t.s_warn
        };
        let causes: Vec<&str> = s
            .causes
            .iter()
            .map(String::as_str)
            .map(miss_cause_label)
            .collect();
        let cause = if causes.is_empty() {
            String::new()
        } else {
            format!(" {}{}{RESET}", fg(t.mute), causes.join("+"))
        };
        format!(" {}✗{}{RESET}{cause}", fg(rgb), s.misses)
    };
    format!(" {}{}%{RESET}{misses}", fg(hit), round_even(s.hit_pct))
}

pub fn render_line1(cfg: &Config, inp: &Line1Input) -> String {
    let t = &cfg.theme;
    let (ink, mute, edge) = (fg(t.ink), fg(t.mute), fg(t.edge));
    let sep = format!("{pad}{edge}│{RESET}{pad}", pad = cfg.density.pad());
    let mut parts: Vec<String> = Vec::with_capacity(5);

    parts.push(window(
        cfg,
        "5h",
        inp.bars.quota,
        inp.msgs_pct,
        inp.projection_5h,
        inp.reset_5h,
        inp.countdown_emoji,
    ));
    if cfg.show_weekly {
        parts.push(window(
            cfg,
            "7d",
            inp.bars.quota,
            inp.weekly_pct,
            inp.projection_7d,
            inp.reset_7d,
            "",
        ));
    }

    // A rose between hot and the worktree hue: reads as "the model", never as a severity.
    // Python strips only the `(used/size)` it appended itself; the name's own parentheses stay
    // (`(… context …)` was already removed by render::strip_context_suffix).
    let accent = fg(blend(t.s_hot, t.wt, 0.5));
    let effort = if inp.effort.is_empty() {
        String::new()
    } else {
        format!(" {mute}{}{RESET}", inp.effort)
    };
    let fast = if inp.fast {
        format!(" {}↯{RESET}", fg(t.s_warn))
    } else {
        String::new()
    };
    let ctx = match inp.ctx_pct {
        Some(c) => format!(
            "{} {}{}%{RESET}",
            spaced_bar(cfg, Some(c), inp.bars.ctx),
            fg(severity(t, c, 70.0, 85.0)),
            round_even(c)
        ),
        None => String::new(),
    };
    parts.push(format!("{accent}{}{RESET}{fast}{effort}{ctx}", inp.model));

    if !inp.cost_text.is_empty() {
        parts.push(format!("{mute}$ {ink}{}{RESET}", inp.cost_text));
    }
    if !inp.cache_text.is_empty() {
        let recache = if inp.recache_text.is_empty() {
            String::new()
        } else {
            format!(" {mute}({}){RESET}", inp.recache_text)
        };
        let stats = inp
            .cache_stats
            .map(|s| cache_stats_text(t, s))
            .unwrap_or_default();
        parts.push(format!(
            "{}❄ {}{RESET}{recache}{stats}",
            fg(cache_color(t, inp.cache_text)),
            inp.cache_text
        ));
    }
    parts.join(&sep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    const EDGE: &str = "\x1b[38;2;75;80;88m";
    const MUTE: &str = "\x1b[38;2;120;125;132m";

    fn cfg() -> Config {
        Config::default()
    }

    #[test]
    fn bar_gradient_and_fill() {
        let c = cfg();
        // 1% of 12 cells → 1 filled cell in pure ok, 11 edge cells
        let b = bar(&c, Some(1.0), 12);
        assert!(b.starts_with("\x1b[38;2;78;200;91m■\x1b[38;2;75;80;88m■"));
        assert_eq!(b.matches('■').count(), 12);
        assert!(b.ends_with("\x1b[0m"));
        // 16% → int(1.92 + 0.5) = 2 filled; second cell is the blended (106,196,91)
        let b = bar(&c, Some(16.0), 12);
        assert!(b.starts_with("\x1b[38;2;78;200;91m■\x1b[38;2;106;196;91m■\x1b[38;2;75;80;88m■"));
        // None → all edge
        assert_eq!(bar(&c, None, 3), format!("{EDGE}■■■\x1b[0m"));
        // 100% → last cell is pure hot
        assert!(bar(&c, Some(100.0), 12).ends_with("\x1b[38;2;232;116;116m■\x1b[0m"));
        // thin glyph
        let mut t = cfg();
        t.thin = true;
        assert!(bar(&t, Some(50.0), 4).contains('━'));
    }

    #[test]
    fn five_hour_window_matches_golden() {
        let c = cfg();
        let got = window(&c, "5h", 12, Some(1.0), "→12%", "4h40m", "");
        let want = format!(
            "{MUTE}5h\x1b[0m {} \x1b[38;2;78;200;91m\x1b[1m 1%\x1b[0m {EDGE}⏰{MUTE}4h40m\x1b[0m {MUTE}→12%\x1b[0m",
            bar(&c, Some(1.0), 12)
        );
        assert_eq!(got, want);
        // no reset time → "--", no chip → nothing after
        let got = window(&c, "7d", 12, None, "", "", "");
        assert_eq!(
            got,
            format!(
                "{MUTE}7d\x1b[0m {} {MUTE}--%\x1b[0m {EDGE}⏰{MUTE}--\x1b[0m",
                bar(&c, None, 12)
            )
        );
    }

    #[test]
    fn full_line_matches_golden_first_line() {
        let c = cfg();
        let golden = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/golden-orbit.raw"
        ))
        .unwrap();
        let first = golden.lines().next().unwrap();
        let inp = Line1Input {
            msgs_pct: Some(1.0),
            weekly_pct: Some(16.0),
            reset_5h: "4h40m",
            reset_7d: "2d19h",
            countdown_emoji: "",
            projection_5h: "→12%",
            projection_7d: "→32%",
            model: "Fable 5.1",
            effort: "",
            fast: false,
            recache_text: "",
            ctx_pct: Some(8.0),
            cost_text: "",
            cache_text: "49m",
            cache_stats: None,
            bars: Bars::FULL,
        };
        assert_eq!(render_line1(&c, &inp), first);
    }

    #[test]
    fn cache_color_bands() {
        let t = &cfg().theme;
        assert_eq!(cache_color(t, "COLD"), t.s_hot);
        assert_eq!(cache_color(t, "<1m"), t.s_warn);
        assert_eq!(cache_color(t, "1m"), t.s_ok);
        assert_eq!(cache_color(t, "1h00m"), t.s_ok);
    }

    #[test]
    fn model_without_context_and_cost_segment() {
        let mut c = cfg();
        c.show_weekly = false;
        let inp = Line1Input {
            msgs_pct: None,
            weekly_pct: None,
            reset_5h: "--",
            reset_7d: "",
            countdown_emoji: "",
            projection_5h: "",
            projection_7d: "",
            model: "Opus 5.5 (1M context)",
            effort: "",
            fast: false,
            recache_text: "",
            ctx_pct: None,
            cost_text: "1.53",
            cache_text: "COLD",
            cache_stats: None,
            bars: Bars::FULL,
        };
        let out = render_line1(&c, &inp);
        assert!(out.contains("\x1b[38;2;200;134;171mOpus 5.5 (1M context)\x1b[0m"));
        assert!(out.contains(&format!("{MUTE}$ \x1b[38;2;218;221;225m1.53\x1b[0m")));
        assert!(out.ends_with("\x1b[38;2;232;116;116m❄ COLD\x1b[0m"));
        assert_eq!(out.matches('│').count(), 3); // 4 parts (5h, model, cost, cache) → 3 separators
    }

    #[test]
    fn model_own_parentheses_survive_next_to_the_ctx_bar() {
        let c = cfg();
        let inp = Line1Input {
            msgs_pct: None,
            weekly_pct: None,
            reset_5h: "--",
            reset_7d: "",
            countdown_emoji: "",
            projection_5h: "",
            projection_7d: "",
            model: "Opus (beta)",
            effort: "",
            fast: false,
            recache_text: "",
            ctx_pct: Some(10.0),
            cost_text: "",
            cache_text: "",
            cache_stats: None,
            bars: Bars::FULL,
        };
        let out = render_line1(&c, &inp);
        assert!(
            out.contains(&format!(
                "\x1b[38;2;200;134;171mOpus (beta)\x1b[0m {}",
                bar(&c, Some(10.0), 6)
            )),
            "{out:?}"
        );
    }

    #[test]
    fn effort_sits_between_the_model_and_the_ctx_bar() {
        let c = cfg();
        let mut inp = Line1Input {
            msgs_pct: None,
            weekly_pct: None,
            reset_5h: "--",
            reset_7d: "",
            countdown_emoji: "",
            projection_5h: "",
            projection_7d: "",
            model: "Fable 5.1",
            effort: "xhigh",
            fast: false,
            recache_text: "",
            ctx_pct: Some(8.0),
            cost_text: "",
            cache_text: "",
            cache_stats: None,
            bars: Bars::FULL,
        };
        let out = render_line1(&c, &inp);
        assert!(
            out.contains(&format!(
                "\x1b[38;2;200;134;171mFable 5.1\x1b[0m {MUTE}xhigh\x1b[0m {}",
                bar(&c, Some(8.0), 6)
            )),
            "{out:?}"
        );
        // without a context bar the effort still follows the name
        inp.ctx_pct = None;
        assert!(render_line1(&c, &inp).ends_with(&format!(
            "\x1b[38;2;200;134;171mFable 5.1\x1b[0m {MUTE}xhigh\x1b[0m"
        )));
    }

    #[test]
    fn cache_stats_colour_the_ratio_and_the_misses() {
        let t = &cfg().theme;
        let stats = |hit_pct, misses, requests| CacheStats {
            hit_pct,
            misses,
            requests,
            causes: &[],
        };
        let (ok, warn, hot) = (fg(t.s_ok), fg(t.s_warn), fg(t.s_hot));
        assert_eq!(
            cache_stats_text(t, stats(98.0, 0, 4)),
            format!(" {ok}98%{RESET}")
        );
        assert_eq!(
            cache_stats_text(t, stats(85.0, 2, 40)),
            format!(" {warn}85%{RESET} {warn}✗2{RESET}")
        );
        assert_eq!(
            cache_stats_text(t, stats(60.0, 5, 20)),
            format!(" {hot}60%{RESET} {hot}✗5{RESET}")
        );
        let mute = fg(t.mute);
        let causes = ["tools_changed".to_string(), "ttl_expired_5m".to_string()];
        let s = CacheStats {
            causes: &causes,
            ..stats(91.0, 2, 40)
        };
        assert_eq!(
            cache_stats_text(t, s),
            format!(" {ok}91%{RESET} {warn}✗2{RESET} {mute}tools+ttl{RESET}")
        );
        // a cause name this table does not know is shown as sent; no misses → no cause
        let causes = ["new_cause".to_string()];
        let s = CacheStats {
            causes: &causes,
            ..stats(91.0, 1, 40)
        };
        assert!(cache_stats_text(t, s).ends_with(&format!(" {mute}new_cause{RESET}")));
        let s = CacheStats {
            causes: &causes,
            ..stats(91.0, 0, 40)
        };
        assert_eq!(cache_stats_text(t, s), format!(" {ok}91%{RESET}"));
    }

    #[test]
    fn cache_stats_follow_the_countdown_and_need_it() {
        let c = cfg();
        let mut inp = Line1Input {
            msgs_pct: None,
            weekly_pct: None,
            reset_5h: "--",
            reset_7d: "",
            countdown_emoji: "",
            projection_5h: "",
            projection_7d: "",
            model: "Fable 5.1",
            effort: "",
            fast: false,
            recache_text: "",
            ctx_pct: None,
            cost_text: "",
            cache_text: "COLD",
            cache_stats: Some(CacheStats {
                hit_pct: 91.0,
                misses: 2,
                requests: 40,
                causes: &[],
            }),
            bars: Bars::FULL,
        };
        let out = render_line1(&c, &inp);
        assert!(
            out.ends_with(&format!(
                "\x1b[38;2;232;116;116m❄ COLD{RESET}{}",
                cache_stats_text(&c.theme, inp.cache_stats.unwrap())
            )),
            "{out:?}"
        );
        inp.cache_text = "";
        assert!(!render_line1(&c, &inp).contains('✗'));
    }
}
