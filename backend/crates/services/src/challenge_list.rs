// backend/crates/services/src/challenge_list.rs

//! The challenges of a workspace, filtered, sorted, a page at a time. For any
//! member, archived or not: it only reads.
//!
//! The number of queries does not depend on the number of challenges, on the
//! page or in the workspace. The long texts and the flag are not read, only
//! whether there is one.
//!
//! An assignee who lost their access is not one here, in what is shown as in
//! what is filtered: looking for them finds nothing, and a challenge that only
//! they were assigned to is free. Both ask `permissions_service::with_access`,
//! the same rule as everywhere.
//!
//! A search is one more filter. It reads the long texts, so it is bounded in
//! time, and what it looks for stays out of every log.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use domain::dto::challenge::{ChallengeAssignee, ChallengeStatus, Difficulty};
use domain::dto::challenge_list::{
    AssigneeFilter, CategoryCounts, ChallengeCounts, ChallengeExtras, ChallengeHead, ChallengePage,
    ChallengeSearchInput, ChallengeSort, ChallengeSummary, SortOrder,
};
use domain::dto::person::Person;
use domain::entities::{challenge_assignments, challenge_tags, challenges, tags, workspaces};
use sea_orm::sea_query::{Alias, CaseStatement, Expr, ExprTrait, Func, Query, SelectStatement};
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait, Order,
    QueryFilter, QueryOrder, QuerySelect, QueryTrait, RuntimeErr, Select, Selector, SelectorTrait,
    TransactionTrait,
};
use uuid::Uuid;

use crate::challenge_service::ChallengeError;
use crate::page_cursor::{self, InvalidCursor};
use crate::{
    attachment_service, note_service, people, permissions_service, search_text, tag_service,
    workspace_service,
};

/// How a name sorts: as a dictionary would, in any language. The collation of
/// the database compares bytes on an Alpine image, `Zebra` before `abc`.
const NAME: &str = r#""challenges"."name" COLLATE "und-x-icu""#;

/// The bound of `ck_challenges_name`, in characters.
const NAME_MAX_CHARS: usize = 200;

/// The rank of a challenge without a difficulty, so that it comes last: past
/// `insane` going up, before `easy` going down.
fn no_difficulty(order: SortOrder) -> i32 {
    match order {
        SortOrder::Asc => 5,
        SortOrder::Desc => 0,
    }
}

fn rank(difficulty: Difficulty) -> i32 {
    match difficulty {
        Difficulty::Easy => 1,
        Difficulty::Medium => 2,
        Difficulty::Hard => 3,
        Difficulty::Insane => 4,
    }
}

const DIFFICULTIES: [Difficulty; 4] = [
    Difficulty::Easy,
    Difficulty::Medium,
    Difficulty::Hard,
    Difficulty::Insane,
];

/// What a list is sorted by, as the database computes it. `key_of` gives the
/// same for a row already read.
fn sort_key(sort: ChallengeSort, order: SortOrder) -> Expr {
    use challenges::Column;
    match sort {
        ChallengeSort::CreatedAt => Column::CreatedAt.into_expr(),
        ChallengeSort::UpdatedAt => Column::UpdatedAt.into_expr(),
        ChallengeSort::Name => Expr::cust(NAME),
        ChallengeSort::Points => Column::Points.into_expr(),
        ChallengeSort::Difficulty => DIFFICULTIES
            .into_iter()
            .fold(CaseStatement::new(), |ranks, difficulty| {
                ranks.case(Column::Difficulty.eq(difficulty.as_str()), rank(difficulty))
            })
            .finally(no_difficulty(order))
            .into(),
    }
}

/// The value one challenge is sorted by.
#[derive(Debug, Clone, PartialEq)]
enum Key {
    At(DateTime<Utc>),
    Name(String),
    Points(i32),
    Rank(i32),
}

impl Key {
    fn of(head: &ChallengeHead, sort: ChallengeSort, order: SortOrder) -> Self {
        match sort {
            ChallengeSort::CreatedAt => Self::At(head.created_at),
            ChallengeSort::UpdatedAt => Self::At(head.updated_at),
            ChallengeSort::Name => Self::Name(head.name.clone()),
            ChallengeSort::Points => Self::Points(head.points),
            ChallengeSort::Difficulty => Self::Rank(
                head.difficulty
                    .as_deref()
                    .and_then(Difficulty::parse)
                    .map_or(no_difficulty(order), rank),
            ),
        }
    }

    fn into_value(self) -> Expr {
        match self {
            Self::At(at) => Expr::val(at),
            Self::Name(name) => Expr::val(name),
            Self::Points(number) | Self::Rank(number) => Expr::val(number),
        }
    }
}

/// Where a page of challenges ended. What `page_cursor` says of its own holds
/// for this one.
///
/// It names the sort and the order it was made for: read under another, its
/// value would be compared with something else.
#[derive(Debug, PartialEq)]
struct ListCursor {
    key: Key,
    id: Uuid,
}

impl ListCursor {
    const VERSION: u8 = 1;

    fn kind(sort: ChallengeSort, order: SortOrder) -> [u8; 3] {
        let sort = match sort {
            ChallengeSort::CreatedAt => 0,
            ChallengeSort::UpdatedAt => 1,
            ChallengeSort::Name => 2,
            ChallengeSort::Points => 3,
            ChallengeSort::Difficulty => 4,
        };
        let order = match order {
            SortOrder::Asc => 0,
            SortOrder::Desc => 1,
        };
        [Self::VERSION, sort, order]
    }

    fn encode(&self, sort: ChallengeSort, order: SortOrder) -> String {
        let mut bytes = Self::kind(sort, order).to_vec();
        bytes.extend(self.id.as_bytes());
        match &self.key {
            Key::At(at) => bytes.extend(page_cursor::micros(*at)),
            Key::Name(name) => bytes.extend(name.as_bytes()),
            Key::Points(number) | Key::Rank(number) => bytes.extend(number.to_be_bytes()),
        }
        URL_SAFE_NO_PAD.encode(bytes)
    }

    fn parse(text: &str, sort: ChallengeSort, order: SortOrder) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
        let (kind, rest) = bytes.split_first_chunk::<3>()?;
        let (id, value) = rest.split_first_chunk::<16>()?;
        if *kind != Self::kind(sort, order) {
            return None;
        }
        let number = || Some(i32::from_be_bytes(value.try_into().ok()?));
        let key = match sort {
            ChallengeSort::CreatedAt | ChallengeSort::UpdatedAt => {
                Key::At(page_cursor::instant(value.try_into().ok()?)?)
            }
            // U+0000 is the one character PostgreSQL would not compare.
            ChallengeSort::Name => std::str::from_utf8(value)
                .ok()
                .filter(|name| !name.contains('\0') && name.chars().count() <= NAME_MAX_CHARS)
                .map(|name| Key::Name(name.to_owned()))?,
            ChallengeSort::Points => Key::Points(number()?),
            ChallengeSort::Difficulty => Key::Rank(number()?),
        };
        Some(Self {
            key,
            id: Uuid::from_bytes(*id),
        })
    }
}

/// The challenges `input` asks for, and how many there are in each status and
/// each category with the first page.
///
/// `input` has been through `validate()`, for the names of the fields. What
/// bounds the work is held here all the same.
pub async fn search_challenges(
    db: &DatabaseConnection,
    workspace_id: Uuid,
    actor_id: Uuid,
    input: &ChallengeSearchInput,
) -> Result<ChallengePage, ChallengeError> {
    let (workspace, _) =
        workspace_service::get_workspace_for_member_by_id(db, workspace_id, actor_id).await?;
    let (sort, order) = (input.sort, input.order);
    let limit = input.limit.clamp(1, ChallengeSearchInput::MAX_LIMIT);
    let after = input
        .cursor
        .as_deref()
        .map(|text| ListCursor::parse(text, sort, order).ok_or(InvalidCursor))
        .transpose()?;
    let first_page = after.is_none();

    let assigned = assigned(db, &workspace, actor_id, input.assignee).await?;
    let wanted = page(workspace.id, input, assigned, after, limit).into_model::<ChallengeHead>();
    let mut heads = match input.words().next() {
        Some(_) => searched(db, wanted).await?,
        None => wanted.all(db).await?,
    };

    let more = page_cursor::cut(&mut heads, limit);
    let next_cursor = heads.last().filter(|_| more).map(|last| {
        let key = Key::of(last, sort, order);
        ListCursor { key, id: last.id }.encode(sort, order)
    });
    let items = summaries(db, &workspace, heads).await?;
    let (counts, category_counts) = match first_page {
        true => Some(count_challenges(db, workspace.id).await?),
        false => None,
    }
    .unzip();
    Ok(ChallengePage {
        items,
        next_cursor,
        counts,
        category_counts,
    })
}

/// How long a search may run. The slowest a workspace can be made to hold takes
/// a third of it.
const SEARCH_TIMEOUT_MS: &str = "2000";

/// Runs a query that compares texts, within `SEARCH_TIMEOUT_MS`.
///
/// On one core, and without compiling the query: PostgreSQL would do both for
/// what looks this expensive, and sixteen searches at once then took more than
/// the 256 MiB its container had, which kills it for everyone. Compiling took
/// half a second, for a search of thirty milliseconds.
///
/// What is searched is bound to it, and PostgreSQL logs the statement it stops
/// without what is bound, unless its owner asked otherwise: not for this one.
async fn searched<S: SelectorTrait>(
    db: &DatabaseConnection,
    wanted: Selector<S>,
) -> Result<Vec<S::Item>, ChallengeError> {
    let local = |name: &str, value: &str| Func::cust("set_config").arg(name).arg(value).arg(true);
    let bounds = Query::select()
        .expr(local("statement_timeout", SEARCH_TIMEOUT_MS))
        .expr(local("jit", "off"))
        .expr(local("max_parallel_workers_per_gather", "0"))
        .expr(local("log_parameter_max_length_on_error", "0"))
        .take();

    let txn = db.begin().await?;
    txn.query_one(&bounds).await?;
    let found = wanted.all(&txn).await.map_err(|err| match stopped(&err) {
        true => ChallengeError::SearchTimeout,
        false => err.into(),
    })?;
    txn.commit().await?;
    Ok(found)
}

/// Whether PostgreSQL cancelled the query, `query_canceled`.
fn stopped(err: &DbErr) -> bool {
    let (DbErr::Query(RuntimeErr::SqlxError(err)) | DbErr::Exec(RuntimeErr::SqlxError(err))) = err
    else {
        return false;
    };
    err.as_database_error()
        .and_then(|refusal| refusal.code())
        .is_some_and(|code| code == "57014")
}

/// A word shorter than this is in every description: only the name and the
/// tags are looked at.
const DESCRIPTION_MIN_CHARS: usize = 3;

/// Whether a challenge holds `word`, anywhere in its name, its description or
/// one of its tags.
///
/// `strpos`, not `LIKE`: `%` and `_` are characters like the others, and a
/// pattern made to be slow costs a third as much.
fn holds(word: &str) -> Condition {
    let is_in = |text: Expr| {
        Expr::from(
            Func::cust("strpos")
                .arg(text)
                .arg(search_text::sought(word)),
        )
        .gt(0)
    };
    let text = match word.chars().count() < DESCRIPTION_MIN_CHARS {
        true => search_text::normalised(challenges::Column::Name.into_expr()),
        false => Expr::col((challenges::Entity, Alias::new("search_text"))),
    };
    // A tag's slug is what the column would make of it: lowercase, no accent.
    let tagged = challenge_tags::Entity::find()
        .inner_join(tags::Entity)
        .filter(of_the_row(challenge_tags::Column::ChallengeId))
        .filter(is_in(tags::Column::Slug.into_expr().cast_as("text")));
    Condition::any()
        .add(is_in(text))
        .add(Expr::exists(tagged.into_query()))
}

/// The query of one page, and of one challenge more: it tells whether there is
/// another.
fn page(
    workspace_id: Uuid,
    input: &ChallengeSearchInput,
    assigned: Option<Expr>,
    after: Option<ListCursor>,
    limit: u64,
) -> Select<challenges::Entity> {
    use challenges::Column;

    let mut matching = Condition::all().add(Column::WorkspaceId.eq(workspace_id));
    if !input.categories.is_empty() {
        matching = matching.add(Column::Category.is_in(&input.categories));
    }
    if !input.statuses.is_empty() {
        let statuses = input.statuses.iter().map(ChallengeStatus::as_str);
        matching = matching.add(Column::Status.is_in(statuses));
    }
    if !input.difficulties.is_empty() {
        let mut any = Condition::any();
        for filter in &input.difficulties {
            any = any.add(match filter.difficulty() {
                Some(difficulty) => Column::Difficulty.eq(difficulty.as_str()),
                None => Column::Difficulty.is_null(),
            });
        }
        matching = matching.add(any);
    }
    // Each tag, not any. One subquery that counts them, not one for each: ten
    // joins to put in order cost the planner 12 MiB, at every such list.
    let wanted: BTreeSet<Uuid> = input.tag_ids.iter().copied().collect();
    if !wanted.is_empty() {
        let every_one = challenge_tags::Column::TagId
            .count()
            .eq(wanted.len() as i64);
        let carrying = challenge_tags::Entity::find()
            .select_only()
            .column(challenge_tags::Column::ChallengeId)
            .filter(challenge_tags::Column::TagId.is_in(wanted))
            .group_by(challenge_tags::Column::ChallengeId)
            .having(every_one);
        matching = matching.add(Column::Id.in_subquery(carrying.into_query()));
    }
    matching = matching.add_option(assigned);
    // Last: the cheaper conditions leave it fewer challenges to read.
    for word in input.words() {
        matching = matching.add(holds(word));
    }

    let key = || sort_key(input.sort, input.order);
    if let Some(ListCursor { key: value, id }) = after {
        let place = Expr::tuple([key(), Column::Id.into_expr()]);
        let end = Expr::tuple([value.into_value(), Expr::val(id)]);
        matching = matching.add(match input.order {
            SortOrder::Asc => place.gt(end),
            SortOrder::Desc => place.lt(end),
        });
    }
    let order = match input.order {
        SortOrder::Asc => Order::Asc,
        SortOrder::Desc => Order::Desc,
    };

    challenges::Entity::find()
        .select_only()
        .columns([
            Column::Id,
            Column::WorkspaceId,
            Column::Slug,
            Column::Name,
            Column::Category,
            Column::Difficulty,
            Column::Points,
            Column::Status,
            Column::CreatedBy,
            Column::SolvedBy,
            Column::SolvedAt,
            Column::CreatedAt,
            Column::UpdatedAt,
        ])
        .expr_as(Column::FlagEncrypted.is_not_null(), "has_flag")
        .filter(matching)
        .order_by(key(), order.clone())
        .order_by(Column::Id, order)
        .limit(limit + 1)
}

/// Joins a subquery to the challenge the outer query is on.
fn of_the_row<C: ColumnTrait>(challenge_id: C) -> Expr {
    challenge_id
        .into_expr()
        .equals((challenges::Entity, challenges::Column::Id))
}

/// What `filter` asks of the assignments, as a condition on a challenge.
async fn assigned(
    db: &DatabaseConnection,
    workspace: &workspaces::Model,
    actor_id: Uuid,
    filter: Option<AssigneeFilter>,
) -> Result<Option<Expr>, ChallengeError> {
    use challenge_assignments::Column;

    let to = |users: HashSet<Uuid>| -> SelectStatement {
        challenge_assignments::Entity::find()
            .filter(of_the_row(Column::ChallengeId))
            .filter(Column::UserId.is_in(users))
            .into_query()
    };
    let user = match filter {
        None => return Ok(None),
        Some(AssigneeFilter::Me) => actor_id,
        Some(AssigneeFilter::User(user)) => user,
        Some(AssigneeFilter::None) => {
            let everyone: Vec<Uuid> = challenge_assignments::Entity::find()
                .select_only()
                .column(Column::UserId)
                .distinct()
                .inner_join(challenges::Entity)
                .filter(challenges::Column::WorkspaceId.eq(workspace.id))
                .into_tuple()
                .all(db)
                .await?;
            let present = permissions_service::with_access(db, workspace, everyone).await?;
            return Ok(Some(Expr::exists(to(present)).not()));
        }
    };
    // Nobody, when they have no access: the condition then holds nowhere.
    let present = permissions_service::with_access(db, workspace, [user]).await?;
    Ok(Some(Expr::exists(to(present))))
}

/// What the page shows of `heads`, in their order.
async fn summaries(
    db: &DatabaseConnection,
    workspace: &workspaces::Model,
    heads: Vec<ChallengeHead>,
) -> Result<Vec<ChallengeSummary>, ChallengeError> {
    let ids: Vec<Uuid> = heads.iter().map(|head| head.id).collect();
    let mut tags = load_tags(db, &ids).await?;
    let mut assigned = load_assigned(db, workspace, &ids).await?;
    let notes = note_service::count_notes(db, &ids).await?;
    let attachments = attachment_service::count_attachments(db, &ids).await?;

    let mut named: Vec<Option<Uuid>> = Vec::new();
    named.extend(
        heads
            .iter()
            .flat_map(|head| [head.created_by, head.solved_by]),
    );
    for assigned in assigned.values() {
        named.extend(assigned.first.iter().map(|(user, _)| Some(*user)));
    }
    let people = people::load(db, named).await?;

    heads
        .into_iter()
        .map(|head| {
            let id = head.id;
            let Assigned { first, count } = assigned.remove(&id).unwrap_or_default();
            let extras = ChallengeExtras {
                assignees: first
                    .into_iter()
                    .filter_map(|(user, at)| Some(assignee(people.get(&user)?, at)))
                    .collect(),
                assignee_count: count,
                tags: tags.remove(&id).unwrap_or_default(),
                note_count: notes.get(&id).copied().unwrap_or_default(),
                attachment_count: attachments.get(&id).copied().unwrap_or_default(),
            };
            ChallengeSummary::try_from_head(head, workspace, &people, extras)
                .ok_or(ChallengeError::DataIntegrity(id))
        })
        .collect()
}

fn assignee(person: &Person, assigned_at: DateTime<Utc>) -> ChallengeAssignee {
    let Person {
        user_id,
        handle,
        first_name,
        last_name,
        avatar_version,
    } = person.clone();
    ChallengeAssignee {
        user_id,
        handle,
        first_name,
        last_name,
        avatar_version,
        assigned_at,
    }
}

/// The tags each of these challenges carries, by slug; one that has none is
/// absent. Not filtered by workspace: a tag of another one is refused by the
/// summary, not left out in silence.
async fn load_tags<C: ConnectionTrait>(
    conn: &C,
    challenge_ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<tags::Model>>, DbErr> {
    let links = challenge_tags::Entity::find()
        .filter(challenge_tags::Column::ChallengeId.is_in(challenge_ids.iter().copied()))
        .find_also_related(tags::Entity)
        .all(conn)
        .await?;
    let mut by_challenge: HashMap<Uuid, Vec<tags::Model>> = HashMap::new();
    for (link, tag) in links {
        by_challenge
            .entry(link.challenge_id)
            .or_default()
            .extend(tag);
    }
    for tags in by_challenge.values_mut() {
        tag_service::sort_by_slug(tags);
    }
    Ok(by_challenge)
}

/// Who is assigned to one challenge and still has access.
#[derive(Default)]
struct Assigned {
    /// The first of them, with when they were.
    first: Vec<(Uuid, DateTime<Utc>)>,
    count: u64,
}

async fn load_assigned<C: ConnectionTrait>(
    conn: &C,
    workspace: &workspaces::Model,
    challenge_ids: &[Uuid],
) -> Result<HashMap<Uuid, Assigned>, ChallengeError> {
    use challenge_assignments::Column;

    let rows = challenge_assignments::Entity::find()
        .filter(Column::ChallengeId.is_in(challenge_ids.iter().copied()))
        .order_by_asc(Column::AssignedAt)
        .order_by_asc(Column::UserId)
        .all(conn)
        .await?;
    let users: Vec<Uuid> = rows.iter().map(|row| row.user_id).collect();
    let present = permissions_service::with_access(conn, workspace, users).await?;

    let mut by_challenge: HashMap<Uuid, Assigned> = HashMap::new();
    for row in rows {
        if !present.contains(&row.user_id) {
            continue;
        }
        let assigned = by_challenge.entry(row.challenge_id).or_default();
        assigned.count += 1;
        if assigned.first.len() < ChallengeSummary::ASSIGNEES {
            assigned.first.push((row.user_id, row.assigned_at.into()));
        }
    }
    Ok(by_challenge)
}

/// How many challenges the workspace has, by status and by category. One query
/// for both, so the second adds none.
async fn count_challenges(
    db: &DatabaseConnection,
    workspace_id: Uuid,
) -> Result<(ChallengeCounts, Vec<CategoryCounts>), DbErr> {
    use challenges::Column;

    // Grouped as text: on the citext column, which lowers every value it
    // compares, the same query takes twice as long. It splits no category, a
    // challenge holds its slug as `categories` spells it.
    let category = || Column::Category.into_expr().cast_as("text");
    let rows: Vec<(String, String, i64)> = challenges::Entity::find()
        .select_only()
        .column_as(category(), "category_slug")
        .column(Column::Status)
        .column_as(Column::Id.count(), "count")
        .filter(Column::WorkspaceId.eq(workspace_id))
        .group_by(category())
        .group_by(Column::Status)
        .into_tuple()
        .all(db)
        .await?;
    let mut counts = ChallengeCounts::default();
    let mut by_category = BTreeMap::<String, (u64, u64)>::new();
    for (category, status, count) in rows {
        // `ck_challenges_status` admits no other.
        let Some(status) = ChallengeStatus::parse(&status) else {
            continue;
        };
        let count = count.unsigned_abs();
        *match status {
            ChallengeStatus::Todo => &mut counts.todo,
            ChallengeStatus::InProgress => &mut counts.in_progress,
            ChallengeStatus::Solved => &mut counts.solved,
            ChallengeStatus::Blocked => &mut counts.blocked,
        } += count;
        let (total, solved) = by_category.entry(category).or_default();
        *total += count;
        if status == ChallengeStatus::Solved {
            *solved += count;
        }
    }
    let by_category = by_category
        .into_iter()
        .map(|(category, (total, solved))| CategoryCounts {
            category,
            total,
            solved,
        })
        .collect();
    Ok((counts, by_category))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SORTS: [ChallengeSort; 5] = [
        ChallengeSort::CreatedAt,
        ChallengeSort::UpdatedAt,
        ChallengeSort::Name,
        ChallengeSort::Points,
        ChallengeSort::Difficulty,
    ];
    const ORDERS: [SortOrder; 2] = [SortOrder::Asc, SortOrder::Desc];

    fn key(sort: ChallengeSort) -> Key {
        match sort {
            ChallengeSort::CreatedAt | ChallengeSort::UpdatedAt => {
                Key::At(DateTime::from_timestamp_micros(1_798_000_000_123_456).expect("a date"))
            }
            ChallengeSort::Name => Key::Name("\u{1f6a9}".repeat(NAME_MAX_CHARS)),
            ChallengeSort::Points => Key::Points(i32::MAX),
            ChallengeSort::Difficulty => Key::Rank(3),
        }
    }

    /// Read under the sort and the order it was made for, and no other.
    #[test]
    fn a_cursor_comes_back_as_it_went_and_only_there() {
        for (sort, order) in SORTS.into_iter().flat_map(|s| ORDERS.map(|o| (s, o))) {
            let id = Uuid::now_v7();
            let text = ListCursor { key: key(sort), id }.encode(sort, order);
            for (other, way) in SORTS.into_iter().flat_map(|s| ORDERS.map(|o| (s, o))) {
                let read = ListCursor::parse(&text, other, way);
                let expected =
                    ((other, way) == (sort, order)).then(|| ListCursor { key: key(sort), id });
                assert_eq!(read, expected, "{sort:?} {order:?} as {other:?} {way:?}");
            }
        }
    }

    #[test]
    fn a_cursor_that_is_not_ours_is_refused() {
        let raw = |sort: ChallengeSort, value: &[u8]| {
            let mut bytes = ListCursor::kind(sort, SortOrder::Desc).to_vec();
            bytes.extend([7; 16]);
            bytes.extend(value);
            URL_SAFE_NO_PAD.encode(bytes)
        };
        let long = "n".repeat(NAME_MAX_CHARS + 1);
        for (sort, value) in [
            (ChallengeSort::CreatedAt, &(-1_i64).to_be_bytes()[..]),
            (ChallengeSort::CreatedAt, &i64::MAX.to_be_bytes()),
            (ChallengeSort::CreatedAt, &[0; 7]),
            (ChallengeSort::UpdatedAt, &[0; 9]),
            (ChallengeSort::Name, b"a\0b"),
            (ChallengeSort::Name, &[0xff]),
            (ChallengeSort::Name, long.as_bytes()),
            (ChallengeSort::Points, &[0; 3]),
            (ChallengeSort::Difficulty, &[0; 5]),
        ] {
            let read = ListCursor::parse(&raw(sort, value), sort, SortOrder::Desc);
            assert_eq!(read, None, "{sort:?} {value:?}");
        }
        let whole = raw(ChallengeSort::Points, &[0; 4]);
        let mut of_later = URL_SAFE_NO_PAD.decode(&whole).expect("ours");
        of_later[0] += 1;
        assert!(ListCursor::parse(&whole, ChallengeSort::Points, SortOrder::Desc).is_some());
        for text in [
            "",
            "x",
            "not base64!",
            &format!("{whole}="),
            &whole[..8],
            &URL_SAFE_NO_PAD.encode(of_later),
            &"A".repeat(100_000),
        ] {
            let read = ListCursor::parse(text, ChallengeSort::Points, SortOrder::Desc);
            assert_eq!(read, None);
        }
    }
}
