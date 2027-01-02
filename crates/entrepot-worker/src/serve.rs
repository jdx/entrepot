//! One request, from the first byte to the last process.

use crate::config::Config;
use crate::disk::Space;
use crate::growth::{self, Growth};
use crate::job::{self, Job, Outcome};
use crate::link::{DataReader, Incoming, Link, Stop, next};
use crate::mise::{self, Fetched, TooOld};
use crate::process;
use crate::queue::{Ticket, Turn};
use crate::store::{Copy, Lock, Origin, ProjectDir, Store};
use crate::{disk, housekeeping, queue};
use entrepot_core::protocol::{
    Cleaned, Exit, FromWorker, MAGIC, Project, Request, RunRequest, Started, ToWorker,
};
use entrepot_core::size::Size;
use entrepot_core::{Hash, Kind, Manifest};
use entrepot_snapshot::apply::{self, Source};
use entrepot_snapshot::{Applied, BadContent, BadName, CopyDir, Objects};
use jdx_err::{Context as _, Result, bail, ensure};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant, SystemTime};

/// How long processes that a command leaves behind may go on, unless the copy
/// is needed earlier. Build tools tidy their caches this way.
const LEFTOVERS: Duration = Duration::from_secs(600);

/// How long a run that ended may take to let go of the space it used.
const LETTING_GO: Duration = Duration::from_secs(3);

/// What to do about exit code 127.
const MISSING: &str = "exit code 127 means that a program was not found on the worker. If the project needs it, add it to the project's mise.toml, for example with `mise use <tool>`. A system package has to be added to the setup of the worker itself";

/// Serve one connection on stdin and stdout.
pub fn serve(root: &Path) -> Result<()> {
    // SAFETY: both are open and nothing else in this process uses them.
    let (input, mut output) = unsafe { (File::from_raw_fd(0), File::from_raw_fd(1)) };
    // The other side lists its worktrees once it has read this, so whatever
    // happened before now is older than the list.
    let began = SystemTime::now();
    output.write_all(MAGIC)?;
    process::adopt_orphans();
    // Keeps it in the program, where a build looks for it.
    std::hint::black_box(entrepot_core::BUILD);
    let (link, rx) = Link::start(input, output);
    let result = Server::new(root, &link, &rx, began).and_then(|server| server.serve());
    if let Err(error) = result {
        let _ = report(&link, &error);
    }
    Ok(())
}

/// Tell the other side why there is no result.
fn report(link: &Link, error: &jdx_err::Report) -> io::Result<()> {
    match error.downcast_ref::<Stop>() {
        Some(Stop::Gone) => Err(io::ErrorKind::BrokenPipe.into()),
        Some(Stop::Signal(signal)) => link.sender.send(&FromWorker::Exit(Exit::Signal(*signal))),
        None => link.sender.send(&FromWorker::Failed(explain(error))),
    }
}

fn explain(error: &jdx_err::Report) -> String {
    if is_disk_full(error) {
        format!("the worker's disk is full: {error:#}")
    } else {
        format!("{error:#}")
    }
}

fn is_disk_full(error: &jdx_err::Report) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::StorageFull)
    })
}

struct Server<'a> {
    link: &'a Arc<Link>,
    rx: &'a Receiver<Incoming>,
    store: Store,
    config: Config,
    /// Before the other side was told that this one is ready.
    began: SystemTime,
}

impl<'a> Server<'a> {
    fn new(
        root: &Path,
        link: &'a Arc<Link>,
        rx: &'a Receiver<Incoming>,
        began: SystemTime,
    ) -> Result<Self> {
        let store = Store::open(root)?;
        Ok(Self {
            config: Config::load(&store.root)?,
            store,
            link,
            rx,
            began,
        })
    }

    fn serve(&self) -> Result<()> {
        // Housekeeping keeps builds of entrepot that are in use.
        if let Ok(exe) = std::env::current_exe()
            && let Ok(file) = File::open(exe)
        {
            let _ = file.set_modified(SystemTime::now());
        }
        match next(self.link, self.rx)? {
            Incoming::Message(ToWorker::Request(Request::Run(request))) => self.run(*request),
            Incoming::Message(ToWorker::Request(Request::Clean { project, worktree })) => {
                self.clean(&project, worktree.as_deref())
            }
            Incoming::Message(ToWorker::Request(Request::Queue)) => {
                let length = queue::length(&self.store)?;
                Ok(self.link.sender.send(&FromWorker::Queue(length))?)
            }
            Incoming::Message(ToWorker::Request(Request::Hold { first, max_wait })) => {
                self.hold(first, max_wait)
            }
            _ => bail!("the connection began with something other than a request"),
        }
    }

    /// Keep a slot for a command that runs elsewhere. It may use this machine in
    /// any way, so nothing but the slot matters here.
    fn hold(&self, first: bool, max_wait: Option<Duration>) -> Result<()> {
        let ticket = if first {
            Ticket::take_first(&self.store)?
        } else {
            Ticket::take(&self.store)?
        };
        let patience = Patience {
            begin: Instant::now(),
            limit: max_wait,
        };
        let mut told = String::new();
        while let Some(reason) = ticket.try_hold(&self.config)? {
            if told != reason {
                self.link.status(reason.clone());
                told = reason;
            }
            self.link.check()?;
            patience.check(told.trim_start_matches("waiting for "))?;
            std::thread::sleep(Duration::from_millis(100));
        }
        self.link.sender.send(&FromWorker::Granted)?;
        while self.link.check().is_ok() {
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }

    /// Delete a worktree's copy, or all of the project's. One that is in use
    /// stays.
    fn clean(&self, project: &Project, worktree: Option<&str>) -> Result<()> {
        let project = self.store.project(project)?;
        let asked_for = |copy: &Copy| worktree.is_none() || copy.owner().as_deref() == worktree;
        let mut copies = 0;
        let mut bytes = 0;
        for copy in project.copies() {
            // Only then its owner stays the same.
            if let Some(lock) = copy.try_lock()?
                && asked_for(&copy)
            {
                let size = disk::usage(&copy.dir);
                copy.delete(&lock)?;
                copies += 1;
                bytes += size;
            }
        }
        let left = project.copies();
        let in_use = left.iter().filter(|copy| asked_for(copy)).count();
        if left.is_empty() {
            let shared = disk::usage(&project.dir);
            if project.delete_if_unused()? {
                bytes += shared;
            }
        }
        self.store.empty_trash();
        self.link.sender.send(&FromWorker::Cleaned(Cleaned {
            copies,
            bytes,
            in_use: u32::try_from(in_use)?,
            others: u32::try_from(left.len() - in_use)?,
        }))?;
        let _ = hang_up();
        let _ = housekeeping::run(&self.store, &self.config, &self.own_environment());
        Ok(())
    }

    fn run(&self, request: RunRequest) -> Result<()> {
        ensure!(!request.command.argv.is_empty(), "there is no command");
        let running = self.store.mark_run()?;
        for note in self.store.notes() {
            self.link.status(note);
        }
        let project = self.store.project(&request.project)?;
        let using = self.share(&project.lock_path())?;
        // The run before this one may still be letting go of the space it took.
        let start = Instant::now();
        while !self.store.make_room(self.config.min_free)? {
            if start.elapsed() < LETTING_GO {
                self.link.check()?;
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            self.ensure_free(&Space::of(&self.store.root)?)?;
        }
        let sent = self.share(&project.sent_lock_path())?;
        let objects = self.receive(&project, &request)?;
        self.link.sender.send(&FromWorker::Stored)?;

        let begin = Instant::now();
        let patience = Patience {
            begin,
            limit: request.max_wait,
        };
        let mut told = false;
        let mut wait = || {
            patience.check("another run in this worktree to finish")?;
            if !told {
                self.link
                    .status("waiting for another run in this worktree to finish");
                told = true;
            }
            self.link.check()?;
            std::thread::sleep(Duration::from_millis(50));
            Ok(())
        };
        let live = &request.live_worktrees;
        let chosen = project.choose(&request.worktree, live, self.began, &mut wait)?;
        if told {
            self.link.sender.send(&FromWorker::WaitEnded)?;
        }
        let copy = chosen.copy;
        let new = chosen.origin == Origin::New || request.fresh;
        copy.touch()?;
        let ticket = Ticket::take(&self.store)?;
        let reserve = growth::expected(&project, &self.config);
        let reserve = self.wait_for_slot(&ticket, reserve, &patience)?;
        let tmp = job::temp_dir(&ticket.job);
        let mut growth = Growth::new(&ticket, &copy, tmp, new, reserve, &self.config);
        let waited = begin.elapsed();

        let begin = Instant::now();
        let tree = copy.worktree(&request.project.name);
        apply::prepare(&tree)?;
        if request.fresh {
            self.store.discard(&tree.work())?;
        } else if chosen.origin == Origin::Inherited {
            apply::hand_over(&tree)?;
        }
        copy.handed_over()?;
        let source = Source {
            blobs: &project.blobs(),
            objects: &objects,
        };
        let applied = self.apply(&tree, &request, source)?;
        drop(sent);
        let started = Started {
            new_copy: new,
            written: applied.written,
            deleted: applied.deleted,
            waited,
            prepared: Duration::ZERO,
        };
        let result = self.execute(&request, &copy, &tree, &ticket, &mut growth, started, begin);

        // The next run may start; it is likely to be waiting for this copy.
        // None of this may fail the run, which has its result.
        let _ = ticket.ended();
        if result.is_err() {
            // The command has no result, so there is no use in its processes.
            job::clear(&ticket.job);
        }
        let stopped = self.link.is_stopped();
        let leftovers = !process::processes(&ticket.job).is_empty();
        let mut lock = Some(chosen.lock);
        if !leftovers {
            let _ = copy.touch();
            lock.take();
        }
        let gone = match result {
            Ok(message) => self.link.sender.send(&message).is_err(),
            Err(e) => report(self.link, &e).is_err(),
        };
        // From here on nobody waits for this process.
        let _ = hang_up();
        if leftovers {
            let start = Instant::now();
            while !(gone || stopped)
                && start.elapsed() < LEFTOVERS
                && !copy.is_wanted()
                && !process::processes(&ticket.job).is_empty()
            {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        job::clear(&ticket.job);
        if lock.is_some() {
            let _ = copy.touch();
        }
        growth.finish(&project, &copy);
        drop((lock, ticket, using, running));
        self.store.empty_trash();
        if job::all_collected() {
            let _ = housekeeping::run(&self.store, &self.config, &self.own_environment());
        }
        Ok(())
    }

    /// Keep something of the project from being deleted. Tidying one with a long
    /// history takes a while, and meanwhile this run can't start.
    fn share(&self, lock: &Path) -> Result<Lock> {
        let start = Instant::now();
        let mut told = false;
        loop {
            if let Some(lock) = Lock::try_shared(lock)? {
                if told {
                    self.link.sender.send(&FromWorker::WaitEnded)?;
                }
                return Ok(lock);
            }
            if !told && start.elapsed() > Duration::from_secs(1) {
                self.link
                    .status("waiting while this project's files are tidied");
                told = true;
            }
            self.link.check()?;
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Get what the snapshot needs and isn't here yet. Returns where its Git
    /// objects are.
    fn receive(&self, project: &ProjectDir, request: &RunRequest) -> Result<PathBuf> {
        let blobs = project.blobs();
        fs::create_dir_all(&blobs)?;
        let objects = Objects::open(&project.git(), &request.git)?;
        let tips = objects.missing(&request.git.tips);
        self.link.sender.send(&FromWorker::Need {
            files: Self::missing(project, request)?,
            tips: tips.clone(),
            have: if tips.is_empty() {
                vec![]
            } else {
                objects.have()
            },
        })?;
        loop {
            match next(self.link, self.rx)? {
                Incoming::Message(ToWorker::Blob { hash, size }) => {
                    let tmp = blobs.join(format!("{}.{}.tmp", hash.hex(), std::process::id()));
                    let mut file = File::create(&tmp)?;
                    let received = DataReader::new(self.link, self.rx).copy_to(&mut file, size);
                    if !matches!(received, Ok(received) if received == hash) {
                        let _ = fs::remove_file(&tmp);
                        received?;
                        bail!("a file changed while it was being sent");
                    }
                    fs::rename(&tmp, blobs.join(hash.hex()))?;
                }
                Incoming::Message(ToWorker::Pack) => {
                    let mut pack = DataReader::new(self.link, self.rx);
                    if let Err(error) = objects.receive(&mut pack, &tips) {
                        // To Git, an interrupt looks like a pack that ends early.
                        self.link.check()?;
                        return Err(error);
                    }
                }
                Incoming::Message(ToWorker::Sent) => return Ok(project.git()),
                _ => bail!("the snapshot was not sent as expected"),
            }
        }
    }

    /// Files whose content isn't here, each content once.
    fn missing(project: &ProjectDir, request: &RunRequest) -> Result<Vec<u32>> {
        let mut seen = std::collections::HashSet::<Hash>::new();
        let mut missing = Vec::new();
        for (i, entry) in request.manifest.entries().iter().enumerate() {
            if let Kind::File { hash, .. } = &entry.kind
                && seen.insert(*hash)
                && !project.blobs().join(hash.hex()).exists()
            {
                missing.push(u32::try_from(i)?);
            }
        }
        Ok(missing)
    }

    fn ensure_free(&self, space: &Space) -> Result<()> {
        ensure!(
            !space.below(self.config.min_free),
            "the worker's disk is nearly full: {} free, and entrepot leaves at least {} free",
            Size(space.free),
            Size(self.config.min_free)
        );
        Ok(())
    }

    /// Returns how much space is reserved, which can be less than `reserve`.
    fn wait_for_slot(&self, ticket: &Ticket, mut reserve: u64, patience: &Patience) -> Result<u64> {
        let mut told = String::new();
        let mut made_room: Option<Instant> = None;
        let mut full: Option<Instant> = None;
        loop {
            let reason = match ticket.try_start(&self.config, reserve)? {
                Turn::Start => {
                    if !told.is_empty() {
                        self.link.sender.send(&FromWorker::WaitEnded)?;
                    }
                    return Ok(reserve);
                }
                Turn::Wait(reason) => reason,
                Turn::NeedsSpace {
                    wanted,
                    others_running,
                } => {
                    if made_room.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
                        made_room = Some(Instant::now());
                        if self.store.make_room(wanted)? {
                            continue;
                        }
                    }
                    let space = Space::of(&self.store.root)?;
                    if !others_running && space.below(wanted) {
                        if space.below(self.config.min_free)
                            && full.get_or_insert_with(Instant::now).elapsed() < LETTING_GO
                        {
                            // The run that gave up its slot may still hold its copy.
                            made_room = None;
                            self.link.check()?;
                            patience.check("disk space")?;
                            std::thread::sleep(Duration::from_millis(100));
                            continue;
                        }
                        self.ensure_free(&space)?;
                        // It is only a guess, and refusing would leave no way to
                        // correct it. A run that does fill the disk is stopped.
                        reserve = (space.free - self.config.min_free).min(reserve / 2);
                        continue;
                    }
                    "waiting for disk space that other runs have reserved".to_owned()
                }
            };
            if told != reason {
                self.link.status(reason.clone());
                told = reason;
            }
            for _ in 0..4 {
                self.link.check()?;
                patience.check(told.trim_start_matches("waiting for "))?;
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }

    fn apply(&self, tree: &CopyDir, request: &RunRequest, source: Source<'_>) -> Result<Applied> {
        let keep_going = || self.link.check();
        let apply = || apply::apply(tree, &request.manifest, &request.git, source, &keep_going);
        apply().or_else(|error| {
            self.link.check()?;
            if error.is::<BadContent>() || error.is::<BadName>() || is_disk_full(&error) {
                return Err(error);
            }
            // Something in the copy is in the way. Copies are disposable.
            self.store
                .discard(&tree.work())
                .wrap_err_with(|| format!("could not replace a broken copy ({error:#})"))?;
            apply()
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn execute(
        &self,
        request: &RunRequest,
        copy: &Copy,
        tree: &CopyDir,
        ticket: &Ticket,
        growth: &mut Growth<'_>,
        mut started: Started,
        begin: Instant,
    ) -> Result<FromWorker> {
        let cwd = match &request.command.cwd {
            Some(dir) => tree.tree().join(dir.as_path()),
            None => tree.tree(),
        };
        fs::create_dir_all(&cwd).wrap_err("could not create the working directory")?;
        let tmp = job::temp_dir(&ticket.job);
        fs::DirBuilder::new().mode(0o700).create(&tmp)?;

        let mut job = Job {
            id: &ticket.job,
            argv: vec![],
            cwd: &cwd,
            env: self.environment(request, &tmp),
            umask: request.command.umask,
            open_files: request.command.open_files,
            nice: self.config.nice,
        };
        let argv = request.command.argv.iter().cloned();
        let argv: Vec<_> = argv.map(OsString::from_vec).collect();
        // Not in the command's temporary directory: the command must not be able
        // to make one by accident.
        let waiting = copy.dir.join("waiting");
        let tools = mise_config(&request.manifest, &request.command.cwd)
            .and_then(|config| Some((config, find_program(&job.env, "mise")?)));
        let tools = match tools {
            None => None,
            Some((config, own)) => {
                let files: Vec<_> = config.files.iter().map(|f| tree.tree().join(f)).collect();
                let mut mark = config.hash.hex();
                let mise = match mise::too_old(self.link, &mut job, &own, &files)? {
                    None => own,
                    Some(needs) => match self.newer_mise(&job, &own, &needs) {
                        Ok(newer) => {
                            let env = newer.environment(&job.env);
                            job.env.extend(env);
                            // Each has its own wrappers for commands, which it
                            // makes when it installs tools.
                            mark += &format!(" {}", newer.id());
                            newer.program()
                        }
                        Err(e) if e.is::<Stop>() => return Err(e),
                        Err(e) => return Ok(FromWorker::Unsuitable(cannot_update(&needs, &e))),
                    },
                };
                Some((mark, mise))
            }
        };
        if let Some((mark, mise)) = &tools {
            self.install_tools(&mut job, copy, mise, mark)?;
            job.argv = with_mise(mise, &waiting, &argv)?;
            copy.write("waiting", "")?;
        } else {
            job.argv = argv.clone();
        }

        growth.ready(|| self.link.check())?;
        started.prepared = begin.elapsed();
        self.link.sender.send(&FromWorker::Started(started))?;
        let mut guard = || match self.watch_disk(&tmp)? {
            None => Ok(growth.check()),
            full => Ok(full),
        };
        let mut outcome = job.run(self.link, &mut guard, request.progress);
        if let Some((mark, mise)) = &tools {
            // Only one side can delete the file. If it was the launcher, the
            // command may have started. If not, the launcher won't start it.
            let claim = || match fs::remove_file(&waiting) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
                // The launcher can't delete it either. Once nothing is left that
                // could, the file tells what happened. The temporary directory
                // stays, for another try.
                Err(_) => {
                    process::kill_all(&ticket.job);
                    waiting
                        .try_exists()
                        .wrap_err("could not find out whether the command was started")
                }
            };
            let mut unstarted = claim()?;
            if unstarted {
                // What mise left would be in the way of another try.
                process::kill_all(&ticket.job);
            }
            // The tools may have been deleted since they were installed.
            if unstarted
                && matches!(outcome, Ok(Outcome::Exit(_)))
                && !self.link.is_stopped()
                && job::all_collected()
            {
                self.link
                    .status("mise could not start the command, trying again");
                let prepared = (|| {
                    copy.write("tools", "")?;
                    self.install_tools(&mut job, copy, mise, mark)?;
                    job.argv = with_mise(mise, &waiting, &argv)?;
                    copy.write("waiting", "")?;
                    Ok(())
                })();
                outcome = match prepared {
                    Ok(()) => {
                        let outcome = job.run(self.link, &mut guard, request.progress);
                        unstarted = claim()?;
                        outcome
                    }
                    Err(e) => Err(e),
                };
            }
            if unstarted {
                // Whatever mise left has nothing to do any more.
                job::clear(&ticket.job);
                return self.not_started(outcome);
            }
        }
        let outcome = outcome?;
        // Not worth losing the result for, as on a full disk.
        let _ = apply::finished(tree);
        let result = match outcome {
            Outcome::Guard(reason) => FromWorker::Failed(reason),
            Outcome::NotStarted(exit, message) => {
                self.link.status(message);
                FromWorker::Exit(exit)
            }
            // Even success says nothing then: it may have skipped what it could
            // not write.
            Outcome::Exit(exit) if !self.link.is_stopped() => match self.watch_disk(&tmp)? {
                Some(reason) => FromWorker::Failed(reason),
                None => FromWorker::Exit(exit),
            },
            Outcome::Exit(exit) => FromWorker::Exit(exit),
        };
        if let FromWorker::Exit(Exit::Code(127)) = result {
            self.link.status(MISSING);
        }
        Ok(result)
    }

    /// What to report when mise didn't get as far as the command.
    fn not_started(&self, outcome: Result<Outcome>) -> Result<FromWorker> {
        match self.link.stops().first() {
            // It was interrupted, whatever mise made of that.
            Some(Stop::Signal(signal)) => return Ok(FromWorker::Exit(Exit::Signal(*signal))),
            Some(Stop::Gone) => return Err(Stop::Gone.into()),
            None => {}
        }
        let why = match outcome {
            Ok(Outcome::Guard(reason)) => format!("the command was not started: {reason}"),
            Ok(_) => "`mise exec` failed, so the command was not started".into(),
            Err(e) => format!("{e:#}"),
        };
        Ok(FromWorker::NotStarted(why))
    }

    /// Why the disk is too full to go on, after deleting what can be deleted.
    fn watch_disk(&self, tmp: &Path) -> Result<Option<String>> {
        let full = self.config.full();
        if Space::of(&self.store.root)?.below(full) && !self.store.make_room(full)? {
            let free = Space::of(&self.store.root)?.free;
            return Ok(Some(format!(
                "the worker's disk filled up during the run ({} free), so its result says nothing about the code",
                Size(free)
            )));
        }
        // Often the same filesystem, but it can be a small one of its own.
        let space = match Space::of(tmp) {
            // The command may delete it.
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            space => space?,
        };
        if space.below(full.min(space.total / 100)) {
            return Ok(Some(format!(
                "the worker's temporary directory filled up during the run ({} free), so its result says nothing about the code",
                Size(space.free)
            )));
        }
        Ok(None)
    }

    /// The command gets the worker account's own basic environment and what the
    /// other side chose to send, nothing else.
    fn environment(&self, request: &RunRequest, tmp: &Path) -> Vec<(OsString, OsString)> {
        let mut env = self.own_environment();
        env.push(("TMPDIR".into(), tmp.into()));
        env.extend(
            request
                .command
                .env
                .iter()
                .map(|(k, v)| (OsString::from_vec(k.clone()), OsString::from_vec(v.clone()))),
        );
        env
    }

    fn own_environment(&self) -> Vec<(OsString, OsString)> {
        let home = std::env::home_dir().unwrap_or_default();
        let mut path = self.config.path.clone();
        path.extend([home.join(".local/bin"), home.join(".cargo/bin")]);
        path.retain(|dir| dir.is_dir());
        path.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        let mut env: Vec<(OsString, OsString)> = [
            "HOME",
            "USER",
            "LOGNAME",
            "SHELL",
            "LANG",
            "XDG_RUNTIME_DIR",
        ]
        .iter()
        .filter_map(|name| Some(((*name).into(), std::env::var_os(name)?)))
        .collect();
        env.push((
            "PATH".into(),
            std::env::join_paths(path).unwrap_or_default(),
        ));
        env
    }

    /// One that is new enough for the project.
    fn newer_mise(&self, job: &Job<'_>, own: &Path, needs: &TooOld) -> Result<Fetched> {
        let mut env = self.own_environment();
        env.push(("TMPDIR".into(), job::temp_dir(job.id).into()));
        let network = job
            .env
            .iter()
            .filter(|(name, _)| mise::is_for_network(name));
        env.extend(network.cloned());
        let mut fetching = Job {
            id: job.id,
            argv: vec![],
            cwd: Path::new("/"),
            env,
            umask: 0o022,
            open_files: job.open_files,
            nice: job.nice,
        };
        mise::get(&self.store, self.link, &mut fetching, own, needs)
    }

    /// Install the project's tools beforehand, so that a failure to do so isn't
    /// taken for a failure of the command. `mark` stands for the configuration and
    /// the mise that they are installed for.
    fn install_tools(&self, job: &mut Job<'_>, copy: &Copy, mise: &Path, mark: &str) -> Result<()> {
        if copy
            .read("tools")
            .is_some_and(|installed| installed == mark)
        {
            return Ok(());
        }
        self.link.status("installing the project's tools with mise");
        for args in [["trust", "--all"], ["install", "--yes"]] {
            job.argv = vec![mise.into()];
            job.argv.extend(args.map(OsString::from));
            let (ok, output) = job.capture(self.link)?;
            ensure!(
                ok,
                "`mise {}` failed on the worker:\n{}",
                args.join(" "),
                output.trim_end()
            );
        }
        copy.write("tools", mark)?;
        Ok(())
    }
}

fn cannot_update(needs: &TooOld, error: &jdx_err::Report) -> String {
    format!(
        "the project needs mise {}, but the worker has {}, and entrepot could not fetch a newer one, so the command was not started. Try again, or update mise on the worker. {}",
        needs.required,
        needs.own,
        explain(error)
    )
}

/// The command line that runs `argv` with the project's tools. [`job::launch`]
/// deletes `waiting` when mise gets that far.
fn with_mise(mise: &Path, waiting: &Path, argv: &[OsString]) -> Result<Vec<OsString>> {
    let own = std::env::current_exe()?;
    let mut all = vec![mise.into(), "exec".into(), "--".into(), own.into()];
    all.extend(["launch".into(), "--waiting".into(), waiting.into()]);
    all.push("--".into());
    all.extend_from_slice(argv);
    Ok(all)
}

/// How long a run may wait before its command starts.
struct Patience {
    begin: Instant,
    limit: Option<Duration>,
}

impl Patience {
    fn check(&self, what: &str) -> Result<()> {
        match self.limit {
            Some(limit) if self.begin.elapsed() >= limit => bail!(
                "gave up after waiting {} seconds for {what}, so the command was not started",
                limit.as_secs()
            ),
            _ => Ok(()),
        }
    }
}

impl Link {
    fn is_stopped(&self) -> bool {
        !self.stops().is_empty()
    }
}

/// Directories that mise's configuration can be in.
const MISE_DIRS: [&str; 5] = [".config", ".mise", "mise", "conf.d", "locks"];

fn is_mise_dir(dir: &Path) -> bool {
    MISE_DIRS
        .iter()
        .any(|d| dir.file_name() == Some(OsStr::new(d)))
}

/// The mise configuration of a project.
struct MiseConfig {
    hash: Hash,
    /// Relative to the worktree.
    files: Vec<PathBuf>,
}

/// The mise configuration that applies in `cwd`; none without one.
fn mise_config(manifest: &Manifest, cwd: &Option<entrepot_core::RelPath>) -> Option<MiseConfig> {
    let mut search = MiseSearch {
        manifest,
        cwd: cwd.as_ref().map_or(Path::new(""), |c| c.as_path()),
        hasher: blake3::Hasher::new(),
        files: vec![],
    };
    search.dir(Path::new(""), Path::new(""), 0);
    let hash = Hash(*search.hasher.finalize().as_bytes());
    let files = search.files;
    (!files.is_empty()).then_some(MiseConfig { hash, files })
}

struct MiseSearch<'a> {
    manifest: &'a Manifest,
    cwd: &'a Path,
    hasher: blake3::Hasher,
    files: Vec<PathBuf>,
}

impl MiseSearch<'_> {
    /// Look at everything in `dir`, which mise sees at `seen`.
    fn dir(&mut self, seen: &Path, dir: &Path, links: usize) {
        for entry in self.manifest.entries() {
            let path = entry.path.as_path();
            let Ok(below) = path.strip_prefix(dir) else {
                continue;
            };
            let seen = seen.join(below);
            match &entry.kind {
                Kind::File { hash, .. } => self.file(&seen, &hash.0),
                Kind::Symlink { target } => match resolve(self.manifest, path) {
                    Some(Resolved::File(hash)) => self.file(&seen, &hash.0),
                    // As deep as mise's directories go. Links can form a circle.
                    Some(Resolved::Dir(dir))
                        if links < 4
                            && is_mise_dir(&seen)
                            && self.cwd.starts_with(configured_dir(&seen)) =>
                    {
                        self.dir(&seen, &dir, links + 1);
                    }
                    Some(Resolved::Dir(_)) => {}
                    // mise may still find something there.
                    None => self.file(&seen, target),
                },
                Kind::Dir => {}
            }
        }
    }

    fn file(&mut self, path: &Path, content: &[u8]) {
        if is_mise_config(path, self.cwd) {
            self.files.push(path.to_owned());
            for part in [path.as_os_str().as_bytes(), content] {
                self.hasher.update(&(part.len() as u64).to_le_bytes());
                self.hasher.update(part);
            }
        }
    }
}

/// The directory whose mise configuration `dir` belongs to.
fn configured_dir(mut dir: &Path) -> &Path {
    while is_mise_dir(dir) {
        dir = dir.parent().unwrap_or(Path::new(""));
    }
    dir
}

/// Whether mise reads the file at `path` when it runs in `cwd`.
fn is_mise_config(path: &Path, cwd: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let dir = path.parent().unwrap_or(Path::new(""));
    // This one is for the configuration of any tool.
    if dir.ends_with(".config") && !name.starts_with("mise.") {
        return false;
    }
    let is_config = if is_mise_dir(dir) {
        let inside = dir.components().any(|c| {
            let c = c.as_os_str();
            c == ".mise" || c == "mise" || c == ".config"
        });
        inside && (name.ends_with(".toml") || name.ends_with(".lock"))
    } else {
        let name = name.strip_prefix('.').unwrap_or(&name);
        name == "tool-versions"
            || name.starts_with("mise.") && (name.ends_with(".toml") || name.ends_with(".lock"))
    };
    is_config && cwd.starts_with(configured_dir(dir))
}

enum Resolved {
    File(Hash),
    Dir(PathBuf),
}

/// What is at `path` once all links on the way are followed; none if that isn't
/// in the snapshot.
fn resolve(manifest: &Manifest, path: &Path) -> Option<Resolved> {
    // The parts that are still to be walked, the next one last.
    let mut left: Vec<Component<'_>> = path.components().rev().collect();
    let mut at = PathBuf::new();
    let mut links = 0;
    while let Some(part) = left.pop() {
        match part {
            Component::Normal(name) => at.push(name),
            Component::CurDir => {}
            Component::ParentDir if at.pop() => {}
            _ => return None,
        }
        let entry = manifest.get(at.as_os_str().as_bytes());
        if let Some(Kind::Symlink { target }) = entry.map(|entry| &entry.kind) {
            links += 1;
            // As many as Linux follows.
            if links > 40 {
                return None;
            }
            at.pop();
            left.extend(Path::new(OsStr::from_bytes(target)).components().rev());
        }
    }
    let bytes = at.as_os_str().as_bytes();
    match manifest.get(bytes).map(|entry| &entry.kind) {
        Some(Kind::File { hash, .. }) => Some(Resolved::File(*hash)),
        None if bytes.is_empty() || manifest.has_below(bytes) => Some(Resolved::Dir(at)),
        _ => None,
    }
}

fn find_program(env: &[(OsString, OsString)], name: &str) -> Option<PathBuf> {
    let (_, path) = env.iter().rev().find(|(key, _)| key == "PATH")?;
    std::env::split_paths(path)
        .map(|dir| dir.join(name))
        .find(|file| {
            fs::metadata(file).is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0)
        })
}

/// Let go of the connection, so that the other side doesn't wait for this
/// process to end.
fn hang_up() -> io::Result<()> {
    let null = File::options().read(true).write(true).open("/dev/null")?;
    for fd in 0..=2 {
        // SAFETY: both are open; what used `fd` before now uses /dev/null.
        unsafe { libc::dup2(null.as_raw_fd(), fd) };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use entrepot_core::{Entry, RelPath};

    fn config(paths: &[&str], cwd: &str) -> bool {
        let entries = paths.iter().map(|path| Entry {
            path: RelPath::new(*path).unwrap(),
            kind: Kind::File {
                hash: Hash::of(b""),
                size: 0,
                mode: 0o644,
            },
        });
        let manifest = Manifest::new(entries.collect()).unwrap();
        let cwd = (!cwd.is_empty()).then(|| RelPath::new(cwd).unwrap());
        mise_config(&manifest, &cwd).is_some()
    }

    #[test]
    fn mise_projects_are_recognised() {
        for path in [
            "mise.toml",
            ".mise.toml",
            "mise.local.toml",
            ".tool-versions",
            ".config/mise.toml",
            ".config/mise/config.toml",
            ".mise/config.toml",
            "mise/config.toml",
            ".config/mise/conf.d/x.toml",
        ] {
            assert!(config(&[path], ""), "{path}");
            assert!(config(&[path], "a/b"), "{path}");
        }
        for path in [
            "Cargo.toml",
            "x/mise.toml",
            "src/mise.rs",
            "mise-tasks/x",
            ".config/nextest.toml",
        ] {
            assert!(!config(&[path], ""), "{path}");
        }
        assert!(config(&["x/mise.toml"], "x/y"));
    }

    #[test]
    fn mise_configuration_may_be_a_link() {
        let hash = |links: &[(&str, &str)], content: &[u8]| {
            let mut entries = vec![Entry {
                path: RelPath::new("shared/tools/config.toml").unwrap(),
                kind: Kind::File {
                    hash: Hash::of(content),
                    size: 0,
                    mode: 0o644,
                },
            }];
            entries.extend(links.iter().map(|(path, target)| Entry {
                path: RelPath::new(*path).unwrap(),
                kind: Kind::Symlink {
                    target: target.as_bytes().to_vec(),
                },
            }));
            mise_config(&Manifest::new(entries).unwrap(), &None).map(|config| config.hash)
        };
        assert_eq!(hash(&[], b"a"), None);
        for links in [
            &[("mise.toml", "shared/tools/config.toml")][..],
            &[(".config/mise.toml", "../shared/./tools/config.toml")],
            &[("mise.toml", "b"), ("b", "shared/tools/config.toml")],
            &[(".mise", "shared/tools")],
            &[(".config/mise", "../shared/tools")],
            // Through a link to a directory
            &[("mise.toml", "dir/tools/config.toml"), ("dir", "shared")],
            &[
                (".mise", "a/../b/tools"),
                ("a", "shared/tools"),
                ("shared/b", "."),
            ],
            // Links inside a linked directory
            &[
                (".mise", "own"),
                ("own/config.toml", "../shared/tools/config.toml"),
            ],
            &[(".mise", "own"), ("own/conf.d", "../shared/tools")],
        ] {
            assert!(hash(links, b"a").is_some(), "{links:?}");
            // Other tools may have to be installed then.
            assert_ne!(hash(links, b"a"), hash(links, b"b"), "{links:?}");
        }
        // These lead to nothing that was sent.
        for target in ["/etc/mise.toml", "../mise.toml", "missing", "mise.toml"] {
            assert!(hash(&[("mise.toml", target)], b"a").is_some(), "{target}");
        }
        assert_eq!(hash(&[("other", "shared/tools")], b"a"), None);
        // Around in circles
        let circle = [(".mise", "."), ("mise", ".mise"), ("conf.d", "mise")];
        assert_eq!(hash(&circle, b"a"), None);
    }

    #[test]
    fn a_program_has_to_be_executable() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let mut path = Vec::new();
        for (name, mode) in [("a", 0o644), ("b", 0o755)] {
            path.push(dir.path().join(name));
            let file = path.last().unwrap().join("mise");
            fs::create_dir(file.parent().unwrap()).unwrap();
            fs::write(&file, "").unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        }
        let env = [("PATH".into(), std::env::join_paths(&path).unwrap())];
        assert_eq!(find_program(&env, "mise"), Some(path[1].join("mise")));
    }

    #[test]
    fn a_full_disk_is_named() {
        let full = io::Error::from(io::ErrorKind::StorageFull);
        let error = jdx_err::Report::from(full).wrap_err("could not write `a`");
        assert!(explain(&error).starts_with("the worker's disk is full"));
        assert_eq!(explain(&jdx_err::err!("other")), "other");
    }
}
