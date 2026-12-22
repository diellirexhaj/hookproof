//! Static checks. This module reads settings and script files and never
//! starts anything.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::condition;
use crate::decision::REPEATS;
use crate::events::{self, EVENTS, Event, MatchOn, TOOLS};
use crate::matcher::Matcher;
use crate::run::{Machine, Shell, is_shim, on_path};
use crate::settings::{Hook, Places, Settings, clean};
use crate::shell::{self, Word};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Info,
    Warning,
    Error,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Warning => "warning",
            Level::Error => "error",
        }
    }
}

/// Every id with its level. The README table is checked against this.
pub const LINTS: &[(&str, Level)] = &[
    ("settings-file", Level::Error),
    ("duplicate-key", Level::Error),
    ("shape", Level::Error),
    ("unknown-event", Level::Error),
    ("handler", Level::Error),
    ("handler-unsupported", Level::Error),
    ("matcher-invalid", Level::Error),
    ("matcher-never", Level::Error),
    ("if-never", Level::Error),
    ("command-missing", Level::Error),
    ("not-executable", Level::Error),
    ("exec-form", Level::Error),
    ("powershell", Level::Error),
    ("disabled", Level::Warning),
    ("matcher-unknown", Level::Warning),
    ("matcher-ignored", Level::Warning),
    ("if-invalid", Level::Warning),
    ("relative-path", Level::Warning),
    ("unquoted-path", Level::Warning),
    ("exit-1", Level::Warning),
    ("stray-stdout", Level::Warning),
    ("timeout", Level::Warning),
    ("async-decides", Level::Warning),
    ("bash-only", Level::Info),
    ("fails-open", Level::Info),
    ("default-timeout", Level::Info),
    ("no-effect", Level::Info),
    ("duplicate-hook", Level::Info),
];

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub id: &'static str,
    pub level: Level,
    pub file: String,
    pub line: usize,
    pub message: String,
}

pub fn lint(settings: &Settings, places: &Places, machine: &Machine) -> Vec<Finding> {
    let mut l = Linter {
        places,
        machine,
        out: Vec::new(),
    };
    for p in &settings.problems {
        l.push(p.id, &p.shown, p.line, p.message.clone());
    }
    if let Some(file) = &settings.disabled_by {
        l.push(
            "disabled",
            file,
            1,
            "disableAllHooks is true here and wins, so none of these hooks run".into(),
        );
    }
    for (i, hook) in settings.hooks.iter().enumerate() {
        // The hooks of one group share the matcher, one message is enough.
        let first = !settings.hooks[..i]
            .iter()
            .any(|o| o.file == hook.file && o.event == hook.event && o.matcher == hook.matcher);
        l.hook(hook, first);
        let twin = settings.hooks[..i].iter().find(|o| {
            o.file != hook.file
                && o.event == hook.event
                && o.matcher == hook.matcher
                && o.handler == hook.handler
        });
        if let Some(twin) = twin {
            l.at(
                hook,
                "duplicate-hook",
                format!("the same hook as {}; it runs once", twin.place()),
            );
        }
    }
    let order = |id: &str| LINTS.iter().position(|(n, _)| *n == id);
    l.out
        .sort_by(|a, b| (&a.file, a.line, order(a.id)).cmp(&(&b.file, b.line, order(b.id))));
    l.out
}

struct Linter<'a> {
    places: &'a Places,
    machine: &'a Machine,
    out: Vec<Finding>,
}

/// Fields that settings hooks understand.
const FIELDS: &[&str] = &[
    "type",
    "if",
    "timeout",
    "statusMessage",
    "once",
    "command",
    "args",
    "async",
    "asyncRewake",
    "shell",
    "onFailure",
    "url",
    "headers",
    "allowedEnvVars",
    "server",
    "tool",
    "input",
    "prompt",
    "model",
];

impl Linter<'_> {
    fn push(&mut self, id: &'static str, file: &str, line: usize, message: String) {
        let level = LINTS
            .iter()
            .find(|(n, _)| *n == id)
            .map_or(Level::Warning, |l| l.1);
        self.out.push(Finding {
            id,
            level,
            file: file.to_owned(),
            line,
            message,
        });
    }

    fn at(&mut self, hook: &Hook, id: &'static str, message: String) {
        self.push(id, &hook.shown, hook.line, message);
    }

    fn hook(&mut self, hook: &Hook, first_with_matcher: bool) {
        let Some(event) = hook.event() else {
            let hint = match events::closest(&hook.event, EVENTS.iter().map(|e| e.name)) {
                Some(k) => format!("; did you mean {k}?"),
                None => String::new(),
            };
            let name = clean(&hook.event);
            return self.at(
                hook,
                "unknown-event",
                format!("there is no event {name:?}, so this never runs{hint}"),
            );
        };
        if first_with_matcher {
            self.matcher(hook, event);
        }
        self.handler(hook, event);
        self.condition(hook, event);
        self.timeout(hook, event);
        if hook.kind() == "command" && hook.text("command").is_some_and(|c| !c.trim().is_empty()) {
            self.command(hook, event);
        }
    }

    fn matcher(&mut self, hook: &Hook, event: &Event) {
        let Some(text) = hook.matcher.as_deref() else {
            return;
        };
        let shown = clean(text);
        if event.match_on == MatchOn::Nothing {
            if !matches!(text, "" | "*") {
                self.at(
                    hook,
                    "matcher-ignored",
                    format!(
                        "{} does not support matchers, so \"{shown}\" is ignored and the hook always runs",
                        event.name
                    ),
                );
            }
            return;
        }
        if event.match_on == MatchOn::ToolName
            && let Some((tool, Some(_))) = condition::parse(text)
            && TOOLS.contains(&tool)
        {
            return self.at(
                hook,
                "matcher-never",
                format!(
                    "matcher \"{shown}\" is a permission rule and matches no tool; use the matcher \"{tool}\" and put the rule in `if`"
                ),
            );
        }
        let matcher = Matcher::parse(Some(text), event.narrow_matcher());
        match (&matcher, event.match_on) {
            (Matcher::All, _) => {}
            (Matcher::Invalid(e), _) => {
                let glob = text.starts_with('*') || text.contains("|*");
                let hint = match glob {
                    true if event.is_tool_event() && text.contains(['.', '/']) => {
                        "; the matcher sees the tool name, not the file, so use \"Edit|Write\" here and `if` for the file"
                    }
                    true => "; this is a regular expression and not a glob, where any text is `.*`",
                    false => "",
                };
                self.at(
                    hook,
                    "matcher-invalid",
                    format!("matcher \"{shown}\" is not a valid regular expression: {e}{hint}"),
                );
            }
            (_, MatchOn::FileName) if text.contains(['/', '\\']) && !text.contains("\\.") => {
                self.at(
                    hook,
                    "matcher-never",
                    format!(
                        "matcher \"{shown}\" is compared with the file name only, without folders"
                    ),
                );
            }
            (Matcher::Exact(names), MatchOn::ToolName) => {
                for name in names.iter().filter(|n| !n.is_empty()) {
                    self.tool_name(hook, name);
                }
                let bash = |n: &String| n == "Bash";
                if names.iter().any(bash) && !names.iter().any(|n| n == "PowerShell") {
                    self.at(
                        hook,
                        "bash-only",
                        "commands can also run through the PowerShell tool, mostly on Windows; \"Bash|PowerShell\" covers both".into(),
                    );
                }
            }
            (Matcher::Pattern(_), MatchOn::ToolName) => {
                if !text.contains("mcp") && !TOOLS.iter().any(|t| matcher.matches(t)) {
                    self.at(
                        hook,
                        "matcher-unknown",
                        format!("matcher \"{shown}\" matches no built-in tool"),
                    );
                }
            }
            (_, MatchOn::Field { name, values }) if !values.is_empty() => {
                if !values.iter().any(|v| matcher.matches(v)) {
                    self.at(
                        hook,
                        "matcher-never",
                        format!(
                            "matcher \"{shown}\" is compared with `{name}`, which is one of: {}",
                            values.join(", ")
                        ),
                    );
                } else if let Matcher::Exact(names) = &matcher {
                    let odd: Vec<&str> = names
                        .iter()
                        .map(String::as_str)
                        .filter(|n| !n.is_empty() && !values.contains(n))
                        .collect();
                    if !odd.is_empty() {
                        self.at(
                            hook,
                            "matcher-unknown",
                            format!(
                                "`{name}` is never {}; it is one of: {}",
                                clean(&odd.join(" or ")),
                                values.join(", ")
                            ),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    fn tool_name(&mut self, hook: &Hook, name: &str) {
        if TOOLS.contains(&name) {
            return;
        }
        let shown = clean(name);
        if let Some(rest) = name.strip_prefix("mcp__") {
            if !rest.contains("__") {
                self.at(
                    hook,
                    "matcher-never",
                    format!(
                        "\"{shown}\" is compared as a whole name and matches no tool; write \"{shown}__.*\" for every tool of the server"
                    ),
                );
            }
            return;
        }
        if let Some(real) = TOOLS.iter().find(|t| t.eq_ignore_ascii_case(name)) {
            return self.at(
                hook,
                "matcher-never",
                format!(
                    "matchers are case-sensitive, so \"{shown}\" never matches the tool {real}"
                ),
            );
        }
        let hint = match events::closest(name, TOOLS.iter().copied()) {
            Some(t) => format!("; did you mean {t}?"),
            None => String::new(),
        };
        self.at(
            hook,
            "matcher-unknown",
            format!("there is no built-in tool \"{shown}\"{hint}"),
        );
    }

    fn handler(&mut self, hook: &Hook, event: &Event) {
        let kind = hook.kind();
        let needs: &[&str] = match kind {
            "command" => &["command"],
            "http" => &["url"],
            "mcp_tool" => &["server", "tool"],
            "prompt" | "agent" => &["prompt"],
            "" => {
                return self.at(hook, "handler", "the handler has no `type`".into());
            }
            other => {
                let what = format!(
                    "unknown handler type {:?}; it is command, http, mcp_tool, prompt or agent",
                    clean(other)
                );
                return self.at(hook, "handler", what);
            }
        };
        for field in needs {
            if hook.text(field).is_none_or(|t| t.trim().is_empty()) {
                self.at(
                    hook,
                    "handler",
                    format!("a {kind} handler needs `{field}` as a string"),
                );
            }
        }
        if !event.kinds.allows(kind) {
            self.at(
                hook,
                "handler-unsupported",
                format!("{} does not run {kind} hooks", event.name),
            );
        }
        if hook.handler.get("args").is_some_and(|a| !a.is_array()) {
            self.at(hook, "handler", "`args` must be a list of strings".into());
        }
        if let Some(v) = hook.handler.get("onFailure") {
            match v.as_str() {
                Some("block") if REPEATS.contains(&event.name) => self.at(
                    hook,
                    "no-effect",
                    format!("onFailure \"block\" has no effect on {}", event.name),
                ),
                Some("block") if hook.background() => self.at(
                    hook,
                    "no-effect",
                    "onFailure has no effect on a background hook".into(),
                ),
                Some("block" | "continue") => {}
                _ => self.at(
                    hook,
                    "handler",
                    format!("onFailure must be \"block\" or \"continue\", not {v}"),
                ),
            }
        }
        if let Some(v) = hook.handler.get("shell")
            && !matches!(v.as_str(), Some("bash" | "powershell"))
        {
            self.at(
                hook,
                "handler",
                format!("shell must be \"bash\" or \"powershell\", not {v}"),
            );
        }
        if hook.flag("once") {
            self.at(
                hook,
                "no-effect",
                "`once` only works in skill frontmatter, here the hook runs every time".into(),
            );
        }
        for key in hook.handler.keys() {
            if !FIELDS.contains(&key.as_str()) {
                let hint = match events::closest(key, FIELDS.iter().copied()) {
                    Some(k) => format!("; did you mean `{k}`?"),
                    None => String::new(),
                };
                self.at(
                    hook,
                    "no-effect",
                    format!("`{}` is not a documented field{hint}", clean(key)),
                );
            }
        }
    }

    fn condition(&mut self, hook: &Hook, event: &Event) {
        let Some(rule) = hook.handler.get("if") else {
            return;
        };
        if !condition::supported(event.name) {
            return self.at(
                hook,
                "if-never",
                format!(
                    "`if` is not evaluated on {}, and a hook that has it never runs there",
                    event.name
                ),
            );
        }
        let Some((tool, _)) = rule.as_str().and_then(condition::parse) else {
            return self.at(
                hook,
                "if-invalid",
                format!("`if` must be one rule such as \"Bash(git *)\", not {rule}"),
            );
        };
        let matcher = Matcher::parse(hook.matcher.as_deref(), false);
        if TOOLS.contains(&tool) && !matcher.matches(tool) && tool != "Monitor" {
            self.at(
                hook,
                "if-never",
                format!(
                    "`if` wants the tool {tool}, but the matcher \"{}\" does not let it through",
                    clean(hook.matcher.as_deref().unwrap_or(""))
                ),
            );
        }
    }

    fn timeout(&mut self, hook: &Hook, event: &Event) {
        let Some(value) = hook.handler.get("timeout") else {
            if event.name == "PreToolUse" && hook.kind() == "command" && !hook.background() {
                self.at(
                    hook,
                    "default-timeout",
                    "no timeout, so a hook that hangs holds up the tool call for the default 600 s"
                        .into(),
                );
            }
            return;
        };
        let Some(seconds) = value.as_f64().filter(|s| *s > 0.0) else {
            return self.at(
                hook,
                "handler",
                format!("timeout must be a number of seconds above 0, not {value}"),
            );
        };
        if seconds >= 1000.0 {
            self.at(
                hook,
                "timeout",
                format!(
                    "timeout is in seconds, and {value} s is {:.0} minutes; was this meant as milliseconds?",
                    seconds / 60.0
                ),
            );
        } else if event.name == "SessionEnd" && seconds > 60.0 {
            self.at(hook, "timeout", "SessionEnd hooks get at most 60 s".into());
        }
    }

    fn command(&mut self, hook: &Hook, event: &Event) {
        let line = hook.text("command").unwrap_or("");
        let mut scripts = Vec::new();
        if let Some(args) = hook.args() {
            self.exec_form(hook, line, &args, &mut scripts);
        } else {
            match self.machine.shell(hook) {
                Ok(Shell::PowerShell(_)) => self.powershell(hook, line, &mut scripts),
                _ => self.shell_form(hook, line, &mut scripts),
            }
        }
        self.contents(hook, event, line, &scripts);
    }

    fn exec_form(&mut self, hook: &Hook, line: &str, args: &[String], scripts: &mut Vec<PathBuf>) {
        let project = self.places.project.to_string_lossy().into_owned();
        let fill = |s: &str| s.replace("${CLAUDE_PROJECT_DIR}", &project);
        let program = fill(line);
        if !program.contains(['/', '\\']) && program.contains(char::is_whitespace) {
            return self.at(
                hook,
                "exec-form",
                format!(
                    "with `args` set, `command` is only the program; there is no program called {:?}, so move the rest into `args`",
                    clean(&program)
                ),
            );
        }
        if program.contains("${") {
            return;
        }
        let path = Path::new(&program);
        let direct = path.components().count() > 1;
        if direct && path.is_relative() {
            self.relative(hook, &program);
        }
        let on_disk = if direct {
            on_path(&self.places.project.join(path).to_string_lossy())
        } else {
            on_path(&program)
        };
        match on_disk {
            None if direct => self.missing(hook, path),
            None => self.at(
                hook,
                "command-missing",
                format!("no program {:?} on this machine's PATH", clean(&program)),
            ),
            Some(p) if cfg!(windows) && is_shim(&p) => self.at(
                hook,
                "exec-form",
                format!(
                    "{:?} is a .cmd or .bat file on Windows, which exec form cannot start; run the script behind it with node, or leave out `args`",
                    clean(&program)
                ),
            ),
            Some(p) if direct => {
                self.executable(hook, &p);
                scripts.push(p);
            }
            Some(_) => {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                if let Some(i) = script_argument(&program, &args) {
                    self.script(hook, &fill(args[i]), scripts, false);
                }
            }
        }
    }

    fn powershell(&mut self, hook: &Hook, line: &str, scripts: &mut Vec<PathBuf>) {
        let t = line.trim();
        let inner = t
            .strip_prefix(['"', '\''])
            .and_then(|r| r.strip_suffix(['"', '\'']));
        if inner.is_some_and(|i| !i.contains(['"', '\''])) {
            self.at(
                hook,
                "powershell",
                "PowerShell prints a command that is only a quoted string instead of running it; put `&` in front".into(),
            );
        }
        if t.contains("$CLAUDE_PROJECT_DIR") {
            self.at(
                hook,
                "powershell",
                "$CLAUDE_PROJECT_DIR is empty in PowerShell; write ${CLAUDE_PROJECT_DIR} or $env:CLAUDE_PROJECT_DIR".into(),
            );
        }
        let words = shell::powershell_words(line);
        let words: Vec<&str> = words
            .iter()
            .map(String::as_str)
            .skip_while(|w| *w == "&")
            .collect();
        let Some((program, args)) = words.split_first() else {
            return;
        };
        let (path, direct) = match script_argument(program, args) {
            Some(i) => (args[i], false),
            None if program.contains(['/', '\\']) && !is_interpreter(program) => (*program, true),
            None => return,
        };
        let project = self.places.project.to_string_lossy();
        let path = path
            .replace("${CLAUDE_PROJECT_DIR}", &project)
            .replace("$env:CLAUDE_PROJECT_DIR", &project)
            .replace("$env:USERPROFILE", &self.places.home.to_string_lossy());
        if !path.contains(['$', '(', '*']) {
            self.script(hook, &path, scripts, direct);
        }
    }

    fn shell_form(&mut self, hook: &Hook, line: &str, scripts: &mut Vec<PathBuf>) {
        let Some(parsed) = shell::parse(line) else {
            return;
        };
        for words in &parsed.commands {
            let mut words = words.as_slice();
            while words.first().is_some_and(|w| shell::is_assignment(&w.text)) {
                words = &words[1..];
            }
            let Some(first) = words.first() else { continue };
            let target = if is_interpreter(&first.text) {
                let args: Vec<&str> = words[1..].iter().map(|w| w.text.as_str()).collect();
                script_argument(&first.text, &args).map(|i| (&words[i + 1], false))
            } else if first.text.contains(['/', '\\']) {
                Some((first, true))
            } else {
                None
            };
            let Some((word, direct)) = target else {
                continue;
            };
            if word.bare_variable && word.text.contains("CLAUDE_PROJECT_DIR") {
                self.at(
                    hook,
                    "unquoted-path",
                    "CLAUDE_PROJECT_DIR is not quoted, so this breaks when the project path has a space; write \"$CLAUDE_PROJECT_DIR\"/...".into(),
                );
            }
            if let Some(path) = self.expand(word) {
                self.script(hook, &path, scripts, direct);
            }
        }
    }

    /// `None` when the path depends on something unknown.
    fn expand(&self, word: &Word) -> Option<String> {
        let project = self.places.project.to_string_lossy();
        let home = self.places.home.to_string_lossy();
        let mut t = word.text.clone();
        if !word.literal {
            for (name, value) in [("CLAUDE_PROJECT_DIR", &project), ("HOME", &home)] {
                t = t
                    .replace(&format!("${{{name}}}"), value)
                    .replace(&format!("${name}/"), &format!("{value}/"));
            }
        }
        if let Some(rest) = t.strip_prefix("~/") {
            t = format!("{home}/{rest}");
        }
        (!t.contains(['$', '`', '*', '?'])).then_some(t)
    }

    fn script(&mut self, hook: &Hook, path: &str, scripts: &mut Vec<PathBuf>, direct: bool) {
        // Git Bash writes `C:\x` as `/c/x`.
        let native = match path.strip_prefix('/').and_then(|r| r.split_once('/')) {
            Some((drive, rest)) if cfg!(windows) => {
                if drive.len() != 1 {
                    // Such as `/usr/bin/env`, which exists only inside Git Bash.
                    return;
                }
                format!("{drive}:/{rest}")
            }
            _ => path.to_owned(),
        };
        let p = Path::new(&native);
        if p.is_relative() {
            self.relative(hook, path);
        }
        let full = self.places.project.join(p);
        if !full.is_file() {
            return self.missing(hook, p);
        }
        if direct {
            self.executable(hook, &full);
        }
        scripts.push(full);
    }

    fn relative(&mut self, hook: &Hook, path: &str) {
        self.at(
            hook,
            "relative-path",
            format!(
                "{:?} depends on the folder Claude is working in, which can change during a session; start it with \"$CLAUDE_PROJECT_DIR\"/",
                clean(path)
            ),
        );
    }

    fn missing(&mut self, hook: &Hook, path: &Path) {
        let full = self.places.project.join(path);
        self.at(
            hook,
            "command-missing",
            format!("{} does not exist", self.places.show(&full)),
        );
    }

    #[cfg(unix)]
    fn executable(&mut self, hook: &Hook, path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let runs = std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0);
        if !runs {
            let shown = self.places.show(path);
            self.at(
                hook,
                "not-executable",
                format!(
                    "{shown} is not executable; run chmod +x, or start it through its interpreter"
                ),
            );
        }
    }

    /// Windows has no such permission, and Git Bash goes by the first line.
    #[cfg(not(unix))]
    fn executable(&mut self, _: &Hook, _: &Path) {}

    /// Looks for the usual mistakes in the command and the scripts it starts.
    /// This is text search, so it can be wrong, and the messages say "seems".
    fn contents(&mut self, hook: &Hook, event: &Event, line: &str, scripts: &[PathBuf]) {
        const LIMIT: u64 = 256_000;
        let mut texts = vec![(None, line.to_owned())];
        for s in scripts {
            let small = std::fs::metadata(s).is_ok_and(|m| m.len() <= LIMIT);
            if let Some(bytes) = small.then(|| std::fs::read(s).ok()).flatten() {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                texts.push((Some(self.places.show(s)), text));
            }
        }
        let has = |needles: &[&str]| {
            texts
                .iter()
                .any(|(_, t)| needles.iter().any(|n| t.contains(n)))
        };
        let exits = |code: &str| {
            has(&[
                &format!("exit {code}"),
                &format!("exit({code})"),
                &format!("SystemExit({code})"),
                &format!("exitCode = {code}"),
            ])
        };
        let answers = has(&[
            "permissionDecision",
            "hookSpecificOutput",
            "\"decision\"",
            "'decision'",
        ]);
        let blocks = exits("2") || (answers && has(&["deny", "block"]));

        if event.can_decide() && !blocks && !answers && exits("1") {
            self.at(
                hook,
                "exit-1",
                format!(
                    "it seems to report a problem with exit 1, which does not block {}; use exit 2",
                    event.name
                ),
            );
        }
        if blocks && hook.background() {
            self.at(
                hook,
                "async-decides",
                "it seems to block, but a background hook cannot decide anything".into(),
            );
        } else if blocks
            && event.can_decide()
            && !REPEATS.contains(&event.name)
            && hook.handler.get("onFailure").is_none()
            && !(self.machine.lacks_git_bash() && event.name == "PreToolUse")
        {
            self.at(
                hook,
                "fails-open",
                "a crash or a timeout of this guard lets the action through; \"onFailure\": \"block\" changes that".into(),
            );
        }
        if answers {
            for (file, text) in &texts {
                let Some((n, printed)) = stray_print(text) else {
                    continue;
                };
                let place = match file {
                    Some(f) => format!("{f}:{n}"),
                    None => "the command".to_owned(),
                };
                self.at(
                    hook,
                    "stray-stdout",
                    format!(
                        "{place} seems to print text next to the JSON answer, which then counts as plain text; send it to stderr: {}",
                        clean(printed)
                    ),
                );
            }
        }
    }
}

fn is_interpreter(program: &str) -> bool {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let name = name.strip_suffix(".exe").unwrap_or(name);
    matches!(
        name,
        "sh" | "bash"
            | "zsh"
            | "pwsh"
            | "powershell"
            | "node"
            | "bun"
            | "deno"
            | "python"
            | "python3"
            | "py"
            | "ruby"
            | "perl"
            | "php"
    )
}

/// Which argument is the script. `node -e code` and `python -m module` have
/// none.
fn script_argument(program: &str, args: &[&str]) -> Option<usize> {
    if !is_interpreter(program) {
        return None;
    }
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    if name.starts_with("pwsh") || name.starts_with("powershell") {
        let flag = args.iter().position(|a| a.eq_ignore_ascii_case("-file"))?;
        return (flag + 1 < args.len()).then_some(flag + 1);
    }
    let i = args
        .iter()
        .position(|a| !matches!(*a, "-u" | "-I" | "-B" | "-s" | "run"))?;
    (!args[i].starts_with('-')).then_some(i)
}

/// The first line that prints something to stdout that is not JSON.
fn stray_print(text: &str) -> Option<(usize, &str)> {
    text.lines().enumerate().find_map(|(i, raw)| {
        let l = raw.trim();
        let prints = ["echo ", "printf ", "print(", "console.log("]
            .iter()
            .any(|p| l.starts_with(p));
        let elsewhere = l.contains('>')
            || l.contains("file=")
            || l.contains('|')
            || l.contains("$(")
            || l.ends_with('(');
        let json = ["{", "json", "JSON"].iter().any(|j| l.contains(j));
        // `echo "$result"` may well print the JSON.
        let variable = l.contains("\"$")
            || (l.starts_with("print(") && !l.contains(['"', '\'']))
            || (l.starts_with("console.log(") && !l.contains(['"', '\'', '`']));
        (prints && !elsewhere && !json && !variable).then_some((i + 1, l))
    })
}

pub fn counts(findings: &[Finding]) -> Value {
    let n = |l: Level| findings.iter().filter(|f| f.level == l).count();
    serde_json::json!({
        "errors": n(Level::Error), "warnings": n(Level::Warning), "infos": n(Level::Info)
    })
}
