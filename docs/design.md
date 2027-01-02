# Design

`entrepot run -- <command>` runs a command on another machine against an exact snapshot of the current worktree. Output and exit code come back as if the command had run here.

It exists for coding agents. Many of them on one machine overload it, while others stand idle. An agent should be able to put `entrepot run --` in front of a normal command and otherwise not notice.

This describes stage 1: one worker machine, chosen in the configuration. See [Not in stage 1](#not-in-stage-1).

## What matters most

**A check must never pass on code that isn't there.** A wrong pass is worse than a slow run or an error, so whenever these two conflict, entrepot does the extra work or refuses.

Then, in this order: failures of entrepot can't be mistaken for failures of the command, nothing keeps running after its caller is gone, the disk doesn't fill up, and repeated runs are fast.

## A run, step by step

1. **Snapshot.** List the worktree, hash what changed since the last snapshot, and list it again. If the two lists differ, start over.
2. **Connect** with `ssh`, at the same time as step 1. If this build of entrepot isn't on the worker yet, copy it there.
3. **Send** the list. The worker answers with what it lacks, and gets only that. From here on, edits don't affect the run.
4. **Wait** for this worktree's copy, then for a free slot.
5. **Apply** the snapshot to the copy.
6. **Run** the command, streaming its output.
7. **Return** its exit code. The worker tidies up after the connection is closed.

## Live progress

On Unix, when a local CLX/1 host is attached, each run starts a remote build
activity. A dedicated worker pipe carries progress separately from stdout and
stderr. Only the command inherits its write end. The client reassembles
complete lines, scopes all identifiers to that attempt, and forwards records
of at most 512 bytes. A lost progress consumer has no say in the exit code.
The snapshot row counts regular files and their total size. Queue and setup
show the worker's wait and preparation times and the number of writes.
While waiting, the client reports `capacity_wait` so that CLX agents can
distinguish a resource wait from a human prompt. Use public labels only.
The local host can save progress history.

A local build reporter can supply `ENTREPOT_PROGRESS_SOCKET`, a Unix datagram
socket. It receives `phase running ahead remote` with numeric counts and a
fixed label. Queue counts are zero outside a slot wait. An `exited` message
means a command result came back, including when that result was 125. The
reporter can use this to distinguish tool failure from infrastructure failure.
These datagrams contain no worker names, command text, output or CLX labels.

Fleet reports for machines with worker monitoring include the age in seconds
of the oldest locked waiting ticket when known. The age comes from the
ticket's modification time. No per-job labels are sent to the hub.

## The snapshot

It contains every file that Git tracks or would offer to add, with the bytes that are on disk now. Submodules are included.

Git decides *which* files belong to it. It doesn't provide the *content*: filters and line-ending conversion would make that differ from what a local command reads.

**Ignored files are left out and named,** because they are often secrets such as `.env`. entrepot prints their names when the list changes and again whenever a command fails, since a missing file may be the reason. `--include` sends one anyway. Files that Git hides because of `core.ignorecase` are named too. Untracked sockets and named pipes are not, since Git doesn't list them and they have no content to send.

Left out and named as well: repositories inside the worktree that aren't submodules, sockets and other special files, and untracked links to absolute paths.

**Git's view comes along.** The copy has HEAD, its history, the tags that can be reached from it and the same index, including files added with `git add -N` or marked `--assume-unchanged`. So `git describe --dirty`, `git status` and `git log` give the same answers, with two exceptions. Repositories inside the worktree that were left out don't show up in `git status`. And submodules come as files, without their own Git data, so Git on the worker doesn't notice changes in them: `git status` doesn't list them and `git describe` doesn't add `-dirty` for them. The Git settings and ignore rules of the account on the worker don't count. Not sent: other branches, remotes, hooks and personal settings. A remote's URL can contain a password.

## The copy

Each worktree has one copy on the worker, and it stays there between runs together with its build output. That is what makes repeated builds incremental.

Bringing a copy up to date follows these rules:

- **A file that didn't change keeps its modification time,** or build tools would rebuild everything.
- **A file that did change gets the time it was written on the worker,** never its time on the other machine. Suppose you edit a file at 10:00 while the worker is still building the version from 9:59, and that build ends at 10:05. With the original time, the edit would look older than the build, and the next check would pass without compiling it. The time is also kept ahead of earlier runs if the worker's clock is set back. It gets a new time even if a command already put the same content there.
- **Nothing is assumed about what a command left behind.** A file counts as unchanged only while its size, times and inode are exactly as entrepot recorded them. Changed files are put back. Files that aren't in the snapshot and aren't ignored are deleted. In the copy's `.git`, only the index stays; Git objects that a command made are deleted, and links are removed rather than followed, so an update never writes outside the copy.
- **Ignored files that a command made stay,** as they would locally.
- **Every name is there exactly as in the snapshot.** To the usual filesystem of macOS, `a` and `A` are one name, and so are two ways to write `é`. If a worktree has both, the copy can't hold it, so the run fails and names them instead of testing one in place of the other. The same goes for a name that isn't valid Unicode. What a command left under another spelling is renamed, so a directory that only changed its case keeps its build output.
- **Content is hashed again as it is written,** and paths never lead through a link out of the copy.

**A new worktree inherits build output.** It takes over the copy of a worktree that was deleted, or one that nobody used for an hour, before it starts an empty one. Everything ignored is deleted first except directories marked with [`CACHEDIR.TAG`](https://bford.info/cachedir/), such as Cargo's `target`. The copy is marked until that is done, so that an interrupted run doesn't leave the other worktree's files to the next one.

## What is where on the worker

Everything is in one directory, `~/.cache/entrepot` unless configured otherwise:

```text
bin/                  entrepot itself, one file for each build of it
locks/  queue/        who uses what, and who is next
trash/                what is being deleted
mise/<version>/       a newer mise than the worker's own, for projects that need one
notes/ disk ...       what the next run should be told, and how full the disk was
projects/<project>/
  git/                Git objects, shared by the project's copies
  blobs/              file contents that were sent, for a day
  <n>/                a copy: the worktree in `work/<project>`, and what entrepot recorded about it
```

A program for Linux can contain the one for macOS, and copies that to a Mac. Both ends have to be the same build, so each program contains a hash of the sources it was built from, and the build fails if the two differ. On a Mac, the copied program has the hash of the Linux program in its name, not its own.

`entrepot run` needs no daemon and nothing to install. One process serves one connection. Processes coordinate through file locks, which the kernel releases however a process ends.

Commands get a temporary directory of their own, `/tmp/entrepot-<id>`, which is deleted afterwards. On macOS it is `e-<id>` in the account's own temporary directory, with a file `e-<id>.processes` beside it. It isn't in `/private/tmp`, because sandboxes often let every program use that, so a test of one could give another result than it does without entrepot. The name is short because the path of a Unix socket has to be.

## Which worker

Without options, it is the one in the configuration. `--needs macos` takes one of those that the configuration says run macOS. A worktree stays on the one it used before, because its build output is there. A new one goes to the machine where the fewest runs have a slot or wait for one. A run that still waits for another one in its own worktree doesn't count, since it can't use a slot yet. If a machine can't be reached or doesn't get ready, entrepot says so and takes another one, where the worktree then stays. The same happens if the project needs a newer mise than the machine has and entrepot can't fetch it. Otherwise the run stays on a machine that is ready, because the command may have started.

## The environment

A command gets the worker account's basic variables, such as `HOME` and `PATH`, plus those from here that are known to be options: `RUSTFLAGS`, `RUST_*`, `CARGO_TARGET_*_RUSTFLAGS`, `CARGO_PROFILE_*`, `CI`, `LANG` and similar. Leaving `RUSTFLAGS="-D warnings"` behind silently would be a wrong pass; sending everything would send credentials. Others are sent with `--env`.

If the project has a [mise](https://mise.jdx.dev) configuration and the worker has mise, tools are installed beforehand and the command runs under `mise exec`. Installing is a separate step, so that a failed download isn't reported as a failed command. `mise exec` itself can fail too, for example because the tools were deleted since. entrepot then installs them again and tries once more. If mise still doesn't get as far as the command, entrepot says that the command wasn't started.

**If the worker's mise is older than the project's `min_version`, entrepot fetches a newer one** into its own directory and uses that for the run. Projects often raise `min_version` within hours of a release of mise, before the machines are updated, and mise may belong to `root` there. The machine's own mise is never changed.

- **mise says whether it is too old.** entrepot reads `min_version` from the project's configuration files, and only if one of them asks for more than the worker has does it ask mise. Not every file has to count: `mise.ci.toml` doesn't without `MISE_ENV=ci`. A soft minimum is a recommendation, so nothing is fetched for it. Without a `min_version`, this costs nothing, and otherwise one call of `mise --version`.
- **mise also checks what is fetched.** A copy of the worker's mise runs `mise self-update` to the version that the project names, so it is as authentic as any update of mise. Naming the version makes mise take a release that is less than a day old, which it skips otherwise. If that number was never released, the newest one that mise takes by itself will do, if it is new enough. Of what was sent with the run, it gets only the variables for proxies and certificates. A script in the place of mise isn't copied, since it would update the mise that it starts.
- **It is used for everything:** to trust the configuration, to install the tools and to run the command. It also comes first in the command's `PATH`, so a task that calls `mise` gets it too.
- **It has its own data directory** and shares only the tools and plugins with the account. mise points the account's shims and command wrappers to whichever mise ran last, so they would break when this one is deleted.
- **One run fetches it, and others wait for that.** It gets its final name only when it is complete and has said its version, so nothing that was interrupted is ever used. Later runs use the newest that is there.

If it can't be fetched, the command isn't started, and the message has both versions.

Only tools that the project declares are installed. When a command ends with 127, entrepot adds that the project has to declare the missing program. Installing it on the worker by hand would help until the next machine.

System libraries aren't sent or installed. If a project needs one that the worker lacks, the build fails there and the message is the build's own, so set a worker up like the machines whose results it stands in for.

## Waiting

A second run in the same worktree waits for the first, because both need the same copy. It keeps the snapshot from when it was started. Runs in other worktrees go on at the same time, up to `max_jobs`. They start in the order they arrived, and only while enough memory and disk space are available. entrepot says what a run is waiting for. It never skips the command. `--max-wait` sets a limit in seconds, for a caller that would rather do something else than wait; reaching it is a failure of entrepot.

`entrepot hold` runs a command on this side while it holds a slot of the worker, for work that uses the machine in another way, such as a virtual machine that is started over `ssh`. So there is one queue for everything heavy. With `--first` it goes before all that wait, but it doesn't end what is running. The worker gives the slot to others when the connection closes, so if it is lost, the command goes on with a warning. Signals are passed on to the command. In a terminal, an interrupt that is sent only to entrepot isn't, because it can't be told from Ctrl-C, which reaches the command anyway.

Commands run at a lower priority than other work on the machine.

## Stopping

| What happens | What entrepot does |
| --- | --- |
| Ctrl-C, or `SIGTERM`, `SIGHUP`, `SIGQUIT` | Passes the signal to the command. After 5 seconds, or at a second signal, it kills it |
| `entrepot` is killed, or the connection closes | The worker does the same, starting with `SIGTERM` |
| The connection goes silent | Both ends give up after 30 seconds without a single byte |
| The worker doesn't get ready, as when its login shell hangs | The run here fails with 125 after a minute without progress, or with `--needs` tries another worker |
| The same signal also ends `ssh`, as when a whole tree of processes is stopped | The run ends with the signal's code, such as 143, not with 125 |
| The worker's process fails | The command is killed, and the run here fails with 125 |
| The worker's process is killed | The run here fails with 125. The next run ends what is left of it |
| The output's reader goes away, as with `\| head` | The command's pipe is closed too |

Before the command is sent, there is nothing to pass a signal to, and it just ends `entrepot`. Git may be listing files here at that moment. Ctrl-C in a terminal reaches it too. After a signal to `entrepot` alone, it ends when it is done or when it next writes to the closed pipe.

Killing covers all processes of a run, including those in sessions of their own, those that lost their parent and those that cleared their environment. After the worker's process was killed, the next run can miss two kinds: one that has both a session of its own and a cleared environment, and one that ends after a few milliseconds and starts its successor each time.

On macOS, orphans can't be adopted, and the system hides the environment of its own programs, such as `sh`. But every process has a number that is never used again until the next start, and it keeps the number of the process that started it. So the worker looks at the processes whenever one of the run starts another, and notes the numbers of all of them, also in a file for the next run. What can be missed is a process with a session of its own and without the marker, if the one that started it ended within a millisecond or two.

Background processes that a command leaves behind don't delay its result. They may go on for ten minutes, or until the copy is needed. Build tools use this to tidy their caches.

## Whose failure it is

The command's exit code is passed through. If a signal ended it, the code is 128 plus the signal's number, as in a shell.

**Exit code 125 with a message starting with `entrepot: error:` means that entrepot failed and the command has no result.** That includes mistakes in the arguments of `entrepot run`, and a disk that fills up while a command runs. The command would fail with an error that looks like its own, or skip what it can't write and succeed, so entrepot watches free space and reports this instead. It watches the disks that hold its own directory and the command's temporary directory, not others that a command may write to.

A command can end with 125 too. entrepot then says so in the last line: `entrepot: the command itself ended with exit code 125`.

**A caller may want to run the command itself when entrepot can't.** It must not do that after 125, since the command may have started, or even finished. With `--not-started 75`, entrepot ends with 75 instead when the command certainly didn't start: the worker couldn't be reached, the connection was lost before everything was sent, the worker said that it gave up earlier, the project needs a newer mise that can't be fetched, or mise failed before it got to the command. If the connection is lost later than that, only the worker knows, so it stays 125.

A program that doesn't exist on the worker gives 127, and one that can't be executed 126.

## Disk use

A disk that fills up slowly is worse than a failed run: it stops everything else on the machine, and by then nobody knows what the files were for.

**What stays, and who deletes it.**

| What | Stays | Deleted by |
| --- | --- | --- |
| A worktree's copy with its build output | while the worktree is in use | entrepot |
| Git objects of a project | as long as the project has a copy | entrepot |
| Files that were sent | a day, or less if space is needed | entrepot |
| Builds of entrepot | three days after their last use | entrepot |
| Versions of mise that entrepot fetched | three days after their last use | entrepot |
| Temporary files of a run | until the run ends | entrepot |
| Tools and build caches outside entrepot's directory | yes, all projects share them | the tool that they belong to |

**The layout is the record.** Everything is made at a place that says what it is and which run or worktree it is for, so there is no list that can disagree with the disk. Only a run's temporary directory is elsewhere. Its name follows from the run's ticket, and the ticket is written first. After a crash, the next run finds the ticket without its process, and deletes what it stood for. A test makes a hundred runs, kills many of them on either side at any moment, and then accounts for every file that is left.

**After a run**, when nobody is waiting for it, the worker deletes copies unused for `max_idle_hours`. Then it deletes until everything fits in `max_size` and `min_free` is free on the disk, beginning with what is cheapest to replace: files that were sent, then copies, then the Git objects of projects without copies. Copies whose worktree is gone go first, then those unused the longest. Copies in use are never deleted.

**By hand**, `entrepot clean` deletes the copy of the worktree it is typed in, and `--all` those of all the project's worktrees. One worktree is the default because agents tidy up after themselves, and what they delete of others costs those a build from nothing. It says how many copies are left. A copy that is in use stays in both cases, also while its run still waits for a slot. Like the tidying above, it takes the copy's lock first, and it looks at whose copy it is only then, because a copy can go to another worktree. Git objects and sent files go with the last copy.

**Before a run**, space is reserved for it: half as much again as earlier runs of the project added, or a fifth of `max_run_size` for a project's first run. The reservation counts for other runs until it is used up. If it doesn't fit next to `min_free`, idle copies are deleted. If that isn't enough, the run waits for the others that have reserved space. If there are none, it starts with what there is, because the reservation is only a guess. Runs that came later wait behind it, even if they would fit. It is refused only when less than `min_free` is free.

**During a run**, it is stopped if it has added more than `max_run_size`, or if the disk falls below a fifth of `min_free`. A copy that was there before is measured right before the command starts, so what the snapshot itself adds or deletes doesn't count. For 100,000 files that takes about 0.2 seconds. If part of it can't be looked into even then, such as a directory of another user, files from there that turn up later don't count if they are older than the run. Measuring goes on beside the command and pauses for twenty times as long as it took. ext4 has no cheap way to make this limit exact, so a command that writes very fast can exceed it for some seconds. What a command writes into a directory and makes unreadable before the next measurement isn't seen until the run ends, since entrepot doesn't open directories while commands use them. The limit on free space still holds then. If it ends before that is noticed, its result counts. Failing it then would free nothing, and what it left is cleaned up like everything else.

**Directories of other tools** can be named under `[shared]` with a limit. entrepot measures them once a day, and when their settings change. When one is over its limit, entrepot runs the command given for it, such as `mise prune --yes`, and says so before the next run if that didn't help. It never deletes anything inside them itself. After deleting copies it runs `mise prune --configs`, since mise keeps a note of each configuration that it was told to trust.

**What entrepot doesn't know** still fills the disk. So it notes after runs how much is used beyond its own files, which needs no search. It does that only when no other run is going on, since nobody can say how much of the growth is that run's. If that has been growing and the disk would be full within two days, it says so before the next run, with the speed. Since runs have no daemon, it notices only on machines where it is used.

## Safety

entrepot is for your own code on your own machines. It doesn't isolate commands from each other or from the worker account, so **don't run other people's code with it**. Use an account on the worker that has no special rights and holds nothing valuable. It does guard against accidents: a copy that a command has replaced by something else, such as a link, is thrown away instead of being written through.

The worker never connects back, and gets no credentials unless one is named with `--env` or `--include`.

## Limits

- A worker runs the same system on the same kind of processor as the machine that asks, or macOS on Apple silicon. It needs Git.
- `stdin` is empty, and there is no terminal.
- The worktree has another path there. Tools that print absolute paths show that one.
- Files that commands create aren't brought back.
- A worktree with names that the worker's disk can't tell apart or can't store doesn't run there.
- Toolchains aren't compared. If the machines have different versions of Rust and the project doesn't pin one, results can differ.
- A submodule's files are there, but not its own Git repository.
- Empty directories that Git doesn't know about aren't sent.

## Health checks

`entrepot health` is separate from all of the above: a service that checks its machine once a minute, and a hub on Cloudflare that sends the mails and shows a page. [health.md](health.md) says how to use it. A run never starts it, asks it or waits for it.

- **It is a system service, not one of the account that it watches.** When memory runs out, the kernel may kill everything in an account while the machine itself goes on. A service in that account dies with it, and a sign of life from the machine says that all is well. So the service has an account of its own, and one of its checks is whether the services of another account still run.
- **It is the last to be killed,** and its memory is never moved to the disk. It sends from its own process.
- **A killed program is a failure even if memory is free again,** which it is right afterwards. Only the kernel's log tells a machine without memory from a service that reached a limit of its own. The kernel's counter mixes them. Reading that log is the only special right that the service has. A kill counts for ten minutes, and until a report about it was accepted.
- **The machine compares, and the hub decides about mails.** Another limit or check needs no change in the hub. The hub needs to know only names and keys.
- **What often passes by itself has to last.** A job that a timer starts counts as failed until its next run, so one bad run would look like half an hour of trouble. The machine says in the report how many minutes a check should wait, and the hub counts them, because it remembers them when the service on the machine restarts. A short time in which all is fine doesn't start the count again, or a job that fails each time would never be mailed: up to a third of the wait, and at least five minutes. On Linux, a failed job also keeps counting as failed while it runs again, however long that takes. systemd only says so about a `oneshot` service. Other types, launchd and Windows don't tell such a job from a service that is back, and the list is lost when the service restarts. Then the third of the wait has to do. The page shows the failure from the start, but what ended before the wait was over isn't listed later.
- **What can't be checked is a warning,** and a check that vanishes while it fails is called "no longer checked", not "fine".
- **Bootstrap package counts come from a local file.** Loading a project can run code, so a separate account scans it hourly. The service reads only counts or a fixed status, waits at most two seconds for one outstanding read and warns on lost coverage. Available upgrades alone send no extra mail.
- **OS updates are a warning.** When asked, the service reads the local update list once an hour and repeats the result in each report. It retries after five minutes if the check failed. Other checks go first so a slow update tool gets only what remains of the 30 seconds. Only the count or a short error goes to the hub, since the output can include private repository addresses.
- **Silence is noticed by the hub.** If the hub itself was down, it counts from its return, or it would call every machine silent.
- **Nothing is marked as mailed before the mail is out.** The hub works out the news from what was mailed and what is the case now. If a mail fails, the next one, a minute later, has the state by then, and also what is over by then. If nobody says for 10 seconds whether a mail went out, the hub waits up to 5 minutes for the answer before it sends another. A mail can come twice if the hub is stopped at the wrong moment.
- **Reports are signed, not only sent with a password.** The hub knows only public keys, so its settings hold no secrets, and a report can't be changed or sent again. Whoever takes over a machine can lie about that machine and nothing else. The type of key, P-256, is one that TPMs and Apple's Secure Enclave have too.
- **Machines at one place are silent for one reason.** When one of them is silent and none of the others has reported for two minutes, its mail waits until all are silent or one reports. So a home without a network leads to one mail, not to one for each machine, and a single silent machine isn't held up by others that still report. Their return waits in the same way, for at most 10 minutes. Silence that is shared by every machine may be Cloudflare's own problem, and the mail says so.
- **The page never takes the lack of news for good news.** It goes by the machines in the settings, not by those that report, so one that never reported shows. It shows what the newest report says, also what isn't sure enough for a mail. A copy of the page that stays open says how old it is.
- **Two locks on the page.** Cloudflare Access asks for the login, and the hub compares which application let the request in. Two paths have to be public in Access, and a mistake there must not make the page public.
- **Numbers are for the page and the fleet command.** CPU use, load averages (on Unix), memory, disks and optional read-only worker job counts are sent as numbers, but what is wrong is decided by the machine, as before. The hub keeps one byte each per minute of CPU and memory use for a day per machine in its existing state. It uses arrival time so clock differences between machines cannot shift the charts. A missing sample has its own value.
- **On macOS it is a daemon,** with an account of its own, because an agent runs only while somebody is signed in. macOS lets no such account read which programs were killed, so there only the lack of memory itself counts.
- **On Windows it is a service with a virtual account,** which Windows makes for one service, without a password. The program talks to Windows's service manager itself, because Windows ends a service that doesn't. `health run` finds out by itself whether Windows started it, so the same command also works in a terminal. A service has no output, so messages go to the event log.
- **The fleet command reads the same state as the page.** Both require the same Access audience. Reading the API never wakes the alarm, sends a report or changes the hub. Saved JSON preserves missing samples and report ages at capture.
- **Optional Guichet fleet push.** When the secret `GUICHET_FLEET` is set on the hub, each one-minute look pushes a bounded format-1 fleet snapshot (machines, checks, 15-minute 24h series, 7-day disk samples, active needs and recent resolved problems) to Guichet's `POST /integrations/v1/fleet` endpoint using a write-only provider token. Push errors are logged and never delay or interrupt email alerting.
- **Only `health` and `fleet` exist on Windows.** The rest needs Unix. Those commands aren't in the program there, and their crates are empty.
- **A deploy from `main` brings code and no settings.** The repository is public, and the settings name machines and addresses. So the workflow tells Cloudflare to keep each of them, by name, and fails if one is missing. Its token can edit this Worker and nothing else. Of what wrangler says, it shows only the version or the number of an error, since the rest can contain settings.
- **Each report names its format,** because machines and hub aren't updated together. The hub tells "can't be read" from "silent".

## Not in stage 1

Choosing between machines by how busy they are, except for `--needs`, bringing files back, picking up a run after a disconnect, falling back to running locally, and isolation for code that isn't trusted.
