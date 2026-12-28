# Makefile for PwnForge project
.PHONY: help up down migrate seed reset-db reset-storage test test-backend lint api-types nginx-check prod-check clean

# Set the default goal to 'help' if no target is specified
.DEFAULT_GOAL := help

COMPOSE_FILE := docker-compose.dev.yml

## up: Start the development environment (builds images if needed)
up:
	docker compose -f $(COMPOSE_FILE) up -d

## down: Stop and remove containers (keeps volumes)
down:
	docker compose -f $(COMPOSE_FILE) down

## migrate: Apply pending migrations to the database
migrate:
	cd backend && cargo run --bin migration

## seed: Populate the database with test data
seed:
	cd backend && cargo run --bin seed

## reset-db: Destroy and recreate the development database (DESTRUCTIVE)
#
# The dev database drifts for one specific reason: migrations on an unreleased
# branch get edited in place, and a database that already applied the old
# version never sees the change - the row in `seaql_migrations` says it is
# applied. The failure then surfaces as a missing column in an unrelated test,
# which is a slow thing to work out from scratch. This is the shortcut.
#
# Destroys every row in the dev database. Volumes only, nothing outside Docker.
reset-db:
	@echo "This destroys the development database. Ctrl-C within 3s to abort."
	@sleep 3
	docker compose -f $(COMPOSE_FILE) rm -sf db
	docker volume rm -f pwnforge_db-data
	docker compose -f $(COMPOSE_FILE) up -d db
	@echo "Waiting for Postgres to accept connections..."
	@until docker compose -f $(COMPOSE_FILE) exec -T db pg_isready -q 2>/dev/null; do sleep 1; done
	@echo "Database recreated. Migrations run on the next backend start, or: make migrate"

## reset-storage: Destroy and re-provision the bundled Garage node (DESTRUCTIVE)
#
# Wipes every stored object and every bucket, then re-runs the bootstrap.
# Refuses unless PWNFORGE_S3_ENDPOINT is a local address, so an operator whose
# .env points at their real S3 cannot lose it to a command named "reset".
# Override with ALLOW_REMOTE_RESET=1. The guard and its reasoning live in
# ops/scripts/reset-storage.sh.
reset-storage:
	COMPOSE_FILE=$(COMPOSE_FILE) ./ops/scripts/reset-storage.sh

## test-backend: Run the backend suite against the dev stack
#
# Four things have to be true before `cargo test` passes from a clone, and
# none of them is legible from the failure you get when they are not:
#
#   1. The root `.env` has to be loaded. cargo does not read it and the test
#      harnesses only call `std::env::var`, so a run from `backend/` sees none
#      of it. The failure names the missing variable, which reads like a bad
#      value rather than a file nothing ever opened.
#   2. `PWNFORGE_S3_ENDPOINT` in `.env` is the in-network address, and has to
#      be. It is a deployment setting there, with provider presets spelling out
#      real AWS and R2 endpoints, so it cannot also be the host address. From
#      the host it is 127.0.0.1, which is this target's job to say.
#   3. `garage-init` is a one-shot behind the `garage` profile that provisions
#      the buckets and the access key. A plain `up -d` skips it and leaves a
#      Garage node with neither.
#   4. cargo has to run from `backend/`. rustup picks the toolchain from the
#      current directory, not from `--manifest-path`, so a run from the root
#      ignores backend/rust-toolchain.toml and uses the default toolchain,
#      which then trips over `rust-version` or, worse, quietly tests with a
#      different compiler than CI and the image. Every cargo call in this file
#      changes directory for that reason.
#
# Only the endpoints are rewritten here; passwords, buckets and the region all
# come from `.env`, so changing one needs no edit in this file.
test-backend:
	@echo "Starting the services the suite talks to..."
	@docker compose -f $(COMPOSE_FILE) up -d --wait db redis garage
	@docker compose -f $(COMPOSE_FILE) up garage-init
	@echo "Running backend tests..."
	@set -a; . ./.env; set +a; \
	 DATABASE_URL=$$(printf '%s' "$$DATABASE_URL" | sed 's|@db:|@127.0.0.1:|'); \
	 REDIS_URL=$$(printf '%s' "$$REDIS_URL" | sed 's|@redis:|@127.0.0.1:|'); \
	 PWNFORGE_S3_ENDPOINT=http://127.0.0.1:3900; \
	 export DATABASE_URL REDIS_URL PWNFORGE_S3_ENDPOINT; \
	 cd backend && cargo test --all-features --no-fail-fast

## test: Launch the test suite for backend and frontend
#
# Delegates the backend half rather than calling cargo directly: run bare, it
# hits all three traps described above.
test: test-backend
	@echo "Running frontend tests..."
	cd frontend && pnpm test

## lint: Check the code (clippy + eslint/tsc)
lint:
	@echo "Running backend linting..."
	cd backend && cargo clippy --all-targets --all-features -- -D warnings
	@echo "Running frontend linting..."
	cd frontend && pnpm lint && pnpm tsc --noEmit

## api-types: Export the OpenAPI spec and regenerate the frontend types from it
#
# Both outputs are committed: backend/openapi.json, written by the ignored
# `openapi::tests::export` test, and frontend/src/lib/api/schema.gen.ts,
# generated from it by openapi-typescript. CI regenerates each and fails when
# it differs from the committed file, so run this after any change to a route
# annotation or a DTO, and commit the two files with that change. The export
# needs no service and no `.env`: it only serializes the spec.
api-types:
	cd backend && cargo test -p api openapi::tests::export -- --ignored --exact
	cd frontend && pnpm gen:api


## nginx-check: Check whom the frontend's nginx takes the client's address from
#
# Runs the nginx configuration of this checkout in its base image, between
# throwaway clients and a stand-in backend: whom it believes, what it passes
# on, how much one client may hold, and what it refuses to start with. Needs Docker and python3, builds
# nothing, and removes what it created. Not in CI, so run it after a change to
# frontend/nginx*.conf, frontend/40-trusted-proxies.sh or the published port.
nginx-check:
	@./ops/nginx-check.sh

## prod-check: Run the production compose from local images in a throwaway project
#
# Builds the backend and frontend images from this checkout, starts every
# service of docker-compose.yml in the `pwnforge-prodcheck` project with
# generated test values, and fails unless all of them turn healthy within
# PRODCHECK_TIMEOUT_SECS (default 300). It removes the containers, volumes,
# network and images it created, failure included, but the build cache stays,
# and it touches no other container or volume. On failure it prints the
# state of every service. It also runs nginx-check, on the image it built.
# The details are in ops/prod-check.sh.
prod-check:
	@./ops/prod-check.sh

## clean: Remove build artifacts and temporary files
clean:
	docker compose -f $(COMPOSE_FILE) down --volumes --remove-orphans
	rm -rf backend/target frontend/dist frontend/node_modules

## help: Display this help
help:
	@grep -E '^## ' $(MAKEFILE_LIST) | sed 's/## //' | awk -F': ' '{printf "  \033[36m%-12s\033[0m %s\n", $$1, $$2}'