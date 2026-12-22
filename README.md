# hookproof

Tests and lints [Claude Code hooks](https://code.claude.com/docs/en/hooks), so you find out that a guard does nothing before you need it.

A hook that crashes, times out, prints a stray line or has the wrong matcher usually *fails open*: Claude Code carries on as if the hook had nothing to say. This guard was meant to stop `rm -rf`:

```console
$ hookproof fire PreToolUse --tool Bash --input '{"command":"rm -rf /"}' --trust-project
.claude/settings.json:7  "$CLAUDE_PROJECT_DIR"/.claude/hooks/no-rm.sh
  exit 1 after 647 ms
  stderr   rm -rf is not allowed in this project
  FAILED OPEN: exit 1 does not block, only exit 2 does; the tool call goes ahead through the normal permission flow

.claude/settings.json:8  node .claude/hooks/no-push.js
  exit 0 after 511 ms
  stdout   checking Bash
  no decision: exit 0 without JSON; the tool call goes ahead through the normal permission flow
  note: plain text on stdout reaches nobody on this event

Not run:
  .claude/settings.json:14  matcher "edit|write" does not match "Bash"

Result: FAILED OPEN (1 of 2 hooks failed)
```

The first hook noticed the command and complained, and Claude would still have executed it, because exit code 1 does not block. That is real output, from the project used for the samples on this page.

Unofficial. Not affiliated with or endorsed by Anthropic.

## Install

Download a program for Linux, Windows or macOS from the
[latest release](https://github.com/diellirexhaj/hookproof/releases/latest), or build it:

```sh
cargo install --git https://github.com/diellirexhaj/hookproof
```

## Use

```sh
hookproof list                      # which hooks are configured, and where?
hookproof lint                      # find mistakes without running anything
hookproof fire PreToolUse --tool Bash --input '{"command":"rm -rf /"}'
hookproof fire SessionStart --field source=resume
hookproof test                      # run the cases in hookproof.toml
hookproof bench PreToolUse -n 50    # hooks run on every tool call, so time matters
hookproof events                    # all events, and what exit 2 does on each
```

Run it in the folder where you start Claude Code, or pass `--project`. It reads the same files: `~/.claude/settings.json` (or the one in `CLAUDE_CONFIG_DIR`), `.claude/settings.json` and `.claude/settings.local.json`.

In PowerShell 5, quotes inside an argument need a backslash: `--input '{\"command\":\"ls\"}'`.

### What is run, and what is not

- `list`, `lint` and `--dry-run` only read files.
- `fire`, `test` and `bench` run your hooks, because that is the only way to know what they do. They first print each command with the file and line it comes from.
- Hooks from a project's settings files may have been written by someone else. They only run after you answer `y`, or with `--trust-project`. Read them first.
- Hooks from your own user settings run without a question. If one of them starts a script inside the project, that script runs too.
- The simulated tool call is text on the hook's stdin. hookproof never runs it, so `rm -rf /` is safe to use as input. A test checks this. If a hook itself runs the text it is given, then that happens here too.
- When a hook reaches its timeout, everything it started is ended with it. Processes left behind after a normal exit are ended as well, because there is no session they could belong to.

### fire

Builds the JSON that Claude Code would send, picks the hooks whose matcher and `if` apply, and runs them at the same time, with the same shell, environment variables and timeout. For every hook it shows the exit code, the output, the time, and one of these:

| Result | Meaning |
| --- | --- |
| `blocked` | The action does not happen |
| `asked` | The user is asked |
| `deferred` | A `claude -p` run pauses here |
| `allowed` | The hook approved, so the permission prompt is skipped |
| `feedback` | Claude is told something, but the action is not blocked. On `Stop` this keeps Claude working |
| `no decision` | The hook ran and left it to Claude Code |
| `FAILED OPEN` | The hook did not do its job, and the action goes ahead |

If several hooks run, the strongest result counts, and a failure is never hidden behind an `allowed`.

`--field name=value` sets any field of the event, with dots for nested ones. `--dry-run` shows the JSON and which hooks would run. `--expect blocked` turns the call into a check.

### test

Cases live in `hookproof.toml`:

```toml
[[case]]
name = "rm -rf is blocked"
event = "PreToolUse"
tool = "Bash"
input = { command = "rm -rf build" }
expect = "blocked"
reason_contains = "not allowed"

[[case]]
name = "ls is left alone, and quickly"
event = "PreToolUse"
tool = "Bash"
input = { command = "ls -la" }
expect = "none"
max_ms = 2000
```

With two more cases, for `git push` and `.env`, the project above gives:

```console
$ hookproof test --trust-project
FAIL  rm -rf is blocked  1049 ms
      expected blocked, got failed
      .claude/settings.json:7: FAILED OPEN: exit 1 does not block, only exit 2 does
      .claude/settings.json:8: no decision: exit 0 without JSON
      .claude/settings.json:14: not run, matcher "edit|write" does not match "Bash"
FAIL  git push is blocked  576 ms
      expected blocked, got failed
      .claude/settings.json:7: no decision: exit 0 without output
      .claude/settings.json:8: FAILED OPEN: stdout has other text around the JSON, so all of it is read as plain text and the JSON is ignored
      .claude/settings.json:14: not run, matcher "edit|write" does not match "Bash"
FAIL  .env is protected  0.0 ms
      expected blocked, got none, because no hook ran
      .claude/settings.json:7: not run, matcher "Bash" does not match "Write"
      .claude/settings.json:8: not run, matcher "Bash" does not match "Write"
      .claude/settings.json:14: not run, matcher "edit|write" does not match "Write"
ok    ls is left alone, and quickly  650 ms

4 cases, 1 passed, 3 failed
```

`expect` is one of `blocked`, `allowed`, `asked`, `deferred`, `feedback`, `none` or `failed`. Optional keys:

| Key | Checks |
| --- | --- |
| `reason_contains` | the reason that a hook gave |
| `context_contains` | the text that reaches Claude |
| `max_ms` | how long each hook may take |
| `hooks` | how many hooks have to run |
| `fields` | sets fields of the event, such as `{ permission_mode = "plan" }` |

A misspelled key is an error, so a check cannot be skipped by accident. If a hook blocks because of a syntax error in its script (shells exit with 2 for those), the case passes with a note.

### lint

```console
$ hookproof lint
.claude/settings.json:7
  warning  exit-1         it seems to report a problem with exit 1, which does not block PreToolUse; use exit 2
  info     bash-only      commands can also run through the PowerShell tool, mostly on Windows; "Bash|PowerShell" covers both
.claude/settings.json:8
  warning  relative-path  ".claude/hooks/no-push.js" depends on the folder Claude is working in, which can change during a session; start it with "$CLAUDE_PROJECT_DIR"/
  warning  stray-stdout   .claude/hooks/no-push.js:2 seems to print text next to the JSON answer, which then counts as plain text; send it to stderr: console.log('checking', input.tool_name);
  info     fails-open     a crash or a timeout of this guard lets the action through; "onFailure": "block" changes that
.claude/settings.json:14
  error    matcher-never  matchers are case-sensitive, so "edit" never matches the tool Edit
  error    matcher-never  matchers are case-sensitive, so "write" never matches the tool Write
  warning  timeout        timeout is in seconds, and 5000 s is 83 minutes; was this meant as milliseconds?
  info     fails-open     a crash or a timeout of this guard lets the action through; "onFailure": "block" changes that

3 hooks checked: 2 errors, 4 warnings, 3 info
```

| Id | Level | What it means |
| --- | --- | --- |
| `settings-file` | error | The file is not valid JSON, so all its hooks are gone |
| `duplicate-key` | error | An event or field appears twice, and JSON keeps only the last one |
| `shape` | error | A list or object is missing, such as the inner `hooks` list |
| `unknown-event` | error | There is no such event, so the hook never runs |
| `handler` | error | The handler has a wrong type, or a field is missing or has an unusable value |
| `handler-unsupported` | error | The event does not run this type of handler |
| `matcher-invalid` | error | Not a valid regular expression |
| `matcher-never` | error | Can never match: wrong case, a permission rule, a bare MCP server name, a path |
| `if-never` | error | The event does not evaluate `if`, or the matcher excludes the tool it names |
| `command-missing` | error | The script or program does not exist |
| `not-executable` | error | The script has no execute permission (macOS and Linux) |
| `exec-form` | error | With `args`, `command` must be one real executable, not a line or a `.cmd` file |
| `powershell` | error | The command does something else in PowerShell than it says |
| `disabled` | warning | `disableAllHooks` is on |
| `matcher-unknown` | warning | Names no built-in tool or known value |
| `matcher-ignored` | warning | The event has no matcher, so the hook always runs |
| `if-invalid` | warning | `if` is not a rule such as `Bash(git *)` |
| `relative-path` | warning | The path depends on the folder Claude is in at that moment |
| `unquoted-path` | warning | Breaks when the project path has a space |
| `exit-1` | warning | The script seems to signal a problem with exit 1, which does not block |
| `stray-stdout` | warning | The script seems to print text next to its JSON, which makes the JSON plain text |
| `timeout` | warning | Looks like milliseconds, or is above a documented limit |
| `async-decides` | warning | A background hook cannot block |
| `bash-only` | info | The matcher covers Bash but not the PowerShell tool |
| `fails-open` | info | A crash or timeout of this guard lets the action through |
| `default-timeout` | info | No timeout on a hook that holds up every tool call |
| `no-effect` | info | A field that does nothing here, or is misspelled |
| `duplicate-hook` | info | The same hook in two files, which runs once |

`exit-1`, `stray-stdout`, `async-decides` and `fails-open` search the text of the scripts. They can be wrong, and they miss a lot. `fire` and `test` look at what really happens.

`--strict` also exits with 1 for warnings.

### bench

```console
$ hookproof bench PreToolUse -n 30 --trust-project
PreToolUse 30 runs
   min  median      p95      max  hook
612 ms  978 ms  1821 ms  1928 ms  .claude/settings.json:7  "$CLAUDE_PROJECT_DIR"/.claude/hooks/no-rm.sh
511 ms  805 ms  1336 ms  1466 ms  .claude/settings.json:8  node .claude/hooks/no-push.js
617 ms  980 ms  1887 ms  1948 ms  all of them, at the same time
```

This was a Windows 11 desktop with 12 logical processors that was busy with other builds, and small `sh` and Node scripts. Take it as a sample of the output, not as a benchmark. Your own numbers are the ones that count: with this hook, Claude would wait that long before every shell command.

Percentiles are nearest rank, so each number is a time that was measured. The time ends when the hook has exited and its output is closed.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Nothing wrong. A hook that blocks is not an error |
| 1 | `lint` found an error, a hook failed in `fire`, `--expect` did not hold, or a case failed |
| 2 | Wrong usage, a file that cannot be read, or project hooks without permission to run |

`bench` exits with 0 even if the hooks fail, and says so.

## CI

```yaml
- uses: actions/checkout@v4
- run: cargo install --locked --git https://github.com/diellirexhaj/hookproof
- run: hookproof --project-only lint --format github
- run: hookproof --project-only test --trust-project --format junit > hooks.xml
```

`--trust-project` runs the commands from the checked-out settings. On pull requests from strangers, give that job no secrets.

`list`, `lint`, `fire`, `test` and `bench` have `--format json` with stable field names.

## Where the rules come from

There is no public specification to test against, so hookproof follows the official documentation as it was on 2026-12-21:
[hooks reference](https://code.claude.com/docs/en/hooks),
[hooks guide](https://code.claude.com/docs/en/hooks-guide),
[settings](https://code.claude.com/docs/en/settings),
[permissions](https://code.claude.com/docs/en/permissions),
[environment variables](https://code.claude.com/docs/en/env-vars) and
[tools reference](https://code.claude.com/docs/en/tools-reference).
Hooks change often. If Claude Code and hookproof disagree, Claude Code is right, and a bug report is welcome.

## Limits

- It is a simulation. It has not been compared with a running Claude Code case by case. For the last word, use `/hooks` and `claude --debug`.
- Only `command` hooks are run. `http`, `mcp_tool`, `prompt` and `agent` hooks are listed and linted, and `fire` says when one is missing from the result.
- Hooks from managed settings, plugins, skills and agents are not read.
- `if` is evaluated for Bash, Read, Edit, Write, NotebookEdit, Grep and Glob. For other tools with a pattern the hook is run, and the output says that this was assumed.
- The documentation does not say what happens with a matcher that is not a valid regular expression, or with a `hookEventName` of another event. hookproof assumes that the hook does not run, and that the JSON is rejected.
- Tool inputs without `--input` are short samples. The transcript file exists but is empty.
- PowerShell is started with `-NoProfile`.
- On macOS and Linux, a process that moves itself into a session of its own survives the timeout, and Ctrl+C ends hookproof but not a hook that is still running.
- On Windows, hooks run in Git Bash as documented, or in PowerShell if there is no Git Bash.

## Related tools

- `/hooks` and `claude --debug`, which are part of Claude Code, show the configured hooks and what they did in a real session.
- [hookprobe](https://github.com/kVadrum/hookprobe) (Bash and jq) sends a synthetic PreToolUse event to one hook script and shows the decision. Good if you want to try a script on its own, without settings, matchers and timeouts.
- [claude-hooks](https://github.com/webdevtodayjason/claude-hooks) is a collection of ready-made hooks with an installer.

## Licence

MIT, see [LICENSE](LICENSE).
