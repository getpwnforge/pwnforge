// backend/crates/services/src/search_text.rs

//! How a text is compared in a search: decomposed (NFD), without the accents
//! that come apart, lowercased, `œ` and `æ` written out.
//!
//! `challenges.search_text` holds this of the name and of the description, by
//! an expression frozen in its migration. What is searched has to go through
//! the same one, or `DECHIFFRER` no longer finds « déchiffrer »:
//! `the_search_compares_what_the_column_holds` keeps the two together. A change
//! here goes with a migration that rebuilds the column.
//!
//! In SQL, not in Rust: PostgreSQL and a crate do not follow the same version
//! of Unicode.

use sea_orm::sea_query::{Expr, Func, Query, SelectStatement};

/// The combining marks NFD takes off the Latin letters.
const ACCENTS: &str = r"[\u0300-\u036f]";

/// `text` as it is compared.
pub fn normalised(text: Expr) -> Expr {
    // Qualified: bare, `normalize` is a keyword that takes no string.
    let decomposed = Func::cust("pg_catalog.normalize").arg(text).arg("NFD");
    let bare = Func::cust("regexp_replace")
        .arg(decomposed)
        .arg(ACCENTS)
        .arg("")
        .arg("g");
    let lower = Func::lower(Expr::cust_with_expr(r#"$1 COLLATE "pg_c_utf8""#, bare));
    let written_out = [("œ", "oe"), ("æ", "ae")]
        .into_iter()
        .fold(lower, |text, (from, to)| {
            Func::cust("replace").arg(text).arg(from).arg(to)
        });
    written_out.into()
}

/// `word` as it is compared, computed once for a whole query rather than for
/// each row.
pub(crate) fn sought(word: &str) -> SelectStatement {
    Query::select().expr(normalised(Expr::val(word))).take()
}
