//! Flag keys, and flags stored under them behind the services' back.
//!
//! Included with `#[path]` by the tests that use it; see `scratch.rs`.

use domain::entities::{categories, challenges, workspaces};
use domain::flag::{Flag, FlagInput};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ActiveModelTrait, ActiveValue::Unchanged, DatabaseConnection, EntityTrait, Set};
use services::flag_cipher::{FlagKeys, MasterKey};
use uuid::Uuid;

/// Two keys drawn for the tests, of the ids b8 and 18.
pub const FIRST: &str = "5b1f0c9e7a3d42866fd1b0a4c85e92373c70e61d9ab8f4052e497dcb16a3f588";
pub const SECOND: &str = "e2947b06d15ca83f700e9d4eb62c81f319d86a57c40be3a27f3510cc68fb9d24";

pub fn keys(current: &str, previous: Option<&str>) -> FlagKeys {
    let parse = |text| MasterKey::parse(text).expect("a valid key");
    FlagKeys::new(parse(current), previous.map(parse)).expect("two different keys")
}

/// A solved challenge of `workspace` whose flag is `text`.
pub async fn insert_flag(
    db: &DatabaseConnection,
    keys: &FlagKeys,
    workspace: Uuid,
    text: &str,
) -> Uuid {
    categories::Entity::insert(categories::ActiveModel {
        slug: Set("pwn".to_owned()),
        color: Set("rose".to_owned()),
        display_order: Set(20),
    })
    .on_conflict(
        OnConflict::column(categories::Column::Slug)
            .do_nothing()
            .to_owned(),
    )
    .exec_without_returning(db)
    .await
    .expect("the category inserts");

    let id = Uuid::now_v7();
    let challenge = challenges::ActiveModel {
        id: Set(id),
        workspace_id: Set(workspace),
        slug: Set(format!("c{}", id.simple())),
        name: Set("Baby ROP".to_owned()),
        category: Set("pwn".to_owned()),
        status: Set("solved".to_owned()),
        solved_at: Set(Some(chrono::Utc::now().into())),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the challenge inserts");
    let workspace = workspaces::Entity::find_by_id(workspace)
        .one(db)
        .await
        .expect("the workspace reads")
        .expect("the workspace exists");
    let flag = Flag::parse(&FlagInput::new(text.to_owned()))
        .expect("a valid flag")
        .expect("a flag");
    let blob = keys
        .seal(&workspace, &challenge, &flag)
        .expect("the flag seals");
    challenges::ActiveModel {
        id: Unchanged(id),
        flag_encrypted: Set(Some(blob)),
        ..Default::default()
    }
    .update(db)
    .await
    .expect("the flag stores");
    id
}
