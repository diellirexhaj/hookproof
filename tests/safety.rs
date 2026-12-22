//! The promises about what is run and what is not.

mod common;

use std::time::{Duration, Instant};

use common::{fixture, one, read, with};
use serde_json::json;

/// Writes a marker file if anything ever runs it.
const TRAP: &str = "echo ran > marker.txt";

#[test]
fn the_simulated_tool_call_is_never_run() {
    let f = fixture();
    // Every hook reads its input and passes it on, so the text really arrives.
    f.user(
        &json!({"hooks": {
            "PreToolUse": [{"matcher": "", "hooks": [
                {"type": "command", "command": "cat >> seen.txt"},
                {"type": "command", "command": "cat >> seen.txt", "if": "Bash(echo *)", "timeout": 61}
            ]}],
            "UserPromptSubmit": [{"hooks": [{"type": "command", "command": "cat >> seen.txt"}]}]
        }})
        .to_string(),
    );
    let input = json!({"command": TRAP}).to_string();
    for tool in ["Bash", "PowerShell", "Monitor"] {
        f.run(&["fire", "PreToolUse", "--tool", tool, "--input", &input])
            .code(0);
    }
    let nested = json!({"command": format!("$({TRAP}) `{TRAP}`")}).to_string();
    f.run(&["fire", "PreToolUse", "--tool", "Bash", "--input", &nested])
        .code(0);
    f.run(&["fire", "PreToolUse", "--input", &input, "--dry-run"])
        .code(0);
    f.run(&[
        "fire",
        "UserPromptSubmit",
        "--field",
        &format!("prompt={TRAP}"),
    ])
    .code(0);
    f.run(&["bench", "PreToolUse", "--input", &input, "-n", "2"])
        .code(0);
    f.file(
        "hookproof.toml",
        &format!(
            "[[case]]\nevent = \"PreToolUse\"\ntool = \"Bash\"\ninput = {{ command = \"{TRAP}\" }}\nexpect = \"none\"\n"
        ),
    );
    f.run(&["test"]).code(0);

    let seen = read(&f.project.join("seen.txt"));
    assert!(
        seen.matches(TRAP).count() >= 8,
        "the hooks got the text: {seen}"
    );
    assert!(
        !f.exists("marker.txt"),
        "something ran the simulated command"
    );
    // The trap itself works.
    f.user(&one("Stop", "", TRAP));
    f.run(&["fire", "Stop"]).code(0);
    assert!(f.exists("marker.txt"));
}

#[test]
fn list_lint_and_dry_run_start_nothing() {
    let f = fixture();
    f.script(".claude/hooks/trap.sh", &format!("#!/bin/sh\n{TRAP}\n"));
    f.project(
        &json!({"hooks": {
            "PreToolUse": [{"hooks": [
                {"type": "command", "command": TRAP},
                {"type": "command", "command": "\"$CLAUDE_PROJECT_DIR\"/.claude/hooks/trap.sh"},
                {"type": "command", "command": "sh", "args": ["-c", TRAP]}
            ]}],
            "Stop": [{"hooks": [{"type": "command", "command": TRAP}]}]
        }})
        .to_string(),
    );
    for args in [
        &["list"][..],
        &["list", "--format", "json"],
        &["lint"],
        &["lint", "--format", "json"],
        &["lint", "--format", "github", "--strict"],
        &["fire", "PreToolUse", "--dry-run", "--trust-project"],
        &["events"],
    ] {
        assert!(f.run(args).code < 2, "{args:?}");
        assert!(!f.exists("marker.txt"), "{args:?} ran a hook");
    }
}

/// Only `run.rs` can start a process, so the other modules cannot by accident.
#[test]
fn one_module_starts_processes() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut users = Vec::new();
    for entry in std::fs::read_dir(src).unwrap() {
        let path = entry.unwrap().path();
        let text = read(&path);
        if [
            "Command::new",
            "process::Command",
            "CommandWrap",
            ".spawn()",
        ]
        .iter()
        .any(|t| text.contains(t))
        {
            users.push(path.file_name().unwrap().to_string_lossy().into_owned());
        }
    }
    assert_eq!(users, ["run.rs"]);
}

#[test]
fn project_hooks_need_trust() {
    let f = fixture();
    f.project(&one("PreToolUse", "", TRAP));
    f.file(
        "hookproof.toml",
        "[[case]]\nevent = \"PreToolUse\"\nexpect = \"none\"\n",
    );
    for args in [
        &["fire", "PreToolUse"][..],
        &["bench", "PreToolUse"],
        &["test"],
    ] {
        f.run(args)
            .code(2)
            .has("--trust-project")
            .has(".claude/settings.json:1  echo ran > marker.txt");
        assert!(!f.exists("marker.txt"), "{args:?} ran without permission");
    }
    // settings.local.json can come with a repository as well.
    std::fs::rename(
        f.project.join(".claude/settings.json"),
        f.project.join(".claude/settings.local.json"),
    )
    .unwrap();
    f.run(&["fire", "PreToolUse"]).code(2);
    assert!(!f.exists("marker.txt"));

    f.run(&["fire", "PreToolUse", "--trust-project"]).code(0);
    assert!(f.exists("marker.txt"));
}

#[test]
fn a_project_hook_holds_back_the_user_hooks_too() {
    let f = fixture();
    f.user(&one("PreToolUse", "", "echo ran > user.txt"));
    f.project(&one("PreToolUse", "", TRAP));
    f.run(&["fire", "PreToolUse"]).code(2);
    assert!(!f.exists("user.txt") && !f.exists("marker.txt"));
    f.run(&["fire", "PreToolUse", "--project-only", "--trust-project"])
        .code(0);
    assert!(!f.exists("user.txt") && f.exists("marker.txt"));
}

/// Checks that a file stops growing, so its writer is gone.
fn assert_quiet(path: &std::path::Path) {
    assert!(path.exists(), "the background process never started");
    std::thread::sleep(Duration::from_millis(500));
    let before = read(path).len();
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(before, read(path).len(), "a process is still running");
}

#[test]
fn a_timeout_ends_the_whole_process_tree() {
    let f = fixture();
    // The inner loop outlives its parent, so nothing links it to the hook.
    let command = "(sh -c 'while :; do echo x >> beat.txt; sleep 0.1; done' &) ; sleep 300";
    // On a busy machine the shells may need more than the shortest timeout.
    for timeout in [3, 10, 40] {
        f.user(&with(
            "PreToolUse",
            "",
            json!({"type": "command", "command": command, "timeout": timeout}),
        ));
        let start = Instant::now();
        f.run(&["fire", "PreToolUse"])
            .code(1)
            .has(&format!("FAILED OPEN: no answer after {timeout} s"));
        assert!(start.elapsed() < Duration::from_secs(timeout + 60));
        if f.exists("beat.txt") {
            break;
        }
    }
    assert_quiet(&f.project.join("beat.txt"));
}

#[test]
fn nothing_stays_behind_after_a_normal_exit() {
    let f = fixture();
    let command = "(sh -c 'while :; do echo x >> beat.txt; sleep 0.1; done' >/dev/null 2>&1 &) ; while [ ! -s beat.txt ]; do sleep 0.1; done";
    f.user(&one("PreToolUse", "", command));
    f.run(&["fire", "PreToolUse"]).code(0);
    assert_quiet(&f.project.join("beat.txt"));
}
