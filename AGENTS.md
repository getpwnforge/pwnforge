# AGENTS.md

PwnForge: a collaborative CTF/offensive-security platform. Rust/Axum backend, React/TypeScript/Vite frontend, self-hosted or cloud, AGPL v3. Users are security professionals who will test this adversarially. See [docs/security-invariants.md](docs/security-invariants.md) before touching auth, permissions, or file handling.

**You must never open, submit, or merge a Pull Request.** Only the human developer does that. Per [AI_POLICY.md](AI_POLICY.md), an AI agent may prepare code, commits, and messages, but submitting the PR itself is a human-only action, no exceptions. Everything below describes what should be true about the code and commits before the human does that, not a step the agent performs.

## Setup

```bash
docker compose -f docker-compose.dev.yml up -d
```

Never use `docker-compose.yml` for local changes: that's prod, pre-built GHCR images, no hot-reload.

## Commands

```bash
# repo root
make test-backend

# backend/
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings

# frontend/
pnpm lint && pnpm typecheck && pnpm test && pnpm build
```

All seven must pass before the human submits a PR, and they are the checks
`ci.yml` runs.

Run the backend suite through `make test-backend`, not `cargo test` directly;
`make test-backend ARGS='-p services --test team_invitations'` runs part of it.
Parts of the suite talk to a real Postgres, Redis and object store; the target
starts some for the run, apart from the development stack, and removes them.
The tests read them from `PWNFORGE_TEST_*` variables only, through
`crates/test-env`: never make a test read `DATABASE_URL`, `REDIS_URL`,
`PWNFORGE_S3_*` or `.env`, which name the developer's own data. A bare
`cargo test` has none of these variables and fails with the command to run. CI
sets them itself and calls `cargo test --all-features --no-fail-fast`.

## Code style

- Commits: [Conventional Commits](https://www.conventionalcommits.org/), format `type(scope): summary`. Scopes: `auth teams workspaces challenges writeups ws stats api ui db docker ci repo deps`. `api` covers the backend's HTTP surface: routes, extractors, the mapping of errors to responses, and the OpenAPI spec. A feature scope wins when a change touches a single feature, its routes included, so `api` is kept for cross-cutting changes (shared extractors, error mapping, the OpenAPI spec as a whole, router configuration); `ws` covers everything WebSocket, the `ws-pubsub` crate included. `repo` covers repository metadata: root files such as AGENTS.md, CONTRIBUTING.md and README.md, and tooling configuration outside the CI workflows. `deps` covers dependency, toolchain and image updates. Where `deps` and `docker` overlap, a version bump (image, dependency or toolchain) is `deps`, and a change to how the containers are configured is `docker`.
- New primary keys: Postgres-native `uuidv7()`, not app-side UUID generation.
- Case-insensitive text (email, handle, slug): `CITEXT`, not `TEXT`.
- User-facing strings go through `t()` (i18next): one file per namespace under `frontend/src/locales/en/` and `frontend/src/locales/fr/`, kept key for key by `locales.test.ts`.
- API routes under `/api/v1/`; never break an existing v1 route. This holds from the first tagged release: before it, a route may change shape, provided the frontend and the OpenAPI spec follow in the same change.

## Testing instructions

- New endpoints need a positive test (correct role succeeds) and negative tests. Unit tests live in a `#[cfg(test)] mod tests` beside the code, which is the only place a test can reach a private item. Tests that need a real Postgres or Redis go in `crates/services/tests/`; `backend/` itself is a virtual workspace manifest with no `[package]`, so a `backend/tests/` directory would never be compiled. The expected status code for a negative test depends on what the requester should be allowed to know, not just whether they're blocked (see Permissions below):
  - A **member with an insufficient role** (e.g. Viewer trying to write) already knows the resource exists → `403`.
  - A **non-member** (or anyone who shouldn't know the resource exists at all) → `404`, never `403`: a `403` would confirm existence to someone who isn't supposed to know it.
- Migrations: test `down()`, not just `up()`.

## Permissions

**Allowed without asking**: reading code, running the commands above, editing existing files within `backend/` or `frontend/`.

**Ask first**: adding a new dependency, editing anything under `.github/workflows/`, changing `docker-compose*.yml`, database migrations that alter existing tables (new migrations for new tables are fine).

**Never do**: open, submit, comment as, or merge a Pull Request (that action is human-only, regardless of how much of the content you prepared); commit secrets or `.env` values; touch `docker-build.yml`'s publish/signing steps; add `Signed-off-by:` yourself (see below); write raw SQL string interpolation; put roles/permissions/PII into a JWT claim (see [docs/security-invariants.md](docs/security-invariants.md#jwt-claims-carry-identity-never-authority)); return `403` to a non-member where `404` is required to avoid confirming a resource exists (see [docs/security-invariants.md](docs/security-invariants.md#a-404-hides-existence-a-403-admits-it)): this only applies to hiding existence from someone with no access at all, not to a member who lacks a specific permission, see Testing instructions above.

## Before the human opens the PR (you don't do this step)

- Every command in the block above passes, not just for the files touched.
- If the change touches auth, permissions, rate limits, file uploads, or webhooks, the matching rule in [docs/security-invariants.md](docs/security-invariants.md) has been checked: most footguns there are non-obvious rather than things a linter catches.
- Commit message(s) follow the Conventional Commits format above.

## AI-assisted commits

If you materially wrote a commit, the human adds `Assisted-by: <tool>`. Never add `Signed-off-by:` yourself, only the human committer can certify the DCO. Full policy: [AI_POLICY.md](AI_POLICY.md).
