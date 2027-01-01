// crates/domain/src/dto/page.rs

use serde::Deserialize;

/// Where a page of a list starts, for the lists whose pages have one size.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CursorQuery {
    /// `next_cursor` of the page before; absent for the first.
    pub cursor: Option<String>,
}
