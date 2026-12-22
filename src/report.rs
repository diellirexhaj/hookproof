//! Text, JSON, JUnit and GitHub annotation output.

use std::fmt::Write as _;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::decision::{Decision, Verdict, seconds};
use crate::events::Event;
use crate::fire::{Candidate, Fired, Status};
use crate::lint::{Finding, Level};
use crate::run::{End, Outcome};
use crate::settings::{Hook, clean};

#[derive(Clone, Copy)]
pub struct Style {
    pub color: bool,
}

impl Style {
    fn paint(self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_owned()
        }
    }
    pub fn bold(self, s: &str) -> String {
        self.paint("1", s)
    }
    pub fn dim(self, s: &str) -> String {
        self.paint("2", s)
    }
    pub fn red(self, s: &str) -> String {
        self.paint("31", s)
    }
    pub fn green(self, s: &str) -> String {
        self.paint("32", s)
    }
    fn yellow(self, s: &str) -> String {
        self.paint("33", s)
    }
    fn decision(self, d: Decision, s: &str) -> String {
        match d {
            Decision::Failed => self.paint("1;31", s),
            Decision::Blocked | Decision::Asked | Decision::Deferred => self.yellow(s),
            Decision::Allowed => self.green(s),
            Decision::Feedback | Decision::None => self.bold(s),
        }
    }
}

pub fn plural(n: usize, one: &str) -> String {
    match n {
        1 => format!("1 {one}"),
        _ => format!("{n} {one}s"),
    }
}

pub fn millis(d: Duration) -> String {
    let ms = d.as_secs_f64() * 1000.0;
    if ms < 10.0 {
        format!("{ms:.1} ms")
    } else {
        format!("{ms:.0} ms")
    }
}

fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let head: String = s.chars().take(max - 3).collect();
    format!("{head}...")
}

pub fn list_text(hooks: &[Hook], style: Style) -> String {
    let mut out = String::new();
    let mut events: Vec<&str> = Vec::new();
    for h in hooks {
        if !events.contains(&h.event.as_str()) {
            events.push(&h.event);
        }
    }
    for event in events {
        let rows: Vec<[String; 5]> = hooks
            .iter()
            .filter(|h| h.event == event)
            .map(|h| {
                let default = h.handler.get("timeout").is_none();
                let timeout = seconds(h.timeout()) + if default { " (default)" } else { "" };
                let matcher = match h.matcher.as_deref() {
                    None | Some("" | "*") => "(all)".to_owned(),
                    Some(m) => clean(m),
                };
                [
                    matcher,
                    clean(h.kind()),
                    timeout,
                    h.place(),
                    shorten(&h.summary(), 100),
                ]
            })
            .collect();
        let known = if crate::events::find(event).is_none() {
            style.red("  unknown event, never runs")
        } else {
            String::new()
        };
        let _ = writeln!(out, "{}{known}", style.bold(&clean(event)));
        let width = |c: usize| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0);
        let w = [width(0), width(1), width(2), width(3)];
        for [matcher, kind, timeout, place, command] in &rows {
            let _ = writeln!(
                out,
                "  {matcher:<a$}  {kind:<b$}  {timeout:<c$}  {place:<d$}  {command}",
                a = w[0],
                b = w[1],
                c = w[2],
                d = w[3],
            );
        }
        out.push('\n');
    }
    out
}

pub fn list_json(hooks: &[Hook]) -> Value {
    hooks
        .iter()
        .map(|h| {
            json!({
                "event": h.event,
                "known_event": h.event().is_some(),
                "matcher": h.matcher,
                "type": h.kind(),
                "command": h.summary(),
                "timeout_seconds": h.timeout(),
                "timeout_is_default": h.handler.get("timeout").is_none(),
                "scope": h.scope,
                "file": h.shown,
                "line": h.line,
            })
        })
        .collect()
}

/// Shown before anything runs.
pub fn plan(candidates: &[Candidate]) -> String {
    let mut out = String::new();
    for c in candidates.iter().filter(|c| c.status == Status::Runs) {
        let _ = writeln!(out, "  {}  {}", c.hook.place(), c.hook.summary());
    }
    out
}

fn end(outcome: &Outcome) -> String {
    let took = millis(outcome.duration);
    match &outcome.end {
        End::Exit(c) => format!("exit {c} after {took}"),
        End::Signal(n) => format!("ended by signal {n} after {took}"),
        End::TimedOut => format!("stopped after {took}, it reached its timeout"),
        End::CannotStart(_) => "did not start".into(),
    }
}

/// A few lines of untrusted output, indented below a label.
fn quote(out: &mut String, label: &str, text: &str, style: Style) {
    const LINES: usize = 8;
    let text = text.trim_end();
    if text.trim().is_empty() {
        return;
    }
    let total = text.lines().count();
    for (i, line) in text.lines().take(LINES).enumerate() {
        let label = if i == 0 { label } else { "" };
        let line = shorten(&clean(line), 300);
        let _ = writeln!(out, "  {} {line}", style.dim(&format!("{label:<8}")));
    }
    if total > LINES {
        let more = format!("and {}", plural(total - LINES, "more line"));
        let _ = writeln!(out, "  {:<8} {}", "", style.dim(&more));
    }
}

pub fn fire_text(event: &Event, fired: &Fired, style: Style) -> String {
    let mut out = String::new();
    for h in &fired.hooks {
        let hook = h.candidate.hook;
        let Some((outcome, verdict)) = &h.result else {
            continue;
        };
        let _ = writeln!(out, "{}  {}", style.bold(&hook.place()), hook.summary());
        let _ = writeln!(out, "  {}", end(outcome));
        quote(&mut out, "stdout", &outcome.stdout, style);
        quote(&mut out, "stderr", &outcome.stderr, style);
        if let End::CannotStart(e) = &outcome.end {
            quote(&mut out, "error", e, style);
        }
        quote(&mut out, "env file", &outcome.env_file, style);
        out += &verdict_text(verdict, outcome, style);
        out.push('\n');
    }
    let idle: Vec<_> = fired.hooks.iter().filter(|h| h.result.is_none()).collect();
    if !idle.is_empty() {
        let _ = writeln!(out, "Not run:");
        for h in &idle {
            if let Status::Skipped(why) | Status::NotHere(why) = &h.candidate.status {
                let _ = writeln!(out, "  {}  {why}", h.candidate.hook.place());
            }
        }
        out.push('\n');
    }
    let _ = writeln!(out, "Result: {}", result_line(event, fired, style));
    out
}

fn verdict_text(v: &Verdict, outcome: &Outcome, style: Style) -> String {
    let mut out = format!(
        "  {}: {}\n",
        style.decision(v.decision, v.label()),
        clean(&v.why)
    );
    // Not repeated when it is the stderr that was just shown.
    if let Some(r) = v.reason.as_ref().filter(|r| *r != outcome.stderr.trim()) {
        quote(&mut out, "reason", r, style);
    }
    if let Some(c) = &v.context {
        quote(&mut out, "Claude", c, style);
    }
    for n in &v.notes {
        let _ = writeln!(out, "  {} {}", style.yellow("note:"), clean(n));
    }
    out
}

fn result_line(event: &Event, fired: &Fired, style: Style) -> String {
    let ran = fired.ran().count();
    if ran == 0 {
        let what = if fired.hooks.is_empty() {
            format!("there is no hook for {}", event.name)
        } else {
            format!("no hook ran for this {}", event.name)
        };
        return format!("{}, {}", style.bold(&what), event.proceeds);
    }
    let failed = fired.failures();
    let label = match fired.decision {
        Decision::Failed if event.can_decide() => "FAILED OPEN",
        Decision::Failed => "FAILED",
        Decision::None => "no decision",
        d => d.name(),
    };
    let mut line = style.decision(fired.decision, label);
    if failed > 0 && (ran > 1 || fired.decision != Decision::Failed) {
        let _ = write!(line, " ({failed} of {} failed)", plural(ran, "hook"));
    }
    line
}

pub fn fire_json(event: &Event, payload: &Map<String, Value>, fired: &Fired) -> Value {
    let hooks: Vec<Value> = fired
        .hooks
        .iter()
        .map(|h| {
            let hook = h.candidate.hook;
            let mut o = json!({
                "file": hook.shown,
                "line": hook.line,
                "matcher": hook.matcher,
                "type": hook.kind(),
                "command": hook.summary(),
                "ran": h.result.is_some(),
            });
            match (&h.result, &h.candidate.status) {
                (Some((outcome, v)), _) => {
                    let code = match outcome.end {
                        End::Exit(c) => Some(c),
                        _ => None,
                    };
                    o["exit_code"] = json!(code);
                    o["timed_out"] = json!(outcome.end == End::TimedOut);
                    o["duration_ms"] = json!(outcome.duration.as_millis() as u64);
                    o["stdout"] = json!(outcome.stdout);
                    o["stderr"] = json!(outcome.stderr);
                    o["decision"] = json!(v.decision);
                    o["failed_open"] = json!(v.open);
                    o["blocked_by_script_error"] = json!(v.accident);
                    o["explanation"] = json!(v.why);
                    o["reason"] = json!(v.reason);
                    o["context"] = json!(v.context);
                    o["notes"] = json!(v.notes);
                }
                (None, Status::Skipped(why) | Status::NotHere(why)) => o["not_run"] = json!(why),
                (None, Status::Runs) => {}
            }
            o
        })
        .collect();
    json!({
        "version": 1,
        "event": event.name,
        "decision": fired.decision,
        "failed_hooks": fired.failures(),
        "input": payload,
        "hooks": hooks,
    })
}

pub struct CaseResult {
    pub name: String,
    pub problems: Vec<String>,
    pub decision: Decision,
    pub duration: Duration,
    pub failed_hooks: usize,
    /// Where a block came from a broken script.
    pub accidents: Vec<String>,
}

pub fn suite_text(results: &[CaseResult], style: Style) -> String {
    let mut out = String::new();
    for r in results {
        let status = if r.problems.is_empty() {
            style.green("ok  ")
        } else {
            style.red("FAIL")
        };
        let _ = writeln!(
            out,
            "{status}  {}  {}",
            clean(&r.name),
            style.dim(&millis(r.duration))
        );
        for line in r.problems.iter().flat_map(|p| p.lines()) {
            let _ = writeln!(out, "      {}", clean(line));
        }
        for place in r.accidents.iter().filter(|_| r.problems.is_empty()) {
            let _ = writeln!(
                out,
                "      {} {place} blocks because of an error in its script, see `hookproof fire`",
                style.yellow("note:")
            );
        }
        if r.problems.is_empty() && r.failed_hooks > 0 && r.decision != Decision::Failed {
            let _ = writeln!(
                out,
                "      {} {} failed, see `hookproof fire`",
                style.yellow("note:"),
                plural(r.failed_hooks, "other hook")
            );
        }
    }
    let failed = results.iter().filter(|r| !r.problems.is_empty()).count();
    let _ = writeln!(
        out,
        "\n{}, {} passed, {failed} failed",
        plural(results.len(), "case"),
        results.len() - failed
    );
    out
}

pub fn suite_json(results: &[CaseResult]) -> Value {
    let cases: Vec<Value> = results
        .iter()
        .map(|r| {
            json!({
                "name": r.name,
                "passed": r.problems.is_empty(),
                "decision": r.decision,
                "duration_ms": r.duration.as_millis() as u64,
                "failed_hooks": r.failed_hooks,
                "blocked_by_script_error": r.accidents,
                "problems": r.problems,
            })
        })
        .collect();
    let failed = results.iter().filter(|r| !r.problems.is_empty()).count();
    json!({
        "version": 1,
        "passed": results.len() - failed,
        "failed": failed,
        "cases": cases,
    })
}

fn xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("&#10;"),
            // XML 1.0 has no way to write most control characters.
            c if c.is_control() || matches!(c, '\u{FFFE}' | '\u{FFFF}') => out.push('\u{FFFD}'),
            c => out.push(c),
        }
    }
    out
}

pub fn suite_junit(results: &[CaseResult]) -> String {
    let failed = results.iter().filter(|r| !r.problems.is_empty()).count();
    let total: f64 = results.iter().map(|r| r.duration.as_secs_f64()).sum();
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let _ = writeln!(
        out,
        "<testsuites>\n  <testsuite name=\"hookproof\" tests=\"{}\" failures=\"{failed}\" errors=\"0\" time=\"{total:.3}\">",
        results.len()
    );
    for r in results {
        let _ = write!(
            out,
            "    <testcase classname=\"hookproof\" name=\"{}\" time=\"{:.3}\"",
            xml(&r.name),
            r.duration.as_secs_f64()
        );
        if r.problems.is_empty() {
            out.push_str("/>\n");
        } else {
            let first = r.problems[0].lines().next().unwrap_or("");
            let _ = writeln!(
                out,
                ">\n      <failure message=\"{}\">{}</failure>\n    </testcase>",
                xml(first),
                xml(&r.problems.join("\n"))
            );
        }
    }
    out.push_str("  </testsuite>\n</testsuites>\n");
    out
}

pub fn lint_text(findings: &[Finding], hooks: usize, style: Style) -> String {
    let mut out = String::new();
    let mut place = String::new();
    let width = findings.iter().map(|f| f.id.len()).max().unwrap_or(0);
    for f in findings {
        let here = format!("{}:{}", f.file, f.line);
        if here != place {
            let _ = writeln!(out, "{}", style.bold(&here));
            place = here;
        }
        let level = format!("{:<7}", f.level.name());
        let level = match f.level {
            Level::Error => style.red(&level),
            Level::Warning => style.yellow(&level),
            Level::Info => style.paint("36", &level),
        };
        let _ = writeln!(out, "  {level}  {:<width$}  {}", f.id, f.message);
    }
    if !findings.is_empty() {
        out.push('\n');
    }
    let n = |l: Level| findings.iter().filter(|f| f.level == l).count();
    let _ = writeln!(
        out,
        "{} checked: {}, {}, {} info",
        plural(hooks, "hook"),
        plural(n(Level::Error), "error"),
        plural(n(Level::Warning), "warning"),
        n(Level::Info)
    );
    out
}

/// Workflow commands end at a newline, and properties at `:` or `,`.
fn escape_github(s: &str, property: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '%' => out.push_str("%25"),
            '\r' => out.push_str("%0D"),
            '\n' => out.push_str("%0A"),
            ':' if property => out.push_str("%3A"),
            ',' if property => out.push_str("%2C"),
            c => out.push(c),
        }
    }
    out
}

pub fn lint_github(findings: &[Finding]) -> String {
    let mut out = String::new();
    for f in findings {
        let command = match f.level {
            Level::Error => "error",
            Level::Warning => "warning",
            Level::Info => "notice",
        };
        let _ = writeln!(
            out,
            "::{command} file={},line={},title=hookproof {}::{}",
            escape_github(&f.file, true),
            f.line,
            f.id,
            escape_github(&f.message, false)
        );
    }
    out
}

pub struct Timing {
    pub label: String,
    pub command: String,
    pub runs: Vec<Duration>,
    pub failed: usize,
}

/// Nearest rank, so the result is always a time that was measured.
pub fn percentile(sorted: &[Duration], p: f64) -> Duration {
    let rank = (p / 100.0 * sorted.len() as f64).ceil() as usize;
    sorted
        .get(rank.clamp(1, sorted.len().max(1)) - 1)
        .copied()
        .unwrap_or_default()
}

pub fn bench_text(timings: &[Timing], style: Style) -> String {
    let mut rows = vec![["min", "median", "p95", "max", "hook"].map(str::to_owned)];
    for t in timings {
        let mut sorted = t.runs.clone();
        sorted.sort_unstable();
        rows.push([
            millis(percentile(&sorted, 0.0)),
            millis(percentile(&sorted, 50.0)),
            millis(percentile(&sorted, 95.0)),
            millis(percentile(&sorted, 100.0)),
            format!("{}  {}", t.label, shorten(&t.command, 80))
                .trim_end()
                .to_owned(),
        ]);
    }
    let w = |c: usize| rows.iter().map(|r| r[c].len()).max().unwrap_or(0);
    let (a, b, c, d) = (w(0), w(1), w(2), w(3));
    let mut out = String::new();
    for (i, [min, median, p95, max, hook]) in rows.iter().enumerate() {
        let line = format!("{min:>a$}  {median:>b$}  {p95:>c$}  {max:>d$}  {hook}");
        let line = if i == 0 { style.dim(&line) } else { line };
        let _ = writeln!(out, "{line}");
    }
    out
}

pub fn bench_json(event: &Event, runs: usize, timings: &[Timing]) -> Value {
    let ms = |d: Duration| (d.as_secs_f64() * 1e6).round() / 1e3;
    let hooks: Vec<Value> = timings
        .iter()
        .map(|t| {
            let mut sorted = t.runs.clone();
            sorted.sort_unstable();
            json!({
                "hook": t.label,
                "command": t.command,
                "min_ms": ms(percentile(&sorted, 0.0)),
                "median_ms": ms(percentile(&sorted, 50.0)),
                "p95_ms": ms(percentile(&sorted, 95.0)),
                "max_ms": ms(percentile(&sorted, 100.0)),
                "failed_runs": t.failed,
            })
        })
        .collect();
    json!({"version": 1, "event": event.name, "runs": runs, "timings": hooks})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_are_measured_values() {
        let d: Vec<Duration> = (1..=20).map(Duration::from_millis).collect();
        assert_eq!(percentile(&d, 0.0), Duration::from_millis(1));
        assert_eq!(percentile(&d, 50.0), Duration::from_millis(10));
        assert_eq!(percentile(&d, 95.0), Duration::from_millis(19));
        assert_eq!(percentile(&d, 100.0), Duration::from_millis(20));
        assert_eq!(percentile(&[], 50.0), Duration::ZERO);
    }

    #[test]
    fn xml_and_annotations_are_escaped() {
        assert_eq!(
            xml("<a & \"b\"\u{1b}>"),
            "&lt;a &amp; &quot;b&quot;\u{FFFD}&gt;"
        );
        assert_eq!(escape_github("a:b,c\nd", true), "a%3Ab%2Cc%0Ad");
    }
}
