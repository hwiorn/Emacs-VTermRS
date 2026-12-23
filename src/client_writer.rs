//! Output queue for one session-server client.
//!
//! Publishers never write to the socket themselves, so a client that stops
//! reading neither blocks the others nor loses its connection. Screen frames
//! are state: when a client falls behind they are skipped, and once its queue
//! has drained the owner is asked for a full snapshot that replaces them.
//! Everything else (replies, events, raw output) is delivered in order.

use std::collections::VecDeque;
use std::io::{ErrorKind, Write};
use std::net::Shutdown;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::net::TcpStream as IpcStream;
#[cfg(unix)]
use std::os::unix::net::UnixStream as IpcStream;

/// Frames are skipped while more than this is waiting.
const FRAME_LIMIT: usize = 256 * 1024;
/// Other messages wait for room above this.
const RELIABLE_LIMIT: usize = 1024 * 1024;
/// Give up on a reliable message when the client reads nothing for this long.
const STALL_LIMIT: Duration = Duration::from_secs(5);
/// How long a closing connection may take to accept the rest of its queue.
const CLOSE_LIMIT: Duration = Duration::from_secs(2);
/// Wake-up interval of a blocked socket write, to notice `abort`.
const WRITE_TICK: Duration = Duration::from_millis(200);
/// Largest single write. A blocking write returns only when all of it is
/// accepted, so this bounds how long progress goes unnoticed.
const WRITE_CHUNK: usize = 16 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Frames {
    Flowing,
    /// Frames were skipped; a snapshot is due when the queue is empty.
    Skipped,
    /// The snapshot was requested. Frames published before it are part of it.
    SnapshotRequested,
}

struct State {
    queue: VecDeque<Vec<u8>>,
    /// Bytes queued or being written.
    pending: usize,
    frames: Frames,
    closing: Option<Instant>,
    failed: bool,
    last_progress: Instant,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn fail(&self) {
        self.lock().failed = true;
        self.changed.notify_all();
    }
}

pub struct ClientWriter {
    shared: Arc<Shared>,
    stream: IpcStream,
}

fn disconnected() -> std::io::Error {
    std::io::Error::new(ErrorKind::BrokenPipe, "client is not reading")
}

impl ClientWriter {
    /// Start the writer thread. `request_snapshot` runs on that thread when
    /// skipped frames must be replaced; it must not block, and should lead to a
    /// `send_snapshot` call.
    pub fn new(
        stream: IpcStream,
        request_snapshot: impl Fn() + Send + 'static,
    ) -> std::io::Result<Self> {
        let output = stream.try_clone()?;
        output.set_write_timeout(Some(WRITE_TICK))?;
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                queue: VecDeque::new(),
                pending: 0,
                frames: Frames::Flowing,
                closing: None,
                failed: false,
                last_progress: Instant::now(),
            }),
            changed: Condvar::new(),
        });
        let thread_shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("vtermrs-client-writer".to_string())
            .spawn(move || {
                run(&thread_shared, &output, request_snapshot);
                thread_shared.fail();
                let _ = output.shutdown(Shutdown::Both);
            })?;
        Ok(Self { shared, stream })
    }

    fn push(&self, state: &mut State, bytes: Vec<u8>) {
        if state.pending == 0 {
            state.last_progress = Instant::now();
        }
        state.pending += bytes.len();
        state.queue.push_back(bytes);
        self.shared.changed.notify_all();
    }

    /// Queue a message that must not be lost, waiting for room if necessary.
    pub fn send(&self, bytes: Vec<u8>) -> std::io::Result<()> {
        let mut state = self.shared.lock();
        while !state.failed && state.pending > 0 && state.pending + bytes.len() > RELIABLE_LIMIT {
            let waited = state.last_progress.elapsed();
            if waited >= STALL_LIMIT {
                return Err(disconnected());
            }
            state = self
                .shared
                .changed
                .wait_timeout(state, STALL_LIMIT - waited)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        if state.failed {
            return Err(disconnected());
        }
        self.push(&mut state, bytes);
        Ok(())
    }

    /// Whether frames are currently skipped, so building one can be avoided.
    pub fn skips_frames(&self) -> bool {
        self.shared.lock().frames != Frames::Flowing
    }

    /// Queue a screen frame, or skip it when the client has fallen behind.
    pub fn send_frame(&self, bytes: Vec<u8>) -> std::io::Result<()> {
        let mut state = self.shared.lock();
        if state.failed {
            return Err(disconnected());
        }
        if state.frames != Frames::Flowing {
            return Ok(());
        }
        if state.pending > 0 && state.pending + bytes.len() > FRAME_LIMIT {
            state.frames = Frames::Skipped;
            self.shared.changed.notify_all();
            return Ok(());
        }
        self.push(&mut state, bytes);
        Ok(())
    }

    /// Queue a full screen, after which frames flow again. The caller must
    /// prevent frames from being published between taking and sending it.
    pub fn send_snapshot(&self, bytes: Vec<u8>) -> std::io::Result<()> {
        self.send(bytes)?;
        self.shared.lock().frames = Frames::Flowing;
        Ok(())
    }

    /// Disconnect now, discarding what is still queued.
    pub fn abort(&self) {
        self.shared.fail();
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

impl Drop for ClientWriter {
    /// The writer thread delivers the rest of the queue, then disconnects.
    fn drop(&mut self) {
        self.shared.lock().closing = Some(Instant::now());
        self.shared.changed.notify_all();
    }
}

fn run(shared: &Shared, mut output: &IpcStream, request_snapshot: impl Fn()) {
    loop {
        let bytes = {
            let mut state = shared.lock();
            loop {
                if state.failed {
                    return;
                }
                if let Some(bytes) = state.queue.pop_front() {
                    break bytes;
                }
                if state.closing.is_some() {
                    return;
                }
                if state.frames == Frames::Skipped {
                    state.frames = Frames::SnapshotRequested;
                    drop(state);
                    request_snapshot();
                    state = shared.lock();
                    continue;
                }
                state = shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
        };
        let mut written = 0;
        while written < bytes.len() {
            let end = bytes.len().min(written + WRITE_CHUNK);
            let result = output.write(&bytes[written..end]);
            let mut state = shared.lock();
            match result {
                Ok(0) => return,
                Ok(n) => {
                    written += n;
                    state.pending -= n;
                    state.last_progress = Instant::now();
                    shared.changed.notify_all();
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    let closing_too_long = state
                        .closing
                        .is_some_and(|since| since.max(state.last_progress).elapsed() > CLOSE_LIMIT);
                    if state.failed || closing_too_long {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Read;
    use std::sync::mpsc;

    fn pair() -> (ClientWriter, IpcStream, mpsc::Receiver<()>) {
        let (server, client) = IpcStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let writer = ClientWriter::new(server, move || {
            let _ = tx.send(());
        })
        .unwrap();
        (writer, client, rx)
    }

    #[test]
    fn stalled_client_skips_frames_then_gets_snapshot() {
        let (writer, mut client, snapshot_due) = pair();
        for _ in 0..100 {
            writer.send_frame(vec![b'f'; 64 * 1024]).unwrap();
        }
        assert!(writer.skips_frames());
        writer.send(b"event".to_vec()).unwrap();
        assert!(snapshot_due.try_recv().is_err(), "queue is not drained yet");

        let reader = std::thread::spawn(move || {
            let mut all = Vec::new();
            client.read_to_end(&mut all).unwrap();
            all
        });
        snapshot_due.recv_timeout(Duration::from_secs(5)).unwrap();
        writer.send_frame(b"stale".to_vec()).unwrap();
        writer.send_snapshot(b"snapshot".to_vec()).unwrap();
        writer.send_frame(b"next".to_vec()).unwrap();
        drop(writer);

        let all = reader.join().unwrap();
        let frames = all.iter().take_while(|&&b| b == b'f').count();
        // The socket takes some more, about 200 KB on Linux.
        assert!(frames % (64 * 1024) == 0 && frames <= 3 * FRAME_LIMIT, "{frames}");
        assert_eq!(&all[frames..], b"eventsnapshotnext");
    }

    #[test]
    fn reliable_messages_wait_for_a_slow_client() {
        let (writer, mut client, _rx) = pair();
        let reader = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(700));
            let mut all = Vec::new();
            client.read_to_end(&mut all).unwrap();
            all.len()
        });
        for _ in 0..30 {
            writer.send(vec![b'x'; 100 * 1024]).unwrap();
        }
        drop(writer);
        assert_eq!(reader.join().unwrap(), 30 * 100 * 1024);
    }

    #[test]
    fn slow_but_reading_client_is_not_disconnected() {
        let (writer, mut client, _rx) = pair();
        let reader = std::thread::spawn(move || {
            // About 8 seconds for the first message.
            let mut chunk = [0u8; 4096];
            let mut total = 0;
            while total < 900_000 {
                match client.read(&mut chunk) {
                    Ok(n) if n > 0 => total += n,
                    other => panic!("disconnected after {total} bytes: {other:?}"),
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            let mut rest = Vec::new();
            client.read_to_end(&mut rest).unwrap();
            total + rest.len()
        });
        writer.send(vec![b'x'; 900_000]).unwrap();
        writer.send(vec![b'y'; 200_000]).unwrap();
        drop(writer);
        assert_eq!(reader.join().unwrap(), 1_100_000);
    }

    #[test]
    fn abort_unblocks_and_disconnects() {
        let (writer, mut client, _rx) = pair();
        writer.send(vec![b'x'; 512 * 1024]).unwrap();
        writer.abort();
        assert!(writer.send(b"late".to_vec()).is_err());
        let mut all = Vec::new();
        client.read_to_end(&mut all).unwrap();
        assert!(all.len() < 512 * 1024);
    }
}
