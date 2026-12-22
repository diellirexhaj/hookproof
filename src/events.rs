//! What the hooks reference says about each event.

/// What the `matcher` field is compared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchOn {
    /// A matcher on this event is silently ignored.
    Nothing,
    ToolName,
    Field {
        name: &'static str,
        /// All documented values, empty when users can define their own.
        values: &'static [&'static str],
    },
    /// The last part of `file_path`.
    FileName,
}

/// What exit code 2 does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitTwo {
    Blocks,
    /// Stderr goes to Claude, but nothing is stopped.
    Feedback,
    /// No effect on what happens. The text says who sees stderr, if anybody.
    NoEffect(&'static str),
}

/// Which JSON fields carry a decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decides {
    /// `hookSpecificOutput.permissionDecision`: allow, deny, ask, defer.
    Permission,
    /// The same fields, but everything except allow blocks.
    SkillCommand,
    /// `permissionDecision` without defer, or a top-level `decision`.
    ModelSwitch,
    /// `hookSpecificOutput.decision.behavior`.
    PermissionRequest,
    /// Top-level `decision: "block"` stops something.
    Block,
    /// Top-level `decision: "block"` only sends the reason to Claude.
    Feedback,
    /// `hookSpecificOutput.action`.
    Elicitation,
    /// Stdout is the worktree path, a non-zero exit code fails.
    WorktreeCreate,
    /// Only the exit code counts.
    WorktreeRemove,
    Nothing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kinds {
    All,
    /// Everything but `agent`.
    NoAgent,
    /// No `prompt` and no `agent`.
    NoModel,
    CommandAndMcp,
    CommandOnly,
}

impl Kinds {
    pub fn allows(self, kind: &str) -> bool {
        match self {
            Self::All => true,
            Self::NoAgent => kind != "agent",
            Self::NoModel => !matches!(kind, "agent" | "prompt"),
            Self::CommandAndMcp => matches!(kind, "command" | "mcp_tool"),
            Self::CommandOnly => kind == "command",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Event {
    pub name: &'static str,
    pub match_on: MatchOn,
    pub exit_two: ExitTwo,
    pub decides: Decides,
    pub kinds: Kinds,
    /// What a block does, as the end of a sentence.
    pub blocked: &'static str,
    /// What happens when nothing blocks.
    pub proceeds: &'static str,
}

const USER: ExitTwo = ExitTwo::NoEffect("only the user sees stderr");
const NOBODY: ExitTwo = ExitTwo::NoEffect("the exit code and stderr are ignored");

const fn field(name: &'static str, values: &'static [&'static str]) -> MatchOn {
    MatchOn::Field { name, values }
}

const fn event(
    name: &'static str,
    match_on: MatchOn,
    exit_two: ExitTwo,
    decides: Decides,
    kinds: Kinds,
    blocked: &'static str,
    proceeds: &'static str,
) -> Event {
    Event {
        name,
        match_on,
        exit_two,
        decides,
        kinds,
        blocked,
        proceeds,
    }
}

const TOOL_CALL: &str = "the tool call goes ahead through the normal permission flow";

pub const EVENTS: &[Event] = &[
    event(
        "SessionStart",
        field("source", &["startup", "resume", "clear", "compact", "fork"]),
        USER,
        Decides::Nothing,
        Kinds::CommandAndMcp,
        "",
        "the session starts",
    ),
    event(
        "Setup",
        field("trigger", &["init", "maintenance"]),
        NOBODY,
        Decides::Nothing,
        Kinds::CommandOnly,
        "",
        "setup continues",
    ),
    event(
        "InstructionsLoaded",
        field(
            "load_reason",
            &[
                "session_start",
                "nested_traversal",
                "path_glob_match",
                "include",
                "compact",
            ],
        ),
        NOBODY,
        Decides::Nothing,
        Kinds::NoModel,
        "",
        "the instructions stay loaded",
    ),
    event(
        "UserPromptSubmit",
        MatchOn::Nothing,
        ExitTwo::Blocks,
        Decides::Block,
        Kinds::All,
        "the prompt is rejected",
        "the prompt reaches Claude",
    ),
    event(
        "UserPromptExpansion",
        field("command_name", &[]),
        ExitTwo::Blocks,
        Decides::Block,
        Kinds::All,
        "the command is not expanded",
        "the command is expanded",
    ),
    event(
        "PreSkillShellCommand",
        field("tool_name", &["Bash", "PowerShell"]),
        ExitTwo::Blocks,
        Decides::SkillCommand,
        Kinds::NoModel,
        "the skill loads without running this command",
        "the command runs while the skill loads",
    ),
    event(
        "MessageDisplay",
        MatchOn::Nothing,
        ExitTwo::NoEffect("the original text is displayed"),
        Decides::Nothing,
        Kinds::NoModel,
        "",
        "the text is displayed",
    ),
    event(
        "PreToolUse",
        MatchOn::ToolName,
        ExitTwo::Blocks,
        Decides::Permission,
        Kinds::All,
        "the tool call does not run",
        TOOL_CALL,
    ),
    event(
        "PermissionRequest",
        MatchOn::ToolName,
        ExitTwo::NoEffect("deny through the `decision` object instead"),
        Decides::PermissionRequest,
        Kinds::NoAgent,
        "the permission is denied",
        "the user is asked as usual",
    ),
    event(
        "PermissionDenied",
        MatchOn::ToolName,
        NOBODY,
        Decides::Nothing,
        Kinds::All,
        "",
        "the call stays denied",
    ),
    event(
        "PostToolUse",
        MatchOn::ToolName,
        ExitTwo::Feedback,
        Decides::Feedback,
        Kinds::All,
        "",
        "Claude continues; the tool already ran",
    ),
    event(
        "PostToolUseFailure",
        MatchOn::ToolName,
        ExitTwo::Feedback,
        Decides::Feedback,
        Kinds::All,
        "",
        "Claude continues; the tool already failed",
    ),
    event(
        "PostToolBatch",
        MatchOn::Nothing,
        ExitTwo::Blocks,
        Decides::Block,
        Kinds::All,
        "Claude stops before the next model call",
        "Claude continues",
    ),
    event(
        "Notification",
        field(
            "notification_type",
            &[
                "permission_prompt",
                "idle_prompt",
                "auth_success",
                "auth_storage_failure",
                "elicitation_dialog",
                "elicitation_url_dialog",
                "elicitation_complete",
                "elicitation_response",
                "agent_needs_input",
                "agent_completed",
                "quota_auto_resume_fired",
                "quota_auto_resume_stale",
                "quota_auto_resume_disabled",
                "plugin_notification",
            ],
        ),
        NOBODY,
        Decides::Nothing,
        Kinds::NoModel,
        "",
        "the notification is shown",
    ),
    event(
        "SubagentStart",
        field("agent_type", &[]),
        USER,
        Decides::Nothing,
        Kinds::NoModel,
        "",
        "the subagent starts",
    ),
    event(
        "SubagentStop",
        field("agent_type", &[]),
        ExitTwo::Blocks,
        Decides::Block,
        Kinds::All,
        "the subagent keeps working",
        "the subagent stops",
    ),
    event(
        "TaskCreated",
        MatchOn::Nothing,
        ExitTwo::Blocks,
        Decides::Block,
        Kinds::All,
        "the task is not created",
        "the task is created",
    ),
    event(
        "TaskCompleted",
        MatchOn::Nothing,
        ExitTwo::Blocks,
        Decides::Block,
        Kinds::All,
        "the task stays open",
        "the task is marked as completed",
    ),
    event(
        "Stop",
        MatchOn::Nothing,
        ExitTwo::Blocks,
        Decides::Block,
        Kinds::All,
        "Claude keeps working",
        "Claude stops",
    ),
    event(
        "StopFailure",
        field(
            "error",
            &[
                "rate_limit",
                "authentication_failed",
                "oauth_org_not_allowed",
                "account_on_hold",
                "billing_error",
                "invalid_request",
                "model_not_found",
                "server_error",
                "max_output_tokens",
                "cloud_credential_error",
                "unknown",
            ],
        ),
        NOBODY,
        Decides::Nothing,
        Kinds::NoModel,
        "",
        "the turn has already ended",
    ),
    event(
        "Interrupt",
        field("source", &["user", "session", "system"]),
        NOBODY,
        Decides::Nothing,
        Kinds::NoModel,
        "",
        "the interrupt happens",
    ),
    event(
        "TeammateIdle",
        MatchOn::Nothing,
        ExitTwo::Blocks,
        Decides::Block,
        Kinds::All,
        "the teammate keeps working",
        "the teammate goes idle",
    ),
    event(
        "ConfigChange",
        field(
            "source",
            &[
                "user_settings",
                "project_settings",
                "local_settings",
                "policy_settings",
                "skills",
            ],
        ),
        ExitTwo::Blocks,
        Decides::Block,
        Kinds::NoModel,
        "the changed settings are not loaded",
        "the changed settings are loaded",
    ),
    event(
        "CwdChanged",
        MatchOn::Nothing,
        USER,
        Decides::Nothing,
        Kinds::NoModel,
        "",
        "the folder has already changed",
    ),
    event(
        "DirectoryAdded",
        field("source", &["slash_command", "register_repo_root"]),
        ExitTwo::NoEffect("stderr goes to the debug log"),
        Decides::Nothing,
        Kinds::NoModel,
        "",
        "the folder is already added",
    ),
    event(
        "FileChanged",
        MatchOn::FileName,
        USER,
        Decides::Nothing,
        Kinds::NoModel,
        "",
        "the file has already changed",
    ),
    event(
        "WorktreeCreate",
        MatchOn::Nothing,
        ExitTwo::Blocks,
        Decides::WorktreeCreate,
        Kinds::NoModel,
        "the worktree is not created",
        "the worktree is used",
    ),
    event(
        "WorktreeRemove",
        MatchOn::Nothing,
        ExitTwo::Blocks,
        Decides::WorktreeRemove,
        Kinds::NoModel,
        "the removal fails if the folder still exists",
        "the worktree counts as removed",
    ),
    event(
        "PreCompact",
        field("trigger", &["manual", "auto"]),
        ExitTwo::Blocks,
        Decides::Block,
        Kinds::NoModel,
        "the conversation is not compacted",
        "the conversation is compacted",
    ),
    event(
        "PostCompact",
        field("trigger", &["manual", "auto"]),
        USER,
        Decides::Nothing,
        Kinds::NoModel,
        "",
        "the conversation is already compacted",
    ),
    event(
        "PreModelSwitch",
        field("to_model", &[]),
        ExitTwo::Blocks,
        Decides::ModelSwitch,
        Kinds::NoModel,
        "the model does not change",
        "the model changes",
    ),
    event(
        "PostModelSwitch",
        field("to_model", &[]),
        USER,
        Decides::Nothing,
        Kinds::NoModel,
        "",
        "the model has already changed",
    ),
    event(
        "Elicitation",
        field("mcp_server_name", &[]),
        ExitTwo::Blocks,
        Decides::Elicitation,
        Kinds::NoModel,
        "the request is declined and no dialog appears",
        "the dialog appears",
    ),
    event(
        "ElicitationResult",
        field("mcp_server_name", &[]),
        ExitTwo::Blocks,
        Decides::Elicitation,
        Kinds::NoModel,
        "the answer is turned into a decline",
        "the answer goes to the server",
    ),
    event(
        "SessionEnd",
        field(
            "reason",
            &["clear", "resume", "logout", "prompt_input_exit", "other"],
        ),
        USER,
        Decides::Nothing,
        Kinds::NoModel,
        "",
        "the session ends",
    ),
];

/// Tool names from the tools reference.
pub const TOOLS: &[&str] = &[
    "Agent",
    "Artifact",
    "AskUserQuestion",
    "Bash",
    "CodeHost",
    "CronCreate",
    "CronDelete",
    "CronList",
    "Edit",
    "EndConversation",
    "EnterPlanMode",
    "EnterWorktree",
    "ExitPlanMode",
    "ExitWorktree",
    "Glob",
    "Grep",
    "ListAgents",
    "ListMcpResourcesTool",
    "ListPlugins",
    "ListSkills",
    "LSP",
    "McpEvents",
    "Monitor",
    "NotebookEdit",
    "PowerShell",
    "propose_skills",
    "PushNotification",
    "Read",
    "ReadMcpResourceTool",
    "RemoteTrigger",
    "REPL",
    "ReportFindings",
    "ScheduleWakeup",
    "SearchPlugins",
    "SearchSkills",
    "SendFeedback",
    "SendMessage",
    "SendUserFile",
    "ShareOnboardingGuide",
    "Skill",
    "SubagentHandback",
    "SuggestPluginInstall",
    "SuggestSkills",
    "TaskCreate",
    "TaskGet",
    "TaskList",
    "TaskOutput",
    "TaskStop",
    "TaskUpdate",
    "TodoWrite",
    "ToolSearch",
    "WaitForMcpServers",
    "WebFetch",
    "WebSearch",
    "Workflow",
    "Write",
];

pub fn find(name: &str) -> Option<&'static Event> {
    EVENTS.iter().find(|e| e.name == name)
}

/// The known name closest to a misspelled one, if any is close.
pub fn closest<'a>(name: &str, known: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let wanted = name.to_lowercase();
    known
        .map(|k| (distance(&wanted, &k.to_lowercase()), k))
        .filter(|(d, k)| *d <= (k.len() / 4).max(1))
        .min_by_key(|(d, _)| *d)
        .map(|(_, k)| k)
}

fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = diagonal + usize::from(ca != *cb);
            diagonal = row[j + 1];
            row[j + 1] = cost.min(diagonal + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

impl Event {
    /// True when a hook on this event can stop or decide something, so that a
    /// broken hook lets something through.
    pub fn can_decide(&self) -> bool {
        !matches!(self.decides, Decides::Nothing | Decides::Feedback)
    }

    /// The documented default, in seconds.
    pub fn default_timeout(&self, kind: &str) -> f64 {
        match self.name {
            // Shared by all hooks of the event.
            "SessionEnd" => 1.5,
            "MessageDisplay" => 10.0,
            "UserPromptSubmit" | "Interrupt" | "PreModelSwitch" | "PostModelSwitch" => 30.0,
            _ => match kind {
                "prompt" => 30.0,
                "agent" => 60.0,
                _ => 600.0,
            },
        }
    }

    /// Plain text on stdout becomes context for Claude.
    pub fn takes_plain_context(&self) -> bool {
        matches!(
            self.name,
            "UserPromptSubmit" | "UserPromptExpansion" | "SessionStart" | "PostModelSwitch"
        )
    }

    pub fn has_env_file(&self) -> bool {
        matches!(
            self.name,
            "SessionStart" | "Setup" | "CwdChanged" | "FileChanged"
        )
    }

    pub fn is_tool_event(&self) -> bool {
        self.match_on == MatchOn::ToolName || self.name == "PreSkillShellCommand"
    }

    /// `FileChanged` and `StopFailure` treat hyphens, spaces and commas as
    /// regular expression characters.
    pub fn narrow_matcher(&self) -> bool {
        matches!(self.name, "FileChanged" | "StopFailure")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_blocking_events_say_what_is_blocked() {
        let mut names: Vec<_> = EVENTS.iter().map(|e| e.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), EVENTS.len());
        for e in EVENTS {
            assert_eq!(e.can_decide(), !e.blocked.is_empty(), "{}", e.name);
        }
    }

    #[test]
    fn suggests_close_names_only() {
        let known = || EVENTS.iter().map(|e| e.name);
        assert_eq!(closest("pretooluse", known()), Some("PreToolUse"));
        assert_eq!(closest("PreToolUsed", known()), Some("PreToolUse"));
        assert_eq!(closest("OnSave", known()), None);
    }
}
