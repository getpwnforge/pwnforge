//! Resolves what the operator typed to one account. Shared by every command
//! that targets a user, and by `--actor`, so an account is named the same way
//! everywhere.
//!
//! Usernames are chosen by their owners, and one of them can read as the id of
//! somebody else. So a value is never taken for the first thing it could mean:
//! either the operator says what it is (`id:`, `username:` or `email:`), or it
//! has to designate a single account.

use std::fmt;

use domain::entities::{user_emails, users};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};
use services::auth_service;
use uuid::Uuid;

/// What the operator typed, by what they said it is.
#[derive(Debug, PartialEq, Eq)]
enum Selector<'a> {
    Id(Uuid),
    Username(&'a str),
    Email(&'a str),
    /// No selector: an id, a username or an address.
    Bare(&'a str),
}

impl<'a> Selector<'a> {
    /// A username never holds a `:`, so a prefix cannot be part of one.
    fn parse(typed: &'a str) -> anyhow::Result<Self> {
        if let Some(id) = typed.strip_prefix("id:") {
            return Uuid::parse_str(id)
                .map(Self::Id)
                .map_err(|_| anyhow::anyhow!("'{id}' is not an account id"));
        }
        if let Some(username) = typed.strip_prefix("username:") {
            return Ok(Self::Username(username));
        }
        if let Some(address) = typed.strip_prefix("email:") {
            return Ok(Self::Email(address));
        }
        Ok(Self::Bare(typed))
    }
}

/// The one account a value designates.
#[derive(Debug)]
pub struct Found {
    pub user: users::Model,
    /// The operator said what the value is, rather than leaving it to be
    /// worked out.
    pub explicit: bool,
}

/// An account, by the selector that names it and nothing else.
struct Candidate<'a>(&'a users::Model);

impl fmt::Display for Candidate<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "  id:{}  (username {})", self.0.id, self.0.username)
    }
}

/// The account `typed` designates, or a refusal the operator can act on: when
/// several match, it lists each with the selector to type instead.
pub async fn find_user(db: &DatabaseConnection, typed: &str) -> anyhow::Result<Found> {
    let selector = Selector::parse(typed)?;

    let candidates = match selector {
        Selector::Id(id) => by_id(db, id).await?,
        Selector::Username(username) => by_username(db, username).await?,
        Selector::Email(address) => by_address(db, address).await?,
        Selector::Bare(value) if value.contains('@') => by_address(db, value).await?,
        Selector::Bare(value) => {
            let mut found = by_username(db, value).await?;
            if let Ok(id) = Uuid::parse_str(value) {
                found.extend(by_id(db, id).await?);
                found.dedup_by_key(|user| user.id);
            }
            found
        }
    };

    match <[users::Model; 1]>::try_from(candidates) {
        Ok([user]) => Ok(Found {
            user,
            explicit: !matches!(selector, Selector::Bare(_)),
        }),
        Err(none) if none.is_empty() => anyhow::bail!("no account matches '{typed}'"),
        Err(several) => {
            let list: Vec<String> = several.iter().map(|u| Candidate(u).to_string()).collect();
            anyhow::bail!(
                "'{typed}' matches {} accounts. Name the one you mean by its id:\n{}",
                several.len(),
                list.join("\n")
            )
        }
    }
}

async fn by_id(db: &DatabaseConnection, id: Uuid) -> anyhow::Result<Vec<users::Model>> {
    Ok(users::Entity::find_by_id(id).all(db).await?)
}

async fn by_username(db: &DatabaseConnection, name: &str) -> anyhow::Result<Vec<users::Model>> {
    Ok(users::Entity::find()
        .filter(users::Column::Username.eq(name))
        .all(db)
        .await?)
}

/// An address belongs to the account that verified it. Failing that, any
/// number of registrations can wait on it.
async fn by_address(db: &DatabaseConnection, address: &str) -> anyhow::Result<Vec<users::Model>> {
    let mut holders = user_emails::Entity::find()
        .filter(user_emails::Column::Email.eq(auth_service::normalize_email(address)))
        .all(db)
        .await?;
    if holders.iter().any(|email| email.verified_at.is_some()) {
        holders.retain(|email| email.verified_at.is_some());
    }

    Ok(users::Entity::find()
        .filter(users::Column::Id.is_in(holders.into_iter().map(|email| email.user_id)))
        .order_by_asc(users::Column::Id)
        .all(db)
        .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "019b6a00-0000-7000-8000-000000000001";

    #[test]
    fn a_selector_says_what_the_value_is() {
        let id = Uuid::parse_str(ID).expect("a UUID");
        let simple = id.simple().to_string();

        assert_eq!(
            Selector::parse(&format!("id:{ID}")).unwrap(),
            Selector::Id(id)
        );
        assert_eq!(
            Selector::parse(&format!("username:{simple}")).unwrap(),
            Selector::Username(&simple)
        );
        assert_eq!(
            Selector::parse("email:ada@example.test").unwrap(),
            Selector::Email("ada@example.test")
        );
        // Without one, nothing is decided from the look of the value.
        assert_eq!(Selector::parse(&simple).unwrap(), Selector::Bare(&simple));
        assert_eq!(Selector::parse(ID).unwrap(), Selector::Bare(ID));
    }

    #[test]
    fn an_id_selector_takes_an_id_only() {
        let err = Selector::parse("id:ada").unwrap_err();
        assert_eq!(err.to_string(), "'ada' is not an account id");
    }
}
