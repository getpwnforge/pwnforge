// backend/crates/services/src/transfer.rs

//! The bytes of one file between a client and the store, one chunk at a time:
//! neither side is read faster than the other takes, so a transfer holds a
//! few chunks whatever the size of the file.
//!
//! Both ways the bytes are counted and hashed as they pass, and the size
//! announced is only what they are checked against. Going up, a file that is
//! not whole is an error. Going down, the last chunk leaves once the hash of
//! the whole is the one recorded: an object changed in the store ends in a cut
//! connection, never in a file that looks complete.
//!
//! No access is checked here, nor any row read: that is `attachment_service`.
//! No error holds a byte of the file.

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
pub use http_body::Frame;
use http_body::{Body, SizeHint};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout, timeout_at};

use crate::storage_service::{Bucket, ObjectStore, ObjectStream, StorageError};

/// What `infer` is given: every signature it knows is within it.
const HEAD_BYTES: usize = 8 * 1024;

/// How slow a transfer may be, on the client's side and on the store's.
#[derive(Debug, Clone, Copy)]
pub struct Pace {
    /// The longest one side may go without giving or taking a byte.
    pub idle: Duration,
    /// Given to every transfer, on top of what its size allows.
    pub grace: Duration,
    /// The rate below which a transfer ends up cut. Without it, one byte
    /// every `idle` would hold a slot for years.
    pub floor_bytes_per_sec: u64,
}

impl Pace {
    /// 50 MiB in 14 minutes at worst.
    pub const DEFAULT: Self = Self {
        idle: Duration::from_secs(30),
        grace: Duration::from_secs(30),
        floor_bytes_per_sec: 64 * 1024,
    };

    fn clock(self, len: u64) -> Clock {
        let allowed = Duration::from_secs(len / self.floor_bytes_per_sec.max(1));
        Clock {
            idle: self.idle,
            end: Instant::now() + self.grace + allowed,
        }
    }
}

struct Clock {
    idle: Duration,
    end: Instant,
}

impl Clock {
    /// When the step that starts now has to be over.
    fn step(&self) -> Instant {
        self.end.min(Instant::now() + self.idle)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TransferError {
    #[error("the body does not have the size it announced")]
    SizeMismatch,

    /// The client gave or took nothing for `Pace::idle`, or was too slow for
    /// the size of the file.
    #[error("the client stopped")]
    ClientStalled,

    #[error("the client went away")]
    ClientGone,

    /// Its own error is logged where it came up.
    #[error(transparent)]
    Store(#[from] StorageError),

    #[error("the object store stopped")]
    StoreStalled,

    /// The object has the size of the file, and other bytes.
    #[error("the object is not the file that was sent")]
    Altered,
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// A body whose bytes come through a channel, for the store to read on the way
/// up and for the client on the way down.
///
/// It announces its size, and ends well only once that many bytes went
/// through. If its sender goes away before, it ends in an error: hyper then
/// cuts the connection, and the other side sees a transfer that failed.
pub struct ChannelBody {
    chunks: mpsc::Receiver<Bytes>,
    left: u64,
    cut: Arc<AtomicBool>,
}

/// A body of exactly `len` bytes, and what feeds it. One chunk waits in
/// between: the sender is as slow as the reader.
pub fn channel_body(len: u64) -> (mpsc::Sender<Bytes>, ChannelBody) {
    let (sender, chunks) = mpsc::channel(1);
    let body = ChannelBody {
        chunks,
        left: len,
        cut: Arc::default(),
    };
    (sender, body)
}

impl ChannelBody {
    /// How many bytes are still to come.
    pub fn left(&self) -> u64 {
        self.left
    }

    /// Set once the body ended in an error. That error is ours and not the
    /// reader's, which cannot tell.
    pub(crate) fn cut(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cut)
    }
}

impl Body for ChannelBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        if self.left == 0 || self.cut.load(Ordering::Acquire) {
            return Poll::Ready(None);
        }
        match std::task::ready!(self.chunks.poll_recv(cx)) {
            Some(chunk) if chunk.len() as u64 <= self.left => {
                self.left -= chunk.len() as u64;
                Poll::Ready(Some(Ok(Frame::data(chunk))))
            }
            _ => {
                self.cut.store(true, Ordering::Release);
                Poll::Ready(Some(Err("the transfer was cut".into())))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.left == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}

/// A body on loan to whoever handles the request. It comes back when they drop
/// it, read to its end or not.
pub struct Lent<B> {
    body: Option<B>,
    back: Arc<Mutex<Option<B>>>,
}

/// Where a `Lent` body comes back.
pub struct Loan<B>(Arc<Mutex<Option<B>>>);

pub fn lend<B: Body + Unpin>(body: B) -> (Lent<B>, Loan<B>) {
    let back = Arc::default();
    let loan = Loan(Arc::clone(&back));
    let body = Some(body);
    (Lent { body, back }, loan)
}

impl<B> Drop for Lent<B> {
    fn drop(&mut self) {
        *self.back.lock().unwrap_or_else(PoisonError::into_inner) = self.body.take();
    }
}

impl<B: Body + Unpin> Body for Lent<B> {
    type Data = B::Data;
    type Error = B::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<B::Data>, B::Error>>> {
        match &mut self.body {
            Some(body) => Pin::new(body).poll_frame(cx),
            None => Poll::Ready(None),
        }
    }

    fn is_end_stream(&self) -> bool {
        self.body.as_ref().is_none_or(Body::is_end_stream)
    }

    fn size_hint(&self) -> SizeHint {
        self.body.as_ref().map(Body::size_hint).unwrap_or_default()
    }
}

impl<B: Body + Unpin> Loan<B> {
    /// The body, once dropped, if there is still something to read in it.
    pub fn unread(self) -> Option<B> {
        let mut back = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        back.take().filter(|body| !body.is_end_stream())
    }
}

/// Reads what is left of a body, for `during` at most, and keeps none of it.
pub async fn read_out<B: Body + Unpin>(mut body: B, during: Duration) {
    let reading = async {
        while let Some(Ok(_)) = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await
        {
        }
    };
    let _ = timeout(during, reading).await;
}

/// What is known of a file once all of it went through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Received {
    pub sha256: [u8; 32],
    /// What its first bytes look like. An indication: nothing is refused on
    /// it, and nothing serves a file under it.
    pub content_type: &'static str,
}

/// Sends `body` to the store under `key`, and returns what went through once
/// the store has all of it: `len` bytes, neither more nor less.
///
/// An error leaves the object in doubt. The store may hold it whole, when only
/// its answer was lost, and may even finish writing it later: the caller has
/// to have it deleted.
pub async fn receive<B>(
    store: &ObjectStore,
    key: &str,
    len: u64,
    mut body: B,
    pace: Pace,
) -> Result<Received, TransferError>
where
    B: Body<Data = Bytes> + Send + Unpin,
{
    let clock = pace.clock(len);
    let (to_store, stored) = channel_body(len);

    let put = async {
        let put = store.put_stream(Bucket::Attachments, key, stored);
        match timeout_at(clock.end + clock.idle, put).await {
            Ok(outcome) => outcome.map_err(TransferError::Store),
            Err(_) => Err(TransferError::StoreStalled),
        }
    };

    // Owns the sender: however it ends, the store's body ends with it.
    let read = async {
        let to_store = to_store;
        let mut hash = Sha256::new();
        let mut head = Vec::with_capacity(HEAD_BYTES);
        let mut received = 0u64;
        loop {
            let next = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx));
            let chunk = match timeout_at(clock.step(), next).await {
                Err(_) => return Err(Stop::Because(TransferError::ClientStalled)),
                Ok(Some(Err(_))) => return Err(Stop::Because(TransferError::ClientGone)),
                Ok(None) if received == len => break,
                Ok(None) => return Err(Stop::Because(TransferError::SizeMismatch)),
                // Trailers, which mean nothing here.
                Ok(Some(Ok(frame))) => match frame.into_data() {
                    Ok(chunk) if !chunk.is_empty() => chunk,
                    _ => continue,
                },
            };
            received += chunk.len() as u64;
            if received > len {
                return Err(Stop::Because(TransferError::SizeMismatch));
            }
            hash.update(&chunk);
            let room = HEAD_BYTES - head.len();
            head.extend_from_slice(&chunk[..chunk.len().min(room)]);
            match timeout_at(clock.step(), to_store.send(chunk)).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Err(Stop::StoreGaveUp),
                Err(_) => return Err(Stop::Because(TransferError::StoreStalled)),
            }
        }
        Ok(Received {
            sha256: hash.finalize().into(),
            content_type: infer::get(&head)
                .map_or("application/octet-stream", |kind| kind.mime_type()),
        })
    };

    let mut put = std::pin::pin!(put);
    let mut read = std::pin::pin!(read);
    let mut stored = false;
    let read = loop {
        tokio::select! {
            read = &mut read => break read,
            // A store that refuses is not kept waiting for the client.
            outcome = &mut put, if !stored => {
                outcome?;
                stored = true;
            }
        }
    };
    match read {
        Ok(received) => {
            if !stored {
                put.await?;
            }
            Ok(received)
        }
        Err(Stop::Because(why)) => {
            // A moment for the request to the store to close, and no more.
            if !stored {
                let _ = timeout(Duration::from_secs(1), put).await;
            }
            Err(why)
        }
        Err(Stop::StoreGaveUp) => {
            if !stored {
                put.await?;
            }
            let early = "the store answered before it had the object";
            Err(StorageError::Backend(early.to_owned()).into())
        }
    }
}

/// Why the client's side of `receive` stopped.
enum Stop {
    Because(TransferError),
    /// The store's error says why.
    StoreGaveUp,
}

/// Feeds `client` with `object`, whose bytes must hash to `sha256`, and
/// returns once the last of them is handed over.
///
/// The last chunk waits for the hash of the whole. On any error the client's
/// body ends short of its size, which cuts the connection.
pub async fn send(
    mut object: ObjectStream,
    sha256: &[u8],
    len: u64,
    client: mpsc::Sender<Bytes>,
    pace: Pace,
) -> Result<(), TransferError> {
    let clock = pace.clock(len);
    let mut hash = Sha256::new();
    let mut read = 0u64;
    // The chunk not sent yet, for want of knowing whether it is the last.
    let mut held: Option<Bytes> = None;

    loop {
        // A client that leaves gives its slot back now, not once the store has
        // answered.
        let next = tokio::select! {
            next = timeout_at(clock.step(), object.next()) => next,
            () = client.closed(), if len > 0 => return Err(TransferError::ClientGone),
        };
        let chunk = match next {
            Err(_) => return Err(TransferError::StoreStalled),
            Ok(Some(Err(error))) => return Err(error.into()),
            Ok(None) => break,
            Ok(Some(Ok(chunk))) if chunk.is_empty() => continue,
            Ok(Some(Ok(chunk))) => chunk,
        };
        read += chunk.len() as u64;
        hash.update(&chunk);
        if let Some(chunk) = held.replace(chunk) {
            hand_over(&client, chunk, &clock).await?;
        }
    }

    if read != len || hash.finalize().as_slice() != sha256 {
        return Err(TransferError::Altered);
    }
    match held {
        Some(chunk) => hand_over(&client, chunk, &clock).await,
        None => Ok(()),
    }
}

/// Feeds `client` with `pieces`, and returns once it has taken the last one, or
/// `within` after the start: however slowly it reads, what the pieces are cut
/// from is not kept longer. Its body then ends short of its size, which cuts
/// the connection.
pub async fn send_pieces(
    pieces: impl Iterator<Item = Bytes>,
    client: mpsc::Sender<Bytes>,
    within: Duration,
) -> Result<(), TransferError> {
    let taken = async {
        for piece in pieces {
            if client.send(piece).await.is_err() {
                return Err(TransferError::ClientGone);
            }
        }
        // The last one still waits in the channel. The connection drops the
        // body once it has it.
        client.closed().await;
        Ok(())
    };
    tokio::time::timeout(within, taken)
        .await
        .unwrap_or(Err(TransferError::ClientStalled))
}

async fn hand_over(
    client: &mpsc::Sender<Bytes>,
    chunk: Bytes,
    clock: &Clock,
) -> Result<(), TransferError> {
    match timeout_at(clock.step(), client.send(chunk)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err(TransferError::ClientGone),
        Err(_) => Err(TransferError::ClientStalled),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage_service::MemoryStore;

    /// The pieces are let go of with the last one taken, or at the deadline
    /// for a client that does not read, or at once for one that left.
    #[tokio::test]
    async fn pieces_are_held_no_longer_than_their_client_takes() {
        let pieces = || (0..50).map(|_| Bytes::from_static(&[7; 1024]));
        let long = Duration::from_secs(20);

        let (client, body) = channel_body(50 * 1024);
        let feed = tokio::spawn(send_pieces(pieces(), client, long));
        let read = read_whole(body).await.expect("the whole");
        assert_eq!(read, 50 * 1024);
        feed.await.expect("no panic").expect("all taken");

        // Until the last one is taken, not only sent.
        let (client, body) = channel_body(1024);
        let mut feed = tokio::spawn(send_pieces(pieces().take(1), client, long));
        let early = tokio::time::timeout(Duration::from_millis(100), &mut feed).await;
        assert!(early.is_err(), "nobody has read it");
        assert_eq!(read_whole(body).await.expect("the whole"), 1024);
        feed.await.expect("no panic").expect("taken");

        let (client, body) = channel_body(50 * 1024);
        let started = std::time::Instant::now();
        let stalled = send_pieces(pieces(), client, Duration::from_millis(200)).await;
        assert!(matches!(stalled, Err(TransferError::ClientStalled)));
        assert!(started.elapsed() < long);
        assert!(read_whole(body).await.is_err(), "it ends short");

        let (client, body) = channel_body(50 * 1024);
        drop(body);
        let gone = tokio::time::timeout(long / 2, send_pieces(pieces(), client, long)).await;
        assert!(matches!(gone, Ok(Err(TransferError::ClientGone))));
    }

    /// The bytes of a body, to its end.
    async fn read_whole(mut body: ChannelBody) -> Result<usize, BoxError> {
        let mut read = 0;
        while let Some(frame) = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await
        {
            read += frame?.into_data().map_or(0, |data| data.len());
        }
        Ok(read)
    }

    /// Short enough for a test to wait for, long enough for a busy machine.
    const BRISK: Pace = Pace {
        idle: Duration::from_millis(200),
        grace: Duration::from_secs(20),
        floor_bytes_per_sec: 1024,
    };

    /// What a client does next.
    #[derive(Clone)]
    enum Step {
        Gives(Vec<u8>),
        Leaves,
        Waits(Duration),
    }
    use Step::{Gives, Leaves, Waits};

    /// A client's body that follows a script, over and over once `forever`.
    struct Script {
        steps: std::collections::VecDeque<Step>,
        forever: bool,
        waiting: Option<Pin<Box<tokio::time::Sleep>>>,
    }

    fn script(steps: impl IntoIterator<Item = Step>) -> Script {
        Script {
            steps: steps.into_iter().collect(),
            forever: false,
            waiting: None,
        }
    }

    impl Body for Script {
        type Data = Bytes;
        type Error = &'static str;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, &'static str>>> {
            loop {
                if let Some(waiting) = &mut self.waiting {
                    std::task::ready!(waiting.as_mut().poll(cx));
                    self.waiting = None;
                }
                let step = self.steps.pop_front();
                if self.forever {
                    self.steps.extend(step.clone());
                }
                match step {
                    None => return Poll::Ready(None),
                    Some(Leaves) => return Poll::Ready(Some(Err("connection reset"))),
                    Some(Gives(bytes)) => {
                        return Poll::Ready(Some(Ok(Frame::data(bytes.into()))));
                    }
                    Some(Waits(long)) => self.waiting = Some(Box::pin(tokio::time::sleep(long))),
                }
            }
        }
    }

    fn memory() -> ObjectStore {
        ObjectStore::Memory(MemoryStore::new())
    }

    fn sha256(bytes: &[u8]) -> [u8; 32] {
        Sha256::digest(bytes).into()
    }

    /// Bytes that no chunk repeats.
    fn file(len: usize) -> Vec<u8> {
        (0..len as u32)
            .flat_map(u32::to_le_bytes)
            .take(len)
            .collect()
    }

    /// The object is what was sent, whatever the chunks; the hash is its own;
    /// its type is read from its first bytes, even cut in the middle.
    #[tokio::test]
    async fn a_file_lands_whole_with_its_hash_and_type() {
        let png = [b"\x89PNG\r\n\x1a\n".to_vec(), file(20_000)].concat();
        for (file, content_type) in [
            (png, "image/png"),
            (file(20_000), "application/octet-stream"),
            (vec![], "application/octet-stream"),
        ] {
            let store = memory();
            let len = file.len();
            let chunks = [
                &file[..len.min(3)],
                &[],
                &file[len.min(3)..len.min(9_000)],
                &file[len.min(9_000)..],
            ];
            let body = script(chunks.map(|chunk| Gives(chunk.to_vec())));
            let received = receive(&store, "k", len as u64, body, BRISK)
                .await
                .expect("the file is whole");
            assert_eq!(received.sha256, sha256(&file));
            assert_eq!(received.content_type, content_type);
            let stored = store.get(Bucket::Attachments, "k", usize::MAX).await;
            assert_eq!(stored.expect("it is stored"), file);
        }
    }

    /// Each way a client can fail its own announcement, and the error it gets.
    /// The store's body ends in an error, so it keeps nothing.
    #[tokio::test]
    async fn a_file_that_is_not_whole_is_not_stored() {
        let short = Duration::from_millis(1);
        let long = BRISK.idle * 5;
        for (what, steps) in [
            ("SizeMismatch", vec![Gives(file(99))]),
            ("SizeMismatch", vec![Gives(file(101))]),
            ("SizeMismatch", vec![Gives(file(60)), Gives(file(60))]),
            ("ClientGone", vec![Gives(file(60)), Leaves]),
            ("ClientGone", vec![Gives(file(60)), Waits(short), Leaves]),
            (
                "ClientStalled",
                vec![Gives(file(60)), Waits(long), Gives(file(40))],
            ),
        ] {
            let store = memory();
            let error = receive(&store, "k", 100, script(steps), BRISK)
                .await
                .expect_err("the file is not whole");
            assert_eq!(format!("{error:?}"), what);
            assert!(matches!(&store, ObjectStore::Memory(held) if held.is_empty()));
        }
    }

    /// A byte before each idle limit is still too slow for the whole, whose
    /// time follows its size.
    #[tokio::test]
    async fn a_client_that_drips_is_cut_at_the_end_of_its_time() {
        let mut drip = script([Waits(BRISK.idle / 2), Gives(vec![0])]);
        drip.forever = true;
        let pace = Pace {
            grace: Duration::from_millis(500),
            ..BRISK
        };
        let started = Instant::now();
        let error = receive(&memory(), "k", 1024, drip, pace)
            .await
            .expect_err("it is too slow");
        assert!(matches!(error, TransferError::ClientStalled), "{error:?}");
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(1500), "{took:?}");
        assert!(took < Duration::from_secs(10), "{took:?}");

        let largest = Pace::DEFAULT.clock(50 * 1024 * 1024);
        let allowed = largest.end - Instant::now();
        assert_eq!(allowed.as_secs_f64().round(), 830.0, "14 minutes");
    }

    /// Reads a body to its end, and returns what came before the error.
    async fn drain(mut body: ChannelBody) -> (Vec<u8>, bool) {
        let mut read = Vec::new();
        while let Some(frame) = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await
        {
            match frame {
                Ok(frame) => read.extend_from_slice(&frame.into_data().expect("data")),
                Err(_) => return (read, false),
            }
        }
        (read, true)
    }

    async fn stored(file: &[u8]) -> (ObjectStore, ObjectStream) {
        let store = memory();
        store
            .put(Bucket::Attachments, "k", file.to_vec(), "")
            .await
            .expect("it is stored");
        let stream = store.get_stream(Bucket::Attachments, "k", file.len() as u64);
        let stream = stream.await.expect("it opens");
        (store, stream)
    }

    #[tokio::test]
    async fn a_file_comes_back_whole() {
        for len in [0, 1, MemoryStore::CHUNK, 10 * MemoryStore::CHUNK + 1] {
            let file = file(len);
            let (_store, object) = stored(&file).await;
            let (sender, body) = channel_body(len as u64);
            let hash = sha256(&file);
            let (sent, read) =
                tokio::join!(send(object, &hash, len as u64, sender, BRISK), drain(body));
            sent.expect("the object is the file");
            assert_eq!(read, (file, true), "{len} bytes");
        }
    }

    /// The object has the right size and one byte that differs, the first of
    /// all: everything but the last chunk is gone by the time the hash says
    /// so, the last one stays, and the body ends in an error.
    #[tokio::test]
    async fn an_altered_object_never_looks_complete() {
        for chunks in [1, 4] {
            let file = file(chunks * MemoryStore::CHUNK);
            let mut altered = file.clone();
            altered[0] ^= 1;
            let (_store, object) = stored(&altered).await;
            let (sender, body) = channel_body(file.len() as u64);
            let hash = sha256(&file);
            let (sent, (read, whole)) = tokio::join!(
                send(object, &hash, file.len() as u64, sender, BRISK),
                drain(body)
            );
            assert!(matches!(sent, Err(TransferError::Altered)), "{sent:?}");
            assert!(!whole, "the client must see a failure");
            assert_eq!(read, altered[..(chunks - 1) * MemoryStore::CHUNK]);
        }
    }

    /// A client that takes nothing is let go after the idle time; one that
    /// left, at once.
    #[tokio::test]
    async fn a_client_that_stops_reading_is_let_go() {
        let file = file(20 * MemoryStore::CHUNK);
        let hash = sha256(&file);
        let len = file.len() as u64;

        let (_store, object) = stored(&file).await;
        let (sender, body) = channel_body(len);
        let sent = send(object, &hash, len, sender, BRISK).await;
        assert!(
            matches!(sent, Err(TransferError::ClientStalled)),
            "{sent:?}"
        );
        drop(body);

        let (_store, object) = stored(&file).await;
        let (sender, body) = channel_body(len);
        drop(body);
        let started = Instant::now();
        let sent = send(object, &hash, len, sender, BRISK).await;
        assert!(matches!(sent, Err(TransferError::ClientGone)), "{sent:?}");
        assert!(started.elapsed() < BRISK.idle);
    }
}
