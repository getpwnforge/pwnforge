# Security invariants

Rules the codebase already follows, written down because breaking one is
usually invisible in review: the code still compiles, the tests still pass, and
nothing looks wrong until someone goes looking. Referenced from
[AGENTS.md](../AGENTS.md) and [SECURITY.md](../SECURITY.md).

## JWT claims carry identity, never authority

An access token holds `sub`, `iat` and `exp`, and nothing else. No roles, no
permissions, no email address, no display name.

Two reasons. A JWT is only checked for signature and expiry, so any permission
baked into one stays valid for the rest of its lifetime: demoting someone, or
removing them from a team, would not take effect until their token expired.
And a JWT is not encrypted: it is base64, readable by anyone holding it, so
every claim is published to the client and to anything that logs a request.

Permissions are resolved per request against the database, at the moment the
resource is loaded: in its extractor where one exists (`WorkspaceMember`), or in
the service call the handler makes first (`team_service::get_team_for_member`).
Suspension is checked the same way, through a short-lived cache that fails
through to the database rather than guessing. A request fills that cache only
where it is empty, and a change that blocks an account (a suspension, a
deletion) writes the blocked state into it rather than deleting the entry: a
request that read the account just before the change cannot then cache it as
active again.

## A 404 hides existence, a 403 admits it

The status code answers "what is this caller allowed to *know*", which is not
the same question as "what are they allowed to do".

- A **member whose role is insufficient** for an action already knows the
  resource exists, since they can see it. Answering `403` tells them nothing new.
- A **non-member**, or anyone who should not know the resource exists at all,
  gets `404`. A `403` here confirms that the slug or id they guessed is real,
  which turns the endpoint into an enumeration oracle.
- A **team member excluded from a workspace** counts as a non-member of it,
  even though their team can see it: they get `404`, exactly as if the
  workspace did not exist.

In practice this means resolving the resource and the caller's membership as a
single step, so "no such resource" and "not yours" cannot be told apart. See
`team_service::get_team_for_member` and `workspace_service::get_workspace_for_member`.
Role checks (`team_service::require_role`, `Membership::satisfies`) are only
reachable once membership is established.

What the request holds is looked at after that, or it would say what the status
hides:

- **An id in a path is a `PathId`, never a `Uuid`.** One that does not parse gets
  the `404` of one nobody has, in the same words. With `Uuid`, axum answers
  before the session is even looked at.
- **A handler does not call `validate()`** on a body meant for a workspace. The
  service judges it, in the order `challenge_service` states: access, role,
  archive, input, the thing itself, then whose it is. The list of challenges and
  the history of one do call it: they only read, so there is no archive to
  answer first, and the extractor has checked the access.
- **A filter that names something of elsewhere matches nothing.** A tag of
  another workspace, or someone who is not in this one, gives an empty list, the
  same as an id nobody has, and no error that would tell the two apart.
- **A cursor is not signed, and grants nothing** (`services::page_cursor`). The
  access and the filters are applied again on every page, so one made up only
  names another place in the same list. One that does not parse, or that was made
  for another sort, is refused (`422 invalid_cursor`), never taken for the first
  page. The id is part of the place, or rows of the same instant would be
  repeated or lost.

Two tests hold this for every route under `/workspaces/{slug}`, and fail on one
they do not know instead of leaving it out. `spec_walk` plays a visitor without
a session, a suspended account, a stranger and an excluded member on each route
of the OpenAPI document, and compares what the stranger gets, byte for byte, with
the answer for a workspace that does not exist. `content_matrix` plays each role
on what a workspace contains: live, archived, and past an event that locks it.

## One access resolution per resource, whatever the route

Every route that reaches a workspace (its detail, its members, its avatar, and
later its attachments) resolves access through the same function in
`workspace_service`, by slug or by id. No route re-derives the rule locally.

A second copy drifts without anyone noticing: a rule added to one path, such as
"an archived workspace's content is read-only", is missing from the other, which
quietly becomes a side door around it. (Read-only covers the content, not who
reaches it: excluding a member or removing a guest stays possible on an archived
workspace, while a write that can grant or change access is refused.)

## Whoever left is named on what they did, and assigned to nothing

Two rules, for two questions:

- **Who did this** is answered whether they still have access or not: the
  author of a note, the creator and the solver of a challenge, everyone a line
  of its history names (`people::load`). A deleted account is `null`.
- **Who is on this** is answered for those who have access now
  (`permissions_service::with_access`). An assignment outlives the access, and
  comes back with it, but until then it shows nowhere: not among the assignees,
  not in their number, and not through a filter. Asking for the challenges of
  someone excluded finds none, and a challenge that was theirs alone is listed
  as free. A filter that forgot the rule would tell what the display hides.

The history of a challenge never sends a `payload` as it is stored. Each line is
read back into the event that wrote it (`ActivityEvent::read`), and answered as
a type that names its fields. The title of a note and the name of a file are not
in the feed: they are read as they are now, and are `null` once the note or the
file is deleted. The privacy templates say who stays named: change them with
this.

The arrival of a guest (`member.joined`) names two people by id, the guest and
who invited them, and never the address of the invitation: guests and viewers
read the feed. Deleting either account takes its id out of the line, and the
line stays (`activity_service::forget_arrivals`). That runs **after** the
account's row is deleted. Before it, an arrival being committed would keep the
id, and the deletion of a workspace, which takes its members and then its feed,
could deadlock with this one.

## What outlasts a request reads the account again

The session, the account and the role are looked at when a request comes in. For
a request that ends within its 30 seconds, that is soon enough. An operation that
can last longer reads **the account and the role again, in the transaction that
writes its result**: an upload has fourteen minutes, in which its sender can be
suspended, ask for the deletion of their account, or leave the team.

- The account is read on its row and not in the gate's cache, which can be a few
  seconds late (`suspension_cache::read`, from the end of an upload).
- A blocked account gets the gate's `401`, and nothing is kept of what it sent.
- A download only reads. It checks once, at its start, and one under way goes on
  to its end: what it sends could already be read then.

## Leaving a team lifts no restriction

Someone who leaves a team, or is removed from it, loses every access the team
gave them, and what restricted them waits for their return. `team_departures`
records who left and when, `departed_workspace_restrictions` the workspaces they
were excluded from or held to a role no higher than their team role. Nothing of
it stays in `workspace_members`: a row there grants access whether or not its
holder is on the team, so off the team only a guest may have one.

- **Back on the team**, the restrictions apply again, whatever role they return
  with. One that would now raise them is dropped. The Captain or an Admin lifts
  them the usual way.
- **Coming back takes an invitation that names them**, by account or by an
  address they have verified, issued after they left, by someone who is an Admin
  or the Captain at the time it is accepted. A generic link never does it: it
  names nobody, so it does not say that anyone decided they may return. The
  answer is the `404` an unknown link gets.
- **As a guest**, an exclusion still closes the workspace, and a kept role caps
  the invited one. An Admin inviting them by username is told
  (`invitee_excluded`); a Member is not, since only Admins see exclusions, and
  neither is anyone inviting by address.
- **An invitation to a team lasts as long as its author's right to issue it.**
  Leaving, being removed, dropping below Admin or having one's account deleted
  deletes the ones they issued, generic and targeted.
- **So does a guest invitation to a workspace.** Its rule is the one that lets
  someone invite there, on the team and at least Member on that workspace
  (`workspace_invitation_service::inviting_access`), read again after every
  change that can end it: leaving or being removed, a lower team role, an
  exclusion, one's own included, a lower override or the end of a higher one,
  the account's deletion. What they have pending there is then cancelled, as
  `revoked`, its address erased. Accepting reads the rule once more, and answers
  the usual `404` when the author no longer passes it. Guests already admitted
  stay.
- **What was addressed to them goes with them.** Leaving a team, or being
  removed from it, deletes the invitations to that team that name them, and
  cancels the guest invitations pending for them on every workspace of it, by
  account or by an address they have verified. One the departure could not know
  was theirs, sent to an address they verify only later, is refused on its date:
  as for the team itself, an invitation has to be issued after `left_at`,
  however it names them. It is off their list too. One sent after they left is
  a new decision and is good, within the restrictions kept above.
- **An author barred from the instance ends nothing.** While their account is
  suspended, or its deletion scheduled, their invitations to a team or to a
  workspace are answered with the usual `404`, on acceptance and on preview, and
  are off the invitee's lists, which the counts and badges are made from
  (`invitation_service::barred_authors`, on the database and not on the gate's
  cache). They stay pending, listed as such where the team manages them, and are
  good again if that is lifted before they expire. Declining such an invitation
  stays allowed, on purpose: it only ends it, gives no access, and tells the
  invitee nothing they did not know.

A departure and a return lock in one order: accounts, team, member, the team's
workspaces by id, `workspace_members`, then invitations. The invitation to the
team is read again once the team is locked, since a departure may have landed
after the first read. For the same reason, accepting a guest invitation looks
for a departure once it has found its invitee off the team, and not only when it
reads the invitation. `left_at` and the `created_at` of `team_invitations` and
`workspace_invitations` are all the database's clock; an application-side date
on any would make their comparison meaningless. A new way to join a team goes through `team_service::add_member`,
which ends the departure; inserting the row directly would leave the
restrictions unapplied.

Sending or accepting a guest invitation locks the accounts it involves before
the workspace, and sending one locks its author's `team_members` row: a change
to their access is either seen, or comes after and finds the invitation. A new
way to change someone's access on a workspace calls
`workspace_invitation_service::close_without_right` once it is written.

A guest who is removed from a workspace, or leaves it, has the other invitations
to that workspace still pending for them cancelled, for the same reason: access
that ended comes back by a new decision, not by an older invitation.

## A password is written in one place, and sessions follow it

`account_password::write` is the only code that writes `users.password_hash`,
for the change from the settings, the reset by mail and the operator's
commands. In the transaction of its caller it locks the account, checks that
what justified the change still holds, writes the hash, spends every reset link
still pending and ends every session. The settings alone spare one, the session
that asked, and only if it belongs to the account.

- **The account's row is the lock, and it comes first**
  (`session_service::lock_user`), before its sessions and its links. Opening a
  session, rotating one, issuing a link and changing the password all take it,
  so one of them waits for the other and then reads what it left.
- **What was checked before the lock is read again under it.** Argon2 runs
  outside of any transaction, and a password can change in the time it takes. A
  sign-in whose password was replaced meanwhile, or whose account was
  suspended, opens no session; a change whose current password is no longer the
  current one writes nothing.
- **A link is spent by the reset it allows, or by any other.** Changing the
  password from the settings kills the reset link that whoever read the mailbox
  asked for before.

## A replayed refresh token ends the sessions once

A refresh token presented after a rotation retired it is a copy: every session
of the account ends. With it, every token of the account that a rotation
retired is marked `reuse_detected`, in the same transaction, and from then on is
refused as any ended session is. One replay is the signal; the next ones say
nothing new. Left as they were, any old copy could sign its owner out of the
sessions opened since, for the thirty days it had left, and fill the audit log.

`auth/refresh` is limited per IP before the token is looked up, then per account
once it is known to be live, and before it is spent. A `429` there never ends a
session: the token was not looked at, or not touched. The frontend keeps the
session, waits for the delay given, one timer per tab and one delay for all of
them (`refresh-pause.ts`), and the first tab to wake up refreshes for the
others. Only a refusal that is not a `429` signs out.

## Work that takes megabytes waits for a slot

A rate limit counts requests over time, not what they hold at once, and a
`spawn_blocking` task outlives the request that started it. Anything that takes
megabytes per request goes through a `services::work_slots::WorkSlots`, one per
kind of work for the whole process: `HASHES` for every Argon2 computation,
`UPLOADS` for the avatar bodies, `RENDERS` for the avatar renders. The files
sent and received have theirs in `services::transfer_slots`, and so do the large
texts, notes above all. Their counts come from one budget, written in
`work_slots`, and it is that budget a new kind of work, or a larger count, has to
fit in.

- The slot moves into the blocking closure, so it is held for as long as the
  memory is, past the request's timeout included.
- Freed memory goes back to the system: the backend image sets
  `MALLOC_MMAP_THRESHOLD_`. Without it glibc keeps the buffers of every thread
  that did such work, and the slots bound nothing over time.
- The avatar slot is taken before the body is read, after authentication.
- A request that waits too long is answered `503 service_unavailable`. A sign-in
  waits and is refused the same way whether the account exists or not, and
  costs the same Argon2 computation (`password_service::NO_ACCOUNT_HASH`). A
  refusal counts as no failed attempt.

A transfer of a file lasts minutes, so its slot has rules of its own:

- **It goes with the transfer, not with the request.** The body of a download
  outlives its handler, and an upload has to clean up after a client that left:
  each runs in a task of `BackgroundTasks`, which holds the slot. Dropping it is
  the only way to give it back, whether the transfer ends, is cut, fails, is
  stopped or panics.
- **An account has two uploads and four downloads at most**, refused at once
  with `429 too_many_transfers`: a single one would otherwise take every place.
- **Only the transfer leaves the 80 requests of `app.rs`.** What comes before
  it, the session, the role and the first transaction, uses the database pool
  those 80 are sized for. `middleware::transfer::Opening` holds the place until
  then.
- **Every wait is bounded** (`transfer::Pace`), on the client's side and on the
  store's: a silent one gives its place back after 30 seconds.

A large text, a note of 100,000 characters for one, has rules of its own too
(`api::large_text`):

- **Under 64 KiB, it takes no place, whatever happens.** With every place taken,
  an ordinary note is still read and written. The size a request announces
  decides for a write, with that of the stored text, which comes back in the
  answer; the size stored decides for a read, before the text is loaded. A
  request that announces nothing counts as large.
- **The place is held until the client has the last byte,** or for 30 seconds at
  most. Given back when the handler ends, it would bound nothing: the text sits
  in memory for as long as its client reads slowly.
- **A note is escaped a piece at a time,** small ones included, never turned into
  JSON whole: a control character takes six bytes there.
- **A route that takes more than 64 KiB says so itself,** in axum
  (`NOTE_BODY_BYTES`, `CHALLENGE_BODY_BYTES`) and in a `location` of
  `frontend/nginx.conf` that matches it to its last character. `nginx-check`
  holds both sides of each limit.

An answer that lists has no place. Those of a workspace come in pages instead,
each under 512 KiB with the longest texts it may hold, and the budget in
`work_slots` counts one for every connection nginx has left once the transfers,
the large texts and the avatars have theirs. So a page of challenges leaves out
the long texts and shows five assignees with their number rather than all of
them, and a test holds its size (`the_largest_page_fits_its_share_of_the_memory`).
A new list has a page, or a quota that keeps it under that size.

The bundled database has less room: 384 MiB, of which its buffers take 128 and
twenty busy connections about 85. `shared_buffers` and the memory limit are set
together in `docker-compose.yml`, and changing either, or the size of the pool,
takes a new measure. A caller chooses the shape of the queries that filter:

- a connection keeps sixteen prepared statements (`PREPARED_STATEMENTS`), since
  a list of another length is another statement, with a plan of its own;
- a filter with several values is one condition or one subquery, never a join
  for each: PostgreSQL tries joins in every order, and ten tags asked for that
  way took 12 MiB to plan. `the_heaviest_list_is_planned_in_little_memory`
  explains every query of a list, and a new filter belongs in it.

Either one alone let a single account have the database killed, at the 256 MiB
it had then.

nginx, in front, holds no slot but has a budget too. The bodies it is receiving
sit in a sized `/tmp`, those of attachments aside, which it passes on as they
come, and what each connection costs, in nginx and in the
kernel, is multiplied by a fixed number of connections: `worker_processes` times
`worker_connections` in `frontend/nginx.main.conf`, those to the backend
included, and the `tcp_rmem` and `tcp_wmem` of `docker-compose.yml`. Raising any
of them takes a new measure against the container's memory limit.

That fixed number is shared, so one client gets at most 100 requests at once
(`limit_conn` in `frontend/nginx.conf`), then `429`. A proxied request takes two
connections, hence less than half of the 256. The WebSocket will hold two per
open tab, all the time: both numbers are to be set again with it. nginx counts a
request once its headers are read, and one whose headers never end is not
counted: only a proxy in front stops those.

## A Redis that is gone keeps nobody waiting

Redis holds the rate limits and a cache of who is suspended, nothing that would
be missed. So its absence costs a request about one second, not one per command,
and never the thirty after which a request is given up. `services::redis_link` is
the only way to it:

- **One command waits, not each.** The first that has no answer within a second
  closes the link, and every other fails at once until Redis is back. A sign-in
  sends five commands one after the other: a bound on each would be a bound on
  nothing. A request waits a second time only if Redis comes back and goes again
  while it runs. The `ConnectionManager` of the `redis` crate makes each command
  wait for its attempts to connect, 9.5 seconds with its defaults: its feature
  stays off.
- **Connecting has a longer bound, and no request waits for it.** A task of its
  own tries again until Redis answers, so a restart of Redis takes no restart of
  the backend.
- **Slow is not gone, up to a second.** A Redis that answers in 300 ms is waited
  for. A single answer that takes longer than a second closes the link for the
  whole instance: until the next attempt to connect succeeds, at once if Redis is
  well, the limits that let through do not count. An error it answers with, about
  a key or a command, does not close the link.
- **Connected is not enough.** The `redis` crate reports a success on a Redis
  that wants a password it was not given: every command then fails, and the
  limits that let through let everything through. So a connection is used once a
  `PING` has passed on it, at the start as later. A refused login stops the
  start; later, it leaves the link closed, and the logs name what to look at.
  Redis reading its data (`LOADING`) is waited for, like one that is not there.
- **The way to it is trusted.** The `redis` crate is built without TLS, so
  `rediss://` is refused at the start, and with `redis://` the password and the
  rest pass in clear. Redis stays on the host or on a private network, as in the
  Compose files.
- **What a failure means is the caller's to say:** a limit refuses or lets
  through by the table below, the suspension is read from the database, a mail
  that cannot be counted is not sent, and `/health` answers `503`.

## Rate limits fail open only where a secret sits underneath

When the limiter itself is unavailable, whether Redis is down or the network
blipped, an endpoint either refuses the request or lets it through. The
deciding question is whether anything else bounds abuse of that route:

| Underneath the endpoint | On limiter failure | Examples |
| --- | --- | --- |
| A password or an opaque token the caller must already hold | Fail **open** | `login`, `refresh`, `password/reset`, `email/verify`, `email/resend` |
| Nothing | Fail **closed** (`503`) | `register`, `password/forgot`, `contact`, `setup` |
| A session any account can open, and nothing bounding the work | Fail **closed** (`503`) | avatar upload, attachment upload, password change |
| A session on any team, and a mail to an address the caller names | Fail **closed** (`503`) | team and workspace invitations, by username or by address |
| A seat in a workspace, and rows that stay | Fail **closed** (`503`) | creation of a workspace, of a challenge, of a tag, of a note |
| A seat in a workspace, and secrets that come out | Fail **closed** (`503`) | reveal of a flag |
| A seat in a workspace, and seconds of the database | Fail **closed** (`503`) | search among the challenges |
| A role in a workspace, which an Admin can take away | Fail **open** | every other write under `/workspaces/{slug}` |

All but the first and the last are the ones that matter. The routes in the second are
reachable by anyone and most of them send mail to an address the caller never
proved they own, so an unlimited one is a free mailer, and for `register`,
unbounded account creation and an Argon2 CPU sink as well. The avatar upload
needs a session, but any account will do, and it hands attacker-chosen bytes
to an image decoder: an unmetered one is a CPU sink. An attachment is written to
a disk shared with the database, sixty an hour for an account. A password change has a
password underneath, but behind a session: whoever holds a stolen one could
otherwise guess the current password as fast as the server runs Argon2, and
make it run Argon2 as often. An invitation needs no more than a team of one's
own, and each one mails the invitee.

The last row is one limit for every write under a workspace, 120 a minute and
2,000 an hour for an account, on top of what each route has of its own. The
`WorkspaceMember` extractor counts it, so a new route cannot forget it, and
`spec_walk` checks that each one does. It passes without Redis because nothing
rests on it alone: refusing would stop everyone from working for as long as
Redis is down. It then leaves one line a minute in the logs, with the number of
writes that went uncounted.

It counts methods, and a read may have to be a `POST`: a flag that comes out, or
a search whose text must not reach nginx's log. Such a route takes
`WorkspaceMember<role::Reading<R>>`, is not counted there, and needs a limit of
its own where it costs more than a list. `challenges/search` has one for the
requests that hold a `q`; without it, it is a list like the others. Both are in
`READS_BY_POST`, which `spec_walk` checks.

A search reads every description of the workspace, so its bounds only hold
together:

- 64 characters and 4 words, and 60 a minute for an account;
- two seconds of the database (`statement_timeout`), then a `503`;
- one core and no compilation (`jit`): left to choose, PostgreSQL took enough
  memory for sixteen searches at once to have its container killed. These three
  settings are the transaction's alone;
- four at once, two for an account (`transfer_slots::SEARCHES`): the sixty of a
  single one, sent together, held every connection to the database. The place
  goes with the query and not with the request, which a client can drop.

Its text is compared with `strpos`, never `LIKE`: `%` and `_` mean nothing
there, and the worst pattern costs a third as much. Column and words go through
one SQL expression (`services::search_text`), which only changes with a migration
that rebuilds the column.

A count and what is left of its window come in one answer
(`rate_limit_service::check_windows`), and two windows in one as well. Asked for
apart, Redis could go in between, and a limit that fails open would let through
a request it had just found over the limit. When the answer has no delay, the
client is told the whole window.

`api::redis_outage` sends a request to every row of the table, and to every
other use of Redis, with it there, gone and frozen. A new use goes in both.

How many of anything an account, a team or a workspace may have is in
`services::quotas`, all in one place, with the lock each is counted under:
without it, creations sent at once all see room for one more.

A client is one IPv4 address, or one IPv6 /64: whoever has an IPv6 connection
has all of its addresses, and counted one by one they would be as many budgets.
`rate_limit_service::ip_key` is the only way an address gets into a key.

The invitation limits are per flow (team or workspace, by username or by
address), each with one window per author and one per team or workspace.
Under them sits one more, on the mailbox reached: three invitations a day,
whoever sends them. Sign-up mail has a count of its own, five a day, so that
neither uses up the other's.
That one never refuses the request, since a refusal would tell the author
the address was being flooded: past it, or when it cannot be read, the
request is answered as usual and only its mail is not sent. Its key holds
the address hashed, reduced to what names the mailbox
(`rate_limit_service::mailbox`): no `+tag`, no dots for Gmail, the domain in
its ASCII form. Each of those would otherwise be a fresh budget for the same
inbox. The key alone is reduced: the mail goes to the address as given, and an
address that cannot be reduced is counted as it is, never left uncounted.

The confirmation of a contact message goes to whatever address the visitor
typed, so it is capped the same way, by mailbox, but on a count of its own: two
a day. It neither spends the three above nor depends on them. Shared, three
messages in someone's name would keep their invitations from reaching them for a
day. Past the cap, or when it cannot be read, the operator still gets the
message and the visitor the same `204`. The confirmation is sent after the
answer (`BackgroundTasks`), as the sign-up notices are: sent before it, a slow
mail server would tell by the time taken whether the address was at its cap.

A window keyed on something a victim owns, an identifier or an address,
counts only the requests that got past the checks that justify it. Anyone
could fill it otherwise, and lock the victim out of signing in or of
resetting their password. So the IP window comes first, then Turnstile, then
that window: a sign-in counts against its identifier only once Turnstile has
passed; a reset request spends its address window after Turnstile; a resend
spends the windows of the account only with a live token for it.

## Failing a sign-in on a name does not keep its owner out

Without Turnstile, which is the default, anyone can fail sign-ins on anyone's
name. A count that bounds the search for a password is then also a way to lock
its owner out, so two things go together:

- **Every attempt is counted before its password is checked**
  (`rate_limit_service::reserve_login`): ten per quarter of an hour for an
  identifier from one network, fifty an hour for it from anywhere, both or
  neither, in one Lua script. Counted after, attempts sent together all read
  the count of the first. Counted one by one, a network already refused would go
  on filling the count all networks share.
- **A browser that already signed in to the account goes past those refusals**,
  the one per IP included, with ten attempts per quarter of an hour of its own.
  It holds the `known_device` cookie (`services::known_device`).

An attempt is given back unless its password was wrong. Nothing ever clears a
count: a third party who fills one would see it empty, and learn that someone
signs in with that address.

The cookie is a JWT signed with a key derived from `JWT_SECRET` and a label of
its own. The label is not optional: its claims include those of an access token,
and with the same key it would be one.

- **The signature is checked before any query.** A forged cookie is no cookie,
  and takes the ordinary path, IP limit included.
- **It holds a digest of the password's hash**, checked once the account is
  read. A new password ends every known device; the browser that chose it gets a
  new cookie. A reset by mail sets one too, and that is the way in for an owner
  on a new browser while their name is under attack.
- **Its attempts are counted on its own random number**, not on its account: a
  stolen cookie does not close the owner's other devices.
- **It never says whose it is.** Naming another account with it counts on the
  same windows, and once those refuse, answers `401` at the cost of a real
  check, never `429`. So a browser known for one account that signs in to
  another one under attack is told its password is wrong, even when it is right.
- **A sign-out keeps it.** It is worth nothing but those attempts.

An identifier no account could have (`LoginIdentifier`) names nobody and is not
looked up. PostgreSQL's `citext` holds `İ` for an `i`, Redis keys do not: each
spelling was a new count on the same account.

## An address is verified only from the mail sent to it

`email/verify` accepts one thing: a link mailed to the address. A sign-in
on an unverified address answers with a token of another kind,
`email_verification_resend`, which `email/resend` accepts and `email/verify`
never does. Knowing the password proves nothing about the mailbox: an account
registered with someone else's address would otherwise verify it, and receive
what is addressed to it, invitations included.

Anyone can register with anyone's address, so its owner can receive a link for
an account they never created. Confirming it would lend their address to a
stranger, so nothing is confirmed that was not named first:

- the mail and the page give the name of the account, and say to confirm
  nothing if it is not theirs;
- opening the link only reads (`email/preview`), so a mail scanner that follows
  links, or runs the page, confirms nothing. The confirmation is a click, and
  `email/verify` requires the username that was on screen;
- if other accounts wait on the address, the page lists them and preselects
  none. The link proves the mailbox, which is all any of them needs, so it can
  confirm any one of them, and none of another address.

A mistake can be undone. The address is then the account's, so its owner asks
for a reset, which replaces the password and ends every session (see
[above](#a-password-is-written-in-one-place-and-sessions-follow-it)).

Who asks for another mail decides what it is worth (`email/resend`). The handle
proves a password: one mail, within its hour, under the daily cap on sign-up
mail to the mailbox. Past the cap the answer is the same `202`, and no link is
issued, because a new one ends the one before, which the mailbox may still
have. A link that was received proves the mailbox, expired or used included: it
can ask again, for any account waiting there, outside the cap. Otherwise others
could keep the owner of an address out by using the cap up. Either way an
account gets one link a minute and five an hour, counted on the account: a new
token brings no new allowance.

Every link that carries a token carries it in the fragment (`#token=`),
which the browser never sends, so it stays out of every access log; a page
that reads one drops it from the address bar. An account that verifies no address
within seven days is deleted by the cleanup task, so an address registered
by someone who does not own it is not held for good.

## Registration never says whether an address has an account

An address is unique once verified, not once typed: a partial unique index
covers the verified ones (`idx_unique_verified_email`), and any number of
registrations can wait on the same address. So `auth/register` creates the
account whether the address is free, verified by someone else or held by
another registration, and nothing that follows tells these cases apart:

- **The answer.** `202`, no body, no cookie, after the same statements and the
  same commit. Only the username is an explicit refusal (`username_taken`):
  usernames are public.
- **The username afterwards.** Taken in every case, for the seven days the
  cleanup of unverified accounts leaves to confirm.
- **A sign-in.** With the username, `403 email_not_verified`. With the address,
  `401`: an address names the account that verified it and no other. Whoever has
  not confirmed yet signs in with their username, and the text of every `401`
  says so.
- **The time taken.** The address is never looked up while someone waits for an
  answer. That happens in the background task that sends the mail, for
  `password/forgot` too. The task starts after a random delay
  (`BackgroundTasks::spawn_apart`): run at once, it slowed the caller's next
  request by an amount that told whether the address was verified.

A sign-in with a verified address takes about 0.1 ms longer than with an unknown
one: a row is read. That is accepted, since it takes hundreds of tries on one
address, from the machine itself, where fifty an hour are allowed. A floor on
the answer's duration would not hold under load.

Only the mailbox learns which case it was: an address nobody verified gets the
verification link of the new account, a verified one gets a notice with plain
links to sign in and to reset the password. Both count against the daily cap on
sign-up mail to one mailbox, checked before a link is issued.

The first account to confirm an address keeps it, and the index decides between
two at once. The others are told (`email_already_confirmed`) by a link that only
the mailbox received. They are not deleted then: their usernames would become
free, which anyone can see.

An address no mail can go to (`a..b@example.test`) is refused before all of
it, with the answer a malformed address gets: `validation_failed`, from its
form alone. That check never looks the address up, so it answers a taken
one and a free one the same.

Two places still tell. Inviting by address answers `AlreadyMember` when a
member of the inviter's own team or workspace has that address verified,
which tells the inviter which address one of their members holds. The setup
wizard, behind its token and while it still has to run, names a taken address
(`admin_email_taken`).

Once it has run, the token that ran it must not become a way to ask. So
`SetupToken`, the first extractor of every setup route but `setup/status`, reads
the state of the setup in the database before it looks at the token, and answers
the same `404` before the body is read. The database decides, since another
instance may have run the wizard. `setup_service::complete` does it again under
the lock of the settings, before any rule about names, for the requests that
were already on their way. The token itself is dropped from memory
(`BootToken::forget`), and one the operator set is never logged: only a
generated one is, having nowhere else to go.

## A command names one account, and shows it before changing it

Usernames are chosen by their owners, so a value typed by an operator can mean
two things. `pwnforge-admin` never settles that by an order of preference: a
name that reads as the id of someone else used to be taken for the id, and the
suspension meant for its owner fell on the other account.

- **One lookup, `lookup::find_user`**, for every account named on the command
  line, `--actor` and the audit search included. `id:`, `username:` and
  `email:` say what the value is. A bare value is accepted only when it matches
  one account; otherwise the command is refused and lists each match with its
  id.
- **One way to a change, `target::TargetArgs::confirm`.** A command that changes
  an account takes `TargetArgs`, which prints the account and asks. A new
  command gets both by using it, and must not look the account up itself.
- **`--yes` needs a selector.** It removes the step where someone reads which
  account was matched, so it is refused with a bare value. Without a terminal
  and without `--yes`, nothing runs.

A new account cannot take a name that reads as an id
(`username_is_no_id`: registration, setup, and the setup's validation of the
administrator). Names taken before that rule stay valid, sign-in included, and
`pwnforge-admin user list --uuid-like` shows them.

## A text the database cannot hold is the client's error

PostgreSQL has no U+0000 in a text and fails the query with SQLSTATE 22021,
while JSON and a percent-encoded path both carry it. Left alone, one byte from
anybody was a 500 and an error line in the logs.

- **The net is in `AppError`.** `is_unstorable_text` finds that failure under
  any error and answers 422 `invalid_text`, without an error line. A route
  that forgets the rules below is covered.
- **The rules say what it means.** A slug holding it names nothing, so
  `get_team_by_slug` and `get_workspace_by_slug` answer 404 before any query.
  A sign-in identifier holding it names nobody (`LoginIdentifier`). Every text
  field stored as sent has `custom(function = no_nul)`, which names the field.

Do not refuse it in `JsonBody` instead: a password may hold it, since only its
hash is stored. `a_slug_with_a_nul_names_nothing_on_any_route` reads the routes
from the OpenAPI spec, so a new route that takes a slug is tested as soon as it
is documented.

## The logs hold an id and the nature of an error

A log line names an account by `user_id` and says what kind of failure it was.
It never holds a text that came from a client or from another service: logs are
shipped, kept and read by more people than the database.

- **An error is logged through `log_error::brief`**, never by its `Debug`.
  PostgreSQL quotes the row it refused, a mail server the address it does not
  know, an HTTP client the URL it called. What stays is the SQLSTATE and the
  constraint, the SMTP code, the HTTP status, or the message of an error of
  ours. `services/tests/log_fields.rs` reads the sources and refuses the rest,
  the object storage's errors excepted.
- **A refused JSON body** is logged by the field and the position. The value can
  be a password sent as a number, and an unknown field is the client's text.
- **An address with no account** is logged as `address_pseudonym`, a keyed
  digest: repeated attempts can be told, but a guess cannot be checked against
  the logs, as it could against a plain hash.
- **The name of a file is the client's text too.** It comes in a header,
  `X-Filename`, never in the URL, which nginx logs. It goes to the database and
  to the members who list the files, and nowhere else: not in the feed, the logs
  or an error.
- **What someone searches is in no log.** It goes in a body, never in the URL.
  `SearchText` masks its `Debug`, and its `Serialize` too, since `validator`
  keeps the value it refuses. PostgreSQL gets it as a bound value, so the
  statement it logs when it stops a search holds `$1`, and the search sets
  `log_parameter_max_length_on_error` to 0 for itself, in case the server asks
  for more. `what_is_searched_is_in_no_log` drives each way a search ends.
- **A body that carries a secret has no `Debug`.** The list in
  `domain/src/dto/mod.rs` does not compile otherwise; add a new one to it.

PostgreSQL keeps a log of its own, where the `DETAIL` line of an error quotes the
row. Both compose files set `log_error_verbosity=terse`, which leaves that line
out. An external database needs the same setting, and, if it logs statements or
their duration, `log_parameter_max_length=0`, without which it writes every bound
value: see the README.

`the_logs_hold_nothing_a_client_typed` drives the failures and reads the log at
`debug`. The `console` mail backend prints whole messages to the output, which
is its purpose; it is refused outside of local development.

## Only nginx decides the client's address

`X-Forwarded-For` is attacker-controlled: anyone can send one. What makes it
usable is not its shape or its length but who handed it over, so it is read
only when the connection comes from a proxy the operator listed. That decision
is made once, in the frontend's nginx (`real_ip` in
`frontend/nginx.main.conf`), and everything after it uses the result: the
access log, nginx's own limit, and the backend, which gets it as `X-Real-IP`.

- **By peer, not by counting hops.** A count holds only if every request goes
  through every hop, and one that reaches the port directly breaks that. The
  header is read from the right, up to the first address that is not a listed
  proxy: what a client put on the left is never reached.
- **A shared network is not a proxy.** Cloudflare's ranges, or any CDN's, carry
  the requests of all its customers, with an `X-Forwarded-For` one of them may
  have written. Only an address that nobody else can send from goes in
  `TRUSTED_PROXIES`.
- **nginx replaces the headers it passes on, it never adds to them.** A new
  `location` that proxies to the backend sets `X-Real-IP` and
  `X-Forwarded-For` to `$remote_addr`.
- **The backend chooses nothing.** `ClientIp` takes one valid `X-Real-IP`, and
  only with `BEHIND_NGINX`, which describes the compose file and is not a
  setting. Anything else is no address: nothing is recorded, and the rate
  limits count on the TCP peer. The mistake then groups clients, which is
  visible, and never lets one choose.
- **Docker's gateway is trusted only if the port is on the loopback.** It is
  the address of a proxy running on the host, but also the one Docker gives to
  clients from outside that it relays: those who come by IPv6, and possibly all
  of them without root. So `HTTP_BIND` defaults to `127.0.0.1`, and the
  frontend refuses to start (`frontend/40-trusted-proxies.sh`) when the two
  disagree. Refuse, not warn: nothing else would show that addresses are being
  forged.

A proxy missing from `TRUSTED_PROXIES` makes every client resolve to that
proxy, and all the per-IP limits collapse into one shared bucket: a single
attacker exhausting the login window locks out the entire instance. The access
log shows it, with the same address first and after `peer=` on every line.
`make nginx-check` tests all of this but the backend's part.

## A tag is only put on something of its own workspace

`challenge_tags` and `challenge_note_tags` hold two ids and no workspace, so the
database takes a link between a challenge and the tag of another team. The
services are all that stands in the way, and a leak here is a name another team
gave.

- **Writing goes through `tag_service::lock_usable_tags`**, for challenges and
  for notes alike. It takes the workspace, not an id of anything else, and
  hands back only tags of that workspace and system ones. Never insert a link
  from ids that did not come out of it.
- **An unknown tag and another workspace's are one answer**, `UnknownTag`, from
  one query that filters on the workspace. Looking the tag up first and
  comparing its workspace after would be a way to tell them apart.
- **Reading checks again.** `TagResponse::all_of` refuses a tag of another
  workspace, and every response that shows tags takes them from it: the
  challenge or the note is then a 500 with its id in the logs, rather than a
  leak nobody sees. One such note fails the list it is in.
- **System tags belong to nobody.** Any workspace uses them, none renames or
  deletes them, Captain included.

## The locks of a challenge are taken in one order

Two transactions that take the same locks in opposite orders wait for each other
until PostgreSQL kills one, and somebody gets a 500. A write on a challenge, on
its notes, its files or on the tags of its workspace takes what it needs of
these, in this order, and nothing after the last:

1. **the workspace's row**, `FOR SHARE` (`workspace_service::lock_for_member`):
   an archive or a move of `ends_at` cannot land before the commit;
2. **the workspace's catalogue** (`tag_service::lock_catalogue`), for a write to
   the tags themselves and for the creation or the deletion of a challenge.
   Without it the quotas can be passed, of tags and of challenges, and two
   operations that delete the same links in different
   orders can deadlock: two deletions of tags with two sets of them
   (`two_deletions_and_two_sets_do_not_deadlock`), or the deletion of a tag with
   that of a challenge two notes of which carry it
   (`a_tag_and_a_challenge_deleted_at_once_do_not_deadlock`). A stronger lock on
   the workspace's row would not do: two writers already sharing it would each
   wait for the other;
3. **the tags**, by id: `FOR KEY SHARE` to put them on something
   (`tag_service::lock_usable_tags`), `FOR UPDATE` to delete one;
4. **the challenge's row**, `FOR NO KEY UPDATE`
   (`challenge_service::locked_challenge`). It is also the lock of everything
   that hangs off the challenge, its notes and files included: their quota,
   their revisions and the refusal of a write on a deleted challenge all rest on
   it. Nothing locks a note's own row, nor an attachment's, so never write one
   without it;
5. **the attachments' quota**, an advisory lock on the whole instance
   (`attachment_service::begin_upload`), for the start of an upload alone. The
   quotas are sums, and two uploads that read them at once would both fit.
   Every upload of the instance waits for it: hold it for the sums and the
   reservation, never for a transfer.

Moving a flag to a new key (`flag_service::reseal`) takes the last one alone, a
challenge at a time, so it keeps to the order. It reads the flag again under that
lock, or a correction made meanwhile would be undone.

The order matters even between locks no two operations seem to share: with the
catalogue taken after the challenge, the deletion of a challenge, a set of its
tags and the deletion of one of them wait for each other in a ring, which
`the_locks_are_taken_in_an_order_that_makes_no_cycle` builds.

One cycle is left, and accepted: the purge of an account that wrote several notes
on a challenge, while that challenge is deleted. Neither side is half done: the
purge runs again on its schedule, and the deletion of the challenge is to be
asked for again. Closing it would mean ordering by hand what two cascades do.

An operation takes its instant after its last lock, which dates the row and its
line in the feed. This is the one place that states the order; the services refer
to it.

## A file is announced before it is stored, and is never opened by a browser

An attachment is whatever a member sends, malware included: that is what the
feature is for. Nothing here looks inside one, and nothing may run it.

- **It only ever comes out as a download.** `application/octet-stream`,
  `Content-Disposition: attachment`, `nosniff`, and a CSP of `default-src
  'none'; sandbox`. An HTML page shown on our origin would act as whoever opens
  it. Never serve one inline, by its own type, or by a public or presigned URL.
- **Access is checked on every download,** and the file is looked up by its id,
  its challenge and its workspace in one query. An id from elsewhere is a `404`.
- **`Filename` is the only way in for a name.** It replaces separators, control
  characters and those that reorder text, so that `photo<RLO>gnp.exe` cannot
  pass for an image. The header of a download is written from it
  (`Filename::content_disposition`), never from the raw text.
- **The object is queued for deletion before its first byte is sent,** due an
  hour later, in the transaction that reserves its size. A crash at any point
  leaves a row that names it. That row leaves the queue in the transaction that
  records the attachment, and only if it is not about to come due.
- **When the outcome of that transaction is unknown, nothing is deleted.** The
  cleanup starts by updating the row: gone, the attachment was recorded, and its
  object must stay.
- **The role and the account are read again once the file has come.** Fourteen
  minutes are enough to be suspended, to be removed from the workspace, or for
  the challenge to be deleted.
- **Deleting one does not need the store.** The row goes and the object is queued
  in one transaction; a store that does not answer delays the object alone.
- **A quota is a sum, never a counter:** the files recorded plus the sizes
  reserved, in a single statement. In two, a file passing from one to the other
  could be in neither. Too many files on a challenge is a `422`; too many bytes,
  a `507`.
- **What deletes a challenge or a workspace queues its prefix** before the
  commit. The rows go by cascade, and with them the only trace of the objects.

`pwnforge-admin storage orphans --delete` trusts the database over the bucket.
Over a database restored from an old backup, that would delete every file sent
since. It refuses when no object matches, keeps what is less than 24 hours old,
looks each object up again before it deletes it, and past 10% of the objects asks
for their number to be typed: `--yes` does not do. The audit log keeps how many
objects went, their size and their share of the bucket, and no key or name.

## Flag encryption covers the flag field, and nothing people type

`challenges.flag_encrypted` holds a flag under AES-256-GCM, with a key derived
from `PWNFORGE_FLAG_KEY` and the workspace's `key_salt`
(`services::flag_cipher`).

- **What it covers:** a flag entered in that field, against someone who reads
  the database without the master key: a dump, a leaked replica, a backup that
  does not hold `.env` too. A flag altered, or moved to another challenge, does
  not open.
- **What the database still says:** that there is a flag, its length, who solved
  the challenge and when.
- **Not against someone who can write to the database.** They can give
  themselves a seat on the team and ask the application, or delete the traces.
- **Nor against the server:** whoever runs the instance, or runs code in the
  backend, has the master key.
- **What it does not cover:** a flag typed anywhere else. Notes, their titles
  and excerpts, descriptions and connection info are stored in clear, and stay
  in every backup taken while they existed, even once deleted. Every member of
  the workspace reads its notes, viewers and guests included, and leaves no
  trace.

A flag comes out through `flag_service::reveal` alone, for a Member and up. It
commits a line of `flag_reveals` before it answers: no trace, no flag. An account
gets 30 a minute and 200 an hour, none without Redis, and no cache keeps the
answer (`no-store`). That line
is kept 90 days and outlives the challenge; a deleted account leaves it without
a name or an address. The privacy templates say all of this: change them with
it.

- **`Flag` has no `Serialize` and a masked `Debug`.** Check its text in
  `Flag::parse`, never with `#[validate(length)]`, whose error holds the value,
  and never read it with `String::from_utf8`, whose error shows the bytes.
- **A flag goes in a body, never in a URL:** nginx logs the whole request line.
- **The fixed blob in the tests is the format.** If it no longer opens, neither
  do the flags of any instance: the code is wrong. Never recompute it.
- **A new format changes both `info` strings together,** the key's
  (`pwnforge-flag-v1`) and the key id's (`pwnforge-flag-key-id`). The new id is
  what tells the two formats apart, since nothing else in the blob does, and it
  makes the old format a former key: the code opens both, writes the new one,
  and the rotation converts what is stored. With one string alone changed, a
  flag in the old format cannot be told from a damaged one.
- **The instance does not start with a key that is not the database's**
  (`flag_service::check_keys`). Started anyway, it would write new flags with
  that key and leave the database split between two.
- **`key_salt` is not a secret.** It sits in the same backups as what it salts,
  so destroying it erases nothing there. Changing the master key and destroying
  the former one does, for the whole instance.

Nothing detects a flag in a text: the format changes with every event, and a
filter that misses some would promise what it cannot keep. What the code does
hold is that neither the title nor the body of a note, nor its excerpt, goes to
the feed, to an error or to the logs. The types that carry them have no `Debug`,
`note.added` and `note.deleted` hold ids alone, and
`a_note_s_text_stays_out_of_the_logs_the_feed_and_the_errors` reads the logs of a
creation and of its refusals.
