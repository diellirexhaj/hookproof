//! Builds the JSON an event sends to a hook. The fields and examples follow
//! the hooks reference.

use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use serde_json::{Map, Value, json};

use crate::events::{Event, MatchOn};
use crate::settings::Places;

pub struct Request<'a> {
    pub event: &'a Event,
    pub tool: Option<&'a str>,
    pub input: Option<Value>,
    /// Overrides, applied last. Dots reach into objects.
    pub fields: Vec<(String, Value)>,
    pub cwd: &'a Path,
    /// Holds the transcript and the scratchpad of the pretended session.
    pub session: &'a Path,
}

/// Recognisable in logs that a hook writes.
pub const SESSION_ID: &str = "00000000-0000-4000-8000-000000000000";
const TOOL_USE_ID: &str = "toolu_00000000000000000000000";

pub fn build(r: &Request, places: &Places) -> Result<Map<String, Value>> {
    let name = r.event.name;
    if !r.event.is_tool_event() && (r.tool.is_some() || r.input.is_some()) {
        bail!("{name} is not about a tool; set its fields with --field name=value");
    }
    let mut p = Map::new();
    let mut set = |k: &str, v: Value| {
        p.insert(k.to_owned(), v);
    };
    set("session_id", json!(SESSION_ID));
    if !matches!(name, "SessionStart" | "Setup" | "InstructionsLoaded") {
        set("prompt_id", json!("00000000-0000-4000-8000-000000000001"));
    }
    set("transcript_path", json!(r.session.join("transcript.jsonl")));
    set("cwd", json!(r.cwd));
    set("scratchpad_dir", json!(r.session.join("scratchpad")));
    if let Some(mode) = permission_mode(name) {
        set("permission_mode", json!(mode));
    }
    if r.event.match_on == MatchOn::ToolName || matches!(name, "Stop" | "SubagentStop") {
        set("effort", json!({"level": "medium"}));
        set("model", json!("claude-opus-5"));
        set("context_window", json!({"context_window_size": 200_000}));
    }
    set("hook_event_name", json!(name));

    let project = &places.project;
    if r.event.is_tool_event() {
        let tool = r.tool.unwrap_or("Bash");
        let mut input = match &r.input {
            Some(v) => v.clone(),
            None => sample_input(tool, r.cwd),
        };
        absolute_paths(tool, &mut input, r.cwd, &places.home);
        set("tool_name", json!(tool));
        match name {
            "PostToolUse" => {
                let response = sample_response(tool, &input);
                set("tool_input", input);
                set("tool_response", response);
            }
            _ => set("tool_input", input),
        }
        if name != "PermissionRequest" {
            set("tool_use_id", json!(TOOL_USE_ID));
        }
        if let Some(server) = mcp_server(tool) {
            set("mcp_server", json!({"name": server, "source": "project"}));
        }
    }
    match name {
        "SessionStart" => {
            set("source", json!("startup"));
            set("model", json!("claude-opus-5"));
        }
        "Setup" => set("trigger", json!("init")),
        "InstructionsLoaded" => {
            set("file_path", json!(project.join("CLAUDE.md")));
            set("memory_type", json!("Project"));
            set("load_reason", json!("session_start"));
        }
        "UserPromptSubmit" => set(
            "prompt",
            json!("Write a function to calculate the factorial of a number"),
        ),
        "UserPromptExpansion" => {
            set("expansion_type", json!("slash_command"));
            set("command_name", json!("example-skill"));
            set("command_args", json!("arg1 arg2"));
            set("command_source", json!("projectSettings"));
            set("prompt", json!("/example-skill arg1 arg2"));
        }
        "PreSkillShellCommand" => {
            set("command_name", json!("example-skill"));
            set("command_source", json!("projectSettings"));
            set("invoked_by", json!("user"));
        }
        "MessageDisplay" => {
            set("turn_id", json!("00000000-0000-4000-8000-000000000002"));
            set("message_id", json!("00000000-0000-4000-8000-000000000003"));
            set("index", json!(0));
            set("final", json!(true));
            set("delta", json!("Here is the plan:\n"));
        }
        "PermissionRequest" => set("permission_suggestions", json!([])),
        "PermissionDenied" => set("reason", json!("[Irreversible Local Destruction]")),
        "PostToolUse" => set("duration_ms", json!(12)),
        "PostToolUseFailure" => {
            set("error", json!("Exit code 1\nError: example failure"));
            set("is_interrupt", json!(false));
            set("duration_ms", json!(4187));
        }
        "PostToolBatch" => set(
            "tool_calls",
            json!([{
                "tool_name": "Read",
                "tool_input": {"file_path": r.cwd.join("README.md")},
                "tool_use_id": TOOL_USE_ID,
                "tool_response": "1\tExample"
            }]),
        ),
        "Notification" => {
            set("message", json!("Claude needs your permission"));
            set("notification_type", json!("permission_prompt"));
        }
        "SubagentStart" => {
            set("agent_id", json!("agent-abc123"));
            set("agent_type", json!("general-purpose"));
        }
        "SubagentStop" => {
            set("stop_hook_active", json!(false));
            set("agent_id", json!("agent-abc123"));
            set("agent_type", json!("general-purpose"));
            set(
                "agent_transcript_path",
                json!(r.session.join("agent-abc123.jsonl")),
            );
            set("last_assistant_message", json!("Analysis complete."));
            set("background_tasks", json!([]));
            set("session_crons", json!([]));
        }
        "TaskCreated" | "TaskCompleted" => {
            set("task_id", json!("1"));
            set("task_subject", json!("Implement user authentication"));
            set("task_description", json!("Add login and signup endpoints"));
        }
        "Stop" => {
            set("stop_hook_active", json!(false));
            set("last_assistant_message", json!("The change is done."));
            set("background_tasks", json!([]));
            set("session_crons", json!([]));
        }
        "StopFailure" => {
            set("error", json!("rate_limit"));
            set("error_details", json!("429 Too Many Requests"));
            set(
                "last_assistant_message",
                json!("API Error: Rate limit reached"),
            );
        }
        "Interrupt" => {
            set("source", json!("user"));
            set("reason", json!("stop"));
            set("via", json!("terminal"));
        }
        "TeammateIdle" => {
            set("teammate_name", json!("researcher"));
            set("team_name", json!("session-a1b2c3d4"));
        }
        "ConfigChange" => {
            set("source", json!("project_settings"));
            set(
                "file_path",
                json!(project.join(".claude").join("settings.json")),
            );
        }
        "CwdChanged" => {
            set("old_cwd", json!(project));
            set("new_cwd", json!(r.cwd));
        }
        "DirectoryAdded" => {
            set("directory", json!(places.home.join("other-repo")));
            set("source", json!("slash_command"));
        }
        "FileChanged" => {
            set("file_path", json!(project.join(".envrc")));
            set("event", json!("change"));
        }
        "WorktreeCreate" => set("name", json!("feature-auth")),
        "WorktreeRemove" => set(
            "worktree_path",
            json!(
                project
                    .join(".claude")
                    .join("worktrees")
                    .join("feature-auth")
            ),
        ),
        "PreCompact" => {
            set("trigger", json!("manual"));
            set("custom_instructions", Value::Null);
        }
        "PostCompact" => {
            set("trigger", json!("manual"));
            set("compact_summary", json!("Summary of the conversation."));
        }
        "PreModelSwitch" | "PostModelSwitch" => {
            set("from_model", json!("claude-sonnet-5"));
            set("to_model", json!("claude-opus-5"));
            set("requested_model", json!("opus"));
            set("source", json!("command"));
            if name == "PreModelSwitch" {
                set("context_tokens", json!(50_000));
                set("prompt_cache_warm", json!(true));
                set("cache_ttl", json!("5m"));
                set("estimated_cache_write_usd", json!(0.3125));
                set("pricing", json!("catalog"));
            }
        }
        "SessionEnd" => set("reason", json!("other")),
        "Elicitation" => {
            set("mcp_server_name", json!("my-mcp-server"));
            set("message", json!("Please provide your username"));
            set("mode", json!("form"));
            set(
                "requested_schema",
                json!({"type": "object", "properties": {"username": {"type": "string", "title": "Username"}}}),
            );
        }
        "ElicitationResult" => {
            set("mcp_server_name", json!("my-mcp-server"));
            set("action", json!("accept"));
            set("content", json!({"username": "alice"}));
            set("mode", json!("form"));
        }
        _ => {}
    }
    for (key, value) in &r.fields {
        assign(&mut p, key, value.clone())?;
    }
    Ok(p)
}

fn permission_mode(event: &str) -> Option<&'static str> {
    match event {
        "PermissionDenied" => Some("auto"),
        "UserPromptSubmit"
        | "UserPromptExpansion"
        | "PreSkillShellCommand"
        | "PreToolUse"
        | "PermissionRequest"
        | "PostToolUse"
        | "PostToolUseFailure"
        | "PostToolBatch"
        | "SubagentStop"
        | "TaskCompleted"
        | "Stop"
        | "Interrupt"
        | "TeammateIdle" => Some("default"),
        _ => None,
    }
}

fn mcp_server(tool: &str) -> Option<&str> {
    let (server, _) = tool.strip_prefix("mcp__")?.split_once("__")?;
    Some(server)
}

fn sample_input(tool: &str, cwd: &Path) -> Value {
    let file = cwd.join("example.txt");
    match tool {
        "Bash" => json!({"command": "echo hello", "description": "Print a greeting"}),
        "PowerShell" => json!({"command": "Write-Output hello", "description": "Print a greeting"}),
        "Monitor" => json!({"command": "tail -f app.log", "description": "Watch the log"}),
        "Write" => json!({"file_path": file, "content": "example\n"}),
        "Edit" => {
            json!({"file_path": file, "old_string": "a", "new_string": "b", "replace_all": false})
        }
        "Read" => json!({"file_path": file}),
        "NotebookEdit" => json!({"notebook_path": cwd.join("a.ipynb"), "new_source": "1 + 1"}),
        "Glob" => json!({"pattern": "**/*.ts"}),
        "Grep" => json!({"pattern": "TODO", "output_mode": "content"}),
        "WebFetch" => json!({"url": "https://example.com/", "prompt": "Summarize the page"}),
        "WebSearch" => json!({"query": "example query"}),
        "Agent" => {
            json!({"prompt": "Find all API endpoints", "description": "Find endpoints", "subagent_type": "Explore"})
        }
        _ => json!({}),
    }
}

fn sample_response(tool: &str, input: &Value) -> Value {
    match tool {
        "Bash" | "PowerShell" => json!({"stdout": "", "stderr": "", "interrupted": false}),
        "Write" => json!({"filePath": input.get("file_path"), "type": "create"}),
        "Edit" => json!({"filePath": input.get("file_path")}),
        _ => json!({}),
    }
}

/// Claude Code expands `~` and relative paths before a hook sees them.
fn absolute_paths(tool: &str, input: &mut Value, cwd: &Path, home: &Path) {
    if !matches!(tool, "Write" | "Edit" | "Read") {
        return;
    }
    let Some(Value::String(path)) = input.get_mut("file_path") else {
        return;
    };
    let joined = match path.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => cwd.join(&*path),
    };
    let mut flat = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                flat.pop();
            }
            other => flat.push(other),
        }
    }
    *path = flat.to_string_lossy().into_owned();
}

/// `a.b=1` sets a field inside an object.
fn assign(target: &mut Map<String, Value>, key: &str, value: Value) -> Result<()> {
    match key.split_once('.') {
        None => {
            target.insert(key.to_owned(), value);
            Ok(())
        }
        Some((head, rest)) => {
            let child = target
                .entry(head.to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            let child = child
                .as_object_mut()
                .with_context(|| format!("cannot set {key}: {head} is not an object"))?;
            assign(child, rest, value)
        }
    }
}

/// `name=value`, where the value may be JSON or plain text.
pub fn parse_field(text: &str) -> Result<(String, Value), String> {
    let (key, value) = text
        .split_once('=')
        .ok_or_else(|| format!("{text:?} is not name=value"))?;
    if key.is_empty() || key.split('.').any(str::is_empty) {
        return Err(format!("{text:?} has an empty field name"));
    }
    let value = serde_json::from_str(value).unwrap_or_else(|_| Value::String(value.to_owned()));
    Ok((key.to_owned(), value))
}

/// The text the matcher of this event is compared with.
pub fn match_value(event: &Event, payload: &Map<String, Value>) -> Option<String> {
    let text = |k: &str| {
        payload
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    match event.match_on {
        MatchOn::Nothing => None,
        MatchOn::ToolName => Some(text("tool_name")),
        MatchOn::Field { name, .. } => {
            let value = text(name);
            // The long-context variant has the same canonical name.
            Some(value.strip_suffix("[1m]").unwrap_or(&value).to_owned())
        }
        MatchOn::FileName => {
            let path = text("file_path");
            Some(path.rsplit(['/', '\\']).next().unwrap_or("").to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{EVENTS, find};

    fn places() -> Places {
        let root = std::env::temp_dir();
        Places {
            project: root.join("proj"),
            home: root.join("home"),
            config: root.join("home").join(".claude"),
            project_only: false,
        }
    }

    fn make(
        event: &str,
        tool: Option<&str>,
        input: Option<Value>,
        fields: &[&str],
    ) -> Map<String, Value> {
        let places = places();
        let r = Request {
            event: find(event).unwrap(),
            tool,
            input,
            fields: fields.iter().map(|f| parse_field(f).unwrap()).collect(),
            cwd: &places.project,
            session: &places.home,
        };
        build(&r, &places).unwrap()
    }

    #[test]
    fn every_event_has_the_field_its_matcher_needs() {
        for e in EVENTS {
            let p = make(e.name, None, None, &[]);
            assert_eq!(p["hook_event_name"], e.name);
            if e.match_on != MatchOn::Nothing {
                let v = match_value(e, &p).unwrap();
                assert!(!v.is_empty(), "{}", e.name);
                if let MatchOn::Field { values, .. } = e.match_on {
                    assert!(
                        values.is_empty() || values.contains(&v.as_str()),
                        "{}",
                        e.name
                    );
                }
            }
        }
    }

    #[test]
    fn paths_become_absolute_and_lose_their_dots() {
        let p = make(
            "PreToolUse",
            Some("Edit"),
            Some(json!({"file_path": "src/../.env"})),
            &[],
        );
        assert_eq!(
            p["tool_input"]["file_path"],
            json!(places().project.join(".env"))
        );
        let p = make(
            "PreToolUse",
            Some("Read"),
            Some(json!({"file_path": "~/x"})),
            &[],
        );
        assert_eq!(p["tool_input"]["file_path"], json!(places().home.join("x")));
    }

    #[test]
    fn fields_override_and_reach_into_objects() {
        let p = make(
            "PreToolUse",
            Some("Bash"),
            None,
            &[
                "permission_mode=plan",
                "tool_input.timeout=5",
                "agent_type=Explore",
            ],
        );
        assert_eq!(p["permission_mode"], "plan");
        assert_eq!(p["tool_input"]["timeout"], 5);
        assert_eq!(p["tool_input"]["command"], "echo hello");
        assert!(parse_field("novalue").is_err() && parse_field("a..b=1").is_err());
    }

    #[test]
    fn mcp_tools_name_their_server() {
        let p = make("PreToolUse", Some("mcp__memory__create"), None, &[]);
        assert_eq!(p["mcp_server"]["name"], "memory");
    }
}
