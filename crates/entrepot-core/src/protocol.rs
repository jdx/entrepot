//! What the two machines say to each other over one SSH connection.
//!
//! Both ends are always the same build: the client copies itself to the worker.
//! So the format can change freely and needs no version negotiation.

use crate::{Hash, Manifest, RelPath};
use jdx_err::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The worker's first bytes. Anything before them came from the login shell.
pub const MAGIC: &[u8] = b"\0entrepot worker ready\n";
/// The login shell's answer when this build isn't on the worker yet, followed
/// by the output of `uname -sm` and a newline.
pub const NEED_BINARY: &[u8] = b"\0entrepot needs binary ";

/// How often each end says that it is still there.
pub const HEARTBEAT: Duration = Duration::from_secs(if cfg!(debug_assertions) { 2 } else { 5 });
/// How long an end may be silent before the other gives up on it. Debug builds
/// are less patient, so that tests don't take minutes.
pub const SILENCE: Duration = Duration::from_secs(if cfg!(debug_assertions) { 10 } else { 30 });

/// How long the worker may take for one step before it is ready. More than
/// [`SILENCE`], since its login shell may do slow things first, or someone has
/// to touch a security key.
pub const STARTUP: Duration = Duration::from_secs(if cfg!(debug_assertions) { 10 } else { 60 });

/// Far above any real manifest; a larger length means the stream is corrupt.
const MAX_FRAME: u32 = 1 << 30;
/// How much file, pack or output data goes in one frame.
pub const CHUNK: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    /// Names the project on the worker: its directory's name and a hash of
    /// where it is on which machine.
    pub id: String,
    /// The directory name the copy gets, since some tools print it.
    pub name: String,
}

/// The parts of the repository that commands ask Git about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitState {
    /// The branch, such as `refs/heads/main`; none when HEAD is detached.
    pub branch: Option<String>,
    /// None in a repository without commits.
    pub commit: Option<String>,
    /// Tags that can be reached from HEAD, as object and ref name.
    pub tags: Vec<(String, String)>,
    /// `git ls-files -v --stage -z`: what is staged. Files that were added with
    /// `git add -N` have the tag `N`.
    pub index: Vec<u8>,
    /// Every object the worker must have, with everything it refers to.
    pub tips: Vec<String>,
    /// The `shallow` file of a repository with cut-off history, else empty.
    pub shallow: Vec<u8>,
    /// Ignore rules that aren't in the worktree, lowest precedence first.
    pub excludes: Vec<u8>,
    /// The few settings that change how Git compares files.
    pub config: Vec<(String, String)>,
    pub object_format: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    pub argv: Vec<Vec<u8>>,
    /// Where in the worktree to run it; none for its root.
    pub cwd: Option<RelPath>,
    pub env: Vec<(Vec<u8>, Vec<u8>)>,
    pub umask: u32,
    /// The soft limit on open files.
    pub open_files: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRequest {
    pub project: Project,
    /// Which of the project's worktrees this is.
    pub worktree: String,
    /// The project's worktrees that still exist.
    pub live_worktrees: Vec<String>,
    pub manifest: Manifest,
    pub git: GitState,
    pub command: Command,
    /// Start from an empty copy.
    pub fresh: bool,
    /// Relay bounded CLX/1 frames separately from command output.
    pub progress: bool,
    /// Fail instead of waiting longer than this for the copy and a slot.
    pub max_wait: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    Run(Box<RunRequest>),
    /// Delete copies of the project that no run uses.
    Clean {
        project: Project,
        /// Only this worktree's, or those of all worktrees.
        worktree: Option<String>,
    },
    /// Say how many runs are going on or waiting.
    Queue,
    /// Keep a slot until the connection closes.
    Hold {
        /// Before all that wait, except others like this.
        first: bool,
        max_wait: Option<Duration>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToWorker {
    Request(Request),
    /// A file's bytes follow as [`Frame::Data`], `size` of them.
    Blob {
        hash: Hash,
        size: u64,
    },
    /// A Git pack follows as [`Frame::Data`], until [`ToWorker::PackEnd`].
    Pack,
    PackEnd,
    /// Everything the worker asked for has been sent.
    Sent,
    Signal(i32),
    /// Nobody reads this output any more.
    CloseOutput(Stream),
    Ping,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stream {
    Stdout,
    Stderr,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FromWorker {
    Need {
        /// Positions in the manifest.
        files: Vec<u32>,
        tips: Vec<String>,
        /// Commits that are there with their whole history.
        have: Vec<String>,
    },
    /// The snapshot is on the worker: changes from here on don't affect the run.
    Stored,
    /// Something worth telling a person, such as what the run is waiting for.
    Status(String),
    Started(Started),
    Exit(Exit),
    /// entrepot, not the command, failed.
    Failed(String),
    /// Like `Failed`, after `Started`, but the command certainly didn't start.
    NotStarted(String),
    /// Like `Failed`, before `Started`, and because of what this machine lacks.
    /// Another one may be able to run the command.
    Unsuitable(String),
    Cleaned(Cleaned),
    Queue(u32),
    /// The slot is taken, and nothing else runs in it.
    Granted,
    Ping,
    Progress(Vec<u8>),
    /// The previously announced lock or capacity wait ended.
    WaitEnded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cleaned {
    /// How many copies were deleted.
    pub copies: u32,
    /// What that freed.
    pub bytes: u64,
    /// Copies that should have been deleted, but are in use.
    pub in_use: u32,
    /// Copies that belong to other worktrees than the one that was asked for.
    pub others: u32,
}

/// How the run began, for `--verbose`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Started {
    pub new_copy: bool,
    pub written: u64,
    pub deleted: u64,
    pub waited: Duration,
    pub prepared: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Exit {
    Code(i32),
    Signal(i32),
}

impl Exit {
    /// The exit code a shell would report.
    pub fn code(self) -> i32 {
        match self {
            Exit::Code(code) => code,
            Exit::Signal(signal) => 128 + signal,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Frame<M> {
    Message(M),
    Data(Vec<u8>),
    Output(Stream, Vec<u8>),
}

const TAG_MESSAGE: u8 = 0;
const TAG_DATA: u8 = 1;
const TAG_STDOUT: u8 = 2;
const TAG_STDERR: u8 = 3;

/// Sends frames; threads can share it.
pub struct Sender<W>(Mutex<W>);

impl<W: Write> Sender<W> {
    pub fn new(writer: W) -> Self {
        Self(Mutex::new(writer))
    }

    fn frame(&self, tag: u8, payload: &[u8]) -> io::Result<()> {
        let len = u32::try_from(payload.len())
            .ok()
            .filter(|len| *len <= MAX_FRAME)
            .ok_or_else(|| io::Error::other("the snapshot has too many files to send"))?;
        let mut writer = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut frame = Vec::with_capacity(5 + payload.len());
        frame.push(tag);
        frame.extend(len.to_le_bytes());
        frame.extend(payload);
        writer.write_all(&frame)?;
        writer.flush()
    }

    pub fn send(&self, message: &impl Serialize) -> io::Result<()> {
        self.frame(
            TAG_MESSAGE,
            &postcard::to_stdvec(message).map_err(io::Error::other)?,
        )
    }

    pub fn data(&self, data: &[u8]) -> io::Result<()> {
        self.frame(TAG_DATA, data)
    }

    pub fn output(&self, stream: Stream, data: &[u8]) -> io::Result<()> {
        let tag = match stream {
            Stream::Stdout => TAG_STDOUT,
            Stream::Stderr => TAG_STDERR,
        };
        self.frame(tag, data)
    }
}

/// Tells how long the other end has been silent.
#[derive(Debug, Clone, Default)]
pub struct Silence(Arc<Mutex<Option<Instant>>>);

impl Silence {
    /// Whether nothing came for so long that nobody can be there any more. Only
    /// time spent waiting counts, not what the reader does in between.
    pub fn is_too_long(&self) -> bool {
        let since = *self.0.lock().unwrap_or_else(|e| e.into_inner());
        since.is_some_and(|since| since.elapsed() > SILENCE)
    }

    fn set(&self, since: Option<Instant>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = since;
    }
}

/// Reads from the other end. Every byte counts as a sign of life: on a slow
/// connection, one message can take longer than [`SILENCE`].
pub struct Listener<R> {
    pub reader: R,
    pub silence: Silence,
}

impl<R: Read> Read for Listener<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.silence.set(Some(Instant::now()));
        let result = self.reader.read(buffer);
        self.silence.set(None);
        result
    }
}

/// Read the next frame; none when the other end closed the connection between
/// two frames.
pub fn receive<M: for<'de> Deserialize<'de>>(reader: &mut impl Read) -> Result<Option<Frame<M>>> {
    let mut header = [0; 5];
    loop {
        match reader.read(&mut header[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    reader.read_exact(&mut header[1..])?;
    let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]);
    if len > MAX_FRAME {
        bail!("the connection carried something that isn't entrepot's");
    }
    let mut payload = Vec::new();
    reader.take(u64::from(len)).read_to_end(&mut payload)?;
    if payload.len() != len as usize {
        let message = "the connection ended in the middle of a message";
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, message).into());
    }
    Ok(Some(match header[0] {
        TAG_MESSAGE => {
            Frame::Message(postcard::from_bytes(&payload).wrap_err("unreadable message")?)
        }
        TAG_DATA => Frame::Data(payload),
        TAG_STDOUT => Frame::Output(Stream::Stdout, payload),
        TAG_STDERR => Frame::Output(Stream::Stderr, payload),
        _ => bail!("the connection carried something that isn't entrepot's"),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(bytes: &[u8]) -> Vec<Frame<ToWorker>> {
        let mut reader = bytes;
        std::iter::from_fn(|| receive(&mut reader).unwrap()).collect()
    }

    #[test]
    fn frames_come_back_as_sent() {
        let mut bytes = Vec::new();
        {
            let sender = Sender::new(&mut bytes);
            sender.send(&ToWorker::Signal(2)).unwrap();
            sender.data(b"abc").unwrap();
            sender.output(Stream::Stderr, b"").unwrap();
        }
        assert_eq!(
            all(&bytes),
            [
                Frame::Message(ToWorker::Signal(2)),
                Frame::Data(b"abc".to_vec()),
                Frame::Output(Stream::Stderr, vec![]),
            ]
        );
    }

    #[test]
    fn a_cut_connection_is_an_error_but_a_closed_one_is_not() {
        let mut bytes = Vec::new();
        Sender::new(&mut bytes).data(b"abcdef").unwrap();
        for cut in 1..bytes.len() {
            let error = receive::<ToWorker>(&mut &bytes[..cut]).unwrap_err();
            // Not a mistake in the protocol.
            assert!(error.is::<io::Error>(), "{cut}");
        }
        assert!(receive::<ToWorker>(&mut &bytes[..0]).unwrap().is_none());
    }

    #[test]
    fn exit_codes_follow_the_shell() {
        assert_eq!(Exit::Code(3).code(), 3);
        assert_eq!(Exit::Signal(9).code(), 137);
    }
}
