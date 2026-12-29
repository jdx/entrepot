# Agent guide

entrepot runs commands on another machine against an exact snapshot of a worktree. Read [docs/design.md](docs/design.md) before changing behavior, and update it in the same pull request.

## Rules for this repository

- **A check must never pass on code that isn't there.** Any change to snapshots or copies needs a test in `crates/entrepot-snapshot/tests/round_trip.rs` that fails without it.
- **The repository is public.** Never put real host names, addresses, accounts or details of anyone's machines in code, docs, commits or pull requests. Use made-up names such as `oak`.
- **Write everything here yourself.** Don't copy code from similar tools or read their source to imitate it.
- **Nothing is released.** Don't publish crates or add release credentials.

## Layout

| Crate | What it does |
| --- | --- |
| `entrepot` | The command line |
| `entrepot-snapshot` | Taking a snapshot, and turning a copy into it |
| `entrepot-core` | Types that the others share, and the protocol |

`entrepot-client` and `entrepot-worker` come next.

## Commands

```sh
mise run build
mise run test       # everything
mise run lint       # hk check --all
mise run lint-fix
mise run render     # after changing the command line
mise run ci         # what CI runs
```

## Conventional commits

Pull request titles must follow `<type>(<scope>): <description>`, since pull requests are squash-merged. Types: `feat`, `fix`, `refactor`, `docs`, `style`, `perf`, `test`, `chore`, `ci`, `security`, `revert`. Scopes are optional: a command such as `run`, or `snapshot`, `worker`, `queue`, `disk`. Start the description in lowercase and use the imperative.

## Dependencies

- Use the lowest specificity that matters in `Cargo.toml`, such as `"1"`.
- For a routine update that the requirement already allows, change only `Cargo.lock`.

<!-- entire-agent:begin -->

Read .entire/agent-guide.md for this repository's workflow, source inspection, and verification guidance.
@.entire/agent-guide.md

<!-- entire-agent:end -->
