//! Commands end when they should, whatever happens to either side.

use crate::world::{World, eventually, finish, processes, read_until, signal, signal_group};
use entrepot_core::protocol::{Frame, FromWorker, MAGIC, SILENCE, STARTUP, Sender, receive};
use std::ffi::CString;
use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::process::Command;
use std::time::{Duration, Instant};

/// A number of seconds that no other test uses, to recognise a `sleep` by.
/// A minute is longer than any test waits, and ends what a failed one leaves.
fn unique() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("60.{}{n:02}", std::process::id())
}

/// A process that is stopped until this is dropped, also when the test fails.
struct Stopped(u32);

impl Stopped {
    fn new(pid: u32) -> Self {
        signal(pid, libc::SIGSTOP);
        Self(pid)
    }
}

impl Drop for Stopped {
    fn drop(&mut self) {
        // It may be gone, and a panic here would hide the first one.
        // SAFETY: no memory is involved.
        unsafe { libc::kill(self.0 as i32, libc::SIGCONT) };
    }
}

/// Much less than what would go on otherwise, and much more than it takes, since
/// machines that run tests can be slow for a while.
const SOON: Duration = Duration::from_secs(20);

/// Processes that hide: without the environment, in a session of their own,
/// and with a parent that is gone.
fn hiding(sleep: &str) -> String {
    format!(
        "sleep {sleep} & env -i PATH=$PATH setsid sleep {sleep} & (setsid sh -c 'sleep {sleep} & sleep {sleep}' &)
         echo ready; sleep {sleep}"
    )
}

#[test]
fn an_interrupt_ends_the_command() {
    for number in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        let world = World::new();
        let sleep = unique();
        let child = world.start_ready(&hiding(&sleep));
        eventually("all processes run", || world.alive(&sleep).len() >= 5);
        signal(child.id(), number);
        // Not 137, so it didn't have to be killed.
        assert_eq!(finish(child).code, 128 + number);
        eventually("all processes end", || world.alive(&sleep).is_empty());
    }
}

/// Linux has nothing to find these by.
#[cfg(target_os = "macos")]
#[test]
fn what_a_killed_worker_left_is_ended_even_when_it_hides() {
    let world = World::new();
    let sleep = unique();
    let child = world.start_ready(&hiding(&sleep));
    eventually("all processes run", || world.alive(&sleep).len() >= 5);
    signal(server(&world), libc::SIGKILL);
    assert_eq!(finish(child).code, 125);
    assert_eq!(world.sh("echo fine").stdout, "fine\n");
    eventually("all processes end", || world.alive(&sleep).is_empty());
}

#[test]
fn a_command_may_handle_the_interrupt() {
    let world = World::new();
    let child =
        world.start_ready("trap 'echo bye; exit 3' INT; echo ready; while :; do sleep 0.1; done");
    signal(child.id(), libc::SIGINT);
    let result = finish(child);
    assert_eq!((result.code, &*result.stdout), (3, "bye\n"));
}

#[test]
fn a_command_that_ignores_the_interrupt_is_killed() {
    let world = World::new();
    let sleep = unique();
    let child = world.start_ready(&format!("trap '' INT TERM; echo ready; sleep {sleep}"));
    let begin = Instant::now();
    signal(child.id(), libc::SIGINT);
    assert_eq!(finish(child).code, 137);
    let took = begin.elapsed();
    assert!(took.as_secs() >= 4, "{took:?}");
    eventually("it ends", || world.alive(&sleep).is_empty());

    // A second interrupt doesn't wait. Only the worker says 137, and without the
    // second one it can't before the 5 seconds are over. So once is proof. A
    // slow machine gets more chances, since entrepot itself gives up after a
    // second and says 130.
    let at_once = (0..10).any(|_| {
        let child = world.start_ready(&format!("trap '' INT TERM; echo ready; sleep {sleep}"));
        let begin = Instant::now();
        signal(child.id(), libc::SIGINT);
        std::thread::sleep(Duration::from_millis(200));
        signal(child.id(), libc::SIGINT);
        let code = finish(child).code;
        let took = begin.elapsed();
        assert!([130, 137].contains(&code), "{code}");
        eventually("it ends", || world.alive(&sleep).is_empty());
        code == 137 && took < Duration::from_secs(5)
    });
    assert!(at_once);
}

#[test]
fn killing_entrepot_ends_the_command() {
    let world = World::new();
    let sleep = unique();
    let mut child = world.start_ready(&hiding(&sleep));
    signal(child.id(), libc::SIGKILL);
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
    eventually("all processes end", || world.alive(&sleep).is_empty());
    assert_eq!(world.sh("echo fine").stdout, "fine\n");
}

/// The process that serves this world's connection.
fn server(world: &World) -> u32 {
    let root = world.root().display().to_string();
    let found = processes(|cmdline| cmdline.contains(&root) && cmdline.contains("worker"));
    assert_eq!(found.len(), 1);
    found[0] as u32
}

#[test]
fn an_interrupt_that_also_closes_the_connection_is_still_an_interrupt() {
    let world = World::new();
    let sleep = unique();
    let child = world.start_ready(&format!("echo ready; sleep {sleep}"));
    // Whoever stops a whole tree of processes ends ssh too, here first.
    signal(server(&world), libc::SIGKILL);
    signal(child.id(), libc::SIGTERM);
    let result = finish(child);
    assert_eq!(result.code, 128 + libc::SIGTERM, "{}", result.stderr);
    assert!(!result.stderr.contains("error"), "{}", result.stderr);
    // It ends what the killed worker left.
    assert_eq!(world.sh("echo fine").stdout, "fine\n");
    eventually("it ends", || world.alive(&sleep).is_empty());
}

/// Start a command that writes without end, and wait until every buffer on the
/// way is full and nothing more fits.
fn start_blocked(world: &World, before: &str) -> std::process::Child {
    let count = world.dir.path().join("count");
    let child = world.start_ready(&format!(
        "{before}echo ready; while head -c 65536 /dev/zero; do echo >>'{}'; done",
        count.display()
    ));
    let written = || std::fs::metadata(&count).map_or(0, |file| file.len());
    eventually("the output is blocked", || {
        // A command that only got no CPU for a while has not filled the pipe.
        let before = written();
        std::thread::sleep(Duration::from_millis(500));
        is_full(child.stdout.as_ref().unwrap()) && written() == before
    });
    child
}

/// Whether as much is in the pipe that this is the reading end of as fits into
/// the smallest one. macOS doesn't tell how large it is.
#[cfg(target_os = "macos")]
fn is_full(pipe: &std::process::ChildStdout) -> bool {
    let mut unread: libc::c_int = 0;
    // SAFETY: `unread` is writable for the call.
    let result = unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD, &raw mut unread) };
    result == 0 && unread >= 16 * 1024
}

/// Whether nothing more fits into the pipe that this is the reading end of.
#[cfg(not(target_os = "macos"))]
fn is_full(pipe: &std::process::ChildStdout) -> bool {
    // Only a writing end can tell, and this opens another one.
    let writer = fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(format!("/proc/self/fd/{}", pipe.as_raw_fd()))
        .unwrap();
    let mut poll = libc::pollfd {
        fd: writer.as_raw_fd(),
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: `poll` is one valid entry, and `writer` is still open.
    unsafe { libc::poll(&mut poll, 1, 0) == 0 }
}

#[test]
fn an_interrupt_counts_although_slow_output_hides_that_the_connection_closed() {
    let world = World::new();
    let mut child = start_blocked(&world, "");
    signal(server(&world), libc::SIGKILL);
    signal(child.id(), libc::SIGTERM);
    std::thread::sleep(Duration::from_secs(2));
    let mut out = child.stdout.take().unwrap();
    std::thread::spawn(move || std::io::copy(&mut out, &mut std::io::sink()));
    let result = finish(child);
    assert_eq!(result.code, 143, "{}", result.stderr);
}

#[test]
fn slow_output_does_not_make_an_old_interrupt_recent() {
    let world = World::new();
    let mut child = start_blocked(&world, "trap '' INT; ");
    signal(child.id(), libc::SIGINT);
    std::thread::sleep(Duration::from_millis(1500));
    signal(server(&world), libc::SIGKILL);
    std::thread::sleep(Duration::from_millis(500));
    let mut out = child.stdout.take().unwrap();
    std::thread::spawn(move || std::io::copy(&mut out, &mut std::io::sink()));
    let result = finish(child);
    assert_eq!(result.code, 125, "{}", result.stderr);
}

#[test]
fn an_old_interrupt_does_not_hide_a_lost_connection() {
    let world = World::new();
    let sleep = unique();
    let child = world.start_ready(&format!("trap '' INT; echo ready; sleep {sleep}"));
    signal(child.id(), libc::SIGINT);
    std::thread::sleep(Duration::from_millis(1500));
    signal(server(&world), libc::SIGKILL);
    let result = finish(child);
    assert_eq!(result.code, 125, "{}", result.stderr);
    assert!(result.stderr.contains("lost the connection"));
    assert_eq!(world.sh("echo fine").stdout, "fine\n");
    eventually("it ends", || world.alive(&sleep).is_empty());
}

#[test]
fn a_connection_that_goes_silent_ends_the_command() {
    // Nothing closes here, as when a cable is pulled.
    let world = World::new();
    let sleep = unique();
    let mut child = world.start_ready(&hiding(&sleep));
    signal(child.id(), libc::SIGSTOP);
    eventually("all processes end", || world.alive(&sleep).is_empty());
    signal(child.id(), libc::SIGKILL);
    child.wait().unwrap();
}

#[test]
fn a_worker_that_goes_silent_is_reported() {
    let world = World::new();
    let sleep = unique();
    let child = world.start_ready(&hiding(&sleep));
    let server = server(&world);
    let stopped = Stopped::new(server);
    let result = finish(child);
    assert_eq!(result.code, 125);
    assert!(
        result.stderr.contains("stopped answering"),
        "{}",
        result.stderr
    );
    drop(stopped);
    eventually("all processes end", || world.alive(&sleep).is_empty());
}

#[test]
fn a_worker_process_that_dies_is_reported_and_cleaned_up_after() {
    let world = World::new();
    // One slot, so that the next run proves that the dead one gave it up.
    world.worker_config("max_jobs = 1\nmin_free = '1MiB'\nmin_free_memory = '1MiB'");
    let sleep = unique();
    let child = world.start_ready(&format!("sleep {sleep} & echo ready; sleep {sleep}"));
    signal(server(&world), libc::SIGKILL);
    let result = finish(child);
    assert_eq!(result.code, 125);
    assert!(
        result.stderr.contains("lost the connection"),
        "{}",
        result.stderr
    );
    assert_eq!(world.sh("echo fine").stdout, "fine\n");
    assert_eq!(world.alive(&sleep), [] as [i32; 0]);
}

#[test]
fn what_is_stopped_is_killed_even_when_it_cannot_be_recognized_any_more() {
    let world = World::new();
    let word = unique();
    // It has the marker of its run only half of the time, and belongs to nobody
    // once the worker's process is gone.
    world.write(
        "repo/flip",
        "n=$(($2 + 1)); [ $n -lt 20000 ] || exit\n\
         if [ -n \"$ENTREPOT_JOB\" ]; then exec env -i J=$ENTREPOT_JOB PATH=$PATH sh flip $1 $n\n\
         else exec env ENTREPOT_JOB=$J sh flip $1 $n; fi\n",
    );
    let child = world.start_ready(&format!(
        "for i in $(seq 8); do (setsid sh flip {word} 0 &) done; echo ready; exec sleep 60"
    ));
    eventually("they run", || world.alive(&word).len() >= 8);
    signal(server(&world), libc::SIGKILL);
    assert_eq!(finish(child).code, 125);
    assert_eq!(world.sh("echo fine").stdout, "fine\n");
    let left = world.alive(&word);
    let stopped = |pid: &&i32| {
        let mut ps = Command::new("ps");
        let out = ps.args(["-o", "stat=", "-p", &pid.to_string()]).output();
        out.unwrap().stdout.trim_ascii_start().starts_with(b"T")
    };
    let stopped = left.iter().filter(stopped).count();
    // Those that it never saw with a marker can't be found.
    for pid in left {
        signal(pid as u32, libc::SIGKILL);
    }
    assert_eq!(stopped, 0);
}

#[test]
fn two_runs_in_one_worktree_each_see_their_own_snapshot() {
    let world = World::new();
    let first = world.start_ready(&format!("echo ready; {}; cat file", world.gate()));
    world.write("repo/file", "two\n");
    let mut second = world.start("cat file");
    let _err = read_until(&mut second, "waiting for another run in this worktree");
    world.write("repo/file", "three\n");
    world.open_gate();
    assert_eq!(finish(first).stdout, "one\n");
    assert_eq!(finish(second).stdout, "two\n");
    assert_eq!(world.copies(), 1);
}

#[test]
fn runs_in_other_worktrees_go_on_at_the_same_time_up_to_the_limit() {
    let world = World::new();
    world.git(&["worktree", "add", "-q", "-b", "other", "../other"]);
    let other = |world: &World| {
        let mut command = world.entrepot(&["run", "--", "echo", "other"]);
        command.current_dir(world.dir.path().join("other"));
        command
    };
    // The other one ends while the first can't.
    let first = world.start_ready(&format!("echo ready; {}", world.gate()));
    let out = other(&world).output().unwrap();
    assert!(!String::from_utf8_lossy(&out.stderr).contains("waiting"));
    assert_eq!(out.stdout, b"other\n");
    world.open_gate();
    assert_eq!(finish(first).code, 0);

    world.worker_config("max_jobs = 1\nmin_free = '1MiB'\nmin_free_memory = '1MiB'");
    let first = world.start_ready(&format!("echo ready; {}", world.gate()));
    let mut second = other(&world).spawn().unwrap();
    let _err = read_until(&mut second, "waiting for a free slot (1 running)");
    world.open_gate();
    assert_eq!(finish(second).stdout, "other\n");
    assert_eq!(finish(first).code, 0);
}

#[test]
fn a_run_that_waits_can_be_interrupted() {
    let world = World::new();
    let mut first = world.start_ready("echo ready; sleep 60");
    let mut second = world.start("echo never");
    let _err = read_until(&mut second, "waiting");
    let begin = Instant::now();
    signal(second.id(), libc::SIGINT);
    let result = finish(second);
    assert_eq!((result.code, &*result.stdout), (130, ""));
    assert!(begin.elapsed() < SOON);
    first.kill().unwrap();
    first.wait().unwrap();
}

#[test]
fn background_processes_do_not_delay_the_result_and_end_when_the_copy_is_needed() {
    let world = World::new();
    let sleep = unique();
    let begin = Instant::now();
    let result = world.sh(&format!("setsid sleep {sleep} & echo done"));
    assert_eq!((result.code, &*result.stdout), (0, "done\n"));
    assert!(begin.elapsed() < SOON);
    assert_eq!(world.alive(&sleep).len(), 1);
    assert_eq!(world.sh("echo next").stdout, "next\n");
    assert_eq!(world.alive(&sleep), [] as [i32; 0]);
}

#[test]
fn nothing_stays_in_the_temporary_directory() {
    let world = World::new();
    let result = world.sh("echo x >$TMPDIR/file; mkdir -p $TMPDIR/a/b; echo $TMPDIR");
    let dir = std::path::PathBuf::from(result.stdout.trim_end());
    // Beside those of other programs: what a sandbox allows depends on the place.
    // The worker doesn't get this test's TMPDIR.
    let usual = if cfg!(target_os = "macos") {
        world.sh("getconf DARWIN_USER_TEMP_DIR").stdout
    } else {
        "/tmp".into()
    };
    assert_eq!(dir.parent(), Some(std::path::Path::new(usual.trim_end())));
    eventually("it is deleted", || !dir.exists());
}

#[test]
fn a_snapshot_that_takes_long_does_not_lose_the_connection() {
    // Git runs this script when it lists the files. It is slower than the time
    // after which a silent connection counts as lost.
    let world = World::new();
    world.write(
        "slow",
        &format!(
            "#!/bin/sh\n[ -e \"$0.done\" ] || {{ >\"$0.done\"; sleep {}; }}\nexit 1\n",
            SILENCE.as_secs() + 3
        ),
    );
    let slow = world.dir.path().join("slow");
    fs::set_permissions(&slow, fs::Permissions::from_mode(0o755)).unwrap();
    world.git(&["config", "core.fsmonitor", slow.to_str().unwrap()]);
    let begin = Instant::now();
    let result = world.sh("echo fine");
    assert!(begin.elapsed() > SILENCE + Duration::from_secs(2));
    assert_eq!(
        (result.code, &*result.stdout),
        (0, "fine\n"),
        "{}",
        result.stderr
    );
}

#[test]
fn waiting_for_a_project_that_is_being_tidied_can_be_interrupted() {
    let world = World::new();
    world.sh("true");
    let project = fs::read_dir(world.root().join("projects"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .file_name();
    let lock = fs::File::open(world.root().join("locks").join(project)).unwrap();
    // Housekeeping after the run has it for a moment.
    lock.lock().unwrap();
    let mut child = world.start("echo never");
    // Before it is connected, an interrupt simply ends the process.
    let _err = read_until(&mut child, "files are tidied");
    let begin = Instant::now();
    signal(child.id(), libc::SIGINT);
    let result = finish(child);
    assert_eq!((result.code, &*result.stdout), (130, ""));
    assert!(begin.elapsed() < SOON, "{:?}", begin.elapsed());
}

#[test]
fn files_of_another_worktree_go_even_if_the_first_run_is_interrupted() {
    let world = World::new();
    world.worker_config("max_jobs = 1\nmin_free = '1MiB'\nmin_free_memory = '1MiB'");
    let run = |dir: &std::path::Path, script: &str| {
        let mut command = world.entrepot(&["run", "--", "sh", "-c", script]);
        command.current_dir(dir).process_group(0);
        command
    };
    let worktree = |name: &str| {
        world.git(&["worktree", "add", "-q", "-b", name, &format!("../{name}")]);
        world.dir.path().join(name)
    };
    let gone = worktree("gone");
    let out = run(&gone, "echo secret >x.ignored").output().unwrap();
    assert_eq!(out.status.code(), Some(0));

    // The only slot is taken, so the next one gets the copy and then waits.
    let mut first = world.start_ready("echo ready; sleep 60");
    world.git(&["worktree", "remove", "--force", "../gone"]);
    let next = worktree("next");
    let mut second = run(&next, "true").spawn().unwrap();
    let mut err = BufReader::new(second.stderr.take().unwrap());
    let mut line = String::new();
    while !line.contains("waiting for a free slot") {
        line.clear();
        assert_ne!(err.read_line(&mut line).unwrap(), 0);
    }
    signal(second.id(), libc::SIGINT);
    second.wait().unwrap();
    first.kill().unwrap();
    first.wait().unwrap();

    let out = run(&next, "ls").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "file\n");
}

#[test]
fn a_repository_reached_through_a_link_keeps_its_copy() {
    let world = World::new();
    std::os::unix::fs::symlink("repo", world.dir.path().join("link")).unwrap();
    for linked in [true, false, true] {
        let dir = world.dir.path().join(if linked { "link" } else { "repo" });
        let mut command = world.entrepot(&["run", "--", "sh", "-c", "ls; echo x >x.ignored"]);
        command.current_dir(&dir).env("PWD", &dir);
        let out = command.output().unwrap();
        assert_eq!(out.status.code(), Some(0));
    }
    assert_eq!(world.sh("ls").stdout, "file\nx.ignored\n");
    assert_eq!(world.copies(), 1);
}

#[test]
fn nothing_goes_on_because_something_else_was_killed_first() {
    let world = World::new();
    let sleep = unique();
    // Each shell would go on as soon as its `sleep` is gone.
    let child = world.start_ready(&format!(
        "trap '' INT TERM; for i in $(seq 40); do (sleep {sleep}; echo $i >>$HOME/late) & done; \
         echo ready; wait"
    ));
    eventually("all of them wait", || world.alive(&sleep).len() >= 80);
    for _ in 0..2 {
        signal(child.id(), libc::SIGINT);
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(finish(child).code >= 128);
    eventually("they end", || world.alive(&sleep).is_empty());
    let late = fs::read_to_string(world.dir.path().join("worker/late"));
    assert_eq!(late.unwrap_or_default(), "");
}

#[test]
fn an_interrupt_during_the_snapshot_ends_it() {
    let world = World::new();
    let sleep = unique();
    let text = format!("#!/bin/sh\n>\"$0.started\"; sleep {sleep}; exit 1\n");
    world.write("slow", &text);
    let slow = world.dir.path().join("slow");
    fs::set_permissions(&slow, fs::Permissions::from_mode(0o755)).unwrap();
    world.git(&["config", "core.fsmonitor", slow.to_str().unwrap()]);
    let mut child = world.start("echo never");
    let started = world.dir.path().join("slow.started");
    eventually("it lists files", || started.exists());
    eventually("it waits", || !world.alive(&sleep).is_empty());
    let begin = Instant::now();
    // As a terminal does it, so Git gets it as well.
    signal_group(child.id(), libc::SIGINT);
    let mut status = None;
    eventually("it ends", || {
        status = child.try_wait().unwrap();
        status.is_some()
    });
    assert_eq!(status.unwrap().signal(), Some(libc::SIGINT));
    assert!(begin.elapsed() < SOON, "{:?}", begin.elapsed());
    eventually("what Git started ends", || world.alive(&sleep).is_empty());
}

#[test]
fn a_failure_of_the_worker_ends_the_command() {
    let world = World::new();
    world.sh("true");
    let sleep = unique();
    let root = world.root();
    let result = world.sh(&format!(
        "mv {0} {0}.gone; sleep {sleep} & sleep {sleep}",
        root.display()
    ));
    assert_eq!(result.code, 125, "{}", result.stderr);
    eventually("all processes end", || world.alive(&sleep).is_empty());
}

#[test]
fn many_first_runs_at_once_all_work() {
    let world = World::new();
    world.write("repo/file", "two\n");
    world.commit();
    std::thread::scope(|scope| {
        for n in 0..8 {
            let world = &world;
            scope.spawn(move || {
                let result = world.sh(&format!("git rev-list --count HEAD && echo {n}"));
                assert_eq!(result.code, 0, "{}", result.stderr);
                assert_eq!(result.stdout, format!("2\n{n}\n"));
            });
        }
    });
}

/// Put an executable script in this world, and return its path.
pub fn script(world: &World, name: &str, text: &str) -> String {
    world.write(name, text);
    let path = world.dir.path().join(name);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

#[test]
fn a_worker_that_goes_silent_while_it_is_sent_something_is_reported() {
    let mut world = World::new();
    // Takes nothing, so that sending blocks once the pipe is full. Before that it
    // says more often that it is there than anything here waits for.
    let mut ping = Vec::new();
    Sender::new(&mut ping).send(&FromWorker::Ping).unwrap();
    fs::write(world.dir.path().join("pings"), ping.repeat(100)).unwrap();
    world.wrapper = script(
        &world,
        "stuck",
        "#!/bin/sh\nprintf '\\0entrepot worker ready\\n'\ncat \"${0%/*}/pings\"\nexec sleep 60\n",
    );
    let mut child = world
        .entrepot(&["run", "--env", "A", "--env", "B", "--", "true"])
        .env("A", "a".repeat(100_000))
        .env("B", "b".repeat(100_000))
        .spawn()
        .unwrap();
    let begin = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if begin.elapsed() > SILENCE + Duration::from_secs(10) {
            child.kill().unwrap();
            panic!("still waiting for the worker");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let result = finish(child);
    assert_eq!(result.code, 125, "{}", result.stderr);
    assert!(
        result.stderr.contains("stopped answering"),
        "{}",
        result.stderr
    );
}

#[test]
fn an_interrupt_while_the_history_is_sent_is_not_a_failure() {
    use std::os::unix::fs::FileExt as _;
    let world = World::new();
    // Hard to compress, so that there is enough of it to send slowly.
    let noise = fs::File::create(world.repo().join("noise")).unwrap();
    let mut block = blake3::hash(b"noise");
    for i in 0..32_768 {
        noise.write_all_at(block.as_bytes(), i * 32).unwrap();
        block = blake3::hash(block.as_bytes());
    }
    world.commit();
    let sending = world.dir.path().join("sending");
    script(
        &world,
        "bin/git",
        &format!(
            "#!/bin/sh\nPATH=${{PATH#*:}}\ncase \"$*\" in\n*pack-objects*)\n\tgit \"$@\" | while dd bs=4096 count=1 2>/dev/null; do >'{}'; sleep 0.1; done ;;\n*) exec git \"$@\" ;;\nesac\n",
            sending.display()
        ),
    );
    let child = world.start("echo never");
    eventually("the history is being sent", || sending.exists());
    std::thread::sleep(Duration::from_millis(500));
    signal(child.id(), libc::SIGINT);
    let result = finish(child);
    assert_eq!(result.code, 130, "{}", result.stderr);
    assert!(!result.stderr.contains("error"), "{}", result.stderr);
}

/// Runs on the worker in place of the command it gets: changes a file each time
/// the snapshot is done, so that the run starts over. Then it does `rest`, where
/// `$n` counts the attempts.
fn keep_changing(world: &mut World, rest: &str) {
    // What was there before must not look like the end of the snapshot, and the
    // worker must not have the file already.
    world.sh("true");
    let done = world.dir.path().join("home/.cache/entrepot/worktrees");
    fs::remove_dir_all(&done).unwrap();
    world.write("repo/file", "0\n");
    let text = format!(
        "#!/bin/sh\necho >>\"$0.count\"; n=$(grep -c '' \"$0.count\")\n\
         until ls '{done}' 2>/dev/null | grep -qv tmp; do sleep 0.02; done\n\
         rm -r '{done}'; echo \"$n\" >'{file}'\n{rest}\nexec \"$@\"\n",
        done = done.display(),
        file = world.repo().join("file").display(),
    );
    world.wrapper = script(world, "changing", &text);
}

#[test]
fn an_interrupt_ends_all_attempts() {
    let mut world = World::new();
    keep_changing(
        &mut world,
        "if [ \"$n\" -eq 2 ]; then >\"$0.now\"; sleep 1.5; fi",
    );
    let child = world.start("echo never");
    eventually("the second attempt", || {
        world.dir.path().join("changing.now").exists()
    });
    signal(child.id(), libc::SIGINT);
    let result = finish(child);
    assert_eq!(
        (result.code, &*result.stdout),
        (130, ""),
        "{}",
        result.stderr
    );
}

#[test]
fn an_interrupt_in_the_last_attempt_is_not_a_failure() {
    let mut world = World::new();
    // What the worker says about the fifth request arrives late.
    let rest = format!(
        "if [ \"$n\" -eq 5 ]; then\n\
         \"$@\" | tee \"$0.said\" | {{ head -c {}; until [ -e \"$0.go\" ]; do sleep 0.02; done; cat; }}\n\
         exit\nfi",
        MAGIC.len()
    );
    keep_changing(&mut world, &rest);
    let child = world.start("echo never");
    eventually("the worker asks for the file", || {
        let said = fs::read(world.dir.path().join("changing.said")).unwrap_or_default();
        let mut said = said.get(MAGIC.len()..).unwrap_or_default();
        // Up to a message that isn't complete yet.
        std::iter::from_fn(|| receive(&mut said).ok().flatten()).any(|frame| {
            matches!(frame, Frame::Message(FromWorker::Need { files, .. }) if !files.is_empty())
        })
    });
    // So that it can't answer the interrupt first.
    let server = server(&world);
    let stopped = Stopped::new(server);
    signal(child.id(), libc::SIGINT);
    std::thread::sleep(Duration::from_millis(200));
    world.write("changing.go", "");
    let result = finish(child);
    drop(stopped);
    assert_eq!(result.code, 130, "{}", result.stderr);
}

#[test]
fn a_worker_that_never_gets_ready_ends_the_run_even_if_nobody_reads() {
    let mut world = World::new();
    world.wrapper = script(&world, "stuck", "#!/bin/sh\nexec sleep 120\n");
    let (reader, mut writer) = std::io::pipe().unwrap();
    // SAFETY: the pipe is open and stays so.
    unsafe {
        let flags = libc::fcntl(writer.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(writer.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    while writer.write(&[0; 1024]).is_ok() {}
    while writer.write(&[0]).is_ok() {}
    let mut command = world.entrepot(&["run", "--", "true"]);
    let mut child = command.stderr(writer).spawn().unwrap();
    let begin = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if begin.elapsed() > STARTUP + Duration::from_secs(10) {
            child.kill().unwrap();
            panic!("still running");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(child.wait().unwrap().code(), Some(125));
    drop(reader);
}

#[test]
fn an_interrupt_while_tools_are_installed_is_not_a_failure() {
    let world = World::new();
    world.write("repo/mise.toml", "");
    let sleep = unique();
    script(
        &world,
        "worker/.local/bin/mise",
        &format!("#!/bin/sh\n[ \"$1\" != install ] || sleep {sleep}\n"),
    );
    let child = world.start("echo never");
    eventually("tools are being installed", || {
        !world.alive(&sleep).is_empty()
    });
    signal(child.id(), libc::SIGINT);
    let result = finish(child);
    assert_eq!(result.code, 130, "{}", result.stderr);
    assert!(!result.stderr.contains("error"), "{}", result.stderr);
}

#[test]
fn a_worker_that_never_gets_ready_is_reported() {
    let mut world = World::new();
    world.wrapper = script(&world, "stuck", "#!/bin/sh\nexec sleep 120\n");
    let mut child = world.start("true");
    let begin = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if begin.elapsed() > STARTUP + Duration::from_secs(10) {
            child.kill().unwrap();
            panic!("still waiting for the worker");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let result = finish(child);
    assert_eq!(result.code, 125, "{}", result.stderr);
    assert!(
        result.stderr.contains("did not get ready"),
        "{}",
        result.stderr
    );
}

#[test]
fn a_worktree_that_is_newer_than_the_request_keeps_its_copy() {
    let mut world = World::new();
    world.sh("true");
    // This run stops after it is ready, when it reads its settings.
    let settings = world.dir.path().join("worker/.config/entrepot/worker.toml");
    let text = fs::read(&settings).unwrap();
    fs::remove_file(&settings).unwrap();
    let name = CString::new(settings.as_os_str().as_bytes()).unwrap();
    // SAFETY: it is a string that ends with a zero byte.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let sent = world.dir.path().join("sent");
    world.wrapper = script(
        &world,
        "record",
        &format!("#!/bin/sh\ntee '{}' | \"$@\"\n", sent.display()),
    );
    let marker = unique();
    let early = world.start(&format!("echo {marker}"));
    let mut waiting = None;
    eventually("it reads its settings", || {
        waiting = fs::File::options()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&settings)
            .ok();
        waiting.is_some()
    });
    // With the list of worktrees.
    eventually("the request is sent", || {
        let sent = fs::read(&sent).unwrap_or_default();
        String::from_utf8_lossy(&sent).contains(&marker)
    });

    world.wrapper.clear();
    fs::remove_file(&settings).unwrap();
    fs::write(&settings, &text).unwrap();
    world.git(&["worktree", "add", "-q", "../newer"]);
    let newer = |script: &str| {
        let mut command = world.entrepot(&["run", "--", "sh", "-c", script]);
        command
            .current_dir(world.dir.path().join("newer"))
            .process_group(0);
        command
    };
    let gate = world.dir.path().join("running");
    let first = newer(&format!("touch '{}'; {}", gate.display(), world.gate()))
        .spawn()
        .unwrap();
    eventually("the newer worktree's command runs", || gate.exists());

    waiting.unwrap().write_all(&text).unwrap();
    let early = finish(early);
    assert_eq!(early.stdout, format!("{marker}\n"), "{}", early.stderr);
    // It still has its copy, so another run there has to wait for it.
    let mut second = newer("true").spawn().unwrap();
    let _err = read_until(&mut second, "waiting for another run in this worktree");
    world.open_gate();
    assert_eq!(finish(first).code, 0);
    assert!(second.wait().unwrap().success());
}

#[test]
fn a_worker_of_another_kind_is_refused() {
    let mut world = World::new();
    script(&world, "other/uname", "#!/bin/sh\necho Plan9 mips\n");
    let text = format!(
        "#!/bin/sh\nfor a; do shift; case $a in PATH=*) a=PATH={}:${{a#PATH=}};; esac; \
         set -- \"$@\" \"$a\"; done\nexec \"$@\"\n",
        world.dir.path().join("other").display()
    );
    world.wrapper = script(&world, "elsewhere", &text);
    let result = world.sh("echo never");
    assert_eq!((result.code, &*result.stdout), (125, ""));
    assert!(
        result.stderr.contains("it runs Plan9 mips"),
        "{}",
        result.stderr
    );
}
