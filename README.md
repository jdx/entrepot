# entrepot

Run commands on another machine as if they ran here.

> [!WARNING]
> entrepot is experimental. Nothing is released yet, and everything may change.

```sh
entrepot run -- cargo test
```

This will send a snapshot of the current Git worktree, including changes that aren't committed, to a worker machine. It will run the command there, stream the output and return the same exit code. The worker keeps a copy for each worktree, so the next build is incremental.

It is made for coding agents, which can keep typing normal commands while the heavy work happens elsewhere.

`entrepot run` isn't here yet. The [design](docs/design.md) explains how it will work and what it does when something goes wrong.

## License

[MIT](LICENSE)
