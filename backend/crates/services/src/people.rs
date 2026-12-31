// backend/crates/services/src/people.rs

//! Who the rows of a workspace refer to, by name.

use std::collections::{BTreeSet, HashMap};

use domain::dto::person::Person;
use domain::entities::users;
use sea_orm::{ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter};
use uuid::Uuid;

/// The people of these ids, in one query. One whose account is gone is absent.
///
/// Whether they still have access to anything is not looked at: for the author
/// of what is shown, whom the reader sees whether they left or not.
pub(crate) async fn load<C: ConnectionTrait>(
    conn: &C,
    ids: impl IntoIterator<Item = Option<Uuid>>,
) -> Result<HashMap<Uuid, Person>, DbErr> {
    let ids: BTreeSet<Uuid> = ids.into_iter().flatten().collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(users::Entity::find()
        .filter(users::Column::Id.is_in(ids))
        .all(conn)
        .await?
        .into_iter()
        .map(|user| (user.id, user.into()))
        .collect())
}
