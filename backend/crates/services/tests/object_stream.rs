//! Objects streamed to and from the store: whether a real one takes what the
//! SDK sends, and what a store that misbehaves does to a transfer.
//!
//! The real store comes from `test_env`. The other is a socket that answers
//! as the test tells it to: what is under test is the request we make and how
//! long we wait, and Garage cannot be made to freeze.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use services::storage_service::{Bucket, ObjectStore, S3Store, StorageError, attachment_key};
use services::transfer::{Pace, TransferError, channel_body, receive};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use uuid::Uuid;

#[path = "common/logs.rs"]
mod logs;
#[path = "common/storage.rs"]
mod storage;

use logs::Logs;
use storage::storage_config;

const MIB: usize = 1024 * 1024;

fn store() -> ObjectStore {
    ObjectStore::S3(S3Store::new(&storage_config()))
}

fn key() -> String {
    attachment_key(Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7())
}

fn file(len: usize) -> Vec<u8> {
    (0..len as u32)
        .flat_map(u32::to_le_bytes)
        .take(len)
        .collect()
}

/// A client's body of `len` bytes that gives `file` in chunks, and what is
/// needed to give the rest of it.
fn sends(file: Vec<u8>, len: usize) -> services::transfer::ChannelBody {
    let (sender, body) = channel_body(len as u64);
    tokio::spawn(async move {
        for chunk in file.chunks(64 * 1024) {
            if sender.send(Bytes::copy_from_slice(chunk)).await.is_err() {
                return;
            }
        }
    });
    body
}

async fn read_back(store: &ObjectStore, key: &str, len: usize) -> Vec<u8> {
    let mut object = store
        .get_stream(Bucket::Attachments, key, len as u64)
        .await
        .expect("the object opens");
    let mut whole = Vec::new();
    while let Some(chunk) = object.next().await {
        whole.extend_from_slice(&chunk.expect("the store sends it whole"));
    }
    whole
}

/// Garage takes the signature of a streamed body, empty or of several
/// chunks, and gives the same bytes back.
#[tokio::test]
async fn a_streamed_object_round_trips_through_the_real_store() {
    let store = store();
    for len in [0, 1, 3 * MIB + 7] {
        let (key, file) = (key(), file(len));
        let body = sends(file.clone(), len);
        let received = receive(&store, &key, len as u64, body, Pace::DEFAULT)
            .await
            .unwrap_or_else(|error| panic!("the store takes {len} bytes: {error}"));
        assert_eq!(received.sha256[..], Sha256::digest(&file)[..]);
        assert!(read_back(&store, &key, len).await == file, "{len} bytes");
        store.delete(Bucket::Attachments, &key).await.ok();
    }
}

/// An object that is not there, and one of another size than the row says,
/// are told apart before a byte is sent to anyone.
#[tokio::test]
async fn an_object_missing_or_of_another_size_does_not_open() {
    let store = store();
    let key = key();
    let missing = store.get_stream(Bucket::Attachments, &key, 3).await;
    assert!(matches!(missing, Err(StorageError::NotFound)));

    store
        .put(Bucket::Attachments, &key, vec![1, 2, 3], "")
        .await
        .expect("it is stored");
    for expected in [2, 4] {
        let other = store.get_stream(Bucket::Attachments, &key, expected).await;
        assert!(
            matches!(other, Err(StorageError::UnexpectedSize { found: 3, .. })),
            "{expected} bytes expected"
        );
    }
    store.delete(Bucket::Attachments, &key).await.ok();
}

/// A client that leaves halfway leaves no object, and no error in the logs:
/// the store is not at fault. The same capture shows a store that is.
#[tokio::test]
async fn a_cut_upload_stores_nothing_and_blames_nobody() {
    let logs = Logs::capture();
    let store = store();
    let key = key();
    let cut = sends(file(MIB), 2 * MIB);
    let error = receive(&store, &key, 2 * MIB as u64, cut, Pace::DEFAULT)
        .await
        .expect_err("half the file is missing");
    assert!(matches!(error, TransferError::ClientGone), "{error:?}");
    assert!(matches!(
        store.get(Bucket::Attachments, &key, 4 * MIB).await,
        Err(StorageError::NotFound)
    ));
    let needle = "object storage request failed";
    assert!(!logs.text().contains(needle), "{}", logs.text());

    let mut config = storage_config();
    config.secret_access_key = "0".repeat(64);
    let refusing = ObjectStore::S3(S3Store::new(&config));
    let refused = receive(&refusing, &key, 3, sends(file(3), 3), Pace::DEFAULT).await;
    assert!(matches!(refused, Err(TransferError::Store(_))));
    assert!(logs.text().contains(needle), "control: {}", logs.text());
}

/// A store at the other end of a socket.
async fn listening() -> (ObjectStore, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let mut config = storage_config();
    let address = listener.local_addr().expect("an address");
    config.endpoint = Some(format!("http://{address}"));
    (ObjectStore::S3(S3Store::new(&config)), listener)
}

/// Reads a request up to `body` bytes of its body.
async fn read_request(socket: &mut TcpStream, body: usize) {
    let mut read = Vec::new();
    let mut chunk = vec![0; 64 * 1024];
    loop {
        let n = socket.read(&mut chunk).await.expect("the request reads");
        assert!(n > 0, "the request ended early");
        read.extend_from_slice(&chunk[..n]);
        let head = read.windows(4).position(|four| four == b"\r\n\r\n");
        if head.is_some_and(|head| read.len() - head - 4 >= body) {
            return;
        }
    }
}

const STORED: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n";

/// The client gives its second half only once the store has the first: a
/// server that waited for the whole file would wait forever.
#[tokio::test]
async fn the_store_gets_the_start_before_the_client_sends_the_end() {
    let (store, listener) = listening().await;
    let half = Arc::new(Notify::new());

    let (client, body) = channel_body(2 * MIB as u64);
    let arrived = Arc::clone(&half);
    tokio::spawn(async move {
        let half = vec![7; MIB];
        client.send(half.clone().into()).await.expect("it is read");
        arrived.notified().await;
        client.send(half.into()).await.expect("it is read");
    });
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("the store is asked");
        read_request(&mut socket, MIB).await;
        half.notify_one();
        let mut rest = vec![0; MIB];
        socket.read_exact(&mut rest).await.expect("the second half");
        socket.write_all(STORED).await.expect("the answer leaves");
    });

    let pace = Pace {
        idle: Duration::from_secs(10),
        ..Pace::DEFAULT
    };
    receive(&store, "k", 2 * MIB as u64, body, pace)
        .await
        .expect("the file goes through");
}

/// A store that freezes for eight seconds, as one does while it flushes, then
/// goes on. The SDK's own protection gave up on it.
#[tokio::test]
async fn a_store_that_freezes_for_a_while_is_waited_for() {
    let (store, listener) = listening().await;
    let len = 8 * MIB;
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("the store is asked");
        tokio::time::sleep(Duration::from_secs(8)).await;
        read_request(&mut socket, len).await;
        socket.write_all(STORED).await.expect("the answer leaves");
    });
    receive(
        &store,
        "k",
        len as u64,
        sends(file(len), len),
        Pace::DEFAULT,
    )
    .await
    .expect("the file goes through");
}

/// One that freezes for good is given up on, on the way up and on the way
/// down, and the client is not the one to blame.
#[tokio::test]
async fn a_store_that_freezes_for_good_is_given_up_on() {
    let pace = Pace {
        idle: Duration::from_secs(1),
        ..Pace::DEFAULT
    };
    let len = 8 * MIB;
    let (store, listener) = listening().await;
    let frozen = tokio::spawn(async move {
        let up = listener.accept().await.expect("the store is asked");
        let (mut down, _) = listener.accept().await.expect("the store is asked");
        read_request(&mut down, 0).await;
        down.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 1000\r\n\r\n12345")
            .await
            .expect("the start leaves");
        std::future::pending::<()>().await;
        drop((up, down));
    });

    let error = receive(&store, "k", len as u64, sends(file(len), len), pace)
        .await
        .expect_err("nothing takes the file");
    assert!(matches!(error, TransferError::StoreStalled), "{error:?}");

    let object = store.get_stream(Bucket::Attachments, "k", 1000).await;
    let (sender, _body) = channel_body(1000);
    let object = object.expect("the answer starts");
    let error = services::transfer::send(object, &[0; 32], 1000, sender, pace)
        .await
        .expect_err("the rest never comes");
    assert!(matches!(error, TransferError::StoreStalled), "{error:?}");
    frozen.abort();
}

/// A client that leaves while the store is silent ends the transfer there and
/// then: its slot does not wait for the store.
#[tokio::test]
async fn a_client_that_leaves_is_not_kept_for_the_store() {
    let (store, listener) = listening().await;
    let silent = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("the store is asked");
        read_request(&mut socket, 0).await;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 1000\r\n\r\n12345")
            .await
            .expect("the start leaves");
        std::future::pending::<()>().await;
        drop(socket);
    });

    let object = store.get_stream(Bucket::Attachments, "k", 1000).await;
    let object = object.expect("the answer starts");
    let (sender, body) = channel_body(1000);
    let sending = services::transfer::send(object, &[0; 32], 1000, sender, Pace::DEFAULT);
    let leaving = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(body);
    };
    let (sent, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(sending, leaving)
    })
    .await
    .expect("well before the store is given up on");
    assert!(matches!(sent, Err(TransferError::ClientGone)), "{sent:?}");
    silent.abort();
}
