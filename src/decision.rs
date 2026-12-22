//! Turns what a hook printed and how it ended into what Claude Code would do.

use serde::Serialize;
use serde_json::{Map, Value};

use crate::events::{Decides, Event, ExitTwo};
use crate::run::{End, Outcome};
use crate::settings::Hook;

/// Ordered from weakest to strongest: when several hooks disagree, the
/// strongest wins. A failure ranks above an allow so that it is not hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    /// The hook ran and left the decision to Claude Code.
    None,
    /// Something was sent to Claude, nothing was stopped.
    Feedback,
    Allowed,
    /// The hook did not do its job.
    Failed,
    Asked,
    Deferred,
    Blocked,
}

impl Decision {
    pub const NAMES: &'static [(&'static str, Decision)] = &[
        ("blocked", Decision::Blocked),
        ("allowed", Decision::Allowed),
        ("asked", Decision::Asked),
        ("deferred", Decision::Deferred),
        ("feedback", Decision::Feedback),
        ("none", Decision::None),
        ("failed", Decision::Failed),
    ];

    pub fn name(self) -> &'static str {
        Self::NAMES
            .iter()
            .find(|(_, d)| *d == self)
            .map_or("none", |(n, _)| n)
    }
}

#[derive(Debug, Clone)]
pub struct Verdict {
    pub decision: Decision,
    /// A guard that failed and let the action through.
    pub open: bool,
    /// Plain words, without the decision itself.
    pub why: String,
    /// The reason the hook gave.
    pub reason: Option<String>,
    /// Text that reaches Claude.
    pub context: Option<String>,
    pub notes: Vec<String>,
    /// Exit 2 that comes from a broken script and not from a rule.
    pub accident: bool,
}

impl Verdict {
    /// `blocked`, `no decision` or `FAILED OPEN`.
    pub fn label(&self) -> &'static str {
        match self.decision {
            Decision::Failed if self.open => "FAILED OPEN",
            Decision::Failed => "FAILED",
            Decision::None => "no decision",
            other => other.name(),
        }
    }
}

/// Text over this length is replaced by a file path and a preview.
const CONTEXT_CAP: usize = 10_000;

/// `onFailure` has no effect on these.
pub const REPEATS: [&str; 4] = ["Stop", "SubagentStop", "TaskCompleted", "TeammateIdle"];

/// Events that pass `additionalContext` on to Claude.
const TAKES_CONTEXT: [&str; 11] = [
    "SessionStart",
    "SubagentStart",
    "UserPromptSubmit",
    "UserPromptExpansion",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PostToolBatch",
    "Stop",
    "SubagentStop",
    "PostModelSwitch",
];

/// Events that discard `continue`.
const IGNORES_CONTINUE: [&str; 16] = [
    "Setup",
    "InstructionsLoaded",
    "MessageDisplay",
    "Notification",
    "TaskCreated",
    "ConfigChange",
    "CwdChanged",
    "DirectoryAdded",
    "FileChanged",
    "WorktreeCreate",
    "WorktreeRemove",
    "PreCompact",
    "PostCompact",
    "SessionEnd",
    "Elicitation",
    "ElicitationResult",
];

enum Printed {
    Nothing,
    Plain,
    Object(Map<String, Value>),
    /// Meant as JSON, but not usable.
    Broken(String),
}

struct Judge<'a> {
    event: &'a Event,
    hook: &'a Hook,
    run: &'a Outcome,
    lacks_git_bash: bool,
    notes: Vec<String>,
}

pub fn judge(event: &Event, hook: &Hook, run: &Outcome, lacks_git_bash: bool) -> Verdict {
    let mut j = Judge {
        event,
        hook,
        run,
        lacks_git_bash,
        notes: Vec::new(),
    };
    let mut verdict = j.verdict();
    for text in [&verdict.context, &verdict.reason].into_iter().flatten() {
        if text.chars().count() > CONTEXT_CAP {
            j.notes.push(format!(
                "the text has {} characters; above {CONTEXT_CAP}, Claude only gets a file path and a preview",
                text.chars().count()
            ));
        }
    }
    if run.held_open && run.end != End::TimedOut {
        j.notes.push(
            "a process it started kept stdout open, which delays every call by up to 10 s; redirect its output".into(),
        );
        if verdict.decision == Decision::Allowed && event.decides == Decides::Permission {
            verdict.decision = Decision::Blocked;
            verdict.why = "it allowed the call, but Claude Code refuses an allow while a background process still holds stdout".into();
        }
    }
    verdict.notes = j.notes;
    verdict
}

/// Seconds without a needless fraction.
pub fn seconds(s: f64) -> String {
    if s.fract() == 0.0 {
        format!("{s:.0} s")
    } else {
        format!("{s} s")
    }
}

impl Judge<'_> {
    fn note(&mut self, text: impl Into<String>) {
        self.notes.push(text.into());
    }

    fn make(&self, decision: Decision, why: impl Into<String>) -> Verdict {
        Verdict {
            decision,
            open: false,
            why: why.into(),
            reason: None,
            context: None,
            notes: Vec::new(),
            accident: false,
        }
    }

    fn none(&self, why: &str) -> Verdict {
        self.make(Decision::None, format!("{why}; {}", self.event.proceeds))
    }

    fn blocked(&self, why: &str, reason: Option<String>) -> Verdict {
        Verdict {
            reason,
            ..self.make(
                Decision::Blocked,
                format!("{why}, so {}", self.event.blocked),
            )
        }
    }

    fn stderr(&self) -> Option<String> {
        let t = self.run.stderr.trim();
        (!t.is_empty()).then(|| t.to_owned())
    }

    fn failure_blocks(&self) -> bool {
        match self.hook.text("onFailure") {
            Some("block") => !REPEATS.contains(&self.event.name) && self.event.can_decide(),
            Some(_) => false,
            None => {
                self.lacks_git_bash
                    && self.hook.args().is_none()
                    && self.hook.text("shell").is_none()
                    && matches!(
                        self.event.name,
                        "PreToolUse" | "PermissionRequest" | "PreSkillShellCommand"
                    )
            }
        }
    }

    fn failure(&self, what: &str) -> Verdict {
        if self.failure_blocks() {
            let rule = match self.hook.text("onFailure") {
                Some(_) => "onFailure is \"block\"",
                None => "without Git Bash a failing guard blocks",
            };
            return self.blocked(&format!("{what}; {rule}"), self.stderr());
        }
        if self.event.decides == Decides::WorktreeCreate {
            return self.blocked(what, self.stderr());
        }
        let open = self.event.can_decide();
        Verdict {
            open,
            ..self.make(Decision::Failed, format!("{what}; {}", self.event.proceeds))
        }
    }

    fn verdict(&mut self) -> Verdict {
        if self.hook.background() {
            let wakes = self.hook.flag("asyncRewake") && self.run.end == End::Exit(2);
            return if wakes {
                Verdict {
                    context: self.stderr().or(Some(self.run.stdout.trim().to_owned())),
                    ..self.make(
                        Decision::Feedback,
                        "exit 2 of a background hook wakes Claude",
                    )
                }
            } else {
                let context = match read(&self.run.stdout) {
                    Printed::Object(map) if self.validate(&map).is_ok() => map
                        .get("hookSpecificOutput")
                        .and_then(|i| i.get("additionalContext"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    _ => None,
                };
                Verdict {
                    context,
                    ..self.none("a background hook cannot decide anything")
                }
            };
        }
        let code = match &self.run.end {
            End::CannotStart(e) => return self.failure(&format!("it cannot start: {e}")),
            End::TimedOut => {
                let what = format!(
                    "no answer after {}, so its output is discarded",
                    seconds(self.hook.timeout())
                );
                return if self.event.name == "PreModelSwitch" {
                    self.blocked(&what, None)
                } else {
                    self.failure(&what)
                };
            }
            End::Signal(n) => return self.failure(&format!("it was ended by signal {n}")),
            End::Exit(c) => *c,
        };
        match self.event.decides {
            Decides::WorktreeCreate => return self.worktree_create(code),
            Decides::WorktreeRemove if code != 0 => {
                return self.blocked(&format!("exit {code}"), self.stderr());
            }
            Decides::WorktreeRemove => return self.none("exit 0"),
            _ => {}
        }
        if matches!(self.event.name, "StopFailure" | "Interrupt") {
            return self.none("output and exit code are ignored on this event");
        }

        let printed = match read(&self.run.stdout) {
            Printed::Object(map) => match self.validate(&map) {
                Ok(()) => Printed::Object(map),
                Err(e) => Printed::Broken(e),
            },
            other => other,
        };
        match (code, printed) {
            (2, printed) => self.exit_two(printed),
            (0, Printed::Object(map)) => self.fields(&map, code),
            (0, Printed::Nothing) => self.none("exit 0 without output"),
            (0, Printed::Plain) => self.plain(),
            (0, Printed::Broken(e)) => self.failure(&format!("exit 0, but {e}")),
            (_, Printed::Object(map)) => {
                if self.failure_blocks() {
                    return self.failure(&format!("exit {code}"));
                }
                self.note(format!(
                    "exit {code} is ignored because stdout is valid JSON; exit 0 when printing a decision"
                ));
                self.fields(&map, code)
            }
            (_, printed) => {
                let mut what = match self.event.can_decide() {
                    true => format!("exit {code} does not block, only exit 2 does"),
                    false => format!("exit {code} is an error"),
                };
                if let Printed::Broken(e) = printed {
                    what += &format!(", and {e}");
                }
                if matches!(code, 126 | 127) {
                    self.note("this exit code usually means the shell could not run the command");
                }
                self.failure(&what)
            }
        }
    }

    fn exit_two(&mut self, printed: Printed) -> Verdict {
        let name = self.event.name;
        let stderr = self.run.stderr.to_lowercase();
        if REPEATS.contains(&name)
            && self.run.stdout.trim().is_empty()
            && (stderr.contains("no such file") || stderr.contains("can't open"))
        {
            return self.failure(
                "exit 2 with a message about a missing file counts as a missing script here",
            );
        }
        let fields = match &printed {
            Printed::Object(map) => Some(map),
            _ => None,
        };
        let inner = fields.and_then(|m| m.get("hookSpecificOutput"));
        if matches!(name, "Stop" | "SubagentStop")
            && fields.and_then(|m| m.get("continue")) == Some(&Value::Bool(false))
        {
            return self.none("`continue: false` wins over exit 2");
        }
        match self.event.exit_two {
            ExitTwo::Blocks => {
                let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_owned);
                let permission = inner.and_then(|i| i.get("permissionDecision"));
                let own = if permission.and_then(Value::as_str) == Some("deny") {
                    text(inner.and_then(|i| i.get("permissionDecisionReason")))
                } else if fields.is_some_and(|m| m.get("decision").is_some_and(|d| d == "block")) {
                    text(fields.and_then(|m| m.get("reason")))
                } else {
                    None
                };
                if permission.and_then(Value::as_str) == Some("allow") {
                    self.note("it also printed an allow, which exit 2 overrules");
                }
                let reason = own.or_else(|| self.stderr());
                if reason.is_none() {
                    self.note("stderr is empty, so nobody learns why");
                }
                // Shells and Python use exit 2 for their own errors.
                let accident = [
                    "syntax error",
                    "unexpected eof",
                    "unterminated quoted",
                    "can't open file",
                    "no such file",
                ]
                .iter()
                .any(|e| stderr.contains(e));
                if accident {
                    self.note("this looks like a broken script and not like a rule, so it blocks every call");
                }
                Verdict {
                    accident,
                    ..self.blocked("exit 2", reason)
                }
            }
            ExitTwo::Feedback => Verdict {
                context: self.stderr(),
                ..self.make(
                    Decision::Feedback,
                    format!("exit 2 shows stderr to Claude; {}", self.event.proceeds),
                )
            },
            ExitTwo::NoEffect(who) => {
                if self.event.decides == Decides::PermissionRequest {
                    if let Printed::Object(map) = &printed {
                        return self.fields(map, 2);
                    }
                    return self.failure(&format!("exit 2 is not a decision on this event; {who}"));
                }
                self.none(&format!("exit 2 cannot stop anything on {name}, {who}"))
            }
        }
    }

    fn plain(&mut self) -> Verdict {
        let text = self.run.stdout.trim().to_owned();
        if holds_output_object(&text) {
            return self.failure(
                "stdout has other text around the JSON, so all of it is read as plain text and the JSON is ignored",
            );
        }
        if self.event.takes_plain_context() {
            return Verdict {
                context: Some(text),
                ..self.none("plain text on stdout becomes context for Claude")
            };
        }
        if self.event.name == "PreCompact" {
            return self.none("plain text on stdout becomes instructions for the summary");
        }
        self.note("plain text on stdout reaches nobody on this event");
        self.none("exit 0 without JSON")
    }

    fn worktree_create(&self, code: i32) -> Verdict {
        if code != 0 {
            return self.blocked(&format!("exit {code}"), self.stderr());
        }
        let path = self
            .run
            .stdout
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| !l.is_empty());
        match path {
            Some(p) => self.none(&format!("exit 0 with the path {p:?}")),
            None => self.blocked("it printed no path", None),
        }
    }

    /// The documented schema. A violation makes Claude Code drop all fields.
    fn validate(&self, map: &Map<String, Value>) -> Result<(), String> {
        let wrong =
            |k: &str, want: &str| Err(format!("the JSON is rejected: `{k}` must be {want}"));
        for (key, ok, want) in [
            (
                "continue",
                Value::is_boolean as fn(&Value) -> bool,
                "true or false",
            ),
            ("suppressOutput", Value::is_boolean, "true or false"),
            ("stopReason", Value::is_string, "a string"),
            ("systemMessage", Value::is_string, "a string"),
            ("terminalSequence", Value::is_string, "a string"),
            ("reason", Value::is_string, "a string"),
            ("hookSpecificOutput", Value::is_object, "an object"),
        ] {
            if map.get(key).is_some_and(|v| !ok(v)) {
                return wrong(key, want);
            }
        }
        if let Some(d) = map.get("decision")
            && !matches!(d.as_str(), Some("block" | "approve"))
        {
            return Err(format!(
                "the JSON is rejected: top-level `decision` can only be \"block\", not {d}"
            ));
        }
        let Some(inner) = map.get("hookSpecificOutput").and_then(Value::as_object) else {
            return Ok(());
        };
        let name = self.event.name;
        match inner.get("hookEventName").and_then(Value::as_str) {
            None => {
                return Err(format!(
                    "the JSON is rejected: `hookSpecificOutput` needs \"hookEventName\": \"{name}\""
                ));
            }
            Some(n) if n == name => {}
            Some("PreToolUse") if name == "PreSkillShellCommand" => {}
            Some(n) => {
                return Err(format!(
                    "the JSON is rejected: `hookEventName` is {n:?} but this is {name}"
                ));
            }
        }
        if inner
            .get("additionalContext")
            .is_some_and(|v| !v.is_string())
        {
            return wrong("additionalContext", "a string");
        }
        if let Some(d) = inner.get("permissionDecision") {
            let known: &[&str] = match self.event.decides {
                Decides::ModelSwitch => &["allow", "deny", "ask"],
                _ => &["allow", "deny", "ask", "defer"],
            };
            if !d.as_str().is_some_and(|d| known.contains(&d)) {
                return Err(format!(
                    "the JSON is rejected: `permissionDecision` is {d}, not one of {}",
                    known.join(", ")
                ));
            }
        }
        if self.event.decides == Decides::PermissionRequest
            && let Some(d) = inner.get("decision")
            && !matches!(
                d.get("behavior").and_then(Value::as_str),
                Some("allow" | "deny")
            )
        {
            return wrong("decision.behavior", "\"allow\" or \"deny\"");
        }
        Ok(())
    }

    fn fields(&mut self, map: &Map<String, Value>, code: i32) -> Verdict {
        let empty = Map::new();
        let inner = map
            .get("hookSpecificOutput")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let text = |m: &Map<String, Value>, k: &str| m.get(k)?.as_str().map(str::to_owned);
        let permission = inner.get("permissionDecision").and_then(Value::as_str);
        let blocks = map.get("decision").is_some_and(|d| d == "block");
        let reason = text(inner, "permissionDecisionReason").or_else(|| text(map, "reason"));
        let changed = inner.get("updatedInput").is_some();
        let stops = map.get("continue") == Some(&Value::Bool(false));

        let mut v = match self.event.decides {
            Decides::Permission => {
                let old = map.get("decision").and_then(Value::as_str);
                if permission.is_none() && old.is_some() {
                    self.note("top-level `decision` is deprecated on PreToolUse, use hookSpecificOutput.permissionDecision");
                }
                match permission.or(match old {
                    Some("approve") => Some("allow"),
                    Some("block") => Some("deny"),
                    _ => None,
                }) {
                    Some("deny") => self.blocked("it denied the call", reason),
                    Some("ask") => Verdict {
                        reason,
                        ..self.make(Decision::Asked, "the user is asked before the tool call runs")
                    },
                    Some("defer") => Verdict {
                        reason,
                        ..self.make(
                            Decision::Deferred,
                            "a `claude -p` run pauses at this call; an interactive session follows the normal permission flow",
                        )
                    },
                    Some("allow") => {
                        let extra = if changed { " with changed input" } else { "" };
                        let why = format!(
                            "the tool call runs{extra} without asking, unless a deny or ask rule applies"
                        );
                        Verdict {
                            reason,
                            ..self.make(Decision::Allowed, why)
                        }
                    }
                    _ if changed => self.none("it only changed the tool input"),
                    _ => self.none("the JSON holds no decision"),
                }
            }
            Decides::SkillCommand => {
                if stops {
                    Verdict {
                        reason: text(map, "stopReason"),
                        ..self.make(
                            Decision::Blocked,
                            "it returned `continue: false`, so invoking the skill fails",
                        )
                    }
                } else if blocks || changed || matches!(permission, Some("deny" | "ask" | "defer"))
                {
                    self.blocked("anything but an allow blocks here", reason)
                } else {
                    self.none("the JSON does not block")
                }
            }
            Decides::ModelSwitch => match permission {
                _ if blocks => self.blocked("it returned `decision: \"block\"`", reason),
                Some("deny") => self.blocked("it denied the switch", reason),
                Some("ask") => Verdict {
                    reason,
                    ..self.make(
                        Decision::Asked,
                        "the user is asked before the model changes",
                    )
                },
                Some("allow") => self.make(Decision::Allowed, "the model changes"),
                _ => self.none("the JSON holds no decision"),
            },
            Decides::PermissionRequest => {
                let d = inner.get("decision").and_then(Value::as_object);
                match d.and_then(|d| d.get("behavior")).and_then(Value::as_str) {
                    Some("deny") => {
                        self.blocked("it denied the request", d.and_then(|d| text(d, "message")))
                    }
                    Some(_) => self.make(
                        Decision::Allowed,
                        "the permission is granted without asking, unless a deny rule applies",
                    ),
                    None => self.none("the JSON holds no decision"),
                }
            }
            Decides::Block
                if stops && matches!(self.event.name, "Stop" | "SubagentStop" | "TeammateIdle") =>
            {
                self.none("it returned `continue: false`")
            }
            Decides::Block if stops && self.event.name == "PostToolBatch" => {
                let reason = text(map, "stopReason").or(reason);
                self.blocked("it returned `continue: false`", reason)
            }
            Decides::Block if blocks => {
                if reason.is_none() {
                    self.note("`reason` is missing, so nobody learns why");
                }
                self.blocked("it returned `decision: \"block\"`", reason)
            }
            Decides::Block => self.none("the JSON does not block"),
            Decides::Feedback if blocks => Verdict {
                context: reason,
                ..self.make(
                    Decision::Feedback,
                    format!("Claude gets the reason; {}", self.event.proceeds),
                )
            },
            Decides::Elicitation => {
                if code != 0 && !inner.is_empty() {
                    self.note(format!("hookSpecificOutput is ignored on exit {code}"));
                }
                match inner.get("action").and_then(Value::as_str) {
                    // The reason is documented to be discarded here.
                    _ if blocks => self.blocked("it returned `decision: \"block\"`", None),
                    Some("decline" | "cancel") if code == 0 => {
                        self.blocked("it declined the request", None)
                    }
                    Some("accept") if code == 0 => self.make(
                        Decision::Allowed,
                        "the request is answered without a dialog",
                    ),
                    _ => self.none("the JSON holds no decision"),
                }
            }
            _ => self.none("this event has no decision"),
        };
        if let Some(context) = text(inner, "additionalContext") {
            if !TAKES_CONTEXT.contains(&self.event.name) {
                self.note("`additionalContext` reaches nobody on this event");
            } else if v.context.is_none() {
                v.context = Some(context);
            }
        }
        let on_stop = matches!(self.event.name, "Stop" | "SubagentStop");
        if on_stop && !stops && v.decision == Decision::None && v.context.is_some() {
            v.decision = Decision::Feedback;
            v.why = format!("Claude gets the text, so {}", self.event.blocked);
        }
        if stops && v.decision != Decision::Blocked {
            self.note(match self.event.name {
                "PreToolUse" => {
                    "`continue: false` ends Claude's turn but does not block this call; add permissionDecision \"deny\""
                }
                name if IGNORES_CONTINUE.contains(&name) => {
                    "`continue: false` is ignored on this event"
                }
                _ => "`continue: false` ends Claude's turn",
            });
        }
        self.misplaced(map, v)
    }

    /// Fields at the wrong level are dropped without any message, which is one
    /// of the quietest ways for a guard to do nothing.
    fn misplaced(&mut self, map: &Map<String, Value>, v: Verdict) -> Verdict {
        for key in [
            "additionalContext",
            "updatedInput",
            "permissionDecisionReason",
        ] {
            if map.contains_key(key) {
                self.note(format!(
                    "`{key}` at the top level is ignored, it belongs inside hookSpecificOutput"
                ));
            }
        }
        if map.contains_key("permissionDecision") && v.decision == Decision::None {
            return self.failure(
                "`permissionDecision` at the top level is ignored, it belongs inside hookSpecificOutput",
            );
        }
        let inner = map.get("hookSpecificOutput");
        let nested = |k: &str| inner.is_some_and(|i| i.get(k).is_some());
        if self.event.decides == Decides::Block && v.decision == Decision::None {
            if nested("permissionDecision") {
                return self.failure(
                    "`permissionDecision` has no effect on this event, it uses a top-level `decision: \"block\"`",
                );
            }
            if nested("decision") {
                return self.failure(
                    "`decision` inside hookSpecificOutput is ignored on this event, it belongs at the top level",
                );
            }
        }
        v
    }
}

fn read(stdout: &str) -> Printed {
    let t = stdout.trim();
    if t.is_empty() {
        return Printed::Nothing;
    }
    if !t.starts_with('{') || !t.ends_with('}') {
        return Printed::Plain;
    }
    let error = match serde_json::from_str::<Value>(t) {
        Ok(Value::Object(map)) => return Printed::Object(map),
        Ok(_) => return Printed::Plain,
        Err(e) => e,
    };
    // Several JSON lines are a log, unless one of them is meant as the answer.
    let lines: Vec<&str> = t.lines().filter(|l| !l.trim().is_empty()).collect();
    let parsed: Result<Vec<Value>, _> = lines.iter().map(|l| serde_json::from_str(l)).collect();
    match parsed {
        Ok(values) if values.len() > 1 => {
            if values.iter().any(is_output_object) {
                Printed::Broken("stdout holds more than one JSON object".into())
            } else {
                Printed::Plain
            }
        }
        _ => Printed::Broken(format!("stdout looks like JSON but is not valid: {error}")),
    }
}

fn is_output_object(v: &Value) -> bool {
    const KNOWN: [&str; 9] = [
        "continue",
        "stopReason",
        "suppressOutput",
        "systemMessage",
        "terminalSequence",
        "decision",
        "reason",
        "hookSpecificOutput",
        "permissionDecision",
    ];
    v.as_object()
        .is_some_and(|m| KNOWN.iter().any(|k| m.contains_key(*k)))
}

/// Finds a decision that is buried in other output.
fn holds_output_object(text: &str) -> bool {
    text.match_indices('{').take(50).any(|(at, _)| {
        let mut values = serde_json::Deserializer::from_str(&text[at..]).into_iter::<Value>();
        matches!(values.next(), Some(Ok(v)) if is_output_object(&v))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::find;
    use crate::settings::Scope;
    use serde_json::json;
    use std::time::Duration;

    struct Try {
        event: &'static str,
        handler: Value,
        end: End,
        out: &'static str,
        err: &'static str,
        no_git_bash: bool,
    }

    fn on(event: &'static str) -> Try {
        Try {
            event,
            handler: json!({"type": "command", "command": "x", "timeout": 5}),
            end: End::Exit(0),
            out: "",
            err: "",
            no_git_bash: false,
        }
    }

    impl Try {
        fn exit(mut self, code: i32) -> Self {
            self.end = End::Exit(code);
            self
        }
        fn out(mut self, text: &'static str) -> Self {
            self.out = text;
            self
        }
        fn err(mut self, text: &'static str) -> Self {
            self.err = text;
            self
        }
        fn end(mut self, end: End) -> Self {
            self.end = end;
            self
        }
        fn set(mut self, key: &str, value: Value) -> Self {
            self.handler[key] = value;
            self
        }
        fn judge(&self) -> Verdict {
            let hook = Hook {
                event: self.event.into(),
                matcher: None,
                handler: self.handler.as_object().unwrap().clone(),
                scope: Scope::User,
                file: "settings.json".into(),
                shown: "settings.json".into(),
                line: 1,
            };
            let outcome = Outcome {
                end: self.end.clone(),
                stdout: self.out.into(),
                stderr: self.err.into(),
                duration: Duration::ZERO,
                held_open: false,
                env_file: String::new(),
            };
            judge(find(self.event).unwrap(), &hook, &outcome, self.no_git_bash)
        }
        #[track_caller]
        fn is(self, label: &str) -> Verdict {
            let v = self.judge();
            assert_eq!(v.label(), label, "{}: {}", self.event, v.why);
            v
        }
    }

    const DENY: &str = r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"no"}}"#;
    const ALLOW: &str =
        r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}"#;

    #[test]
    fn exit_codes_of_a_guard() {
        let pre = || on("PreToolUse");
        pre().is("no decision");
        let v = pre().exit(2).err("because\n").is("blocked");
        assert_eq!(v.reason.as_deref(), Some("because"));
        assert!(!v.accident);
        for code in [1, 3, 127, -1] {
            let v = pre().exit(code).err("because").is("FAILED OPEN");
            assert!(
                v.why.contains(&format!("exit {code} does not block")),
                "{}",
                v.why
            );
        }
        pre().end(End::TimedOut).out(DENY).is("FAILED OPEN");
        pre().end(End::Signal(9)).is("FAILED OPEN");
        pre().end(End::CannotStart("gone".into())).is("FAILED OPEN");
    }

    #[test]
    fn json_answers_of_a_guard() {
        let pre = || on("PreToolUse");
        assert_eq!(pre().out(DENY).is("blocked").reason.as_deref(), Some("no"));
        pre().out(ALLOW).is("allowed");
        pre().out(r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"ask"}}"#).is("asked");
        pre().out(r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"defer"}}"#).is("deferred");
        // The old form still works.
        pre()
            .out(r#"{"decision":"block","reason":"old"}"#)
            .is("blocked");
        // With valid JSON the exit code does not matter, except for 2.
        let v = pre().exit(1).out(DENY).is("blocked");
        assert!(v.notes[0].contains("exit 1 is ignored"));
        pre().exit(2).out(ALLOW).is("blocked");
        pre().out(r#"{"systemMessage":"hi"}"#).is("no decision");
        assert!(
            pre().out(r#"{"continue":false}"#).is("no decision").notes[0]
                .contains("does not block")
        );
    }

    #[test]
    fn answers_that_do_nothing() {
        for out in [
            "checking...\n{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"deny\"}}",
            "{\"hookSpecificOutput\":{\"permissionDecision\":\"deny\"}}",
            "{\"hookSpecificOutput\":{\"hookEventName\":\"PostToolUse\",\"permissionDecision\":\"deny\"}}",
            "{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"block\"}}",
            "{\"permissionDecision\":\"deny\"}",
            "{\"decision\":\"deny\"}",
            "{\"continue\":\"false\"}",
            "{'decision': 'block'}",
            "{\"decision\":\"block\"}\n{\"decision\":\"block\"}",
        ] {
            on("PreToolUse").out(out).is("FAILED OPEN");
        }
        on("Stop")
            .out(r#"{"hookSpecificOutput":{"hookEventName":"Stop","decision":"block"}}"#)
            .is("FAILED OPEN");
        // A log is not a failed answer.
        on("PreToolUse")
            .out("{\"a\":1}\n{\"b\":2}")
            .is("no decision");
        on("PreToolUse").out("just text").is("no decision");
    }

    #[test]
    fn on_failure_block() {
        let strict = |e| on(e).set("onFailure", json!("block"));
        strict("PreToolUse").exit(1).is("blocked");
        strict("PreToolUse").exit(1).out(ALLOW).is("blocked");
        strict("PreToolUse").end(End::TimedOut).is("blocked");
        strict("PreToolUse").is("no decision");
        strict("Stop").exit(1).is("FAILED OPEN");
        // Without Git Bash this is the default, for shell form only.
        let mut t = on("PreToolUse").exit(1);
        t.no_git_bash = true;
        t.is("blocked");
        let mut t = on("PreToolUse").exit(1).set("args", json!([]));
        t.no_git_bash = true;
        t.is("FAILED OPEN");
        let mut t = on("PreToolUse").exit(1).set("onFailure", json!("continue"));
        t.no_git_bash = true;
        t.is("FAILED OPEN");
    }

    #[test]
    fn events_differ() {
        on("PostToolUse").exit(2).err("fix it").is("feedback");
        on("PostToolUse")
            .out(r#"{"decision":"block","reason":"fix"}"#)
            .is("feedback");
        on("Notification").exit(2).is("no decision");
        on("Stop").exit(2).err("not done").is("blocked");
        on("Stop")
            .exit(2)
            .err("sh: x: No such file or directory")
            .is("FAILED OPEN");
        on("Stop")
            .exit(2)
            .out(r#"{"continue":false}"#)
            .is("no decision");
        on("PermissionRequest").exit(2).is("FAILED OPEN");
        on("PermissionRequest")
            .out(r#"{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"deny","message":"m"}}}"#)
            .is("blocked");
        on("PreModelSwitch").end(End::TimedOut).is("blocked");
        on("WorktreeCreate").is("blocked");
        on("WorktreeCreate")
            .out("log\n/tmp/w\n\n")
            .is("no decision");
        on("WorktreeCreate").exit(1).is("blocked");
        on("StopFailure").exit(1).is("no decision");
        let v = on("SessionStart").out("use tabs").is("no decision");
        assert_eq!(v.context.as_deref(), Some("use tabs"));
        assert!(on("PreToolUse").out("use tabs").judge().context.is_none());
    }

    #[test]
    fn continue_and_context_depend_on_the_event() {
        let stop = r#"{"continue":false,"stopReason":"enough"}"#;
        let note = |event, text: &str| {
            let v = on(event).out(stop).is("no decision");
            assert!(
                v.notes.iter().any(|n| n.contains(text)),
                "{event}: {:?}",
                v.notes
            );
        };
        note("PostToolUse", "ends Claude's turn");
        note("PreToolUse", "does not block this call");
        note("TaskCreated", "ignored");
        note("Setup", "ignored");
        let v = on("PostToolBatch").out(stop).is("blocked");
        assert_eq!(v.reason.as_deref(), Some("enough"));
        on("PreSkillShellCommand").out(stop).is("blocked");

        let v = on("Stop")
            .out(r#"{"hookSpecificOutput":{"hookEventName":"Stop","additionalContext":"run the tests"}}"#)
            .is("feedback");
        assert_eq!(v.context.as_deref(), Some("run the tests"));
        assert!(v.why.contains("keeps working"));
        let v = on("Setup")
            .out(r#"{"hookSpecificOutput":{"hookEventName":"Setup","additionalContext":"x"}}"#)
            .is("no decision");
        assert!(v.context.is_none() && v.notes[0].contains("reaches nobody"));
    }

    #[test]
    fn background_hooks_cannot_block() {
        on("PreToolUse")
            .set("async", json!(true))
            .exit(2)
            .is("no decision");
        on("PreToolUse")
            .set("asyncRewake", json!(true))
            .exit(2)
            .is("feedback");
    }

    #[test]
    fn a_broken_script_is_not_a_rule() {
        let v = on("PreToolUse")
            .exit(2)
            .err("guard.sh: line 3: syntax error near `fi'")
            .is("blocked");
        assert!(v.accident);
        assert!(
            on("PreToolUse")
                .exit(2)
                .err("python3: can't open file 'x'")
                .judge()
                .accident
        );
    }

    #[test]
    fn failures_are_not_hidden_by_an_allow() {
        assert!(Decision::Failed > Decision::Allowed);
        assert!(Decision::Blocked > Decision::Deferred && Decision::Deferred > Decision::Asked);
        assert!(Decision::Asked > Decision::Failed);
    }

    #[test]
    fn hostile_output_does_not_panic() {
        let deep: &'static str = Box::leak("{\"a\":".repeat(20_000).into_boxed_str());
        for out in [
            deep,
            "{",
            "}",
            "{}",
            "{\u{0}}",
            "[{]}",
            "{\"decision\":{}}",
            "{\"hookSpecificOutput\":[]}",
        ] {
            for e in crate::events::EVENTS {
                for code in [0, 1, 2] {
                    let _ = on(e.name).out(out).exit(code).judge();
                }
            }
        }
    }
}
