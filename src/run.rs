//! Starts command hooks the way the hooks reference describes. This is the
//! only module that starts processes, and it only ever starts the `command`
//! of a hook. The simulated tool call is text on stdin and nothing else.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use process_wrap::std::{ChildWrapper, CommandWrap};

use crate::settings::Hook;

/// More output than this is read, so the hook does not stall, but dropped.
const OUTPUT_LIMIT: usize = 4_000_000;

/// How long Claude Code waits for output after the hook itself has exited, for
/// example because a background process still holds stdout.
const LINGER: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq)]
pub enum End {
    Exit(i32),
    Signal(i32),
    TimedOut,
    CannotStart(String),
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub end: End,
    pub stdout: String,
    pub stderr: String,
    pub duration: Duration,
    /// A process started by the hook kept stdout open after the hook ended.
    pub held_open: bool,
    /// What the hook wrote to `CLAUDE_ENV_FILE`.
    pub env_file: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shell {
    /// `sh` on Unix, Git Bash on Windows.
    Bash(PathBuf),
    PowerShell(PathBuf),
}

/// What the machine offers. Looking this up starts nothing.
#[derive(Debug, Clone)]
pub struct Machine {
    pub bash: Option<PathBuf>,
    pub powershell: Option<PathBuf>,
}

impl Machine {
    pub fn detect() -> Machine {
        Machine {
            bash: find_bash(),
            powershell: on_path("pwsh").or_else(|| on_path("powershell")),
        }
    }

    /// The shell for a hook without `args`.
    pub fn shell(&self, hook: &Hook) -> Result<Shell, String> {
        let bash = || self.bash.clone().map(Shell::Bash);
        let powershell = || self.powershell.clone().map(Shell::PowerShell);
        match hook.text("shell") {
            Some("powershell") => powershell().ok_or("PowerShell is not installed".into()),
            Some("bash") => bash().ok_or("Git Bash was not found".into()),
            _ => bash()
                .or_else(powershell)
                .ok_or("neither Git Bash nor PowerShell was found".into()),
        }
    }

    /// On Windows without Git Bash, a failing guard blocks by default.
    pub fn lacks_git_bash(&self) -> bool {
        cfg!(windows) && self.bash.is_none()
    }
}

#[cfg(not(windows))]
fn find_bash() -> Option<PathBuf> {
    Some(PathBuf::from("/bin/sh"))
}

#[cfg(windows)]
fn find_bash() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("CLAUDE_CODE_GIT_BASH_PATH").map(PathBuf::from) {
        let named = p.file_name().and_then(|n| n.to_str());
        if p.is_file() && matches!(named, Some("bash.exe" | "sh.exe" | "bash" | "sh")) {
            return Some(p);
        }
    }
    // `git.exe` is in `Git\cmd`, bash next to it in `Git\bin`. A `bash.exe`
    // found directly on PATH is often the one of WSL, which is no Git Bash.
    let beside_git = on_path("git").and_then(|git| {
        git.ancestors()
            .skip(1)
            .map(|d| d.join("bin").join("bash.exe"))
            .find(|p| p.is_file())
    });
    beside_git.or_else(|| {
        ["ProgramFiles", "ProgramW6432", "LOCALAPPDATA"]
            .iter()
            .filter_map(std::env::var_os)
            .flat_map(|d| {
                let d = PathBuf::from(d);
                [d.join("Git"), d.join("Programs").join("Git")]
            })
            .map(|d| d.join("bin").join("bash.exe"))
            .find(|p| p.is_file())
    })
}

/// Looks a program up without starting it. On Windows this also finds the
/// `.cmd` and `.bat` shims, which exec form cannot start.
pub fn on_path(name: &str) -> Option<PathBuf> {
    let direct = Path::new(name);
    if direct.components().count() > 1 {
        return with_extension(direct);
    }
    let dirs = std::env::var_os("PATH")?;
    std::env::split_paths(&dirs)
        .filter(|d| d.is_absolute())
        .find_map(|d| with_extension(&d.join(name)))
}

fn with_extension(path: &Path) -> Option<PathBuf> {
    if cfg!(windows) && path.extension().is_none() {
        return ["exe", "com", "cmd", "bat"]
            .iter()
            .map(|e| path.with_extension(e))
            .find(|p| p.is_file());
    }
    path.is_file().then(|| path.to_path_buf())
}

pub fn is_shim(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
}

pub struct Surroundings<'a> {
    pub machine: &'a Machine,
    pub project: &'a Path,
    pub cwd: &'a Path,
    pub payload: &'a str,
    /// Set for the events that offer `CLAUDE_ENV_FILE`.
    pub env_file: Option<PathBuf>,
}

/// Runs one command hook. The caller has already asked for permission.
pub fn run(hook: &Hook, around: &Surroundings) -> Outcome {
    let failed = |e: String| Outcome {
        end: End::CannotStart(e),
        stdout: String::new(),
        stderr: String::new(),
        duration: Duration::ZERO,
        held_open: false,
        env_file: String::new(),
    };
    let (mut command, powershell) = match command(hook, around) {
        Ok(c) => c,
        Err(e) => return failed(e),
    };
    environment(&mut command, around, powershell);
    command
        .current_dir(around.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let timeout = Duration::try_from_secs_f64(hook.timeout()).unwrap_or(Duration::MAX);
    let start = Instant::now();
    let mut child = match in_its_own_group(command).spawn() {
        Ok(c) => c,
        Err(e) => return failed(e.to_string()),
    };
    if let Some(mut stdin) = child.stdin().take() {
        let payload = around.payload.to_owned();
        // A hook may exit without reading its input; that is no error.
        std::thread::spawn(move || {
            let _ = stdin.write_all(payload.as_bytes());
        });
    }
    let (sender, done) = channel();
    let stdout = child.stdout().take().map(|s| collect(s, sender.clone()));
    let stderr = child.stderr().take().map(|s| collect(s, sender));

    let status = wait(&mut *child, start, timeout);
    let mut held_open = false;
    if status.is_some() {
        let left = timeout.saturating_sub(start.elapsed()).min(LINGER);
        held_open = !both_closed(&done, left);
    }
    let duration = start.elapsed();
    // Also after a normal exit: a dev server that a hook leaves behind belongs
    // to a session, and here there is none.
    let _ = child.start_kill();
    if status.is_none() {
        let _ = child.wait();
    }
    let text = |buffer: Option<Arc<Mutex<Vec<u8>>>>| {
        let bytes = buffer.map(|b| match b.lock() {
            Ok(g) => g.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        });
        String::from_utf8_lossy(&bytes.unwrap_or_default()).into_owned()
    };
    let end = match status {
        None => End::TimedOut,
        Some(Err(e)) => End::CannotStart(e.to_string()),
        Some(Ok(s)) => match s.code() {
            Some(c) => End::Exit(c),
            None => End::Signal(signal(&s)),
        },
    };
    Outcome {
        end,
        stdout: text(stdout),
        stderr: text(stderr),
        duration,
        held_open,
        env_file: around
            .env_file
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .unwrap_or_default(),
    }
}

/// Waits for the hook process itself, not for what it started. `None` means
/// the time is up.
fn wait(
    child: &mut dyn ChildWrapper,
    start: Instant,
    timeout: Duration,
) -> Option<std::io::Result<std::process::ExitStatus>> {
    loop {
        match child.inner_mut().try_wait() {
            Ok(Some(status)) => return Some(Ok(status)),
            Ok(None) => {}
            Err(e) => return Some(Err(e)),
        }
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            return None;
        }
        // Precise for fast hooks, cheap for slow ones.
        let pause = if elapsed < Duration::from_millis(500) {
            Duration::from_millis(1)
        } else {
            Duration::from_millis(10)
        };
        std::thread::sleep(pause.min(timeout - elapsed));
    }
}

fn both_closed(done: &Receiver<()>, patience: Duration) -> bool {
    let deadline = Instant::now() + patience;
    for _ in 0..2 {
        let left = deadline.saturating_duration_since(Instant::now());
        match done.recv_timeout(left) {
            Ok(()) => {}
            Err(RecvTimeoutError::Disconnected) => return true,
            Err(RecvTimeoutError::Timeout) => return false,
        }
    }
    true
}

/// Reads on a thread into a shared buffer, so that what arrived so far is
/// available even when the pipe never closes.
fn collect(
    mut from: impl Read + Send + 'static,
    done: std::sync::mpsc::Sender<()>,
) -> Arc<Mutex<Vec<u8>>> {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let shared = buffer.clone();
    std::thread::spawn(move || {
        let mut chunk = [0u8; 16 * 1024];
        while let Ok(n) = from.read(&mut chunk) {
            if n == 0 {
                break;
            }
            if let Ok(mut b) = shared.lock() {
                let room = OUTPUT_LIMIT.saturating_sub(b.len());
                b.extend_from_slice(&chunk[..n.min(room)]);
            }
        }
        let _ = done.send(());
    });
    buffer
}

/// A session on Unix, a job object on Windows. Both allow ending everything
/// the hook started, including processes whose parent is already gone.
#[cfg(unix)]
fn in_its_own_group(command: Command) -> CommandWrap {
    let mut c = CommandWrap::from(command);
    c.wrap(process_wrap::std::ProcessSession);
    c
}

#[cfg(windows)]
fn in_its_own_group(command: Command) -> CommandWrap {
    let mut c = CommandWrap::from(command);
    c.wrap(process_wrap::std::KillOnDrop);
    c.wrap(process_wrap::std::JobObject);
    c
}

#[cfg(unix)]
fn signal(status: &std::process::ExitStatus) -> i32 {
    std::os::unix::process::ExitStatusExt::signal(status).unwrap_or(0)
}

#[cfg(not(unix))]
fn signal(_: &std::process::ExitStatus) -> i32 {
    0
}

/// The command to start, and whether PowerShell runs it.
fn command(hook: &Hook, around: &Surroundings) -> Result<(Command, bool), String> {
    let line = hook.text("command").ok_or("the hook has no `command`")?;
    if let Some(args) = hook.args() {
        let project = around.project.to_string_lossy();
        let fill = |s: &str| s.replace("${CLAUDE_PROJECT_DIR}", &project);
        let name = fill(line);
        let program = on_path(&name).ok_or_else(|| {
            let hint = if !name.contains(['/', '\\']) && name.contains(char::is_whitespace) {
                "; with `args` set, `command` is only the program, so move the rest into `args`"
            } else {
                ""
            };
            format!("no program {name:?}{hint}")
        })?;
        if cfg!(windows) && is_shim(&program) {
            return Err(format!(
                "{name:?} is a .cmd or .bat file, which needs a shell; exec form can only start a real executable"
            ));
        }
        let mut c = Command::new(program);
        for a in &args {
            add_arg(&mut c, &fill(a));
        }
        return Ok((c, false));
    }
    Ok(match around.machine.shell(hook)? {
        Shell::Bash(path) => {
            let mut c = Command::new(path);
            c.arg("-c");
            add_arg(&mut c, line);
            (c, false)
        }
        Shell::PowerShell(path) => {
            let line = line.replace("${CLAUDE_PROJECT_DIR}", "${env:CLAUDE_PROJECT_DIR}");
            let mut c = Command::new(path);
            c.args(["-NoProfile", "-NonInteractive", "-Command"]);
            add_arg(&mut c, &line);
            (c, true)
        }
    })
}

#[cfg(not(windows))]
fn add_arg(command: &mut Command, arg: &str) {
    command.arg(arg);
}

/// `Command::arg` writes `"a"b` as `\"a\"b`, which the command line parser of
/// Git Bash does not understand. Node puts the whole argument in quotes, which
/// both parsers understand, so this does the same.
#[cfg(windows)]
fn add_arg(command: &mut Command, arg: &str) {
    use std::os::windows::process::CommandExt;
    command.raw_arg(quote(arg));
}

#[cfg_attr(not(windows), allow(dead_code))]
fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_owned();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            // Backslashes are only special in front of a quote.
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes + 1));
                backslashes = 0;
            }
            _ => backslashes = 0,
        }
        out.push(c);
    }
    out.extend(std::iter::repeat_n('\\', backslashes));
    out.push('"');
    out
}

fn environment(command: &mut Command, around: &Surroundings, powershell: bool) {
    for (name, _) in std::env::vars_os() {
        let text = name.to_string_lossy().to_uppercase();
        if text.starts_with("OTEL_") || text == "CLAUDE_CODE_OAUTH_TOKEN" {
            command.env_remove(&name);
        }
    }
    command
        .env("CLAUDE_PROJECT_DIR", around.project)
        .env("CLAUDE_EFFORT", "medium");
    match &around.env_file {
        Some(p) if !powershell => command.env("CLAUDE_ENV_FILE", p),
        _ => command.env_remove("CLAUDE_ENV_FILE"),
    };
}

#[cfg(test)]
mod tests {
    use super::quote;

    #[test]
    fn quotes_like_node_does() {
        assert_eq!(quote("plain"), "plain");
        assert_eq!(quote(""), "\"\"");
        assert_eq!(quote("a b"), "\"a b\"");
        assert_eq!(quote("\"a\"b"), r#""\"a\"b""#);
        assert_eq!(quote(r#"a\"b c\"#), r#""a\\\"b c\\""#);
        assert_eq!(quote(r"C:\a b\c"), r#""C:\a b\c""#);
    }
}
