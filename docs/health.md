# Health checks

`entrepot health` checks a machine once a minute and reports the outcome to a small program on your own Cloudflare account, the hub. The hub mails you when a check fails, and when a machine stops reporting. It also has a page that shows all machines.

It works on Linux, on Macs with Apple silicon and on Windows with an x64 processor. Windows also supports `entrepot fleet`. `entrepot run` neither needs nor notices any of it.

## Set up the hub

You need a domain on Cloudflare that [may send mail](https://developers.cloudflare.com/email-service/), and your own address confirmed there as a destination.

In a checkout of entrepot, copy `hub/wrangler.example.jsonc` to `hub/wrangler.jsonc`, change what is marked, and run `mise run hub:deploy`. To add or remove a machine, edit the same local file and run the task again. The file contains no secrets.

Use a clean checkout on the branch you want to deploy. The task runs `git pull --ff-only` against its configured upstream, reloads mise, installs the locked dependencies, runs the tests, type checks and dry run, then deploys with your local `hub/wrangler.jsonc`. A failed pull or check stops the deployment. Local commits and uncommitted edits can still be included.

In `jdx/entrepot`, `.github/workflows/deploy-hub.yml` deploys hub changes from `main`. It keeps the settings listed in `hub/wrangler.deploy.jsonc` and the address from the last manual deploy. Change settings from a clean worktree tracking `main`, since a manual deploy also uploads the code in that worktree.

When the hub needs a new setting, follow these steps in order.

1. Merge the change that lists the setting in both `hub/wrangler.example.jsonc` and `hub/wrangler.deploy.jsonc`.
2. Wait for the `deploy-hub` run for that merge (or a newer run on `main` that includes it) to fail because the setting is missing. This leaves the hub unchanged. An older deploy still in progress could otherwise remove the new setting.
3. Add the setting to your local `hub/wrangler.jsonc` and run `mise run hub:deploy` to apply it.

`https://<your address>/health` answers `works` while the hub looks at the machines every minute and its last mail went out. Let something outside Cloudflare ask it now and then. Its first look comes a minute after the first report or the first time that something asks, and until then it says `doesn't work`. It speaks only for the hub, so it can say `works` before any machine has reported.

## Set up the page

`https://<your address>/` shows every machine: what is wrong, how old its report is, how busy it is and how full its disks are. It is for you alone, so [Cloudflare Access](https://developers.cloudflare.com/cloudflare-one/access-controls/) asks for a login before the hub is reached. Reports have to get through without one.

1. In Cloudflare One, add a self-hosted application for the whole address, with a policy that lets only you in.
2. In that application, under Destinations, make the paths `/report` and `/health` public. Reports are protected by their signatures, and `/health` says only whether the hub works.
3. Copy the application's AUD tag to `ACCESS_AUD` in `hub/wrangler.jsonc`, and deploy.

Do the first two before the first deploy if you can: until the paths are public, no report gets through, and the hub calls every machine silent. The hub checks the login itself as well. Without Access, or with another application's tag, nobody gets the page, but reports and mails go on.

The activity charts compare the last 24 hours across machines. Each shows CPU use as bars and memory use as a line over them, with the current CPU use, memory use and, on Unix, 1-minute load average at the right. There is also a Jobs tab (active + queued worker jobs) when any machine reports `[worker]` counts. At 100% CPU all threads are busy. On a machine with 16 threads, 25% means about four busy threads on average. This measures time in use, so it cannot tell you how much work is waiting.

Each bar averages 15 minutes. Hover or tap a bar for its start time, average and sample count. The daily average gives each minute with a reading equal weight; “seen” shows how much of the day that covers and “peak” shows the highest 15-minute bar for CPU and memory, or the highest minute sample for Jobs. An empty interval leaves a gap, while an idle machine leaves a thin line. The current reading becomes stale after two minutes. Each disk bar gains a 7-day used-space sparkline once at least two 6-hour samples exist. Expand a machine's check summary to inspect every check's full message. History starts as reports arrive after the hub upgrade.

The page says that all is fine only if every machine in the settings reported within the last two minutes, nothing in those reports is wrong, and the hub's own mails go out. It gets itself again every minute. If that fails, it says from when it is. Times render in the hub's `TIME_ZONE` with its abbreviation, and adjust to your browser's local timezone when JavaScript runs.

## Push fleet status to Guichet

The hub can push its fleet snapshot to a Guichet instance on every one-minute look, so the machines appear in Guichet's **Fleet** view and dashboard without exposing machine details to Guichet's CLI token.

1. In Guichet's `INTEGRATIONS` secret, add a provider with the `fleet` capability and a fresh random token's lowercase SHA-256 hex digest:

   ```json
   [{"name":"entrepot","capabilities":["fleet"],"sha256":"<64 hex digits>"}]
   ```

2. Set the optional Worker secret `GUICHET_FLEET` on `entrepot-hub` with the Guichet origin, provider name (optional, defaults to `entrepot`), write-only token, and optional `hub_url` link back to the hub page:

   ```sh
   (cd hub && aube exec wrangler secret put GUICHET_FLEET --name entrepot-hub)
   # {"url":"https://guichet.example.com","provider":"entrepot","token":"<token>","hub_url":"https://fleet.example.com"}
   ```

Because `GUICHET_FLEET` is a Worker secret rather than a var, `deploy-hub` preserves it automatically. Push errors are logged and never block or delay health emails.

## Set up a Linux machine

1. Put the program at `/usr/local/bin/entrepot`. The service runs with a high priority to survive, so no other account should be able to change it.
2. Make an account for the service: `sudo useradd --system --no-create-home --shell /usr/sbin/nologin entrepot-health`
3. Make a key and store it encrypted. This prints the public half, for `MACHINES` in the hub's settings:

   ```sh
   sudo sh -c 'mkdir -p /etc/entrepot && entrepot health new-key |
     systemd-creds encrypt --name=entrepot-health-key - /etc/entrepot/health-key.cred'
   ```

   systemd uses the machine's TPM if it has one.
4. Write `/etc/entrepot/health.toml`, and try it with `sudo entrepot health check`.
5. Copy [entrepot-health.service](entrepot-health.service) to `/etc/systemd/system` and run `sudo systemctl enable --now entrepot-health`.

Once the hub has the key, you get a mail that the machine reports for the first time, with anything that isn't fine. Look at that: the service has fewer rights than `sudo`, so a check can work in step 4 and fail in the service. If you don't, `journalctl -u entrepot-health` says why the hub refuses the reports.

## Set up a Mac

The service is a daemon, so it runs from the start of the Mac, whether or not anybody has signed in. If the disk is encrypted with FileVault, that is only after somebody unlocked it.

1. Put the program at `/usr/local/bin/entrepot`, owned by `root`.
2. Make an account for the service, with a free number from 450 to 499:

   ```sh
   sudo sysadminctl -addUser _entrepot-health -roleAccount -UID 460
   ```
3. Make a key that only this account can read. This prints the public half, for `MACHINES` in the hub's settings:

   ```sh
   sudo sh -c 'install -d -m 755 /etc/entrepot && umask 077 &&
     entrepot health new-key > /etc/entrepot/health-key &&
     chown _entrepot-health /etc/entrepot/health-key'
   ```
4. Write `/etc/entrepot/health.toml` with `key = "/etc/entrepot/health-key"`, and try it with `sudo entrepot health check`.
5. Make the file for the service's log. Without it launchd doesn't start the service, and only `launchctl print` says so, with `EX_CONFIG`:

   ```sh
   sudo install -o _entrepot-health -m 644 /dev/null /var/log/entrepot-health.log
   ```
6. Copy [entrepot-health.plist](entrepot-health.plist) to `/Library/LaunchDaemons/dev.jdx.entrepot-health.plist`, owned by `root`, and run `sudo launchctl bootstrap system /Library/LaunchDaemons/dev.jdx.entrepot-health.plist`.

The log says why the hub refuses reports.

## Set up a Windows machine

The service runs from the start of Windows, whether or not anybody has signed in. Do all of this in Windows PowerShell as an administrator.

1. Put the program at `C:\Program Files\entrepot\entrepot.exe`, where only administrators can change it.
2. Make the service, with an account that Windows makes for it alone. It has no password, nobody can sign in with it, and it gets no privileges that it doesn't need. Windows starts the service again if it fails.

   ```powershell
   New-Service entrepot-health '"C:\Program Files\entrepot\entrepot.exe" health run'
   sc.exe config entrepot-health obj= "NT SERVICE\entrepot-health"
   sc.exe privs entrepot-health SeChangeNotifyPrivilege
   sc.exe failure entrepot-health reset= 86400 actions= restart/5000/restart/60000
   sc.exe failureflag entrepot-health 1
   New-EventLog -LogName Application -Source entrepot-health
   ```
3. Make a directory that only administrators and the service can read, and then a key in it. The last line prints the public half, for `MACHINES` in the hub's settings:

   ```powershell
   cd (New-Item -ItemType Directory C:\ProgramData\entrepot)
   icacls . /inheritance:r /grant '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' 'NT SERVICE\entrepot-health:(OI)(CI)RX'
   Start-Process 'C:\Program Files\entrepot\entrepot.exe' 'health new-key' -NoNewWindow -Wait -RedirectStandardOutput health-key -RedirectStandardError health-key.pub
   Get-Content health-key.pub
   ```

   Don't use `>` for the key: Windows PowerShell writes it in an encoding that entrepot doesn't read.
4. Write `C:\ProgramData\entrepot\health.toml` with `key = 'C:\ProgramData\entrepot\health-key'`, and try it with `& 'C:\Program Files\entrepot\entrepot.exe' health check`.
5. Run `Start-Service entrepot-health`.

Its messages are in the event log, such as why the hub refuses reports: `Get-WinEvent -FilterHashtable @{LogName='Application'; ProviderName='entrepot-health'}`

## What to check

```toml
send_to = "https://report.example.com"
machine = "oak"

# Also fails when the kernel killed a program because the machine had no memory
# left. If only a service reached a limit of its own, the limit did its work.
[memory]
warn_below = "8GiB"

[disk."/"]              # where a disk is mounted; any other path is a warning
warn_at = 85            # percent, as `df` counts; these are the defaults
fail_at = 92
read_only = false       # on Linux, a read-only filesystem fails unless true
hint = "To clean up: tidy" # added to the mail

[service.builds]
unit = "user@1000.service" # everything that runs in that account
hint = "Start it with systemctl"

[failed_services]
ignore = ["flaky.service"]

# Optional (Unix only): read running and queued entrepot worker tickets
# strictly read-only. `dir` and `dir/queue` are created mode 0700 and tickets
# under umask 077. Run the worker once (or `mkdir -p -m 700 <dir>/queue` as
# the worker account), grant the health account traverse (`x`) on ancestor
# directories including `dir`, and grant read+execute on `dir/queue` plus both
# existing and future tickets (on Linux, `setfacl -R -m u:entrepot-health:rX`
# and `setfacl -d -m u:entrepot-health:rX` on `<dir>/queue`; see "On a Mac"
# below for macOS). An existing `dir` without `queue/` reports zero jobs; a
# missing `dir` or unreadable ticket omits the job count instead of reporting
# zero.
[worker]
dir = "/home/worker/.cache/entrepot"
max_jobs = 4 # optional; set to match the worker's configured limit, or omit
```

On a Mac:

- `unit` is the label of a daemon, as `sudo launchctl list` shows it. Services of an account that has to sign in can't be checked.
- `[failed_services]` means daemons whose last run failed, without Apple's own.
- The disk with your files is `/System/Volumes/Data`, not `/`.
- `[memory]` also fails while macOS itself calls the lack of memory critical. It can't tell which programs were killed.
- `[worker]` uses macOS ACLs (`chmod +a`) for `_entrepot-health` instead of `setfacl`: grant `search` on ancestor directories and `dir` (`chmod +a "_entrepot-health allow search" ...`), grant `list,search,read,file_inherit` on `<dir>/queue`, and grant `read` on any existing ticket files in `<dir>/queue`.

On Windows:

- `unit` is the name of a service, as `Get-Service` shows it in its column `Name`. A service that is paused or still starting doesn't count as running.
- `[failed_services]` means services that don't run and whose last run ended with an error, without Windows's own.
- A disk is written as `[disk.'C:\']`, with single quotes, or as the directory where it is mounted.
- `[memory]` also fails while Windows itself says that memory is low. What is available is what programs can still get: Windows promises them memory before they use it, so this can be less than the Task Manager shows as available. Windows doesn't kill programs when memory runs out. They fail themselves, and nothing reports which.

Leave out what you don't want. A check that can't be carried out is a warning. All of them together get 30 seconds, and there can be up to 100.

## Bootstrap packages

To show how many installed packages from mise bootstrap have updates, add

```toml
[bootstrap_packages]
summary = "/var/cache/example/packages.json"
```

Have a separate hourly job run `mise bootstrap packages outdated --json` in the intended environments. Count package states across managers and count unavailable managers as skipped. Write only this summary, replacing a regular file atomically in a trusted local directory readable by the service.

```json
{"status":"counts","current":12,"outdated":2,"held":1,"unknown":0,"error":0,"skipped":0}
```

Use `{"status":"failed"}` on failure or `{"status":"unsupported"}` if the command is unavailable. Keep the file under 1 KiB. Its modification time dates the scan. The service warns after three hours, on missing or invalid results, on incomplete coverage and when no packages were reported. Outdated and held counts are informational. A fresh scan can still use an old local index.

## OS updates

Add an empty `[updates]` section to `health.toml` and restart the service to get a warning on the page and by mail. Try it once with `entrepot health check`.

- On Linux this counts packages that APT would upgrade, including upgrades that need new dependencies. It skips packages held back. Leave this check out on systems without APT.
- On macOS it counts macOS updates listed by `softwareupdate`.
- Leave out `[updates]` on Windows. The service can't read the Windows Update list and reports a warning if you enable it.

The service reads the machine's local list once an hour. Leave automatic checks for updates on, since the list can be out of date. Entrepôt never refreshes it, installs updates or restarts the machine. If it can't read the list, it warns and tries again after five minutes.

## When you get a mail

| | |
| --- | --- |
| A machine is silent | After 5 minutes |
| A check fails, or needs a look | After two reports in a row. If the kernel killed a program: at once |
| Little memory is available | After 5 minutes |
| A service is in `[failed_services]` | After 45 minutes, so a job that runs every half hour gets another try. The page shows it at once. Use `[service]` for what always has to run. Fine for 15 minutes starts the count again, so a job that takes longer than that to fail should be `Type=oneshot` on Linux, and may never be mailed on a Mac or on Windows |
| A warning becomes a failure | Once more |
| It is over | After it was fine for 5 minutes |
| It comes back within an hour | Not again, unless it stays for an hour or is worse |
| It is still open | Each morning at 9. Warnings only on Mondays |

If all machines at one `place` go silent, you get one mail that no machine there answers, and one when they are back. The hub waits a few minutes for the last of them. The same goes for all machines together, which may mean that Cloudflare has a problem.

For 5 minutes after a machine started, only silence and killed programs count. The hub sends at most one mail a minute, with everything that is new, and stops after ten in a day about one machine until the next day.

## What is sent

The machine's name, how long it has been up, entrepot's version, and for each check its name, its state and one line of text. For the page it also sends whether it runs Linux, macOS or Windows, its number of threads, how busy they are, its 1- and 5-minute load averages on Unix, how much memory it has and how much is available, the size, free space and path of each disk that it checks, and (when `[worker]` is configured on Unix) how many entrepot jobs are running and queued. The text can contain the names of services, the path where a disk is mounted, and your hints. If a check can't be carried out, it says why, in the words of `systemctl`, `launchctl` or Windows. It never contains commands, logs or environment variables.

The machine only sends. It does nothing with the answer except write a refusal to its log, so the hub can't start anything on it. Each report is signed with the machine's key, which is good for nothing else.

Whoever takes over a machine has its key and can, until you take the key out of the hub's settings:

- say that this machine is fine when it isn't, or the opposite
- put text into this machine's part of the page and into up to ten mails a day to you. The text is short, never becomes a link, and can't change the rest of the page
- see from the answers whether the hub takes the reports

They can't report for another machine, see the page or anything else in the hub, send mail to anybody else, or start anything on any machine.

## Fleet in a terminal

`entrepot fleet` reads the hub over HTTPS. Put the hostname alone in
`~/.config/entrepot/fleet.toml` (or under `$XDG_CONFIG_HOME`).

```toml
host = "fleet.example.com"
```

Keep `/api/fleet` behind the same Access application as the page. Use an
Access application token in `ENTREPOT_FLEET_JWT` or set
`ENTREPOT_FLEET_CLIENT_ID` and `ENTREPOT_FLEET_CLIENT_SECRET` for a service
token the application's policy accepts. Scope these to the viewing command.
The keys that sign machine reports cannot read the dashboard. The command
does not follow redirects or send commands to a machine.

```sh
entrepot fleet
entrepot fleet --watch
entrepot fleet --machine oak --json > oak.json
entrepot fleet --file oak.json
```

Watch refreshes every minute and retries temporary network and server errors on the same interval. Authentication and configuration errors stop the command. JSON emits one report per line. Saved reports
contain machine names, paths and check details. Keep them private.

Each machine shows its last report, including its age. Late means at least
two minutes old, silent at least five. The last values can be stale. A
machine that has never reported has no readings. A successful command means
the report could be read. Check machine states separately.

CPU and used memory are shown in hourly bars for the last 24 hours. The
scale is 0 to 100 percent. A dot marks an hour without samples. The JSON
counts give the number of reporting minutes per hour. Memory history starts
with the first report after the hub upgrade. When `[worker]` job counts are
reported, a `JOBS` row also shows hourly active + queued job averages scaled
to slots or the 24-hour peak. Disk use shows six-hour samples
for the last seven days, scaled to each disk's observed peak. Current free
space comes from the latest report. All histories run oldest to newest.
