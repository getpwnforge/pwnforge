// backend/crates/services/src/departure_service.rs

//! What a departure from a team leaves behind, and what a return finds.
//!
//! A person who leaves a team, or is removed from it, keeps no row in
//! `team_members` nor, unless they are a guest, in `workspace_members`: they
//! have no access and appear on no list. The workspace restrictions they left
//! with are kept apart, and apply again when they return.
//!
//! Every function here takes a transaction, since each of them is one part of
//! a departure or of a return. The rows are locked in one order, whoever
//! locks them: accounts, team, member, workspaces by id, workspace members,
//! invitations.

use std::str::FromStr;

use sea_orm::sea_query::{Expr, LockType, OnConflict, Query};
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseTransaction, DbErr, EntityTrait, ExprTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};
use uuid::Uuid;

use domain::dto::team::TeamRole;
use domain::dto::workspace::Membership;
use domain::entities::{
    departed_workspace_restrictions, team_departures, team_invitations, team_members, teams, users,
    workspace_invitations, workspace_members, workspaces,
};

use crate::invitation_service;

/// Locks the accounts a change refers to, before anything else of it.
///
/// `FOR KEY SHARE`: the rows written afterwards refer to them, so their
/// foreign keys take this same lock. Taken late, it would wait on an account
/// being deleted while that deletion waits on a row held here. An account
/// already gone is skipped, and the caller finds what went with it missing.
pub(crate) async fn lock_accounts(
    txn: &DatabaseTransaction,
    accounts: impl IntoIterator<Item = Uuid>,
) -> Result<(), DbErr> {
    users::Entity::find()
        .select_only()
        .column(users::Column::Id)
        .filter(users::Column::Id.is_in(accounts))
        .order_by_asc(users::Column::Id)
        .lock(LockType::KeyShare)
        .into_tuple::<Uuid>()
        .all(txn)
        .await?;
    Ok(())
}

/// Locks the accounts a membership change refers to (see `lock_accounts`),
/// then its team, before anything else of that change. False when the team is
/// gone.
///
/// `team_lock` is `NoKeyUpdate` for a departure and a return, which run one
/// at a time on a team: a second return would otherwise read the departure
/// too early, find none, and join as if nobody had left. It does not hold up
/// what only refers to the team, a workspace being created for one. It is
/// `KeyShare` for a write that only has to be ordered with the team's
/// deletion.
pub(crate) async fn lock_accounts_then_team(
    txn: &DatabaseTransaction,
    accounts: impl IntoIterator<Item = Uuid>,
    team_id: Uuid,
    team_lock: LockType,
) -> Result<bool, DbErr> {
    lock_accounts(txn, accounts).await?;

    Ok(teams::Entity::find_by_id(team_id)
        .lock(team_lock)
        .one(txn)
        .await?
        .is_some())
}

/// Locks `query`'s workspaces `FOR KEY SHARE`, in id order, and returns the
/// ones still there.
///
/// Before any `workspace_members` row of theirs is touched: deleting a
/// workspace takes its row first, then its members' by cascade. A change that
/// held a member's row and only then referred to the workspace would wait on
/// that deletion while it waits on the change. One deleted meanwhile is left
/// out, so nothing refers to it afterwards.
async fn lock_workspaces(
    txn: &DatabaseTransaction,
    query: sea_orm::Select<workspaces::Entity>,
) -> Result<Vec<Uuid>, DbErr> {
    query
        .select_only()
        .column(workspaces::Column::Id)
        .order_by_asc(workspaces::Column::Id)
        .lock(LockType::KeyShare)
        .into_tuple()
        .all(txn)
        .await
}

/// The role a kept row stands for: an unknown one reads as Viewer, as
/// `permissions_service::resolve` reads it.
fn role_of(role: &str) -> TeamRole {
    TeamRole::from_str(role).unwrap_or(TeamRole::Viewer)
}

/// Whether a row's role holds a member of role `team_role` back: the
/// exclusion, or a role no higher than theirs. An equal one counts, since it
/// still holds them back once their team role goes up. A higher one is a
/// grant, which leaving the team ends.
fn restricts(role: &str, team_role: TeamRole) -> bool {
    role == Membership::Excluded.as_str() || role_of(role).level() <= team_role.level()
}

/// Records that `user_id` left the team, and moves their rows on its
/// workspaces out of `workspace_members`: the ones that hold them back are
/// kept with the departure, the ones that raise them are dropped.
///
/// Guest rows stay, since a guest grant is made independently of the team:
/// someone admitted as a guest who later joined the team comes out of it with
/// the access they came in with.
///
/// The caller holds their `team_members` row `FOR UPDATE`, which every write
/// to these rows takes first (see `workspace_service::write_member`): one
/// that landed before is read here, one that comes later finds no member.
pub(crate) async fn record(
    txn: &DatabaseTransaction,
    team_id: Uuid,
    user_id: Uuid,
    team_role: TeamRole,
) -> Result<(), DbErr> {
    // A departure still recorded for someone on the team is out of date, and
    // so is what it kept: they came back by a way that did not end it, an
    // instance still running the previous version. Their rows say it all.
    team_departures::Entity::delete_by_id((team_id, user_id))
        .exec(txn)
        .await?;

    // `left_at` is the database's, from the column's default, on the clock
    // `team_invitations.created_at` is read from.
    team_departures::Entity::insert(team_departures::ActiveModel {
        team_id: Set(team_id),
        user_id: Set(user_id),
        ..Default::default()
    })
    .exec_without_returning(txn)
    .await?;

    let workspace_ids = lock_workspaces(
        txn,
        workspaces::Entity::find().filter(workspaces::Column::TeamId.eq(team_id)),
    )
    .await?;
    if workspace_ids.is_empty() {
        return Ok(());
    }

    let own_rows = Condition::all()
        .add(workspace_members::Column::UserId.eq(user_id))
        .add(workspace_members::Column::WorkspaceId.is_in(workspace_ids))
        .add(workspace_members::Column::IsGuest.eq(false));

    let kept: Vec<_> = workspace_members::Entity::find()
        .filter(own_rows.clone())
        .all(txn)
        .await?
        .into_iter()
        .filter_map(|row| {
            // No role overrides nothing: there is nothing to keep.
            let role = row.role?;
            restricts(&role, team_role).then(|| departed_workspace_restrictions::ActiveModel {
                workspace_id: Set(row.workspace_id),
                user_id: Set(user_id),
                team_id: Set(team_id),
                role: Set(if role == Membership::Excluded.as_str() {
                    role
                } else {
                    role_of(&role).as_str().to_owned()
                }),
            })
        })
        .collect();

    if !kept.is_empty() {
        departed_workspace_restrictions::Entity::insert_many(kept)
            .exec_without_returning(txn)
            .await?;
    }

    workspace_members::Entity::delete_many()
        .filter(own_rows)
        .exec(txn)
        .await?;

    Ok(())
}

/// Ends the departure of someone who just joined the team again as
/// `team_role`: their restrictions go back to `workspace_members`, then the
/// departure goes, and what was kept with it. Nothing for someone who never
/// left.
///
/// A role higher than `team_role` is not put back: kept to hold them back, it
/// would now raise them. On a workspace that has them as a guest meanwhile,
/// the exclusion wins, and otherwise the lower of the two roles.
pub(crate) async fn restore(
    txn: &DatabaseTransaction,
    team_id: Uuid,
    user_id: Uuid,
    team_role: TeamRole,
) -> Result<(), DbErr> {
    let of_theirs = Condition::all()
        .add(departed_workspace_restrictions::Column::TeamId.eq(team_id))
        .add(departed_workspace_restrictions::Column::UserId.eq(user_id));

    let named: Vec<Uuid> = departed_workspace_restrictions::Entity::find()
        .select_only()
        .column(departed_workspace_restrictions::Column::WorkspaceId)
        .filter(of_theirs.clone())
        .into_tuple()
        .all(txn)
        .await?;
    if !named.is_empty() {
        let still_there = lock_workspaces(
            txn,
            workspaces::Entity::find().filter(workspaces::Column::Id.is_in(named)),
        )
        .await?;

        let restrictions = departed_workspace_restrictions::Entity::find()
            .filter(of_theirs)
            .filter(departed_workspace_restrictions::Column::WorkspaceId.is_in(still_there))
            .all(txn)
            .await?;
        for restriction in restrictions {
            if restricts(&restriction.role, team_role) {
                put_back(txn, restriction).await?;
            }
        }
    }

    team_departures::Entity::delete_by_id((team_id, user_id))
        .exec(txn)
        .await?;

    Ok(())
}

async fn put_back(
    txn: &DatabaseTransaction,
    restriction: departed_workspace_restrictions::Model,
) -> Result<(), DbErr> {
    let guest_role =
        workspace_members::Entity::find_by_id((restriction.workspace_id, restriction.user_id))
            .lock_exclusive()
            .one(txn)
            .await?
            .and_then(|row| row.role);
    let role = capped(&restriction.role, guest_role.as_deref());

    // Not a guest's row any more, as when an Admin sets the role of a member
    // who came in as a guest (`workspace_service::set_member_override`).
    workspace_members::Entity::insert(workspace_members::ActiveModel {
        workspace_id: Set(restriction.workspace_id),
        user_id: Set(restriction.user_id),
        role: Set(Some(role)),
        is_guest: Set(false),
        ..Default::default()
    })
    .on_conflict(
        OnConflict::columns([
            workspace_members::Column::WorkspaceId,
            workspace_members::Column::UserId,
        ])
        .update_columns([
            workspace_members::Column::Role,
            workspace_members::Column::IsGuest,
        ])
        .to_owned(),
    )
    .exec_without_returning(txn)
    .await?;

    Ok(())
}

/// The lower of a kept restriction and another role on the same workspace.
fn capped(restriction: &str, other: Option<&str>) -> String {
    match other {
        Some(other)
            if restriction != Membership::Excluded.as_str()
                && role_of(other).level() < role_of(restriction).level() =>
        {
            role_of(other).as_str().to_owned()
        }
        _ => restriction.to_owned(),
    }
}

/// Deletes the invitations `author_id` issued, generic links and targeted
/// ones: to `team_id` when they may issue none there any more, to every team
/// when their account goes.
pub(crate) async fn revoke_issued_by<C: ConnectionTrait>(
    conn: &C,
    author_id: Uuid,
    team_id: Option<Uuid>,
) -> Result<(), DbErr> {
    let theirs = Condition::all()
        .add(team_invitations::Column::CreatedBy.eq(author_id))
        .add_option(team_id.map(|id| team_invitations::Column::TeamId.eq(id)));
    delete_invitations(conn, theirs).await
}

/// Deletes the invitations to a team that end with `user_id`'s membership:
/// the ones they issued, and the ones addressed to them, by account or by an
/// address they have verified. Those are older than the departure, so they
/// would bring nobody back, and would hold the place of the next one.
pub(crate) async fn revoke_at_departure(
    txn: &DatabaseTransaction,
    team_id: Uuid,
    user_id: Uuid,
) -> Result<(), DbErr> {
    let theirs = Condition::any()
        .add(team_invitations::Column::CreatedBy.eq(user_id))
        .add(invitation_service::addressed_to(
            team_invitations::Column::InvitedUserId,
            team_invitations::Column::InvitedEmail,
            user_id,
        ));
    let of_the_team = Condition::all()
        .add(team_invitations::Column::TeamId.eq(team_id))
        .add(theirs);
    delete_invitations(txn, of_the_team).await
}

/// Locks the rows in id order before deleting them: two of these deletions
/// can meet on the same ones, an invitation being one person's to have
/// issued and another's to have received.
async fn delete_invitations<C: ConnectionTrait>(conn: &C, which: Condition) -> Result<(), DbErr> {
    let ids: Vec<Uuid> = team_invitations::Entity::find()
        .select_only()
        .column(team_invitations::Column::Id)
        .filter(which)
        .order_by_asc(team_invitations::Column::Id)
        .lock_exclusive()
        .into_tuple()
        .all(conn)
        .await?;
    if ids.is_empty() {
        return Ok(());
    }

    team_invitations::Entity::delete_many()
        .filter(team_invitations::Column::Id.is_in(ids))
        .exec(conn)
        .await?;
    Ok(())
}

/// Matches the team invitations `user_id` may answer as far as a departure
/// goes: any, for a team they never left; otherwise only one that names them,
/// issued after they left, by someone who is an Admin of the team or its
/// Captain now.
///
/// A generic link names nobody, so it says nothing about them, whenever it
/// was made. Whether a targeted one is theirs is
/// `invitation_service::addressed_to`'s to say.
pub(crate) fn may_bring_back(user_id: Uuid) -> Condition {
    let of_invitation = |column| Expr::col((team_invitations::Entity, column));
    let departure = |column| Expr::col((team_departures::Entity, column));

    let their_departure = Query::select()
        .expr(Expr::val(1))
        .from(team_departures::Entity)
        .and_where(
            departure(team_departures::Column::TeamId)
                .equals((team_invitations::Entity, team_invitations::Column::TeamId)),
        )
        .and_where(departure(team_departures::Column::UserId).eq(user_id))
        .to_owned();
    let mut before_it_was_issued = their_departure.clone();
    before_it_was_issued.and_where(
        departure(team_departures::Column::LeftAt)
            .lt(of_invitation(team_invitations::Column::CreatedAt)),
    );

    let member = |column| Expr::col((team_members::Entity, column));
    let author_is_admin = Query::select()
        .expr(Expr::val(1))
        .from(team_members::Entity)
        .and_where(
            member(team_members::Column::TeamId)
                .equals((team_invitations::Entity, team_invitations::Column::TeamId)),
        )
        .and_where(member(team_members::Column::UserId).equals((
            team_invitations::Entity,
            team_invitations::Column::CreatedBy,
        )))
        .and_where(
            member(team_members::Column::Role)
                .is_in([TeamRole::Admin.as_str(), TeamRole::Captain.as_str()]),
        )
        .to_owned();

    Condition::any()
        .add(Expr::exists(their_departure).not())
        .add(
            Condition::all()
                .add(
                    Condition::any()
                        .add(team_invitations::Column::InvitedUserId.is_not_null())
                        .add(team_invitations::Column::InvitedEmail.is_not_null()),
                )
                .add(Expr::exists(before_it_was_issued))
                .add(Expr::exists(author_is_admin)),
        )
}

/// Matches the workspace invitations sent since `user_id` left the team of
/// their workspace, or any, for a team they never left. An older one is part of
/// what the departure ended, however it names them: by an address they verified
/// only afterwards, it could not be cancelled with the others.
///
/// The comparison is `may_bring_back`'s, on the same clock: both dates are the
/// database's.
pub(crate) fn not_sent_before_leaving(user_id: Uuid) -> Expr {
    let departure = |column| Expr::col((team_departures::Entity, column));
    let workspace = |column| Expr::col((workspaces::Entity, column));
    let invitation = |column| Expr::col((workspace_invitations::Entity, column));

    Expr::exists(
        Query::select()
            .expr(Expr::val(1))
            .from(team_departures::Entity)
            .inner_join(
                workspaces::Entity,
                workspace(workspaces::Column::TeamId)
                    .equals((team_departures::Entity, team_departures::Column::TeamId)),
            )
            .and_where(workspace(workspaces::Column::Id).equals((
                workspace_invitations::Entity,
                workspace_invitations::Column::WorkspaceId,
            )))
            .and_where(departure(team_departures::Column::UserId).eq(user_id))
            .and_where(
                departure(team_departures::Column::LeftAt)
                    .gte(invitation(workspace_invitations::Column::CreatedAt)),
            )
            .to_owned(),
    )
    .not()
}

/// `not_sent_before_leaving`, turned round, for one invitation.
pub(crate) async fn sent_before_leaving<C: ConnectionTrait>(
    conn: &C,
    invitation_id: Uuid,
    user_id: Uuid,
) -> Result<bool, DbErr> {
    Ok(workspace_invitations::Entity::find_by_id(invitation_id)
        .filter(not_sent_before_leaving(user_id))
        .one(conn)
        .await?
        .is_none())
}

/// What a departure holds `user_id` to on this workspace: `Excluded`, or the
/// role they may not exceed. `None` when nothing was kept for it, or when
/// they never left its team.
pub(crate) async fn kept_restriction<C: ConnectionTrait>(
    conn: &C,
    workspace_id: Uuid,
    user_id: Uuid,
) -> Result<Option<Membership>, DbErr> {
    Ok(
        departed_workspace_restrictions::Entity::find_by_id((workspace_id, user_id))
            .one(conn)
            .await?
            .map(|kept| {
                if kept.role == Membership::Excluded.as_str() {
                    Membership::Excluded
                } else {
                    Membership::Active(role_of(&kept.role))
                }
            }),
    )
}

/// Matches the workspace invitations a kept exclusion does not close to
/// `user_id`: the same rule as `kept_restriction`, inside a listing.
pub(crate) fn not_excluded_from_workspace(user_id: Uuid) -> Expr {
    let kept = |column| Expr::col((departed_workspace_restrictions::Entity, column));

    Expr::exists(
        Query::select()
            .expr(Expr::val(1))
            .from(departed_workspace_restrictions::Entity)
            .and_where(
                kept(departed_workspace_restrictions::Column::WorkspaceId).equals((
                    workspace_invitations::Entity,
                    workspace_invitations::Column::WorkspaceId,
                )),
            )
            .and_where(kept(departed_workspace_restrictions::Column::UserId).eq(user_id))
            .and_where(
                kept(departed_workspace_restrictions::Column::Role)
                    .eq(Membership::Excluded.as_str()),
            )
            .to_owned(),
    )
    .not()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Written out rather than derived from the code under test.
    #[test]
    fn a_role_holds_back_up_to_and_including_the_team_role() {
        assert!(restricts("excluded", TeamRole::Viewer));
        assert!(restricts("viewer", TeamRole::Member));
        assert!(restricts("viewer", TeamRole::Viewer));
        assert!(!restricts("member", TeamRole::Viewer));
        assert!(!restricts("admin", TeamRole::Member));
    }

    #[test]
    fn the_lower_role_wins_and_the_exclusion_over_any() {
        assert_eq!(capped("viewer", Some("member")), "viewer");
        assert_eq!(capped("member", Some("viewer")), "viewer");
        assert_eq!(capped("excluded", Some("viewer")), "excluded");
        assert_eq!(capped("member", None), "member");
    }
}
