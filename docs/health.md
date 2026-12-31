# Health checks

`entrepot health` checks a machine once a minute and reports the outcome to a small program on your own Cloudflare account, the hub. The hub mails you when a check fails, and when a machine stops reporting.

It only works on Linux so far, and there is no page to look at yet. `entrepot run` neither needs nor notices any of it.

## Set up the hub

You need a domain on Cloudflare that [may send mail](https://developers.cloudflare.com/email-service/), and your own address confirmed there as a destination.

In a checkout of entrepot, copy `hub/wrangler.example.jsonc` to `hub/wrangler.jsonc`, change what is marked, and run `mise run hub:deploy`. Do that again to add or remove a machine. The file contains no secrets.

`https://<your address>/health` answers `works` while the hub looks at the machines every minute and its last mail went out. Let something outside Cloudflare ask it now and then. Its first look comes a minute after the first report or the first time that something asks, and until then it says `doesn't work`. It speaks only for the hub, so it can say `works` before any machine has reported.

## Set up a machine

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
hint = "To clean up: tidy" # added to the mail

[service.builds]
unit = "user@1000.service" # everything that runs in that account
hint = "Start it with systemctl"

[failed_services]
ignore = ["flaky.service"]
```

Leave out what you don't want. A check that can't be carried out is a warning. All of them together get 30 seconds, and there can be up to 100.

## When you get a mail

| | |
| --- | --- |
| A machine is silent | After 5 minutes |
| A check fails, or needs a look | After two reports in a row. If the kernel killed a program: at once |
| A warning becomes a failure | Once more |
| It is over | After it was fine for 5 minutes |
| It comes back within an hour | Not again, unless it stays for an hour or is worse |
| It is still open | Each morning at 9. Warnings only on Mondays |

For 5 minutes after a machine started, only silence and killed programs count. The hub sends at most one mail a minute, with everything that is new, and stops after ten in a day about one machine until the next day.

## What is sent

The machine's name, how long it has been up, entrepot's version, and for each check its name, its state and one line of text. The text can contain the names of services, the path where a disk is mounted, and your hints. If a check can't be carried out, it says why, in the words of `systemctl`. It never contains commands, logs or environment variables.

The machine only sends. It does nothing with the answer except write a refusal to its log, so the hub can't start anything on it. Each report is signed with the machine's key, which is good for nothing else. Whoever takes over a machine can report wrong things about that machine and put text into its mails.
