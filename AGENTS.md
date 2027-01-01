# Agent guide

entrepot runs commands on another machine against an exact snapshot of a worktree. Read [docs/design.md](docs/design.md) before changing behavior, and update it in the same pull request.

## Rules for this repository

- **A check must never pass on code that isn't there.** Any change to snapshots or copies needs a test in `crates/entrepot-snapshot/tests/round_trip.rs` that fails without it.
- **The repository is public.** Never put real host names, addresses, accounts or details of anyone's machines in code, docs, commits or pull requests. Use made-up names such as `oak`.
- **Write everything here yourself.** Don't copy code from similar tools or read their source to imitate it.
- **Never tag, publish or bump the version by hand.** See [Releases](#releases). Don't publish crates or add release credentials.
- **`skills/entrepot` tells agents how to use entrepot.** Change it in the same pull request as the behavior it describes. It is for everyone, so nothing about one user's machines belongs there.

## Layout

| Crate | What it does |
| --- | --- |
| `entrepot` | The command line |
| `entrepot-client` | One run, from the machine where the command was typed |
| `entrepot-worker` | One connection on the worker: copies, queue, processes, disk limits |
| `entrepot-health` | The service that checks its machine and reports. The hub, in `hub/`, is a Cloudflare Worker in TypeScript that gets the reports and sends mail |
| `entrepot-snapshot` | Taking a snapshot, and turning a copy into it |
| `entrepot-core` | The protocol and types that the others share |

On Windows only `entrepot health` and `entrepot fleet` work. `entrepot-client` and `entrepot-snapshot` are empty there, and `entrepot-worker` has only what the checks need. CI runs clippy and the tests on Windows, because nothing else compiles that code.

Both ends are always the same build, because the client copies itself to the worker. So the protocol can change freely. Health reports are the exception: change `FORMAT` in `report.rs` when the hub couldn't read them any more, and keep the hub able to read the one before. Files that stay on the worker between versions can't: change `STATE_VERSION` when the recorded state changes.

## Commands

```sh
mise run build
mise run test       # everything in Rust
mise run hub:test   # the hub, without Cloudflare
mise run lint       # hk check --all
mise run lint-fix
mise run render     # after changing the command line
mise run ci         # what CI runs
```

`crates/entrepot/tests/run` tests both ends with a stand-in for `ssh`, and `sshd.rs` with a real one. The full-disk test needs a small filesystem: it makes one with `bwrap`, or uses the directory that `ENTREPOT_TEST_SMALL_DISK` names. It is skipped, with a message, when neither works.

Debug builds give up on a silent connection after 10 seconds instead of 30.

## Releases

`start-release.yml` cuts `release/<version>` from the newest commit on `main` that passed CI, daily if a release is due (`communique.toml`) or by hand. It starts `release.yml` on `main`, which tests and builds that commit, writes the notes, has the changes reviewed, waits for the maintainer in the environment `release`, publishes, and merges the release back with a merge commit. Don't rename `release.yml`: installers check that it signed the release.

- Other pull requests can merge meanwhile. They go into the next release.
- Never squash or rebase a release pull request, never force-push its branch, and never merge it by hand: the tag has to stay in `main`'s history.
- The version comes from the conventional commits since the last release. Before 1.0.0, `feat` and `!` raise the minor version, and anything else the patch version.
- If a check of the release fails, fix it on `main`, and once CI has passed there, run `start-release.yml` with `replace`. If the version changes by that, close the old release pull request first. If publishing stops halfway, repeat the failed jobs of that run. If the release is public already, run `release.yml` on `main` again with that branch instead: it only tests the release and merges it back.
- If the merge back conflicts with `main` after publishing, repeating the job doesn't help. Resolve the conflict on the release branch with a merge of `main`, push it, and run `release.yml` on `main` again with that branch. It publishes nothing twice: it tests the branch and merges it back.

## Conventional commits

Pull request titles must follow `<type>(<scope>): <description>`, since pull requests are squash-merged. Types: `feat`, `fix`, `refactor`, `docs`, `style`, `perf`, `test`, `chore`, `ci`, `security`, `revert`. Scopes are optional: a command such as `run`, or `snapshot`, `worker`, `queue`, `disk`. Start the description in lowercase and use the imperative.

## Dependencies

- Use the lowest specificity that matters in `Cargo.toml`, such as `"1"`.
- For a routine update that the requirement already allows, change only `Cargo.lock`.

<!-- entire-agent:begin -->

Read .entire/agent-guide.md for this repository's workflow, source inspection, and verification guidance.
@.entire/agent-guide.md

<!-- entire-agent:end -->
