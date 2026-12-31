// crates/api/src/large_text.rs
//
// Texts of up to 100,000 characters, in a request or in an answer, and what
// they may take of the memory: see the budget in the services' `work_slots`.
//
// Two things hold it. A text of `LARGE_TEXT_BYTES` or more takes one of the few
// places of `transfer_slots::LARGE_TEXTS`, and keeps it until its client has
// taken the last byte. And a note, whatever its size, is never turned into JSON
// whole: escaped, a text may be six times as long, and a client that reads
// slowly would have us keep all of it. A smaller one never takes a place, so
// large texts cannot keep anyone from reading or writing ordinary notes.

use std::time::Duration;

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use domain::dto::note::NoteResponse;
use services::log_error::brief;
use services::transfer::{channel_body, send_pieces};
use services::transfer_slots::TransferSlot;
use uuid::Uuid;

use crate::error::AppError;
use crate::state::AppState;

/// From here on, a text takes a place. The bodies of every other route stop
/// here too.
pub(crate) const LARGE_TEXT_BYTES: u64 = 64 * 1024;

/// The largest body that writes a note: 100,000 characters of three bytes, or
/// of two that the client escaped. One made only of escaped emojis does not
/// fit, and is refused with 413. `nginx.conf` has the same bound.
pub(crate) const NOTE_BODY_BYTES: usize = 640 * 1024;

/// The same for a challenge, whose description has 20,000 characters: whatever
/// they are, escaped included. `nginx.conf` has the same bound.
pub(crate) const CHALLENGE_BODY_BYTES: usize = 256 * 1024;

/// How long a client has to take the whole of an answer sent in pieces.
const DEADLINE: Duration = Duration::from_secs(30);

/// How much is handed over at once. hyper holds sixteen of them for a client
/// that does not read.
const PIECE_BYTES: usize = 8 * 1024;

/// How much of a text is escaped at once.
const ESCAPED_BYTES: usize = 1024;

/// The size of the body `request` announces. hyper holds the body to it.
pub(crate) fn announced(request: &Request) -> Option<u64> {
    request.body().size_hint().exact()
}

/// A place for a request whose body is large, or whose answer will be:
/// `announced` is what it says of its body, and `stored` the size of the text
/// it answers with. To be taken before the body is read, or the place would
/// come after the memory.
///
/// A body that announces no size counts as large.
pub(crate) async fn place_for(
    state: &AppState,
    account: Uuid,
    announced: Option<u64>,
    stored: u64,
) -> Result<Option<TransferSlot>, AppError> {
    place_for_read(state, account, announced.unwrap_or(u64::MAX).max(stored)).await
}

/// A place for a read of a text of `stored` bytes, when it is large.
pub(crate) async fn place_for_read(
    state: &AppState,
    account: Uuid,
    stored: u64,
) -> Result<Option<TransferSlot>, AppError> {
    if stored < LARGE_TEXT_BYTES {
        return Ok(None);
    }
    Ok(Some(state.large_texts.acquire(account).await?))
}

/// A note as the answer to a request, with the place that request has.
///
/// The place is given back at once when the note turns out small, and taken
/// here when it grew past the bound since its size was read.
pub(crate) async fn note_answer(
    state: &AppState,
    account: Uuid,
    status: StatusCode,
    mut note: NoteResponse,
    place: Option<TransferSlot>,
) -> Result<Response, AppError> {
    let stored = note.body.len() as u64;
    let place = match place {
        Some(place) if stored >= LARGE_TEXT_BYTES => Some(place),
        _ => place_for_read(state, account, stored).await?,
    };

    let text = std::mem::take(&mut note.body);
    let pieces = Pieces::new(&note, text).map_err(|error| {
        tracing::error!(error = %brief(&error), "a note does not serialize");
        AppError::Internal
    })?;
    let size = pieces.size();
    let body = if place.is_none() && size <= LARGE_TEXT_BYTES {
        let mut whole = Vec::with_capacity(size as usize);
        pieces.for_each(|piece| whole.extend_from_slice(&piece));
        Body::from(whole)
    } else {
        let (client, body) = channel_body(size);
        // Not this handler's to wait for: the answer starts now, and the text
        // and its place go with the last piece.
        state.background.spawn(async move {
            let _place = place;
            if let Err(error) = send_pieces(pieces, client, DEADLINE).await {
                tracing::debug!(error = %brief(&error), "a note was not read to its end");
            }
        });
        Body::new(body)
    };

    let mut response = Response::new(body);
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    Ok(response)
}

/// The JSON of a note, a piece at a time, its body last and escaped as it goes.
struct Pieces {
    /// All that comes before the text.
    opening: String,
    text: String,
    /// How much of the text is out.
    at: usize,
    done: bool,
}

impl Pieces {
    const CLOSING: &'static str = "\"}";

    /// `note` without its body, which is `text`.
    fn new(note: &NoteResponse, text: String) -> Result<Self, serde_json::Error> {
        let mut fields = serde_json::to_value(note)?;
        if let Some(fields) = fields.as_object_mut() {
            fields.remove("body");
        }
        let mut opening = fields.to_string();
        // The brace that closes it.
        opening.pop();
        opening.push_str(",\"body\":\"");
        Ok(Self {
            opening,
            text,
            at: 0,
            done: false,
        })
    }

    /// The bytes of all the pieces.
    fn size(&self) -> u64 {
        let mut size = self.opening.len() + Self::CLOSING.len();
        let mut at = 0;
        while at < self.text.len() {
            size += escaped(&self.text, &mut at).len() - 2;
        }
        size as u64
    }
}

/// The next part of `text` as a JSON string, its quotes included. Moves `at`
/// past it.
fn escaped(text: &str, at: &mut usize) -> String {
    let end = text.floor_char_boundary(*at + ESCAPED_BYTES);
    let part = serde_json::Value::from(&text[*at..end]).to_string();
    *at = end;
    part
}

impl Iterator for Pieces {
    type Item = Bytes;

    fn next(&mut self) -> Option<Bytes> {
        if self.done {
            return None;
        }
        let mut piece = std::mem::take(&mut self.opening).into_bytes();
        while self.at < self.text.len() && piece.len() < PIECE_BYTES {
            let part = escaped(&self.text, &mut self.at);
            piece.extend_from_slice(&part.as_bytes()[1..part.len() - 1]);
        }
        if self.at == self.text.len() {
            piece.extend_from_slice(Self::CLOSING.as_bytes());
            self.done = true;
        }
        Some(piece.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};
    use domain::dto::note::NoteKind;

    fn note(title: &str, body: String) -> NoteResponse {
        NoteResponse {
            id: Uuid::nil(),
            kind: NoteKind::Plan,
            title: title.to_owned(),
            body,
            author: None,
            tags: Vec::new(),
            revision: 3,
            created_at: DateTime::<Utc>::UNIX_EPOCH,
            updated_at: DateTime::<Utc>::UNIX_EPOCH,
        }
    }

    /// Put together, the pieces are the JSON of the note, of the size
    /// announced, whatever is in it and wherever it is cut.
    #[test]
    fn the_pieces_are_the_json_of_the_note() {
        let every: String = (1..=0x7f_u8).map(char::from).collect();
        let long = format!("a{}é{}", "\u{1f6a9}".repeat(9_000), every.repeat(300));
        for body in [
            String::new(),
            "x".to_owned(),
            "\\".repeat(ESCAPED_BYTES),
            "\u{1}".repeat(100_000),
            "\u{1f6a9}".repeat(100_000),
            long,
        ] {
            let note = note("}\",\"body\":\"", body);
            let pieces = Pieces::new(&note, note.body.clone()).expect("serializable");
            let size = pieces.size();
            let pieces: Vec<Bytes> = pieces.collect();
            let whole = pieces.concat();
            assert_eq!(whole.len() as u64, size);
            let read: serde_json::Value = serde_json::from_slice(&whole).expect("JSON");
            let expected = serde_json::to_value(&note).expect("serializable");
            assert!(read == expected, "not the same note");
            // Whatever it escapes to, a piece stays near its size.
            let largest = pieces.iter().map(Bytes::len).max().unwrap_or_default();
            assert!(largest < PIECE_BYTES + 6 * ESCAPED_BYTES + 3, "{largest}");
        }
    }
}
