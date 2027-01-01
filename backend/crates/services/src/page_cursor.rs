// backend/crates/services/src/page_cursor.rs

//! Where a page of a list ended, as the text a client sends back for the next
//! one.
//!
//! The next page is asked for by the place of the last row, not by a number of
//! rows to skip: what is added or removed meanwhile neither repeats a row nor
//! hides one. The id is part of the place, so rows of the same instant are
//! still in an order.
//!
//! A cursor is not signed, and says nothing a client may rely on. The access
//! and the filters are applied again on every page, so one made up only names
//! another place in the same list. What does not read as one is refused, never
//! taken for the first page.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use sea_orm::sea_query::{Expr, ExprTrait};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Select};
use uuid::Uuid;

/// 422, as `invalid_cursor`.
#[derive(Debug, thiserror::Error)]
#[error("not a cursor of this list")]
pub struct InvalidCursor;

/// The place of a row in a list that shows the latest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TimeCursor {
    pub(crate) at: DateTime<Utc>,
    pub(crate) id: Uuid,
}

impl TimeCursor {
    const VERSION: u8 = 1;
    const BYTES: usize = 1 + 8 + 16;

    fn encode(&self) -> String {
        let mut bytes = Vec::with_capacity(Self::BYTES);
        bytes.push(Self::VERSION);
        bytes.extend(micros(self.at));
        bytes.extend(self.id.as_bytes());
        URL_SAFE_NO_PAD.encode(bytes)
    }

    fn parse(text: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
        let bytes: [u8; Self::BYTES] = bytes.try_into().ok()?;
        let (version, rest) = bytes.split_first()?;
        let (at, id) = rest.split_first_chunk::<8>()?;
        if *version != Self::VERSION {
            return None;
        }
        Some(Self {
            at: instant(*at)?,
            id: Uuid::from_slice(id).ok()?,
        })
    }
}

/// An instant as a cursor holds it. PostgreSQL keeps microseconds, so nothing
/// is lost.
pub(crate) fn micros(at: DateTime<Utc>) -> [u8; 8] {
    at.timestamp_micros().to_be_bytes()
}

/// The instant `micros` wrote. Before 1970 there is no row, and further back no
/// timestamp of PostgreSQL's: comparing with one would be an error of the
/// database.
pub(crate) fn instant(bytes: [u8; 8]) -> Option<DateTime<Utc>> {
    let micros = i64::from_be_bytes(bytes);
    (micros >= 0)
        .then(|| DateTime::from_timestamp_micros(micros))
        .flatten()
}

/// `query`, the latest first, from where `cursor` says the page before ended,
/// and one row more than `per_page`: it tells `next_cursor` whether there is
/// another page.
///
/// `at` and `id` are the columns the list is ordered by.
pub(crate) fn latest_first<E: EntityTrait>(
    query: Select<E>,
    (at, id): (E::Column, E::Column),
    cursor: Option<&str>,
    per_page: u64,
) -> Result<Select<E>, InvalidCursor> {
    let mut query = query
        .order_by_desc(at)
        .order_by_desc(id)
        .limit(per_page + 1);
    if let Some(text) = cursor {
        let after = TimeCursor::parse(text).ok_or(InvalidCursor)?;
        let place = Expr::tuple([at.into_expr(), id.into_expr()]);
        let end = Expr::tuple([Expr::val(after.at), Expr::val(after.id)]);
        query = query.filter(place.lt(end));
    }
    Ok(query)
}

/// Cuts `rows` to `per_page`. Whether there were more, and so whether the page
/// needs a cursor.
pub(crate) fn cut<T>(rows: &mut Vec<T>, per_page: u64) -> bool {
    let more = rows.len() as u64 > per_page;
    rows.truncate(per_page as usize);
    more
}

/// Cuts the rows of a `latest_first` query to the page, and says where the next
/// one starts, if there is one.
pub(crate) fn next_cursor<T>(
    rows: &mut Vec<T>,
    per_page: u64,
    place: impl Fn(&T) -> TimeCursor,
) -> Option<String> {
    let more = cut(rows, per_page);
    rows.last().filter(|_| more).map(|row| place(row).encode())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cursor() -> TimeCursor {
        TimeCursor {
            at: DateTime::from_timestamp_micros(1_798_000_000_123_456).expect("a date"),
            id: Uuid::now_v7(),
        }
    }

    #[test]
    fn a_cursor_comes_back_as_it_went() {
        let cursor = cursor();
        assert_eq!(TimeCursor::parse(&cursor.encode()), Some(cursor));
    }

    #[test]
    fn a_cursor_that_is_not_ours_is_refused() {
        let raw = |version: u8, micros: i64| {
            let mut bytes = vec![version];
            bytes.extend(micros.to_be_bytes());
            bytes.extend([7; 16]);
            URL_SAFE_NO_PAD.encode(bytes)
        };
        assert!(TimeCursor::parse(&raw(1, 0)).is_some());
        let whole = raw(1, 5);
        for text in [
            "",
            "x",
            "not base64!",
            &whole[..whole.len() - 1],
            &format!("{whole}AAAA"),
            &format!("{whole}=="),
            &raw(0, 5),
            &raw(2, 5),
            // PostgreSQL has no such dates.
            &raw(1, -1),
            &raw(1, i64::MIN),
            &raw(1, i64::MAX),
        ] {
            assert_eq!(TimeCursor::parse(text), None, "{text}");
        }
    }

    #[test]
    fn a_page_has_a_cursor_only_when_there_is_another() {
        for (rows, kept, another) in [(0, 0, false), (2, 2, false), (3, 2, true)] {
            let mut rows: Vec<TimeCursor> = (0..rows).map(|_| cursor()).collect();
            let second = rows.get(1).map(TimeCursor::encode);
            let next = next_cursor(&mut rows, 2, |row| *row);
            assert_eq!(rows.len(), kept);
            assert_eq!(next, second.filter(|_| another));
        }
    }
}
