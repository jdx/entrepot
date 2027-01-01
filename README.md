# <img src="docs/logo.svg" width="56" align="absmiddle" alt=""> entrepot

> [!CAUTION]
> ## This is a personal project. It isn't meant for others to use yet.
>
> Nothing is released, and anything may change or break without notice.

Run commands on another machine as if they ran here.

```sh
entrepot run -- cargo test
```

This sends a snapshot of the current Git worktree, including changes that aren't committed, to a worker machine. It runs the command there, streams the output and returns the same exit code. The worker keeps a copy for each worktree, so the next build is incremental.

It is made for coding agents, which can keep typing normal commands while the heavy work happens elsewhere.

## Setup

You need a machine that `ssh` reaches without a prompt, with Git and your build tools. It has to run the same system on the same kind of processor as yours, or macOS on Apple silicon. entrepot copies itself there.

```sh
cargo install --git https://github.com/jdx/entrepot entrepot
```

To use a Mac from Linux, entrepot has to contain its program for macOS too. In a checkout, this builds both:

```sh
mise run install
```

Name the machine in `~/.config/entrepot/config.toml`:

```toml
worker = "oak"

# Only if the defaults don't fit
[workers.oak]
host = "builder@oak.example"   # what to give `ssh`
root = "~/.cache/entrepot"     # entrepot's directory on the worker

# For `entrepot run --needs macos`. There can be several
[workers.elm]
system = "macos"
```

Only run code that you trust: commands are **not** isolated from the worker's account.

## Things to know

- **Ignored files aren't sent.** entrepot names them. Send one with `--include <path>`.
- **Few environment variables are sent,** such as `RUSTFLAGS` and `RUST_LOG`. Send others with `--env NAME`.
- **Exit code 125** and `entrepot: error:` mean that entrepot failed. Any other code is the command's own.
- **Tools come from the project's [mise](https://mise.jdx.dev) configuration** if the worker has mise. If its mise is older than the project's `min_version`, entrepot fetches a newer one for its own runs and leaves the worker's as it is.
- **Files aren't brought back.** Run commands that change files, such as `cargo fmt`, locally.

`entrepot run --help` lists the options. The [design](docs/design.md) explains how it works and what it does when something goes wrong.

## Limits on the worker

Optional, in `~/.config/entrepot/worker.toml` on the worker:

```toml
max_jobs = 2            # commands at the same time; default: one for each 16 CPUs
max_size = "100GiB"     # all copies together; default: a fifth of the disk, at most 100 GiB
max_run_size = "25GiB"  # stop a run that adds more than this; default: a quarter of max_size
min_free = "50GiB"      # leave this much free; default: a tenth of the disk, at most 50 GiB
max_idle_hours = 72     # delete copies unused for this long
min_free_memory = "4GiB" # wait until this much is available; default: a tenth, at most 4 GiB
nice = 5                # priority of commands, 0 to 19; higher gives way to other work
path = ["~/tools/bin"]  # directories to put first on PATH

# Directories that belong to other tools. entrepot measures them once a day and
# runs `clean` for at most 10 minutes when they are over the limit, but deletes
# nothing in them itself.
[shared.tools]
path = "~/.local/share/mise/installs"
max_size = "20GiB"
clean = ["mise", "prune", "--yes"]
```

## Health checks

`entrepot health` is a separate service that checks a Linux machine or a Mac once a minute. It mails you when memory runs out, a disk fills up, services stop, or the machine goes silent, and a page shows all of your machines. The mails and the page come from your own Cloudflare account. See [Health checks](docs/health.md).

## License

[MIT](LICENSE)
