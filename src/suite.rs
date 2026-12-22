//! `hookproof.toml`: cases with an expected decision.

use std::path::Path;

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::decision::Decision;
use crate::events::{self, EVENTS, Event};
use crate::fire::Fired;

pub const FILE_NAME: &str = "hookproof.toml";

/// Unknown keys are errors: a misspelled check would pass without checking.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSuite {
    #[serde(default, rename = "case")]
    cases: Vec<RawCase>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCase {
    name: Option<String>,
    event: String,
    tool: Option<String>,
    input: Option<Value>,
    #[serde(default)]
    fields: Map<String, Value>,
    expect: String,
    reason_contains: Option<String>,
    context_contains: Option<String>,
    max_ms: Option<u64>,
    hooks: Option<usize>,
}

#[derive(Debug)]
pub struct Case {
    pub name: String,
    pub event: &'static Event,
    pub tool: Option<String>,
    pub input: Option<Value>,
    pub fields: Vec<(String, Value)>,
    pub expect: Decision,
    pub reason_contains: Option<String>,
    pub context_contains: Option<String>,
    pub max_ms: Option<u64>,
    /// How many hooks have to run.
    pub hooks: Option<usize>,
}

pub fn load(path: &Path) -> Result<Vec<Case>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    parse(&text).with_context(|| format!("in {}", path.display()))
}

pub fn parse(text: &str) -> Result<Vec<Case>> {
    let raw: RawSuite = toml::from_str(text)?;
    if raw.cases.is_empty() {
        bail!("there is no [[case]]");
    }
    raw.cases
        .into_iter()
        .enumerate()
        .map(|(i, c)| {
            let label = c.name.clone().unwrap_or_else(|| format!("case {}", i + 1));
            case(c).with_context(|| format!("in {label:?}"))
        })
        .collect()
}

pub fn event(name: &str) -> Result<&'static Event> {
    events::find(name).with_context(|| {
        let hint = match events::closest(name, EVENTS.iter().map(|e| e.name)) {
            Some(k) => format!(", did you mean {k}?"),
            None => "; `hookproof events` lists them".to_owned(),
        };
        format!("there is no event {name:?}{hint}")
    })
}

pub fn decision(name: &str) -> Result<Decision, String> {
    let known = Decision::NAMES;
    known
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, d)| *d)
        .ok_or_else(|| {
            let names: Vec<_> = known.iter().map(|(n, _)| *n).collect();
            format!("{name:?} is not a decision; use {}", names.join(", "))
        })
}

fn case(c: RawCase) -> Result<Case> {
    let event = event(&c.event)?;
    let name = c.name.unwrap_or_else(|| match &c.tool {
        Some(t) => format!("{} {t} is {}", c.event, c.expect),
        None => format!("{} is {}", c.event, c.expect),
    });
    Ok(Case {
        name,
        event,
        tool: c.tool,
        input: c.input,
        fields: c.fields.into_iter().collect(),
        expect: decision(&c.expect).map_err(anyhow::Error::msg)?,
        reason_contains: c.reason_contains,
        context_contains: c.context_contains,
        max_ms: c.max_ms,
        hooks: c.hooks,
    })
}

impl Case {
    /// Everything that is not as expected. Empty means passed.
    pub fn check(&self, fired: &Fired) -> Vec<String> {
        let mut out = Vec::new();
        let ran = fired.ran().count();
        if fired.decision != self.expect {
            let mut text = format!(
                "expected {}, got {}",
                self.expect.name(),
                if ran == 0 {
                    "none, because no hook ran"
                } else {
                    fired.decision.name()
                }
            );
            for h in &fired.hooks {
                match (&h.result, &h.candidate.status) {
                    (Some((_, v)), _) => {
                        // What happens next is the same for every hook.
                        let tail = format!("; {}", self.event.proceeds);
                        let why = v.why.strip_suffix(&tail).unwrap_or(&v.why);
                        text += &format!("\n{}: {}: {why}", h.candidate.hook.place(), v.label());
                    }
                    (
                        None,
                        crate::fire::Status::Skipped(why) | crate::fire::Status::NotHere(why),
                    ) => text += &format!("\n{}: not run, {why}", h.candidate.hook.place()),
                    (None, crate::fire::Status::Runs) => {}
                }
            }
            out.push(text);
        }
        let decided = out.is_empty();
        let contains = |what: &str, wanted: &Option<String>, texts: Vec<&String>| {
            // With the wrong decision, a missing reason is no news.
            let wanted = wanted.as_ref().filter(|_| decided)?;
            if texts.iter().any(|t| t.contains(wanted.as_str())) {
                return None;
            }
            Some(match texts.as_slice() {
                [] => format!("expected a {what} with {wanted:?}, but there is none"),
                t => format!("the {what} does not contain {wanted:?}: {:?}", t[0]),
            })
        };
        let reasons = fired.ran().filter_map(|(_, _, v)| v.reason.as_ref());
        out.extend(contains("reason", &self.reason_contains, reasons.collect()));
        let contexts = fired.ran().filter_map(|(_, _, v)| v.context.as_ref());
        out.extend(contains(
            "context",
            &self.context_contains,
            contexts.collect(),
        ));
        if let Some(max) = self.max_ms {
            for (hook, outcome, _) in fired.ran() {
                let took = outcome.duration.as_millis() as u64;
                if took > max {
                    out.push(format!(
                        "{} took {took} ms, the limit is {max} ms",
                        hook.place()
                    ));
                }
            }
        }
        if let Some(n) = self.hooks
            && n != ran
        {
            out.push(format!("expected {n} hooks to run, but {ran} did"));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_case() {
        let c = parse(
            "[[case]]\nevent = \"PreToolUse\"\ntool = \"Bash\"\ninput = { command = \"ls\" }\nfields = { permission_mode = \"plan\" }\nexpect = \"blocked\"\n",
        )
        .unwrap();
        assert_eq!(c[0].name, "PreToolUse Bash is blocked");
        assert_eq!(c[0].expect, Decision::Blocked);
        assert_eq!(c[0].input.as_ref().unwrap()["command"], "ls");
    }

    #[test]
    fn mistakes_are_errors() {
        for (bad, expect) in [
            ("", "no [[case]]"),
            (
                "[[case]]\nevent = \"PreToolUse\"\nexpect = \"deny\"",
                "use blocked",
            ),
            (
                "[[case]]\nevent = \"PreToolUs\"\nexpect = \"none\"",
                "did you mean PreToolUse?",
            ),
            (
                "[[case]]\nevent = \"Stop\"\nexpect = \"none\"\nreason = \"x\"",
                "reason",
            ),
            ("[[case]]\nevent = \"Stop\"", "expect"),
        ] {
            let err = format!("{:#}", parse(bad).unwrap_err());
            assert!(err.contains(expect), "{bad:?} gave {err:?}");
        }
    }
}
