//! Finds settings files and reads the hooks in them. Nothing here runs hooks.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Map, Value};

use crate::events::{self, Event};
use crate::locate::{Positions, locate};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    User,
    Project,
    Local,
}

impl Scope {
    pub fn name(self) -> &'static str {
        match self {
            Scope::User => "user",
            Scope::Project => "project",
            Scope::Local => "local",
        }
    }

    /// Project files come with a repository, so somebody else may have
    /// written them.
    pub fn needs_trust(self) -> bool {
        self != Scope::User
    }
}

#[derive(Debug, Clone)]
pub struct Places {
    /// The folder a session would start in.
    pub project: PathBuf,
    pub home: PathBuf,
    /// Usually `<home>/.claude`.
    pub config: PathBuf,
    pub project_only: bool,
}

impl Places {
    /// `~/...` and project-relative paths, with forward slashes.
    pub fn show(&self, path: &Path) -> String {
        let text = if let Ok(p) = path.strip_prefix(&self.project) {
            p.to_string_lossy().into_owned()
        } else if let Ok(p) = path.strip_prefix(&self.home) {
            format!("~/{}", p.to_string_lossy())
        } else {
            path.to_string_lossy().into_owned()
        };
        clean(&text.replace('\\', "/"))
    }
}

#[derive(Debug, Clone)]
pub struct Hook {
    pub event: String,
    pub matcher: Option<String>,
    pub handler: Map<String, Value>,
    pub scope: Scope,
    pub file: PathBuf,
    /// The file as shown to the user.
    pub shown: String,
    pub line: usize,
}

impl Hook {
    pub fn text(&self, key: &str) -> Option<&str> {
        self.handler.get(key)?.as_str()
    }

    pub fn flag(&self, key: &str) -> bool {
        self.handler.get(key).and_then(Value::as_bool) == Some(true)
    }

    pub fn kind(&self) -> &str {
        self.text("type").unwrap_or("")
    }

    pub fn event(&self) -> Option<&'static Event> {
        events::find(&self.event)
    }

    /// `None` in shell form.
    pub fn args(&self) -> Option<Vec<String>> {
        let list = self.handler.get("args")?.as_array()?;
        Some(
            list.iter()
                .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
                .collect(),
        )
    }

    /// Runs in the background and cannot decide anything.
    pub fn background(&self) -> bool {
        (self.flag("async") || self.flag("asyncRewake")) && self.event != "Interrupt"
    }

    pub fn timeout(&self) -> f64 {
        let own = self.handler.get("timeout").and_then(Value::as_f64);
        // The shared budget of SessionEnd never goes above a minute.
        let most = if self.event == "SessionEnd" {
            60.0
        } else {
            f64::MAX
        };
        own.filter(|t| *t > 0.0)
            .map(|t| t.min(most))
            .unwrap_or_else(|| {
                self.event()
                    .map_or(600.0, |e| e.default_timeout(self.kind()))
            })
    }

    /// One line that says what would run.
    pub fn summary(&self) -> String {
        let text = |k: &str| self.text(k).unwrap_or("?").to_owned();
        let line = match self.kind() {
            "command" => match self.args() {
                Some(args) => {
                    let quoted = args.iter().map(|a| match a.contains(char::is_whitespace) {
                        true => format!("{a:?}"),
                        false => a.clone(),
                    });
                    std::iter::once(text("command"))
                        .chain(quoted)
                        .collect::<Vec<_>>()
                        .join(" ")
                }
                None => text("command"),
            },
            "http" => format!("POST {}", text("url")),
            "mcp_tool" => format!("{} on MCP server {}", text("tool"), text("server")),
            "prompt" | "agent" => text("prompt"),
            other => format!("unknown type {other:?}"),
        };
        clean(&line)
    }

    pub fn place(&self) -> String {
        format!("{}:{}", self.shown, self.line)
    }
}

/// Something wrong with a settings file itself.
#[derive(Debug, Clone)]
pub struct Problem {
    pub id: &'static str,
    pub file: PathBuf,
    pub shown: String,
    pub line: usize,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.shown, self.line, self.message)
    }
}

#[derive(Debug, Default)]
pub struct Settings {
    pub hooks: Vec<Hook>,
    pub problems: Vec<Problem>,
    /// The files that exist.
    pub files: Vec<(Scope, String)>,
    /// The file whose `disableAllHooks: true` wins, if one does.
    pub disabled_by: Option<String>,
}

pub fn load(places: &Places) -> Settings {
    let mut out = Settings::default();
    let user = places.config.join("settings.json");
    let project = places.project.join(".claude").join("settings.json");
    let mut files = Vec::new();
    if !places.project_only {
        files.push((Scope::User, user.clone()));
    }
    // In the home folder both names lead to the same file.
    let same = match (user.canonicalize(), project.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if !same || places.project_only {
        files.push((Scope::Project, project));
    }
    files.push((Scope::Local, local_settings(places)));

    let mut disabled = None;
    for (scope, file) in files {
        let shown = places.show(&file);
        let problem = |line, message| Problem {
            id: "settings-file",
            file: file.clone(),
            shown: shown.clone(),
            line,
            message,
        };
        let bytes = match std::fs::read(&file) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                out.problems.push(problem(1, format!("cannot read: {e}")));
                continue;
            }
        };
        out.files.push((scope, shown.clone()));
        let text = String::from_utf8_lossy(&bytes);
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
        if text.trim().is_empty() {
            continue;
        }
        let root: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => {
                let hint = if text.contains("//") || text.contains("/*") {
                    "; comments are not allowed here"
                } else {
                    ""
                };
                out.problems.push(problem(
                    e.line().max(1),
                    format!("not valid JSON, so Claude Code skips the whole file with all its hooks: {e}{hint}"),
                ));
                continue;
            }
        };
        if !root.is_object() {
            let text = "must be a JSON object, so Claude Code cannot use it";
            out.problems.push(problem(1, text.to_owned()));
            continue;
        }
        let at = locate(text);
        // Later files have precedence, so the last explicit value wins.
        if let Some(v) = root.get("disableAllHooks").and_then(Value::as_bool) {
            disabled = v.then(|| shown.clone());
        }
        let mut reader = Reader {
            scope,
            file: &file,
            shown: &shown,
            at: &at,
            out: &mut out,
        };
        reader.repeated();
        reader.hooks(&root);
    }
    out.disabled_by = disabled;
    out
}

/// Claude Code reads the local file from the repository root when a session
/// starts in a subfolder, except on Windows and when that root is the home
/// folder.
fn local_settings(places: &Places) -> PathBuf {
    let name = Path::new(".claude").join("settings.local.json");
    if cfg!(not(windows)) {
        let root = places.project.ancestors().find(|d| d.join(".git").exists());
        if let Some(root) = root
            && root != places.home
        {
            return root.join(name);
        }
    }
    places.project.join(name)
}

struct Reader<'a> {
    scope: Scope,
    file: &'a Path,
    shown: &'a str,
    at: &'a Positions,
    out: &'a mut Settings,
}

impl Reader<'_> {
    fn problem(&mut self, id: &'static str, pointer: &str, message: String) {
        self.out.problems.push(Problem {
            id,
            file: self.file.to_path_buf(),
            shown: self.shown.to_owned(),
            line: self.at.line(pointer),
            message,
        });
    }

    fn repeated(&mut self) {
        for (pointer, line) in &self.at.repeated {
            if pointer == "/hooks" || pointer.starts_with("/hooks/") {
                let key = clean(pointer.rsplit('/').next().unwrap_or(pointer));
                self.out.problems.push(Problem {
                    id: "duplicate-key",
                    file: self.file.to_path_buf(),
                    shown: self.shown.to_owned(),
                    line: *line,
                    message: format!(
                        "{key:?} appears twice in the same object; JSON keeps only this one and everything under the first is lost"
                    ),
                });
            }
        }
    }

    fn hooks(&mut self, root: &Value) {
        let Some(hooks) = root.get("hooks") else {
            return;
        };
        let Some(hooks) = hooks.as_object() else {
            return self.problem("shape", "/hooks", "`hooks` must be an object".into());
        };
        for (event, groups) in hooks {
            let base = format!("/hooks/{}", event.replace('~', "~0").replace('/', "~1"));
            let Some(groups) = groups.as_array() else {
                let what = format!("{:?} must hold a list of matcher groups", clean(event));
                self.problem("shape", &base, what);
                continue;
            };
            for (g, group) in groups.iter().enumerate() {
                let base = format!("{base}/{g}");
                let list = group.get("hooks").and_then(Value::as_array);
                let Some(list) = list else {
                    let hint = if group.get("type").is_some() || group.get("command").is_some() {
                        "; the handler has to go inside `\"hooks\": [ ... ]`"
                    } else {
                        ""
                    };
                    let what = format!(
                        "this group under {:?} has no `hooks` list, so it runs nothing{hint}",
                        clean(event)
                    );
                    self.problem("shape", &base, what);
                    continue;
                };
                let matcher = match group.get("matcher") {
                    None => None,
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(_) => {
                        let what = "`matcher` must be a string".to_owned();
                        self.problem("shape", &format!("{base}/matcher"), what);
                        continue;
                    }
                };
                for (h, handler) in list.iter().enumerate() {
                    let base = format!("{base}/hooks/{h}");
                    let Some(handler) = handler.as_object() else {
                        self.problem("shape", &base, "a handler must be an object".into());
                        continue;
                    };
                    self.out.hooks.push(Hook {
                        event: event.clone(),
                        matcher: matcher.clone(),
                        handler: handler.clone(),
                        scope: self.scope,
                        file: self.file.to_path_buf(),
                        shown: self.shown.to_owned(),
                        line: self.at.line(&base),
                    });
                }
            }
        }
    }
}

/// Settings and hook output are untrusted text on their way to a terminal or
/// a CI log, where control characters could rewrite what the reader sees.
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let hidden = matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
        if c.is_control() || hidden {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}
