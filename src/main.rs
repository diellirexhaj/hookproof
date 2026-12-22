use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{Map, Value, json};

use hookproof::decision::Decision;
use hookproof::events::{EVENTS, Event};
use hookproof::fire::{Candidate, Fired, Status, fire, select};
use hookproof::lint::{self, Level};
use hookproof::payload::{self, Request};
use hookproof::report::{self, CaseResult, Style, Timing, plural};
use hookproof::run::Machine;
use hookproof::settings::{self, Places, Settings, clean};
use hookproof::suite;

/// Test runner and linter for Claude Code hooks.
///
/// `list` and `lint` only read files. `fire`, `test` and `bench` run the
/// commands from your settings files, after showing them. The simulated tool
/// call is only text on stdin and is never run.
///
/// Exit codes: 0 clean, 1 findings, a failed hook or a failed case, 2 wrong
/// usage or a file that could not be read.
///
/// Unofficial, not affiliated with Anthropic.
#[derive(Parser)]
#[command(version, verbatim_doc_comment)]
struct Cli {
    #[command(flatten)]
    places: PlaceArgs,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct PlaceArgs {
    /// Folder a Claude Code session would start in
    #[arg(long, global = true, default_value = ".", value_name = "DIR")]
    project: PathBuf,
    /// Home folder to use instead of yours; its .claude/settings.json is read
    #[arg(long, global = true, env = "HOOKPROOF_HOME", value_name = "DIR")]
    home: Option<PathBuf>,
    /// Leave out the hooks from your user settings
    #[arg(long, global = true)]
    project_only: bool,
}

#[derive(Args)]
struct RunArgs {
    /// Run the hooks from this project's settings files without asking
    #[arg(long)]
    trust_project: bool,
    /// Working directory of the pretended session [default: the project]
    #[arg(long, value_name = "DIR")]
    cwd: Option<PathBuf>,
}

#[derive(Args)]
struct EventArgs {
    /// Event name, such as PreToolUse
    event: String,
    /// Tool name for tool events [default: Bash]
    #[arg(long)]
    tool: Option<String>,
    /// Tool input as JSON, such as '{"command":"rm -rf /"}'
    #[arg(long, value_name = "JSON")]
    input: Option<String>,
    /// Set any field of the event, such as permission_mode=plan
    #[arg(long = "field", value_name = "NAME=VALUE", value_parser = payload::parse_field)]
    fields: Vec<(String, Value)>,
}

#[derive(Subcommand)]
enum Command {
    /// Show the configured hooks, without running anything
    List {
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
    /// Check the configuration for mistakes, without running anything
    Lint {
        /// Exit 1 for warnings too
        #[arg(long)]
        strict: bool,
        #[arg(long, value_enum, default_value_t = LintFormat::Text)]
        format: LintFormat,
    },
    /// Send one simulated event to the matching hooks and explain the result
    Fire {
        #[command(flatten)]
        event: EventArgs,
        #[command(flatten)]
        run: RunArgs,
        /// Exit 1 unless this is the decision
        #[arg(long, value_name = "DECISION", value_parser = suite::decision)]
        expect: Option<Decision>,
        /// Print the event and the matching hooks, but run nothing
        #[arg(long)]
        dry_run: bool,
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
    /// Run the cases in hookproof.toml
    Test {
        /// Case file [default: hookproof.toml in the project]
        file: Option<PathBuf>,
        #[command(flatten)]
        run: RunArgs,
        #[arg(long, value_enum, default_value_t = TestFormat::Text)]
        format: TestFormat,
    },
    /// Measure how long the matching hooks take
    Bench {
        #[command(flatten)]
        event: EventArgs,
        #[command(flatten)]
        run: RunArgs,
        /// How many times to run them
        #[arg(short = 'n', long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=10_000))]
        runs: u32,
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
    /// List the events, what their matcher is compared with and what exit 2 does
    Events,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Format {
    Text,
    Json,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum LintFormat {
    Text,
    Json,
    /// GitHub Actions annotations
    Github,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum TestFormat {
    Text,
    Json,
    Junit,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let style = Style {
        color: std::io::stdout().is_terminal()
            && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()),
    };
    match dispatch(cli, style) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn dispatch(cli: Cli, style: Style) -> Result<u8> {
    if matches!(cli.command, Command::Events) {
        print(&events_text(style));
        return Ok(0);
    }
    let places = find_places(&cli.places)?;
    let settings = settings::load(&places);
    match cli.command {
        Command::Events => Ok(0),
        Command::List { format } => list(&settings, &places, format, style),
        Command::Lint { strict, format } => run_lint(&settings, &places, strict, format, style),
        Command::Fire {
            event,
            run,
            expect,
            dry_run,
            format,
        } => {
            let s = Session::new(&settings, &places, run)?;
            s.fire(&event, expect, dry_run, format, style)
        }
        Command::Test { file, run, format } => {
            let file = file.unwrap_or_else(|| places.project.join(suite::FILE_NAME));
            let cases = suite::load(&file)?;
            Session::new(&settings, &places, run)?.test(&cases, format, style)
        }
        Command::Bench {
            event,
            run,
            runs,
            format,
        } => Session::new(&settings, &places, run)?.bench(&event, runs as usize, format, style),
    }
}

/// `print!` panics when the reader goes away, as in `hookproof ... | head`.
fn print(text: &str) {
    let mut out = std::io::stdout().lock();
    if out
        .write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .is_err()
    {
        std::process::exit(0);
    }
}

fn print_json(value: &Value) {
    print(&format!("{value:#}\n"));
}

/// Without the `\\?\` that `canonicalize` adds on Windows, which most programs
/// do not understand.
fn absolute(path: &Path) -> Result<PathBuf> {
    let real = path
        .canonicalize()
        .with_context(|| format!("cannot open the folder {}", path.display()))?;
    if !real.is_dir() {
        bail!("{} is not a folder", path.display());
    }
    let text = real.to_string_lossy();
    Ok(match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => real,
    })
}

fn find_places(args: &PlaceArgs) -> Result<Places> {
    let project = absolute(&args.project)?;
    let (home, config) = match &args.home {
        Some(h) => {
            let home = absolute(h)?;
            let config = home.join(".claude");
            (home, config)
        }
        None => {
            let home = std::env::home_dir().context("cannot find your home folder, use --home")?;
            let config = std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|v| !v.is_empty())
                .map_or_else(|| home.join(".claude"), PathBuf::from);
            (home, config)
        }
    };
    Ok(Places {
        project,
        home,
        config,
        project_only: args.project_only,
    })
}

fn no_settings(settings: &Settings, places: &Places) -> Option<String> {
    if !settings.files.is_empty() || !settings.problems.is_empty() {
        return None;
    }
    let mut looked = vec![".claude/settings.json", ".claude/settings.local.json"]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if !places.project_only {
        looked.push(places.show(&places.config.join("settings.json")));
    }
    let mut text = format!("no settings files found, looked for {}", looked.join(", "));
    // Claude Code only reads the folder a session starts in.
    let above = places
        .project
        .ancestors()
        .skip(1)
        .find(|d| **d != *places.home && d.join(".claude").join("settings.json").is_file());
    if let Some(d) = above {
        text += &format!(
            "; {} has one, but Claude Code only reads the folder a session starts in",
            clean(&d.to_string_lossy())
        );
    }
    Some(text)
}

fn list(settings: &Settings, places: &Places, format: Format, style: Style) -> Result<u8> {
    let broken = !settings.problems.is_empty();
    if format == Format::Json {
        let problems: Vec<Value> = settings
            .problems
            .iter()
            .map(|p| json!({"file": p.shown, "line": p.line, "message": p.message}))
            .collect();
        print_json(&json!({
            "version": 1,
            "disabled_by": settings.disabled_by,
            "hooks": report::list_json(&settings.hooks),
            "problems": problems,
        }));
    } else {
        print(&report::list_text(&settings.hooks, style));
        if let Some(text) = no_settings(settings, places) {
            print(&(text + "\n"));
        } else {
            let files: Vec<&str> = settings.files.iter().map(|f| f.1.as_str()).collect();
            print(&format!(
                "{} in {}\n",
                plural(settings.hooks.len(), "hook"),
                files.join(", ")
            ));
        }
        if let Some(file) = &settings.disabled_by {
            print(&format!(
                "{} disableAllHooks is true in {file}, so none of them run\n",
                style.red("disabled:")
            ));
        }
    }
    for p in &settings.problems {
        eprintln!("error: {p}");
    }
    Ok(if broken { 2 } else { 0 })
}

fn run_lint(
    settings: &Settings,
    places: &Places,
    strict: bool,
    format: LintFormat,
    style: Style,
) -> Result<u8> {
    let findings = lint::lint(settings, places, &Machine::detect());
    match format {
        LintFormat::Text => {
            print(&report::lint_text(&findings, settings.hooks.len(), style));
            if let Some(text) = no_settings(settings, places) {
                eprintln!("note: {text}");
            }
        }
        LintFormat::Json => print_json(&json!({
            "version": 1,
            "hooks": settings.hooks.len(),
            "findings": findings,
            "summary": lint::counts(&findings),
        })),
        LintFormat::Github => print(&report::lint_github(&findings)),
    }
    let limit = if strict { Level::Warning } else { Level::Error };
    Ok(u8::from(findings.iter().any(|f| f.level >= limit)))
}

fn events_text(style: Style) -> String {
    use hookproof::events::{ExitTwo, MatchOn};
    let mut out = style.dim(&format!(
        "{:<22}{:<20}{}",
        "event", "matcher compares", "exit 2"
    )) + "\n";
    for e in EVENTS {
        let on = match e.match_on {
            MatchOn::Nothing => "-",
            MatchOn::ToolName => "tool_name",
            MatchOn::Field { name, .. } => name,
            MatchOn::FileName => "file name",
        };
        let two = match e.exit_two {
            ExitTwo::Blocks => format!("blocks: {}", e.blocked),
            ExitTwo::Feedback => "does not block, stderr goes to Claude".into(),
            ExitTwo::NoEffect(why) => format!("does not block, {why}"),
        };
        out += &format!("{:<22}{on:<20}{two}\n", e.name);
    }
    out
}

/// Everything the commands that run hooks have in common.
struct Session<'a> {
    settings: &'a Settings,
    places: &'a Places,
    machine: Machine,
    cwd: PathBuf,
    trusted: bool,
    /// Removed at the end.
    temp: tempfile::TempDir,
}

impl<'a> Session<'a> {
    fn new(settings: &'a Settings, places: &'a Places, args: RunArgs) -> Result<Self> {
        for p in &settings.problems {
            eprintln!("warning: {p}");
        }
        Ok(Self {
            settings,
            places,
            machine: Machine::detect(),
            cwd: match &args.cwd {
                Some(d) => absolute(d)?,
                None => places.project.clone(),
            },
            trusted: args.trust_project,
            temp: tempfile::Builder::new().prefix("hookproof-").tempdir()?,
        })
    }

    fn payload(
        &self,
        event: &'static Event,
        tool: Option<&str>,
        input: Option<Value>,
        fields: Vec<(String, Value)>,
    ) -> Result<Map<String, Value>> {
        let request = Request {
            event,
            tool,
            input,
            fields,
            cwd: &self.cwd,
            session: self.temp.path(),
        };
        payload::build(&request, self.places)
    }

    fn prepare(&self, args: &EventArgs) -> Result<(&'static Event, Map<String, Value>)> {
        let event = suite::event(&args.event)?;
        let input = match &args.input {
            Some(text) => {
                let v: Value = serde_json::from_str(text).context(if cfg!(windows) {
                    "--input is not valid JSON (PowerShell 5 needs \\\" for every quote)"
                } else {
                    "--input is not valid JSON"
                })?;
                if !v.is_object() {
                    bail!("--input must be a JSON object, such as {{\"command\":\"ls\"}}");
                }
                Some(v)
            }
            None => None,
        };
        let payload = self.payload(event, args.tool.as_deref(), input, args.fields.clone())?;
        Ok((event, payload))
    }

    fn select(&self, event: &Event, payload: &Map<String, Value>) -> Vec<Candidate<'a>> {
        select(self.settings, event, payload, &self.cwd, self.places)
    }

    /// Shows what is about to run and makes sure that hooks from a project,
    /// which somebody else may have written, only run with permission.
    fn authorize(&self, candidates: &[Candidate], times: usize) -> Result<()> {
        let run = |c: &&Candidate| c.status == Status::Runs;
        if !candidates.iter().any(|c| run(&c)) {
            return Ok(());
        }
        let often = if times > 1 {
            format!(" {times} times")
        } else {
            String::new()
        };
        eprintln!("About to run{often}:");
        eprint!("{}", report::plan(candidates));
        let mut foreign: Vec<&str> = candidates
            .iter()
            .filter(run)
            .filter(|c| c.hook.scope.needs_trust())
            .map(|c| c.hook.shown.as_str())
            .collect();
        foreign.dedup();
        if foreign.is_empty() || self.trusted {
            eprintln!();
            return Ok(());
        }
        let files = foreign.join(" and ");
        if std::io::stdin().is_terminal() && std::io::stderr().is_terminal() {
            eprint!("Do you trust the commands from {files}? [y/N] ");
            let mut answer = String::new();
            std::io::stdin().lock().read_line(&mut answer)?;
            if matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
                eprintln!();
                return Ok(());
            }
            bail!("nothing was run");
        }
        bail!(
            "nothing was run: these commands come from {files}. Read them, then pass --trust-project"
        );
    }

    fn run(
        &self,
        event: &Event,
        payload: &Map<String, Value>,
        candidates: &[Candidate<'a>],
    ) -> Result<Fired<'a>> {
        fire(
            candidates,
            event,
            payload,
            &self.machine,
            self.places,
            &self.cwd,
            self.temp.path(),
        )
    }

    fn fire(
        &self,
        args: &EventArgs,
        expect: Option<Decision>,
        dry_run: bool,
        format: Format,
        style: Style,
    ) -> Result<u8> {
        let (event, payload) = self.prepare(args)?;
        let candidates = self.select(event, &payload);
        if dry_run {
            if format == Format::Json {
                print_json(&Value::Object(payload));
                return Ok(0);
            }
            let mut text = format!("Input:\n{:#}\n\n", Value::Object(payload));
            let plan = report::plan(&candidates);
            text += &match plan.is_empty() {
                true => "Would run nothing.\n".to_owned(),
                false => format!("Would run:\n{plan}"),
            };
            let mut others = String::new();
            for c in &candidates {
                if let Status::Skipped(why) | Status::NotHere(why) = &c.status {
                    others += &format!("  {}  {why}\n", c.hook.place());
                }
            }
            if !others.is_empty() {
                text += &format!("Would not run:\n{others}");
            }
            print(&text);
            return Ok(0);
        }
        self.authorize(&candidates, 1)?;
        let fired = self.run(event, &payload, &candidates)?;
        match format {
            Format::Json => print_json(&report::fire_json(event, &payload, &fired)),
            Format::Text => {
                print(&report::fire_text(event, &fired, style));
                if let Some(text) = no_settings(self.settings, self.places) {
                    eprintln!("note: {text}");
                }
            }
        }
        if let Some(wanted) = expect {
            if fired.decision != wanted {
                eprintln!("expected {}, got {}", wanted.name(), fired.decision.name());
                return Ok(1);
            }
            return Ok(0);
        }
        Ok(u8::from(fired.failures() > 0))
    }

    fn test(&self, cases: &[suite::Case], format: TestFormat, style: Style) -> Result<u8> {
        let mut prepared = Vec::new();
        for c in cases {
            let payload = self
                .payload(
                    c.event,
                    c.tool.as_deref(),
                    c.input.clone(),
                    c.fields.clone(),
                )
                .with_context(|| format!("in case {:?}", c.name))?;
            let candidates = self.select(c.event, &payload);
            prepared.push((c, payload, candidates));
        }
        // One list for all cases, every hook once.
        let mut all: Vec<Candidate> = Vec::new();
        for c in prepared.iter().flat_map(|(_, _, list)| list) {
            let known = |o: &Candidate| std::ptr::eq(o.hook, c.hook);
            if c.status == Status::Runs && !all.iter().any(known) {
                all.push(c.clone());
            }
        }
        self.authorize(&all, 1)?;

        let mut results = Vec::new();
        for (case, payload, candidates) in &prepared {
            let fired = self.run(case.event, payload, candidates)?;
            results.push(CaseResult {
                name: case.name.clone(),
                problems: case.check(&fired),
                decision: fired.decision,
                duration: fired.wall,
                failed_hooks: fired.failures(),
                accidents: fired
                    .ran()
                    .filter(|(_, _, v)| v.accident)
                    .map(|(hook, _, _)| hook.place())
                    .collect(),
            });
        }
        match format {
            TestFormat::Text => print(&report::suite_text(&results, style)),
            TestFormat::Json => print_json(&report::suite_json(&results)),
            TestFormat::Junit => print(&report::suite_junit(&results)),
        }
        Ok(u8::from(results.iter().any(|r| !r.problems.is_empty())))
    }

    fn bench(&self, args: &EventArgs, runs: usize, format: Format, style: Style) -> Result<u8> {
        let (event, payload) = self.prepare(args)?;
        let candidates = self.select(event, &payload);
        let active: Vec<&Candidate> = candidates
            .iter()
            .filter(|c| c.status == Status::Runs)
            .collect();
        if active.is_empty() {
            bail!(
                "no hook matches this {}, so there is nothing to measure",
                event.name
            );
        }
        self.authorize(&candidates, runs)?;
        let mut timings: Vec<Timing> = active
            .iter()
            .map(|c| Timing {
                label: c.hook.place(),
                command: c.hook.summary(),
                runs: Vec::with_capacity(runs),
                failed: 0,
            })
            .collect();
        let mut wall = Timing {
            label: "all of them, at the same time".into(),
            command: String::new(),
            runs: Vec::with_capacity(runs),
            failed: 0,
        };
        for _ in 0..runs {
            let fired = self.run(event, &payload, &candidates)?;
            for (t, (_, outcome, verdict)) in timings.iter_mut().zip(fired.ran()) {
                t.runs.push(outcome.duration);
                t.failed += usize::from(verdict.decision == Decision::Failed);
            }
            wall.runs.push(fired.wall);
        }
        if timings.len() > 1 {
            timings.push(wall);
        }
        match format {
            Format::Json => print_json(&report::bench_json(event, runs, &timings)),
            Format::Text => {
                print(&format!("{} {}\n", event.name, plural(runs, "run")));
                print(&report::bench_text(&timings, style));
            }
        }
        let failed: usize = timings.iter().map(|t| t.failed).sum();
        if failed > 0 {
            eprintln!(
                "note: {} failed, so this is not the time of a working hook",
                plural(failed, "run")
            );
        }
        Ok(0)
    }
}
