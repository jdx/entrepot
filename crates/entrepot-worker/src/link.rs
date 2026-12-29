//! The connection to the machine that asked for the run.

use entrepot_core::Hash;
use entrepot_core::protocol::{
    Frame, FromWorker, HEARTBEAT, Listener, Sender, Silence, Stream, ToWorker, receive,
};
use jdx_err::{Result, bail};
use std::fs::File;
use std::io::{self, Read};
use std::mem::ManuallyDrop;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};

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
}

pub struct Link {
    pub sender: Sender<File>,
    state: Mutex<State>,
    silence: Silence,
}

/// What the other end sends, apart from what [`Link`] takes care of.
#[derive(Debug)]
pub enum Incoming {
    Message(ToWorker),
    Data(Vec<u8>),
}

impl Link {
    pub fn start(input: File, output: File) -> (Arc<Self>, Receiver<Incoming>) {
        let link = Arc::new(Self {
            sender: Sender::new(output),
            state: Mutex::default(),
            silence: Silence::default(),
        });
        // Never closed: `hang_up` puts something else in its place, maybe while
        // the thread below ends. Closing it then would close that.
        let mut input = ManuallyDrop::new(Listener {
            reader: input,
            silence: link.silence.clone(),
        });
        // Bounded, so that a slow disk slows the sender down.
        let (tx, rx) = mpsc::sync_channel(8);
        let reader = Arc::clone(&link);
        std::thread::spawn(move || {
            let _ = reader.read(&mut *input, &tx);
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

    fn read(&self, input: &mut impl Read, tx: &SyncSender<Incoming>) -> Result<()> {
        loop {
            match receive::<ToWorker>(input)? {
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
        let mut stops = self.state.lock().unwrap().stops.clone();
        if self.silence.is_too_long() {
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

#[cfg(test)]
mod tests {
    use super::*;
    use entrepot_core::protocol::SILENCE;
    use std::io::Write as _;
    use std::os::fd::OwnedFd;
    use std::time::Duration;

    #[test]
    fn a_message_that_arrives_slowly_is_not_silence() {
        let mut bytes = Vec::new();
        Sender::new(&mut bytes)
            .send(&ToWorker::Signal(libc::SIGINT))
            .unwrap();
        Sender::new(&mut bytes).data(&[7; 100]).unwrap();
        let (input, mut client) = io::pipe().unwrap();
        // The signal, and the length of the data.
        let (first, rest) = bytes.split_at(bytes.len() - 100);
        client.write_all(first).unwrap();
        let null = File::options().write(true).open("/dev/null").unwrap();
        let (link, rx) = Link::start(File::from(OwnedFd::from(input)), null);
        let pieces = u32::try_from(rest.len() / 10).unwrap();
        for piece in rest.chunks(10) {
            std::thread::sleep(SILENCE * 12 / 10 / pieces);
            assert_eq!(link.stops(), [Stop::Signal(libc::SIGINT)]);
            client.write_all(piece).unwrap();
        }
        let received = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(received, Incoming::Data(data) if data == [7; 100]));
        assert_eq!(link.stops(), [Stop::Signal(libc::SIGINT)]);
    }
}
