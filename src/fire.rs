//! Picks the hooks that match an event, runs them and collects the verdicts.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use serde_json::{Map, Value, json};

use crate::condition::{self, Verdict as Condition};
use crate::decision::{Decision, Verdict, judge};
use crate::events::Event;
use crate::matcher::Matcher;
use crate::payload::match_value;
use crate::run::{Machine, Outcome, Surroundings, run};
use crate::settings::{Hook, Places, Settings, clean};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Runs,
    /// Claude Code would not run it either.
    Skipped(String),
    /// Claude Code would run it, hookproof does not.
    NotHere(String),
}

#[derive(Debug, Clone)]
pub struct Candidate<'a> {
    pub hook: &'a Hook,
    pub status: Status,
    pub notes: Vec<String>,
    /// A `Bash` matcher picked up a Monitor command. The hook then gets a Bash
    /// call, and its allow has no effect.
    pub monitor_as_bash: bool,
}

/// All hooks of the event, with the reason for those that do not run.
pub fn select<'a>(
    settings: &'a Settings,
    event: &Event,
    payload: &Map<String, Value>,
    cwd: &Path,
    places: &Places,
) -> Vec<Candidate<'a>> {
    let value = match_value(event, payload);
    let mut out: Vec<Candidate> = Vec::new();
    for hook in settings.hooks.iter().filter(|h| h.event == event.name) {
        let mut c = Candidate {
            hook,
            status: Status::Runs,
            notes: Vec::new(),
            monitor_as_bash: false,
        };
        let skip = skip_reason(
            &mut c,
            settings,
            event,
            payload,
            value.as_deref(),
            cwd,
            places,
        )
        .or_else(|| {
            // The same handler in two settings files runs once.
            let twin = out.iter().find(|o| {
                !matches!(o.status, Status::Skipped(_))
                    && o.hook.file != hook.file
                    && o.hook.handler == hook.handler
            })?;
            Some(format!("same handler as {}, runs once", twin.hook.place()))
        });
        if let Some(reason) = skip {
            c.status = Status::Skipped(reason);
        } else if hook.kind() != "command" {
            c.status = Status::NotHere(format!(
                "hookproof does not run {} hooks, so its decision is missing here",
                clean(hook.kind())
            ));
        }
        out.push(c);
    }
    out
}

fn skip_reason(
    c: &mut Candidate,
    settings: &Settings,
    event: &Event,
    payload: &Map<String, Value>,
    value: Option<&str>,
    cwd: &Path,
    places: &Places,
) -> Option<String> {
    let hook = c.hook;
    if let Some(file) = &settings.disabled_by {
        return Some(format!("disableAllHooks is true in {file}"));
    }
    if let Some(value) = value {
        let matcher = Matcher::parse(hook.matcher.as_deref(), event.narrow_matcher());
        let written = clean(hook.matcher.as_deref().unwrap_or(""));
        if let Matcher::Invalid(e) = &matcher {
            return Some(format!(
                "matcher \"{written}\" is not a valid regular expression: {e}"
            ));
        }
        if !matcher.matches(value) {
            let monitor = value == "Monitor"
                && matches!(event.name, "PreToolUse" | "PermissionRequest")
                && matcher.matches("Bash");
            if !monitor {
                return Some(format!(
                    "matcher \"{written}\" does not match \"{}\"",
                    clean(value)
                ));
            }
            c.monitor_as_bash = true;
        }
    }
    let kind = hook.kind();
    if !matches!(kind, "command" | "http" | "mcp_tool" | "prompt" | "agent") {
        return Some(format!("unknown handler type \"{}\"", clean(kind)));
    }
    if !event.kinds.allows(kind) {
        return Some(format!("{kind} hooks are not supported on {}", event.name));
    }
    if kind == "command" && hook.text("command").is_none_or(|c| c.trim().is_empty()) {
        return Some("the handler has no `command`".into());
    }
    if let Some(rule) = hook.text("if") {
        if !condition::supported(event.name) {
            return Some(format!(
                "`if` is not evaluated on {}, and a hook that has it never runs there",
                event.name
            ));
        }
        let input = payload.get("tool_input").unwrap_or(&Value::Null);
        let tool = value.unwrap_or("");
        let check = |tool: &str| condition::evaluate(rule, tool, input, cwd, places);
        let mut verdict = check(if c.monitor_as_bash { "Bash" } else { tool });
        if tool == "Monitor" && !c.monitor_as_bash && verdict == Condition::Skips {
            verdict = check("Bash");
        }
        match verdict {
            Condition::Runs => {}
            Condition::Skips => {
                return Some(format!("`if` \"{}\" does not match", clean(rule)));
            }
            Condition::Unsure(why) => c.notes.push(format!("assumed that `if` matches: {why}")),
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct Ran<'a> {
    pub candidate: Candidate<'a>,
    /// `None` when the hook was not run.
    pub result: Option<(Outcome, Verdict)>,
}

#[derive(Debug, Clone)]
pub struct Fired<'a> {
    pub hooks: Vec<Ran<'a>>,
    pub decision: Decision,
    pub wall: Duration,
}

impl Fired<'_> {
    pub fn ran(&self) -> impl Iterator<Item = (&Hook, &Outcome, &Verdict)> {
        self.hooks
            .iter()
            .filter_map(|h| h.result.as_ref().map(|(o, v)| (h.candidate.hook, o, v)))
    }

    pub fn failures(&self) -> usize {
        self.ran()
            .filter(|(_, _, v)| v.decision == Decision::Failed)
            .count()
    }
}

/// Runs the selected hooks at the same time, as Claude Code does.
pub fn fire<'a>(
    candidates: &[Candidate<'a>],
    event: &Event,
    payload: &Map<String, Value>,
    machine: &Machine,
    places: &Places,
    cwd: &Path,
    session: &Path,
) -> Result<Fired<'a>> {
    std::fs::write(session.join("transcript.jsonl"), "")
        .and_then(|()| std::fs::create_dir_all(session.join("scratchpad")))
        .context("cannot prepare the temporary session folder")?;
    let start = Instant::now();
    let results: Vec<Option<(Outcome, Verdict)>> = std::thread::scope(|scope| {
        let threads: Vec<_> = candidates
            .iter()
            .enumerate()
            .map(|(i, c)| {
                if c.status != Status::Runs {
                    return None;
                }
                Some(scope.spawn(move || {
                    let mut payload = payload.clone();
                    if c.monitor_as_bash {
                        payload.insert("tool_name".into(), json!("Bash"));
                    }
                    let text = Value::Object(payload).to_string() + "\n";
                    let env_file = event.has_env_file().then(|| {
                        let p = session.join(format!("env-{i}.sh"));
                        let _ = std::fs::write(&p, "");
                        p
                    });
                    let around = Surroundings {
                        machine,
                        project: &places.project,
                        cwd,
                        payload: &text,
                        env_file,
                    };
                    let outcome = run(c.hook, &around);
                    let mut verdict = judge(event, c.hook, &outcome, machine.lacks_git_bash());
                    if c.monitor_as_bash && verdict.decision == Decision::Allowed {
                        verdict.decision = Decision::None;
                        verdict.why =
                            "an allow from a Bash matcher has no effect on a Monitor command"
                                .into();
                    }
                    verdict.notes.extend(c.notes.iter().cloned());
                    (outcome, verdict)
                }))
            })
            .collect();
        threads
            .into_iter()
            .map(|t| t.and_then(|t| t.join().ok()))
            .collect()
    });
    let decision = results
        .iter()
        .flatten()
        .map(|(_, v)| v.decision)
        .max()
        .unwrap_or(Decision::None);
    Ok(Fired {
        hooks: candidates
            .iter()
            .cloned()
            .zip(results)
            .map(|(candidate, result)| Ran { candidate, result })
            .collect(),
        decision,
        wall: start.elapsed(),
    })
}
