---
name: entrepot
description: Run a command on another machine against an exact snapshot of the current Git worktree with `entrepot run`, and get its output and exit code back. Use for fleet resource history, heavy builds, tests and lints when the user or project wants them on a worker, to test on macOS from Linux, to hold a worker's slot for other work, and when a command run through entrepot fails, waits or exits with 125.
---

# entrepot

```bash
entrepot run -- cargo test
entrepot run --needs macos -- cargo test   # on a worker that runs macOS
```

The worker gets the files as they are now, including changes that aren't committed.
Later edits don't affect a run. Its copy of the worktree stays there, so the next build
is incremental. `entrepot run --help` has all options.

**Only run code that the user trusts.** Commands aren't isolated from the worker's
account. Don't use it for code from strangers, such as a reproduction from an issue.

On Unix, run `clx run --history -- entrepot run -- cargo test` to keep a
local progress recording. A CLX-aware worker command can report nested
activity. Use `clx inspect --last --json` for its current state. Hosts with
worker monitoring can show the oldest queue wait in `entrepot fleet`.
A queue wait alone is no reason to start a second copy.

## Read the fleet

Use `entrepot fleet` for the last readings and trends or `entrepot fleet
--machine oak --json` for one machine. Check report age, hub warnings and
missing samples before recommending a worker. An idle CPU does not imply
that the build queue has a slot. Never use a machine reporting key to read
the dashboard. See docs/health.md for Access login and offline snapshots.

## What belongs there

- **Good:** builds, tests and lints that take a while and only report a result.
- **Not:** commands that should change files here, such as `cargo fmt`, code generators or
  `--fix`. Files aren't brought back. Run those locally.
- **Not:** commands that ask questions. `stdin` is empty and there is no terminal.
- For a shell feature such as `&&` or a pipe, use `entrepot run -- bash -c '...'`.
  Without that, your own shell runs the rest here.

## Read the result

| Exit code | Meaning |
| --- | --- |
| 125 with `entrepot: error:` | entrepot failed. **The command has no result**, and may have started |
| 125 with `the command itself ended with exit code 125` | The command's own |
| 127 | Usually a program that isn't on the worker. Read the output, since a command can also end with 127 itself |
| Any other | The command's own |

- Never report a failure of entrepot as a passed or failed test. Read the message, fix the
  cause or try again, or run the command locally if that is safe to repeat.
- If a program is missing, the project has to declare it, for example in `mise.toml`.
- If the worker's mise is older than the project's `min_version`, entrepot fetches a newer
  one for its own runs and says so. Don't lower `min_version` or update mise on the worker
  for that. If fetching fails, that is a failure of entrepot before the command starts: the
  run ends with 125, or with the code given to `--not-started`. Try again, and if that
  doesn't help, tell the user which worker needs a newer mise.
- Files that Git ignores aren't sent. entrepot names some of them, but not all: it leaves out
  `node_modules`, Cargo's `target` and caches, and shortens a long list. With `--quiet` it
  names none. If a command misses a file, check with `git check-ignore PATH` and add
  `--include PATH`. Don't send a file with secrets unless the user agrees.
- Only a few environment variables are sent, such as `RUSTFLAGS` and `RUST_LOG`. Add
  others with `--env NAME`.
- If only the worker fails, compare the versions of the tools and the system libraries
  there. They aren't sent.
- If old build output is the suspect, `--fresh` starts from an empty copy. It is slow.

## Tidying up

You don't have to: the worker deletes copies that are unused or take too much space.
`entrepot clean` deletes this worktree's copy, for example when you are done with the
worktree. **Don't add `--all` unless the user asks for it.** It deletes the copies of all
the project's worktrees, also those that others work in, and their next build starts from
nothing.

Both keep a copy that is in use and still end with 0, so read what they say before you
report that a copy is gone.

## Waiting

Runs in one worktree take turns, and each worker runs only a few commands at once.
entrepot says what it waits for. That isn't a hang, so don't kill it or start the same run
again. `--max-wait SECONDS` gives up instead, without starting the command.

For a script that falls back to running locally, add `--not-started 75`, or another code
from 1 to 124 that the command never ends with. That code then means that the command
certainly didn't start. After 125, don't run it again automatically.

## Use a worker in another way

`entrepot hold` runs a command *here* while it holds a slot of the worker, for example for
work over `ssh`:

```bash
entrepot hold --worker elm -- ssh elm ./measure.sh
```

Don't use `entrepot run` with the same worker inside it. It can wait forever for the slot
that `hold` has. `--first` goes ahead of everyone who waits, so ask the user before.

## Check for OS updates

On a machine with `[updates]` in its health configuration, `entrepot health check`
reads the local update list (APT or macOS). The health service
checks hourly. An OS updates warning doesn't prevent runs. Check the message to
tell pending updates from a list that couldn't be read.

With `[bootstrap_packages]`, the health check reads a summary made by a separate job. Outdated and held counts reflect the local index. Check the job if coverage is incomplete or the file is stale. See docs/health.md.
