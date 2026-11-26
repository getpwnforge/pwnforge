use domain::entities::categories;
use domain::types::AccentColor;
use sea_orm::sea_query::OnConflict;
use sea_orm::{ActiveValue::Set, DatabaseConnection, DbErr, EntityTrait};

/// The system categories: slug, colour, display order.
///
/// The slug is the identity, and the frontend translates it into a label.
/// The orders step by ten, so that a category added by an operator can sit
/// between two of these.
pub const CATEGORIES: [(&str, AccentColor, i32); 6] = [
    ("web", AccentColor::Blue, 10),
    ("pwn", AccentColor::Rose, 20),
    ("crypto", AccentColor::Violet, 30),
    ("rev", AccentColor::Teal, 40),
    ("forensic", AccentColor::Amber, 50),
    // The palette has no neutral, and ember is the one colour left.
    ("misc", AccentColor::Ember, 60),
];

/// Upserts the system categories and returns how many rows it wrote.
///
/// On conflict the colour and the order are rewritten, never left alone, so
/// that a corrected colour reaches the instances that already have the
/// category. A category that is not in the list is left as it is: removing
/// one is a migration, since challenges point at it.
///
/// # Errors
///
/// Returns a database error if the upsert fails.
pub async fn seed_categories(db: &DatabaseConnection) -> Result<u64, DbErr> {
    let models = CATEGORIES
        .iter()
        .map(|(slug, color, order)| categories::ActiveModel {
            slug: Set((*slug).to_owned()),
            color: Set(color.as_str().to_owned()),
            display_order: Set(*order),
        });

    categories::Entity::insert_many(models)
        .on_conflict(
            OnConflict::column(categories::Column::Slug)
                .update_columns([categories::Column::Color, categories::Column::DisplayOrder])
                .to_owned(),
        )
        .exec_without_returning(db)
        .await
}
