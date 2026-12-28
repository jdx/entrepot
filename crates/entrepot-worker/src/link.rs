//! The connection to the machine that asked for the run.

use entrepot_core::Hash;
use entrepot_core::protocol::{
    Frame, FromWorker, HEARTBEAT, SILENCE, Sender, Stream, ToWorker, receive,
};
use eyre::{Result, bail};
use std::fs::File;
use std::io::{self, Read};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Why a run ends before its command does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// The person or program at the other end interrupted it.
    Signal(i32),
    /// Nobody is there any more.
    Gone,
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Stop::Signal(signal) => write!(f, "stopped by signal {signal}"),
            Stop::Gone => write!(f, "the connection was lost"),
        }
    }
}

impl std::error::Error for Stop {}

#[derive(Debug, Default)]
struct State {
    stops: Vec<Stop>,
    closed: Vec<Stream>,
    /// When the reader began to wait for the frame it doesn't have yet.
    waiting_since: Option<Instant>,
}

pub struct Link {
    pub sender: Sender<File>,
    state: Mutex<State>,
}

/// What the other end sends, apart from what [`Link`] takes care of.
#[derive(Debug)]
pub enum Incoming {
    Message(ToWorker),
    Data(Vec<u8>),
}

impl Link {
    pub fn start(mut input: File, output: File) -> (Arc<Self>, Receiver<Incoming>) {
        let link = Arc::new(Self {
            sender: Sender::new(output),
            state: Mutex::default(),
        });
        // Bounded, so that a slow disk slows the sender down.
        let (tx, rx) = mpsc::sync_channel(8);
        let reader = Arc::clone(&link);
        std::thread::spawn(move || {
            let _ = reader.read(&mut input, &tx);
            reader.stop(Stop::Gone);
        });
        let beat = Arc::clone(&link);
        std::thread::spawn(move || {
            while beat.sender.send(&FromWorker::Ping).is_ok() {
                std::thread::sleep(HEARTBEAT);
            }
        });
        (link, rx)
    }

    fn read(&self, input: &mut File, tx: &SyncSender<Incoming>) -> Result<()> {
        loop {
            self.state.lock().unwrap().waiting_since = Some(Instant::now());
            let frame = receive::<ToWorker>(input)?;
            self.state.lock().unwrap().waiting_since = None;
            match frame {
                None => return Ok(()),
                Some(Frame::Message(ToWorker::Ping)) => {}
                Some(Frame::Message(ToWorker::Signal(signal))) => self.stop(Stop::Signal(signal)),
                Some(Frame::Message(ToWorker::CloseOutput(stream))) => {
                    self.state.lock().unwrap().closed.push(stream);
                }
                Some(Frame::Message(message)) => tx.send(Incoming::Message(message))?,
                Some(Frame::Data(data)) => tx.send(Incoming::Data(data))?,
                Some(Frame::Output(..)) => bail!("unexpected output"),
            }
        }
    }

    pub fn stop(&self, stop: Stop) {
        self.state.lock().unwrap().stops.push(stop);
    }

    /// All reasons to stop so far, oldest first.
    pub fn stops(&self) -> Vec<Stop> {
        let state = self.state.lock().unwrap();
        let mut stops = state.stops.clone();
        if state.waiting_since.is_some_and(|t| t.elapsed() > SILENCE) {
            stops.push(Stop::Gone);
        }
        stops
    }

    /// Fails once there is a reason to stop.
    pub fn check(&self) -> Result<()> {
        match self.stops().first() {
            Some(stop) => Err((*stop).into()),
            None => Ok(()),
        }
    }

    pub fn is_closed(&self, stream: Stream) -> bool {
        self.state.lock().unwrap().closed.contains(&stream)
    }

    pub fn status(&self, message: impl Into<String>) {
        // A lost connection shows up in `check`.
        let _ = self.sender.send(&FromWorker::Status(message.into()));
    }
}

/// The next message, while the snapshot is being sent.
pub fn next(link: &Link, rx: &Receiver<Incoming>) -> Result<Incoming> {
    loop {
        link.check()?;
        match rx.recv_timeout(std::time::Duration::from_millis(500)) {
            Ok(incoming) => return Ok(incoming),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Stop::Gone.into()),
        }
    }
}

/// Bytes of one file or pack, out of the frames that carry them.
pub struct DataReader<'a> {
    pub link: &'a Link,
    pub rx: &'a Receiver<Incoming>,
    buffer: Vec<u8>,
    at: usize,
    ended: bool,
}

impl<'a> DataReader<'a> {
    pub fn new(link: &'a Link, rx: &'a Receiver<Incoming>) -> Self {
        Self {
            link,
            rx,
            buffer: Vec::new(),
            at: 0,
            ended: false,
        }
    }

    /// Exactly `size` bytes into `file`. Returns their hash.
    pub fn copy_to(&mut self, file: &mut File, size: u64) -> Result<Hash> {
        let mut hasher = blake3::Hasher::new();
        let mut left = size;
        while left > 0 {
            let Incoming::Data(data) = next(self.link, self.rx)? else {
                bail!("a file ended early");
            };
            if data.len() as u64 > left {
                bail!("a file is longer than announced");
            }
            left -= data.len() as u64;
            hasher.update(&data);
            io::Write::write_all(file, &data)?;
        }
        Ok(Hash(*hasher.finalize().as_bytes()))
    }
}

/// Reads until [`ToWorker::PackEnd`].
impl Read for DataReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.at == self.buffer.len() && !self.ended {
            match next(self.link, self.rx).map_err(io::Error::other)? {
                Incoming::Data(data) => {
                    self.buffer = data;
                    self.at = 0;
                }
                Incoming::Message(ToWorker::PackEnd) => self.ended = true,
                Incoming::Message(_) => return Err(io::Error::other("a pack ended early")),
            }
        }
        let n = out.len().min(self.buffer.len() - self.at);
        out[..n].copy_from_slice(&self.buffer[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}
