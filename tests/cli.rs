mod common;

use common::{Fixture, fixture, one, run, with};
use serde_json::{Value, json};

const RM: &str = r#"{"command":"rm -rf /"}"#;

fn fire(f: &Fixture, more: &[&str]) -> Value {
    let mut args = vec!["fire", "PreToolUse", "--input", RM, "--format", "json"];
    args.extend(more);
    f.run(&args).json()
}

#[test]
fn a_working_guard_blocks_and_says_why() {
    let f = fixture();
    f.script(
        ".claude/hooks/guard.sh",
        "#!/bin/sh\nif grep -q 'rm -rf'; then echo 'no recursive delete' >&2; exit 2; fi\n",
    );
    f.project(&one(
        "PreToolUse",
        "Bash",
        "\"$CLAUDE_PROJECT_DIR\"/.claude/hooks/guard.sh",
    ));
    f.run(&["fire", "PreToolUse", "--input", RM, "--trust-project"])
        .code(0)
        .has("exit 2 after")
        .has("stderr   no recursive delete")
        .has("blocked: exit 2, so the tool call does not run")
        .has("Result: blocked");
    f.run(&["fire", "PreToolUse", "--trust-project"])
        .code(0)
        .has("Result: no decision");
}

#[test]
fn failures_are_loud() {
    let f = fixture();
    f.user(&one("PreToolUse", "Bash", "echo 'not allowed' >&2; exit 1"));
    f.run(&["fire", "PreToolUse", "--input", RM])
        .code(1)
        .has("FAILED OPEN: exit 1 does not block, only exit 2 does")
        .has("Result: FAILED OPEN");
    let v = fire(&f, &[]);
    assert_eq!(v["decision"], "failed");
    assert_eq!(v["hooks"][0]["failed_open"], true);
    assert_eq!(v["hooks"][0]["exit_code"], 1);
    assert_eq!(v["input"]["tool_input"]["command"], "rm -rf /");

    f.user(&one("PreToolUse", "Bash", "no-such-program-here"));
    let v = fire(&f, &[]);
    assert_eq!(v["decision"], "failed");
}

#[test]
fn the_hook_gets_the_event_and_the_environment() {
    let f = fixture();
    f.user(&one(
        "PreToolUse",
        "Bash",
        "cat > got.json; echo \"$CLAUDE_PROJECT_DIR|$CLAUDE_CODE_OAUTH_TOKEN|$OTEL_X|$KEPT|$CLAUDE_ENV_FILE\"",
    ));
    let mut c = f.command(&["fire", "PreToolUse", "--input", RM, "--format", "json"]);
    c.env("CLAUDE_CODE_OAUTH_TOKEN", "secret")
        .env("OTEL_X", "x")
        .env("KEPT", "kept")
        .env("CLAUDE_ENV_FILE", "outer");
    let v = run(c).json();
    let printed = v["hooks"][0]["stdout"].as_str().unwrap();
    assert!(printed.contains("my project||"), "{printed}");
    assert!(printed.trim_end().ends_with("||kept|"), "{printed}");
    let got: Value = serde_json::from_str(&common::read(&f.project.join("got.json"))).unwrap();
    assert_eq!(got["tool_name"], "Bash");
    assert_eq!(got["hook_event_name"], "PreToolUse");
    assert_eq!(got, v["input"]);
}

#[test]
fn session_start_can_write_the_env_file() {
    let f = fixture();
    f.user(&one(
        "SessionStart",
        "startup",
        "echo 'export A=1' >> \"$CLAUDE_ENV_FILE\"; echo 'Use tabs'",
    ));
    f.run(&["fire", "SessionStart"])
        .code(0)
        .has("env file export A=1")
        .has("Claude   Use tabs");
    f.run(&["fire", "SessionStart", "--field", "source=resume"])
        .has("matcher \"startup\" does not match \"resume\"")
        .has("no hook ran for this SessionStart");
}

#[test]
fn hooks_run_at_the_same_time_and_the_strongest_wins() {
    let f = fixture();
    let allow = r#"echo '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}'"#;
    // Each waits for the other, so one after the other would time out.
    let meet = |mine: &str, other: &str, then: &str| {
        json!({"type": "command", "timeout": 60, "command":
            format!("touch {mine}; while [ ! -e {other} ]; do sleep 0.05; done; {then}")})
    };
    f.user(
        &json!({"hooks": {"PreToolUse": [{"hooks": [
            meet("a", "b", allow), meet("b", "a", "exit 2")
        ]}]}})
        .to_string(),
    );
    let v = fire(&f, &[]);
    assert_eq!(v["hooks"][0]["decision"], "allowed");
    assert_eq!(v["hooks"][1]["decision"], "blocked");
    assert_eq!(v["decision"], "blocked");
}

#[test]
fn matchers_and_conditions_decide_what_runs() {
    let f = fixture();
    let hook = |c: &str, rule: Option<&str>| match rule {
        Some(r) => json!({"type": "command", "command": c, "if": r}),
        None => json!({"type": "command", "command": c}),
    };
    f.user(
        &json!({"hooks": {"PreToolUse": [
            {"matcher": "Bash|Edit", "hooks": [hook("echo list", None)]},
            {"matcher": "^B.*h$", "hooks": [hook("echo pattern", None)]},
            {"matcher": "Bas", "hooks": [hook("echo part", None)]},
            {"matcher": "Bash", "hooks": [hook("echo rm", Some("Bash(rm *)"))]},
            {"matcher": "Bash", "hooks": [hook("echo git", Some("Bash(git *)"))]},
            {"matcher": "[", "hooks": [hook("echo invalid", None)]}
        ]}})
        .to_string(),
    );
    let v = fire(&f, &[]);
    let ran: Vec<&str> = v["hooks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|h| h["ran"] == true)
        .map(|h| h["command"].as_str().unwrap())
        .collect();
    assert_eq!(ran, ["echo list", "echo pattern", "echo rm"]);
    assert!(
        v["hooks"][5]["not_run"]
            .as_str()
            .unwrap()
            .contains("not a valid regular expression")
    );
}

#[test]
fn the_same_hook_in_two_files_runs_once() {
    let f = fixture();
    f.user(&one("PreToolUse", "", "echo x >> count.txt"));
    f.project(&one("PreToolUse", "", "echo x >> count.txt"));
    fire(&f, &["--trust-project"]);
    assert_eq!(
        common::read(&f.project.join("count.txt")).lines().count(),
        1
    );
}

#[test]
fn a_project_in_the_home_folder_is_read_once() {
    let f = fixture();
    f.user(&one("PreToolUse", "", "echo x"));
    let mut c = f.command(&[]);
    c.args(["list", "--project"]).arg(&f.home);
    let out = run(c);
    out.code(0).has("1 hook in ");
}

#[test]
fn exec_form_passes_arguments_as_they_are() {
    let f = fixture();
    f.script("show args.sh", "for a in \"$@\"; do echo \"<$a>\"; done\n");
    f.user(&with(
        "PreToolUse",
        "",
        json!({"type": "command", "command": "sh", "args": [
            "${CLAUDE_PROJECT_DIR}/show args.sh", "$HOME && x", "a\"b", "", "c:\\d\\"
        ]}),
    ));
    let v = fire(&f, &[]);
    assert_eq!(
        v["hooks"][0]["stdout"], "<$HOME && x>\n<a\"b>\n<>\n<c:\\d\\>\n",
        "{v:#}"
    );
    // The whole line in `command` is a common mistake.
    f.user(&with(
        "PreToolUse",
        "",
        json!({"type": "command", "command": "sh guard.sh", "args": []}),
    ));
    f.run(&["fire", "PreToolUse"])
        .code(1)
        .has("move the rest into `args`");
    f.run(&["lint"]).code(1).has("exec-form");
}

#[test]
fn big_input_and_output_do_not_stall() {
    let f = fixture();
    // Never reads its input and prints a lot.
    f.user(&one(
        "PreToolUse",
        "",
        "head -c 3000000 /dev/zero | tr '\\0' x; exit 2",
    ));
    let input = json!({"file_path": "a", "content": "y".repeat(20_000)}).to_string();
    let v = f
        .run(&[
            "fire",
            "PreToolUse",
            "--tool",
            "Write",
            "--input",
            &input,
            "--format",
            "json",
        ])
        .json();
    assert_eq!(v["decision"], "blocked");
    assert_eq!(v["hooks"][0]["stdout"].as_str().unwrap().len(), 3_000_000);
}

#[test]
fn a_held_open_stdout_is_reported() {
    let f = fixture();
    f.user(&one("PostToolUse", "", "sleep 45 & echo started"));
    f.run(&["fire", "PostToolUse"])
        .code(0)
        .has("kept stdout open");
}

#[test]
fn expect_turns_fire_into_a_check() {
    let f = fixture();
    f.user(&one("PreToolUse", "", "exit 2"));
    let go = |d: &str| f.run(&["fire", "PreToolUse", "--expect", d]);
    go("blocked").code(0);
    go("allowed").code(1).has("expected allowed, got blocked");
    go("deny").code(2).has("not a decision");
}

const CASES: &str = r#"
[[case]]
name = "rm is blocked"
event = "PreToolUse"
tool = "Bash"
input = { command = "rm -rf /" }
expect = "blocked"
reason_contains = "recursive"
hooks = 1

[[case]]
name = "ls <passes> & is fast"
event = "PreToolUse"
tool = "Bash"
input = { command = "ls" }
expect = "none"
max_ms = 60000

[[case]]
event = "SessionStart"
expect = "none"
context_contains = "tabs"
"#;

fn suite() -> Fixture {
    let f = fixture();
    let guard = "if grep -q 'rm -rf'; then echo 'no recursive delete' >&2; exit 2; fi";
    let mut s: Value = serde_json::from_str(&one("PreToolUse", "Bash", guard)).unwrap();
    s["hooks"]["SessionStart"] =
        json!([{"hooks": [{"type": "command", "command": "echo Use tabs"}]}]);
    f.user(&s.to_string());
    f
}

#[test]
fn a_suite_that_passes() {
    let f = suite();
    f.file("hookproof.toml", CASES);
    f.run(&["test"])
        .code(0)
        .has("rm is blocked")
        .has("SessionStart is none")
        .has("3 cases, 3 passed, 0 failed");
    let junit = f.run(&["test", "--format", "junit"]);
    junit
        .code(0)
        .has("tests=\"3\" failures=\"0\"")
        .has("name=\"ls &lt;passes&gt; &amp; is fast\"");
}

#[test]
fn a_suite_that_fails() {
    let f = suite();
    f.file(
        "bad.toml",
        r#"
[[case]]
name = "wrong decision"
event = "PreToolUse"
input = { command = "ls" }
expect = "blocked"
[[case]]
name = "wrong reason"
event = "PreToolUse"
input = { command = "rm -rf x" }
expect = "blocked"
reason_contains = "because"
[[case]]
name = "too slow"
event = "PreToolUse"
expect = "none"
max_ms = 0
[[case]]
name = "nothing runs"
event = "PreToolUse"
tool = "Edit"
expect = "blocked"
[[case]]
name = "count"
event = "PreToolUse"
expect = "none"
hooks = 2
"#,
    );
    let file = f.project.join("bad.toml");
    let file = file.to_str().unwrap();
    f.run(&["test", file])
        .code(1)
        .has("expected blocked, got none")
        .has("the reason does not contain \"because\": \"no recursive delete\"")
        .has("ms, the limit is 0 ms")
        .has("expected blocked, got none, because no hook ran")
        .has("matcher \"Bash\" does not match \"Edit\"")
        .has("expected 2 hooks to run, but 1 did")
        .has("5 cases, 0 passed, 5 failed");
    let v = f.run(&["test", file, "--format", "json"]).code(1).json();
    assert_eq!(v["failed"], 5);
    f.run(&["test", file, "--format", "junit"])
        .code(1)
        .has("failures=\"5\"")
        .has("<failure message=\"expected blocked, got none\">");
}

#[test]
fn a_block_by_accident_is_pointed_out() {
    let f = fixture();
    f.user(&one(
        "PreToolUse",
        "",
        "echo 'line 3: syntax error' >&2; exit 2",
    ));
    f.file(
        "hookproof.toml",
        "[[case]]\nevent = \"PreToolUse\"\nexpect = \"blocked\"\n",
    );
    f.run(&["test"])
        .code(0)
        .has("because of an error in its script");
}

#[test]
fn bench_reports_every_hook() {
    let f = fixture();
    f.user(
        &json!({"hooks": {"PreToolUse": [{"hooks": [
            {"type": "command", "command": "exit 0"},
            {"type": "command", "command": "exit 1"}
        ]}]}})
        .to_string(),
    );
    let v = f
        .run(&["bench", "PreToolUse", "-n", "3", "--format", "json"])
        .code(0)
        .json();
    let t = v["timings"].as_array().unwrap();
    assert_eq!(t.len(), 3, "two hooks and all together");
    assert!(t[0]["min_ms"].as_f64().unwrap() > 0.0);
    assert!(t[0]["min_ms"].as_f64() <= t[0]["median_ms"].as_f64());
    assert_eq!(t[1]["failed_runs"], 3);
    f.run(&["bench", "Stop"]).code(2).has("nothing to measure");
    f.run(&["bench", "PreToolUse", "-n", "0"]).code(2);
}

/// Settings, the finding, and a part of its message.
#[test]
fn lint_finds_each_mistake() {
    let f = fixture();
    f.script(
        ".claude/hooks/weak.sh",
        "#!/bin/sh\necho checking\nif bad; then exit 1; fi\n",
    );
    f.script(
        ".claude/hooks/noisy.sh",
        "#!/bin/sh\necho checking\necho '{\"hookSpecificOutput\":{\"permissionDecision\":\"deny\"}}'\n",
    );
    f.script(".claude/hooks/good.sh", "#!/bin/sh\nexit 2\n");
    let dir = "\\\"$CLAUDE_PROJECT_DIR\\\"/.claude/hooks";
    let pre = |matcher: &str, handler: &str| {
        format!(
            "{{\"hooks\":{{\"PreToolUse\":[{{\"matcher\":\"{matcher}\",\"hooks\":[{{\"type\":\"command\",\"timeout\":5,{handler}}}]}}]}}}}"
        )
    };
    let ok = "\"command\":\"true\"";
    let cases = [
        (
            pre("Bash", "\"command\":\"true\",\"command\":\"x\""),
            "duplicate-key",
            "twice",
        ),
        (
            one("PreTooluse", "", "true"),
            "unknown-event",
            "did you mean PreToolUse?",
        ),
        (
            with("Stop", "", json!({"type": "shell", "command": "x"})),
            "handler",
            "unknown handler type",
        ),
        (
            with("Stop", "", json!({"type": "http"})),
            "handler",
            "needs `url`",
        ),
        (
            pre("", "\"command\":\"true\",\"onFailure\":\"deny\""),
            "handler",
            "onFailure must be",
        ),
        (
            pre("", "\"command\":\"true\",\"timeout\":\"5\""),
            "handler",
            "timeout must be",
        ),
        (
            with("SessionStart", "", json!({"type": "prompt", "prompt": "x"})),
            "handler-unsupported",
            "does not run prompt",
        ),
        (pre("*Bash", ok), "matcher-invalid", "not a glob"),
        (pre("bash", ok), "matcher-never", "case-sensitive"),
        (pre("mcp__db", ok), "matcher-never", "mcp__db__.*"),
        (
            pre("Bash(rm:*)", ok),
            "matcher-never",
            "put the rule in `if`",
        ),
        (
            one("FileChanged", "src/.env", "true"),
            "matcher-never",
            "file name only",
        ),
        (
            one("SessionStart", "begin", "true"),
            "matcher-never",
            "startup",
        ),
        (
            one("Stop", "Bash", "true"),
            "matcher-ignored",
            "does not support matchers",
        ),
        (pre("Bassh", ok), "matcher-unknown", "did you mean Bash?"),
        (pre("Bash", ok), "bash-only", "Bash|PowerShell"),
        (
            with(
                "Stop",
                "",
                json!({"type": "command", "command": "true", "if": "Bash(rm *)"}),
            ),
            "if-never",
            "never runs",
        ),
        (
            pre("Edit", "\"command\":\"true\",\"if\":\"Bash(rm *)\""),
            "if-never",
            "wants the tool Bash",
        ),
        (
            pre("Bash", "\"command\":\"true\",\"if\":\"rm *\""),
            "if-invalid",
            "one rule",
        ),
        (
            pre("", &format!("\"command\":\"{dir}/gone.sh\"")),
            "command-missing",
            ".claude/hooks/gone.sh does not exist",
        ),
        (
            pre(
                "",
                "\"command\":\"sh\",\"args\":[\"${CLAUDE_PROJECT_DIR}/gone.sh\"]",
            ),
            "command-missing",
            "gone.sh",
        ),
        (
            pre("", "\"command\":\"no-such-program\",\"args\":[]"),
            "command-missing",
            "PATH",
        ),
        (
            pre("", "\"command\":\"sh x.sh\",\"args\":[]"),
            "exec-form",
            "only the program",
        ),
        (
            pre("", "\"command\":\".claude/hooks/good.sh\""),
            "relative-path",
            "$CLAUDE_PROJECT_DIR",
        ),
        (
            pre("", "\"command\":\"sh .claude/hooks/good.sh\""),
            "relative-path",
            "working in",
        ),
        (
            pre(
                "",
                "\"command\":\"$CLAUDE_PROJECT_DIR/.claude/hooks/good.sh\"",
            ),
            "unquoted-path",
            "space",
        ),
        (
            pre("", &format!("\"command\":\"{dir}/weak.sh\"")),
            "exit-1",
            "use exit 2",
        ),
        (
            pre("", &format!("\"command\":\"{dir}/noisy.sh\"")),
            "stray-stdout",
            "noisy.sh:2",
        ),
        (
            pre("", &format!("\"command\":\"{dir}/good.sh\"")),
            "fails-open",
            "onFailure",
        ),
        (
            pre("", "\"command\":\"exit 2\",\"async\":true"),
            "async-decides",
            "background",
        ),
        (
            pre("", "\"command\":\"true\",\"timeout\":5000"),
            "timeout",
            "milliseconds",
        ),
        (
            with(
                "SessionEnd",
                "",
                json!({"type": "command", "command": "true", "timeout": 90}),
            ),
            "timeout",
            "60 s",
        ),
        (
            one("PreToolUse", "", "true").replace(",\"timeout\":60", ""),
            "default-timeout",
            "600 s",
        ),
        (
            with(
                "Stop",
                "",
                json!({"type": "command", "command": "true", "once": true}),
            ),
            "no-effect",
            "once",
        ),
        (
            "{\"disableAllHooks\":true}".into(),
            "disabled",
            "none of these hooks run",
        ),
        (
            "{\"hooks\":{\"Stop\":[{\"command\":\"x\"}]}}".into(),
            "shape",
            "has to go inside",
        ),
        ("{".into(), "settings-file", "not valid JSON"),
    ];
    for (settings, id, text) in cases {
        f.project(&settings);
        let v = f.run(&["lint", "--format", "json"]).json();
        let findings = v["findings"].as_array().unwrap();
        assert!(
            findings
                .iter()
                .any(|x| x["id"] == id && x["message"].as_str().unwrap().contains(text)),
            "{id} {text:?}\n{settings}\n{v:#}"
        );
    }
}

#[test]
fn lint_checks_powershell_commands() {
    let f = fixture();
    let shell = |c: &str| {
        with(
            "PreToolUse",
            "",
            json!({"type": "command", "command": c, "timeout": 5, "shell": "powershell"}),
        )
    };
    // Whether PowerShell exists decides if these can be checked.
    if !cfg!(windows) {
        return;
    }
    for (command, id) in [
        ("\"C:\\\\Tools\\\\guard.exe\"", "powershell"),
        ("& $CLAUDE_PROJECT_DIR/x.ps1", "powershell"),
        (
            "powershell -NoProfile -File .claude\\hooks\\x.ps1",
            "relative-path",
        ),
        ("& \"${CLAUDE_PROJECT_DIR}\\gone.ps1\"", "command-missing"),
    ] {
        f.user(&shell(command));
        let v = f.run(&["lint", "--format", "json"]).json();
        let ids: Vec<&Value> = v["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| &x["id"])
            .collect();
        assert!(ids.iter().any(|i| **i == id), "{command}: {ids:?}");
    }
}

#[test]
fn a_good_configuration_is_clean() {
    let f = fixture();
    f.script(
        ".claude/hooks/guard.sh",
        "#!/bin/sh\nif grep -q 'rm -rf'; then echo no >&2; exit 2; fi\n",
    );
    f.project(&with(
        "PreToolUse",
        "Bash|PowerShell",
        json!({
            "type": "command", "timeout": 10, "onFailure": "block",
            "command": "\"$CLAUDE_PROJECT_DIR\"/.claude/hooks/guard.sh"
        }),
    ));
    f.run(&["lint", "--strict"])
        .code(0)
        .has("1 hook checked: 0 errors, 0 warnings, 0 info");
}

#[cfg(unix)]
#[test]
fn a_script_without_execute_permission() {
    let f = fixture();
    f.file("guard.sh", "#!/bin/sh\nexit 2\n");
    f.project(&one("PreToolUse", "", "\"$CLAUDE_PROJECT_DIR\"/guard.sh"));
    f.run(&["lint"])
        .code(1)
        .has("not-executable")
        .has("chmod +x");
    f.run(&["fire", "PreToolUse", "--trust-project"])
        .code(1)
        .has("FAILED OPEN: exit 126");
}

#[test]
fn readme_lists_every_lint_with_its_level() {
    let readme =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md")).unwrap();
    for (id, level) in hookproof::lint::LINTS {
        let row = format!("| `{id}` | {} |", level.name());
        assert!(
            readme.contains(&row),
            "README has no row starting with {row}"
        );
    }
}

#[test]
fn list_shows_where_hooks_come_from() {
    let f = fixture();
    f.user(&one("Stop", "", "echo user"));
    f.project("{\n  \"hooks\": {\n    \"PreToolUse\": [{ \"matcher\": \"Bash\",\n      \"hooks\": [\n        { \"type\": \"command\", \"command\": \"echo hi\" }\n      ] }]\n  }\n}");
    let v = f.run(&["list", "--format", "json"]).code(0).json();
    let hooks = v["hooks"].as_array().unwrap();
    assert_eq!(hooks.len(), 2);
    let p = hooks.iter().find(|h| h["scope"] == "project").unwrap();
    assert_eq!(p["file"], ".claude/settings.json");
    assert_eq!(p["line"], 5);
    assert_eq!(p["timeout_seconds"], 600.0);
    assert_eq!(p["timeout_is_default"], true);
    f.run(&["list"]).code(0).has("~/.claude/settings.json:1");
}

#[test]
fn damaged_settings_are_errors_with_a_line() {
    let f = fixture();
    for (text, expect) in [
        ("{\n \"hooks\": {\n", ".claude/settings.json:"),
        ("[]", "must be a JSON object"),
        ("{\"hooks\": []}", "hooks"),
        ("{\"hooks\": {\"PreToolUse\": {}}}", "PreToolUse"),
        (
            "{\"hooks\": {\"PreToolUse\": [{\"hooks\": \"x\"}]}}",
            "hooks",
        ),
        ("{\"hooks\": {\"PreToolUse\": [\"x\"]}}", "PreToolUse"),
    ] {
        f.project(text);
        f.run(&["lint"]).code(1).has(expect);
        f.run(&["list"]).code(2).has(expect);
    }
    f.project("\n");
    f.run(&["lint"]).code(0);
    f.project(&format!("{}1{}", "[".repeat(100_000), "]".repeat(100_000)));
    f.run(&["lint"]).code(1);
    std::fs::write(f.project.join(".claude/settings.json"), b"\xff\xfe{\0").unwrap();
    f.run(&["lint"]).code(1);
}

#[test]
fn escape_sequences_in_settings_and_output_are_not_passed_on() {
    let f = fixture();
    f.user(&one(
        "Stop",
        "",
        "printf '\\033[31mred\\007\\n' # \u{1b}]0;title\u{7}",
    ));
    for args in [&["list"][..], &["fire", "Stop"], &["lint"]] {
        let out = f.run(args);
        assert!(
            !out.stdout.contains('\u{1b}') && !out.stderr.contains('\u{1b}'),
            "{args:?}"
        );
        assert!(!out.stdout.contains('\u{7}') && !out.stderr.contains('\u{7}'));
    }
}

#[test]
fn usage_errors() {
    let f = fixture();
    f.run(&["fire", "PreToolUs"])
        .code(2)
        .has("did you mean PreToolUse?");
    f.run(&["fire", "PreToolUse", "--input", "{oops"])
        .code(2)
        .has("not valid JSON");
    f.run(&["fire", "PreToolUse", "--input", "[1]"])
        .code(2)
        .has("must be a JSON object");
    f.run(&["fire", "Stop", "--tool", "Bash"])
        .code(2)
        .has("not about a tool");
    f.run(&["fire", "Stop", "--field", "x"])
        .code(2)
        .has("not name=value");
    f.run(&["test"]).code(2).has("cannot read");
    f.run(&["fire", "Stop"])
        .code(0)
        .has("no settings files found");
}
