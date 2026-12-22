//! The `if` field of a handler: one permission rule such as `Bash(git *)`.

use std::path::{Path, PathBuf};

use ignore::gitignore::GitignoreBuilder;
use serde_json::Value;

use crate::settings::Places;
use crate::shell;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Runs,
    Skips,
    /// Not something this tool evaluates. The hook is run, and the reader told.
    Unsure(&'static str),
}

/// Events on which `if` is evaluated. A handler with `if` never runs on others.
pub fn supported(event: &str) -> bool {
    matches!(
        event,
        "PreToolUse"
            | "PostToolUse"
            | "PostToolUseFailure"
            | "PermissionRequest"
            | "PermissionDenied"
            | "PreSkillShellCommand"
    )
}

/// `Tool` or `Tool(content)`.
pub fn parse(rule: &str) -> Option<(&str, Option<&str>)> {
    let rule = rule.trim();
    let named = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '*'))
    };
    match rule.split_once('(') {
        None => named(rule).then_some((rule, None)),
        Some((tool, rest)) => {
            let content = rest.strip_suffix(')')?;
            named(tool).then_some((tool, Some(content)))
        }
    }
}

/// `tool` is the name a rule has to use, which is `Bash` when a `Bash` matcher
/// picked up a Monitor command.
pub fn evaluate(rule: &str, tool: &str, input: &Value, cwd: &Path, places: &Places) -> Verdict {
    let Some((name, content)) = parse(rule) else {
        return Verdict::Unsure("the rule in `if` is malformed");
    };
    if !wildcard(name, tool) {
        return Verdict::Skips;
    }
    let content = match content {
        None | Some("" | "*") => return Verdict::Runs,
        Some(c) => c,
    };
    let field = |k: &str| input.get(k).and_then(Value::as_str);
    let hit = match tool {
        "Bash" | "Monitor" => match field("command") {
            Some(c) => command_matches(content, c),
            None => return Verdict::Unsure("the input has no `command`"),
        },
        "Read" | "Edit" | "Write" | "NotebookEdit" => {
            let key = match tool {
                "NotebookEdit" => "notebook_path",
                _ => "file_path",
            };
            match field(key) {
                Some(p) => match path_matches(content, Path::new(p), cwd, places) {
                    Some(hit) => hit,
                    None => return Verdict::Unsure("the path pattern in `if` is not valid"),
                },
                None => return Verdict::Unsure("the input has no file path"),
            }
        }
        "Grep" | "Glob" => match field("pattern") {
            Some(p) => wildcard(content, p),
            None => return Verdict::Unsure("the input has no `pattern`"),
        },
        "PowerShell" => {
            return Verdict::Unsure("hookproof does not evaluate PowerShell patterns in `if`");
        }
        _ => return Verdict::Unsure("the docs define no pattern for this tool in `if`"),
    };
    if hit { Verdict::Runs } else { Verdict::Skips }
}

/// `*` stands for any text, spaces included.
fn wildcard(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let (Some(first), Some(last)) = (parts.first(), parts.last()) else {
        return false;
    };
    if parts.len() == 1 {
        return pattern == text;
    }
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    for part in &parts[1..parts.len() - 1] {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// Programs that only start another one.
const WRAPPERS: [&str; 7] = [
    "timeout", "time", "nice", "nohup", "stdbuf", "command", "builtin",
];

fn command_matches(pattern: &str, line: &str) -> bool {
    let Some(parsed) = shell::parse(line) else {
        // Claude Code runs the hook when it cannot split the command.
        return true;
    };
    // `git:*` is the older spelling of `git *`.
    let pattern = match pattern.strip_suffix(":*") {
        Some(p) => format!("{p} *"),
        None => pattern.to_owned(),
    };
    let hit = parsed.commands.iter().any(|words| {
        let mut words: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        while words.first().is_some_and(|w| shell::is_assignment(w)) {
            words.remove(0);
        }
        loop {
            let text = words.join(" ");
            let bare = pattern.strip_suffix(" *");
            if wildcard(&pattern, &text) || bare == Some(text.as_str()) {
                return true;
            }
            if !words.first().is_some_and(|w| WRAPPERS.contains(w)) {
                return false;
            }
            words.remove(0);
            // Options and the duration of `timeout 5s`.
            while words.first().is_some_and(|w| {
                w.starts_with(['-', '0', '1', '2', '3', '4', '5', '6', '7', '8', '9'])
            }) {
                words.remove(0);
            }
        }
    });
    // A pattern that names more than the program cannot be ruled out when
    // part of the command is only known at run time.
    let head = pattern.split('*').next().unwrap_or("").trim_end();
    let specific = head.contains(' ') || !pattern.contains('*');
    hit || (specific && (parsed.substitution || parsed.variable))
}

/// Patterns work as in `.gitignore`, anchored at the working directory, or at
/// the project for `/x`, the home folder for `~/x` and the disk for `//x`.
fn path_matches(pattern: &str, path: &Path, cwd: &Path, places: &Places) -> Option<bool> {
    let (root, rest) = if let Some(rest) = pattern.strip_prefix("//") {
        disk_root(rest, path)
    } else if let Some(rest) = pattern.strip_prefix("~/") {
        (places.home.clone(), format!("/{rest}"))
    } else if pattern.starts_with('/') {
        (places.project.clone(), pattern.to_owned())
    } else {
        let rest = pattern.strip_prefix("./").map(|r| format!("/{r}"));
        (
            cwd.to_path_buf(),
            rest.unwrap_or_else(|| pattern.to_owned()),
        )
    };
    let Ok(relative) = path.strip_prefix(&root) else {
        return Some(false);
    };
    let mut b = GitignoreBuilder::new("");
    b.add_line(None, &rest).ok()?;
    let set = b.build().ok()?;
    let hit = set.matched_path_or_any_parents(relative, false).is_ignore();
    Some(hit)
}

fn disk_root(rest: &str, path: &Path) -> (PathBuf, String) {
    // `//c/Users/x` is `C:\Users\x`.
    if cfg!(windows)
        && let Some((drive, tail)) = rest.split_once('/')
        && drive.len() == 1
    {
        let root = PathBuf::from(format!("{}:\\", drive.to_uppercase()));
        return (root, format!("/{tail}"));
    }
    let root = path.ancestors().last().unwrap_or(Path::new("/"));
    (root.to_path_buf(), format!("/{rest}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bash(rule: &str, command: &str) -> bool {
        command_matches(parse(rule).unwrap().1.unwrap(), command)
    }

    #[test]
    fn the_documented_bash_table() {
        assert!(bash("Bash(git *)", "git push"));
        assert!(bash("Bash(git *)", "FOO=bar git push"));
        assert!(bash("Bash(git *)", "npm test && git push"));
        assert!(bash("Bash(git *)", "echo $(git log)"));
        assert!(bash("Bash(rm *)", "echo $(rm -rf /)"));
        assert!(!bash("Bash(rm *)", "echo $(date)"));
        assert!(bash("Bash(git push *)", "echo $(date)"));
        assert!(!bash("Bash(git push *)", "git status"));
    }

    #[test]
    fn details_of_command_patterns() {
        assert!(bash("Bash(ls *)", "ls"), "a trailing ` *` is optional");
        assert!(bash("Bash(npm:*)", "npm test") && !bash("Bash(npm:*)", "npmx"));
        assert!(bash("Bash(rm *)", "timeout 5 rm -rf x"));
        assert!(!bash("Bash(npm test)", "npm test --watch"));
        assert!(
            bash("Bash(rm *)", "for f in *; do rm $f; done"),
            "cannot split"
        );
    }

    #[test]
    fn wildcards() {
        assert!(wildcard("a*b*c", "a--b--c") && wildcard("*", ""));
        assert!(!wildcard("a*bc", "abc_") && !wildcard("ab*ba", "aba"));
    }

    #[test]
    fn file_patterns() {
        let cwd = std::env::temp_dir().join("work");
        let places = Places {
            project: cwd.clone(),
            home: std::env::temp_dir().join("home"),
            config: PathBuf::new(),
            project_only: false,
        };
        let hit = |rule: &str, path: &Path| {
            let input = json!({"file_path": path});
            evaluate(rule, "Edit", &input, &cwd, &places) == Verdict::Runs
        };
        let ts = cwd.join("src").join("deep").join("a.ts");
        assert!(hit("Edit(*.ts)", &ts));
        assert!(hit("Edit(src/**)", &ts));
        assert!(
            !hit("Edit(deep/**)", &ts),
            "anchored at the working directory"
        );
        assert!(hit("Edit(**/deep/**)", &ts));
        assert!(!hit("Edit(*.js)", &ts) && !hit("Write(*.ts)", &ts));
        assert!(hit(
            "Edit(~/notes/**)",
            &places.home.join("notes").join("x")
        ));
        assert!(!hit("Edit(*.ts)", &places.home.join("a.ts")));
        assert!(hit("Edit", &ts));
    }
}
