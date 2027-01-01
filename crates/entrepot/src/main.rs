//! Run commands on another machine as if they ran here.

#[cfg(unix)]
use entrepot_client::config::System;
#[cfg(unix)]
use entrepot_client::{
    FAILED, HoldOptions, RunOptions, config, failure_code, say, set_not_started,
};
use jdx_err::{PanicHook, Renderer, Report, Result};
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
#[cfg(unix)]
use std::time::Duration;
use usage_rs::{Args, Cli, Error, Subcommands};

/// Run commands on another machine as if they ran here
#[derive(Debug, Cli)]
#[usage(bin = "entrepot", version = env!("CARGO_PKG_VERSION"), completion)]
struct Entrepot {
    #[usage(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommands)]
enum Commands {
    #[cfg(unix)]
    Run(Run),
    #[cfg(unix)]
    Hold(Hold),
    #[cfg(unix)]
    Clean(Clean),
    Fleet(Fleet),
    Health(Health),
    /// Generate shell completions
    Completion(usage_rs::completion::Completion),
    /// Generate a usage spec for the CLI
    #[usage(hide)]
    Usage(Usage),
    #[cfg(unix)]
    #[usage(hide)]
    Worker(Worker),
    #[cfg(unix)]
    #[usage(hide)]
    Launch(Launch),
}

/// Run a command on the worker against a snapshot of this worktree
///
/// The snapshot holds the files as they are now, including changes that aren't
/// committed. Files that Git ignores are not sent, and entrepot names them.
///
/// The command's output and exit code are passed through. Exit code 125 and a
/// message starting with `entrepot: error:` mean that entrepot failed and the
/// command has no result.
///
/// If the project needs a newer mise than the worker has, entrepot fetches one
/// for its own runs. If that fails, the command isn't started.
///
/// Examples:
///
///     entrepot run -- cargo test
///     entrepot run -- cargo clippy --all-targets -- -D warnings
///     entrepot run --env DATABASE_URL -- cargo test db
///     entrepot run --include ui/dist -- cargo build
///     entrepot run --needs macos -- cargo test
#[cfg(unix)]
#[derive(Debug, Args)]
#[usage(verbatim_doc_comment)]
struct Run {
    /// Command and arguments to run (after --)
    #[usage(double_dash = "required", required)]
    command: Vec<OsString>,

    /// Worker to run on, as named in the configuration or for `ssh`
    #[usage(short, long, env = "ENTREPOT_WORKER")]
    worker: Option<String>,

    /// Run on a worker with this system: `linux` or `macos`
    ///
    /// The configuration says which system a worker runs. With several, a
    /// worktree stays on the one that it used before, because its build output
    /// is there. A new one goes where the fewest commands are running or waiting.
    #[usage(long, value_name = "SYSTEM")]
    needs: Option<System>,

    /// Also send this environment variable; its value is the one set here
    /// unless `=VALUE` follows
    #[usage(short, long, value_name = "NAME[=VALUE]")]
    env: Vec<String>,

    /// Also send this file or directory although Git ignores it
    #[usage(short, long, value_name = "PATH")]
    include: Vec<PathBuf>,

    /// Start from an empty copy, without earlier build output
    #[usage(long)]
    fresh: bool,

    /// Give up if the command can't start within this many seconds
    ///
    /// Counts while the run waits for another one or for a slot. Giving up is a
    /// failure of entrepot, and the command is not started.
    #[usage(long, value_name = "SECONDS")]
    max_wait: Option<u64>,

    /// Exit code for a failure of entrepot after which the command certainly
    /// didn't start, instead of 125
    ///
    /// A program that calls entrepot can then run the command in another way.
    /// 125 still means that it may have started. Use a code that the command
    /// itself doesn't end with.
    #[usage(long, value_name = "CODE")]
    not_started: Option<u8>,

    /// Print only errors besides the command's output
    #[usage(short, long, conflicts("--verbose"))]
    quiet: bool,

    /// Print where the time goes
    #[usage(short, long)]
    verbose: bool,
}

/// Run a command here while it holds a slot of the worker
///
/// For work that uses the worker in another way, such as over `ssh`. It waits
/// for its turn like `entrepot run`, and counts as one of the commands there.
/// Don't use `entrepot run` with the same worker inside it: that one can wait
/// for the slot that this one holds.
///
/// Examples:
///
///     entrepot hold --worker elm -- ssh elm ./measure.sh
///     entrepot hold --worker elm --first -- ./check-release.sh
#[cfg(unix)]
#[derive(Debug, Args)]
#[usage(verbatim_doc_comment)]
struct Hold {
    /// Command and arguments to run (after --)
    #[usage(double_dash = "required", required)]
    command: Vec<OsString>,

    /// Worker whose slot to hold, as named in the configuration or for `ssh`
    #[usage(short, long, env = "ENTREPOT_WORKER")]
    worker: Option<String>,

    /// Go before everything that is waiting, except others with this flag
    #[usage(long)]
    first: bool,

    /// Give up if the command can't start within this many seconds
    #[usage(long, value_name = "SECONDS")]
    max_wait: Option<u64>,

    /// Exit code for a failure of entrepot, after which the command didn't
    /// start, instead of 125
    #[usage(long, value_name = "CODE")]
    not_started: Option<u8>,
}

/// Delete this worktree's copy on the worker
///
/// This worktree's build output goes with it. Copies of the project's other
/// worktrees stay, unless `--all` is given, and the next run here may take over
/// one that is idle. For a run with an empty copy, use `entrepot run --fresh`.
///
/// A copy that is in use is never deleted. The output says when one was kept.
///
/// Copies are deleted by themselves when they haven't been used for a while or
/// take too much space, so this is rarely needed.
#[cfg(unix)]
#[derive(Debug, Args)]
#[usage(verbatim_doc_comment)]
struct Clean {
    /// Delete the copies of all the project's worktrees. Others may still need
    /// theirs: their next build starts from nothing
    #[usage(long)]
    all: bool,

    /// Worker to clean, as named in the configuration or for `ssh`
    #[usage(short, long, env = "ENTREPOT_WORKER")]
    worker: Option<String>,
}

/// Show machine health, CPU, memory and disk history from the fleet hub
#[derive(Debug, Args)]
struct Fleet {
    /// Display a saved JSON report without connecting to the hub
    #[usage(long, conflicts("--watch"))]
    file: Option<PathBuf>,
    /// Show only this machine
    #[usage(long)]
    machine: Option<String>,
    /// Print the versioned JSON response, one line per refresh
    #[usage(long)]
    json: bool,
    /// Refresh every minute
    #[usage(long)]
    watch: bool,
}

/// Check this machine and report when something is wrong
///
/// Needs a receiver on your own Cloudflare account, which sends the mails. See
/// `docs/health.md` in entrepot's repository.
#[derive(Debug, Args)]
#[usage(verbatim_doc_comment)]
struct Health {
    #[usage(subcommand)]
    command: HealthCommands,
}

#[derive(Debug, Subcommands)]
enum HealthCommands {
    Check(HealthCheck),
    Run(HealthRun),
    NewKey(HealthNewKey),
}

/// Check once and print the outcome, without reporting it
///
/// Exits with 1 unless everything is fine.
#[derive(Debug, Args)]
#[usage(verbatim_doc_comment)]
struct HealthCheck {
    /// What to check
    #[cfg_attr(
        unix,
        usage(long, value_name = "FILE", default = "/etc/entrepot/health.toml")
    )]
    #[cfg_attr(
        windows,
        usage(
            long,
            value_name = "FILE",
            default = r"C:\ProgramData\entrepot\health.toml"
        )
    )]
    config: PathBuf,
}

/// Check and report every minute until stopped, as a service
#[derive(Debug, Args)]
struct HealthRun {
    /// What to check, and where to report
    #[cfg_attr(
        unix,
        usage(long, value_name = "FILE", default = "/etc/entrepot/health.toml")
    )]
    #[cfg_attr(
        windows,
        usage(
            long,
            value_name = "FILE",
            default = r"C:\ProgramData\entrepot\health.toml"
        )
    )]
    config: PathBuf,
}

/// Make a key for this machine's reports
///
/// Prints the secret half, to be stored, and on stderr the public half, for the
/// receiver's settings.
#[derive(Debug, Args)]
#[usage(verbatim_doc_comment)]
struct HealthNewKey {}

#[derive(Debug, Args)]
struct Usage {}

/// Serve a connection on the worker; started by `entrepot run`
#[cfg(unix)]
#[derive(Debug, Args)]
struct Worker {
    /// entrepot's directory on this machine
    #[usage(long)]
    root: PathBuf,
}

/// Start a command on the worker, after tools were set up for it
#[cfg(unix)]
#[derive(Debug, Args)]
struct Launch {
    /// File to delete just before the command starts
    #[usage(long)]
    waiting: Option<PathBuf>,
    #[usage(double_dash = "required", required)]
    command: Vec<OsString>,
}

#[cfg(windows)]
const FAILED: i32 = 125;

#[cfg(windows)]
fn failure_code() -> i32 {
    FAILED
}

#[cfg(windows)]
fn say(line: &str) {
    eprintln!("{line}");
}

fn main() -> ExitCode {
    PanicHook::new()
        .app("entrepot", env!("CARGO_PKG_VERSION"))
        .issues_url("https://github.com/jdx/entrepot/issues")
        .install();

    let renderer = Renderer::new().redactor(|text| format!("entrepot: {text}"));
    let result = match parse() {
        Ok(args) => match dispatch(args.command) {
            Ok(0) => Ok(()),
            Ok(code) => Err(Report::exit(code)),
            Err(err) => {
                say(&renderer.render(&err));
                Err(Report::exit(failure_code()))
            }
        },
        Err(message) => {
            let err = Report::msg(message.trim_start_matches("error: ").trim_end());
            say(&renderer.render(&err));
            Err(Report::exit(FAILED))
        }
    };
    renderer.handle_exit(result)
}

/// A mistake in the arguments of `run` or `hold` must not look like the command's own
/// failure, so it doesn't get the usual exit code 2.
fn parse() -> Result<Entrepot, String> {
    let args: Vec<_> = std::env::args_os().collect();
    let args: Vec<_> = args.iter().map(OsString::as_os_str).collect();
    if args
        .get(1)
        .is_some_and(|arg| *arg == "run" || *arg == "hold")
    {
        match Entrepot::try_parse_from(&args) {
            // The parser answers these below.
            Err(Error::Help { .. } | Error::HelpAll { .. } | Error::Version { .. }) => {}
            Err(error) => {
                return Err(usage_rs::render_failure_plain(
                    Entrepot::spec(),
                    &args[1..],
                    &error,
                ));
            }
            Ok(parsed) => return Ok(parsed),
        }
    }
    Ok(Entrepot::parse())
}

fn dispatch(command: Commands) -> Result<i32> {
    match command {
        #[cfg(unix)]
        Commands::Run(run) => {
            // First, because reading the configuration can fail.
            if let Some(code) = run.not_started {
                set_not_started(code)?;
            }
            let worker = run.worker.as_deref();
            let options = RunOptions {
                command: run.command,
                env: run.env,
                include: run.include,
                fresh: run.fresh,
                quiet: run.quiet,
                verbose: run.verbose,
                max_wait: run.max_wait.map(Duration::from_secs),
            };
            match run.needs {
                Some(system) => {
                    let workers = config::workers(worker, system)?;
                    entrepot_client::run_on_any(workers, system, &options)
                }
                None => entrepot_client::run(&config::worker(worker)?, &options),
            }
        }
        #[cfg(unix)]
        Commands::Hold(hold) => {
            if let Some(code) = hold.not_started {
                set_not_started(code)?;
            }
            entrepot_client::hold(
                &config::worker(hold.worker.as_deref())?,
                &HoldOptions {
                    command: hold.command,
                    first: hold.first,
                    max_wait: hold.max_wait.map(Duration::from_secs),
                },
            )
        }
        #[cfg(unix)]
        Commands::Clean(clean) => {
            entrepot_client::clean(&config::worker(clean.worker.as_deref())?, clean.all)?;
            Ok(0)
        }
        Commands::Fleet(fleet) => {
            entrepot_health::fleet::show(
                fleet.machine.as_deref(),
                fleet.json,
                fleet.watch,
                fleet.file.as_deref(),
            )?;
            Ok(0)
        }
        Commands::Health(health) => match health.command {
            HealthCommands::Check(check) => Ok(i32::from(!entrepot_health::check(&check.config)?)),
            HealthCommands::Run(run) => {
                entrepot_health::run(&run.config)?;
                Ok(0)
            }
            HealthCommands::NewKey(_) => {
                entrepot_health::new_key(&mut io::stdout(), &mut io::stderr())?;
                Ok(0)
            }
        },
        Commands::Completion(completion) => {
            completion.run_split("entrepot", &mut io::stdout(), &mut io::stderr())?;
            Ok(0)
        }
        Commands::Usage(_) => {
            print!(
                "// @generated from usage-rs metadata\n{}",
                Entrepot::to_kdl()
            );
            Ok(0)
        }
        #[cfg(unix)]
        Commands::Worker(worker) => {
            entrepot_worker::serve(&worker.root)?;
            Ok(0)
        }
        #[cfg(unix)]
        Commands::Launch(launch) => {
            let waiting = launch.waiting.as_deref();
            Ok(entrepot_worker::launch(waiting, &launch.command))
        }
    }
}
