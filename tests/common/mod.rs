//! A temporary home and project, and the real binary. The user's own settings
//! are never read: every call passes `--home`.
//!
//! The hooks are small `sh` commands, so on Windows these tests need Git.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

pub struct Fixture {
    _dir: tempfile::TempDir,
    pub home: PathBuf,
    pub project: PathBuf,
}

pub struct Out {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Out {
    #[track_caller]
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("{e}\n{}\n{}", self.stdout, self.stderr))
    }
    #[track_caller]
    pub fn has(&self, text: &str) -> &Self {
        assert!(
            self.stdout.contains(text) || self.stderr.contains(text),
            "no {text:?} in\n--- stdout\n{}\n--- stderr\n{}",
            self.stdout,
            self.stderr
        );
        self
    }
    #[track_caller]
    pub fn code(&self, code: i32) -> &Self {
        assert_eq!(
            self.code, code,
            "--- stdout\n{}\n--- stderr\n{}",
            self.stdout, self.stderr
        );
        self
    }
}

pub fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    // The space is on purpose.
    let project = dir.path().join("my project");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(project.join(".claude").join("hooks")).unwrap();
    Fixture {
        _dir: dir,
        home,
        project,
    }
}

impl Fixture {
    pub fn user(&self, settings: &str) -> &Self {
        std::fs::write(self.home.join(".claude/settings.json"), settings).unwrap();
        self
    }
    pub fn project(&self, settings: &str) -> &Self {
        std::fs::write(self.project.join(".claude/settings.json"), settings).unwrap();
        self
    }
    pub fn file(&self, name: &str, text: &str) -> PathBuf {
        let path = self.project.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }
    /// An executable script.
    pub fn script(&self, name: &str, text: &str) -> PathBuf {
        let path = self.file(name, text);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }
    pub fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_hookproof"));
        c.arg("--home")
            .arg(&self.home)
            .arg("--project")
            .arg(&self.project)
            .args(args)
            .stdin(Stdio::null())
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("HOOKPROOF_HOME")
            .env_remove("CLAUDE_CODE_GIT_BASH_PATH");
        c
    }
    pub fn run(&self, args: &[&str]) -> Out {
        run(self.command(args))
    }
    pub fn exists(&self, name: &str) -> bool {
        self.project.join(name).exists()
    }
}

pub fn run(mut c: Command) -> Out {
    let o = c.output().unwrap();
    Out {
        code: o.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

/// Settings with one hook.
pub fn one(event: &str, matcher: &str, command: &str) -> String {
    with(
        event,
        matcher,
        json!({"type": "command", "command": command, "timeout": 60}),
    )
}

pub fn with(event: &str, matcher: &str, handler: Value) -> String {
    json!({"hooks": {event: [{"matcher": matcher, "hooks": [handler]}]}}).to_string()
}

pub fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}
