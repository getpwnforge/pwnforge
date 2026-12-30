#!/bin/sh
# Runs the backend suite against services of its own, then removes them.
#
# Run through `make test-backend`; the arguments go to `cargo test`, and are
# the whole suite when there are none.
#
# The development stack is never involved. The services come from
# docker-compose.test.yml, in a project named after this process, with
# passwords generated here. The tests only read the PWNFORGE_TEST_* variables
# exported below, which nothing else sets, and `.env` is read by nobody:
# not by this script, not by compose (--env-file), not by the tests.
#
# The containers, their network and the temporary directory are removed on
# exit, failure and Ctrl-C included. Only a SIGKILL leaves them behind:
#
#   docker ps --filter label=dev.pwnforge.test
#
# lists them, and `docker compose -p <project> down` removes a project.

set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
PROJECT=pwnforge-test-$$
TMP=$(mktemp -d)

# Compose runs with an empty environment plus what Docker itself needs, and
# without `.env`: a COMPOSE_PROJECT_NAME or a COMPOSE_FILE found in either
# would aim these commands, `down` included, at another stack.
compose() {
    env -i PATH="$PATH" HOME="$HOME" \
        ${DOCKER_HOST:+DOCKER_HOST="$DOCKER_HOST"} \
        ${DOCKER_CONFIG:+DOCKER_CONFIG="$DOCKER_CONFIG"} \
        ${DOCKER_CONTEXT:+DOCKER_CONTEXT="$DOCKER_CONTEXT"} \
        ${XDG_RUNTIME_DIR:+XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR"} \
        docker compose -p "$PROJECT" -f "$ROOT/docker-compose.test.yml" \
        --env-file "$TMP/env" "$@"
}

cleanup() {
    status=$?
    trap - EXIT INT TERM HUP
    echo "test-backend: removing the test services"
    compose --profile init down --volumes --timeout 1 >"$TMP/down.log" 2>&1 ||
        cat "$TMP/down.log" >&2
    rm -rf "$TMP"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP

# Runs one step quietly, and shows what it and the services said if it fails.
step() {
    if ! "$@" >"$TMP/step.log" 2>&1; then
        echo "test-backend: failed: $*" >&2
        cat "$TMP/step.log" >&2
        compose ps -a >&2 || true
        compose logs --tail 15 >&2 || true
        exit 1
    fi
}

hex() {
    od -An -tx1 -N"$1" /dev/urandom | tr -d ' \n'
}

POSTGRES_PASSWORD=$(hex 24)
REDIS_PASSWORD=$(hex 24)
S3_ACCESS_KEY_ID=GK$(hex 12)
S3_SECRET_ACCESS_KEY=$(hex 32)

sed -e "s/^rpc_secret = .*/rpc_secret = \"$(hex 32)\"/" \
    -e "s/^admin_token = .*/admin_token = \"$(hex 32)\"/" \
    "$ROOT/ops/garage/garage.toml.example" >"$TMP/garage.toml"
chmod 0755 "$TMP"
chmod 0644 "$TMP/garage.toml"

cat >"$TMP/env" <<VALUES
TEST_POSTGRES_PASSWORD=$POSTGRES_PASSWORD
TEST_REDIS_PASSWORD=$REDIS_PASSWORD
TEST_S3_ACCESS_KEY_ID=$S3_ACCESS_KEY_ID
TEST_S3_SECRET_ACCESS_KEY=$S3_SECRET_ACCESS_KEY
TEST_GARAGE_CONFIG=$TMP/garage.toml
VALUES
chmod 0600 "$TMP/env"

echo "test-backend: starting the test services ($PROJECT)"
step compose up -d --quiet-pull --wait db redis garage
step compose run --rm garage-init

# The published address of a service, as 127.0.0.1:port.
address() {
    compose port "$1" "$2"
}

PWNFORGE_TEST_DATABASE_URL=postgresql://pwnforge:$POSTGRES_PASSWORD@$(address db 5432)/pwnforge_test
PWNFORGE_TEST_REDIS_URL=redis://:$REDIS_PASSWORD@$(address redis 6379)/0
PWNFORGE_TEST_S3_ENDPOINT=http://$(address garage 3900)
PWNFORGE_TEST_S3_REGION=garage
PWNFORGE_TEST_S3_ACCESS_KEY_ID=$S3_ACCESS_KEY_ID
PWNFORGE_TEST_S3_SECRET_ACCESS_KEY=$S3_SECRET_ACCESS_KEY
PWNFORGE_TEST_S3_BUCKET_ATTACHMENTS=pwnforge-test-attachments
PWNFORGE_TEST_S3_BUCKET_AVATARS=pwnforge-test-avatars
export PWNFORGE_TEST_DATABASE_URL PWNFORGE_TEST_REDIS_URL \
    PWNFORGE_TEST_S3_ENDPOINT PWNFORGE_TEST_S3_REGION \
    PWNFORGE_TEST_S3_ACCESS_KEY_ID PWNFORGE_TEST_S3_SECRET_ACCESS_KEY \
    PWNFORGE_TEST_S3_BUCKET_ATTACHMENTS PWNFORGE_TEST_S3_BUCKET_AVATARS

# From backend/: rustup picks the toolchain from the current directory, so a
# run from the root would ignore backend/rust-toolchain.toml.
cd "$ROOT/backend"
[ "$#" -gt 0 ] || set -- --no-fail-fast
echo "test-backend: cargo test --all-features $*"
# Line tables for our own crates and nothing for the dependencies: half the disk
# of full debug symbols. A panic still names its file and line, and a backtrace
# those of our code; only a debugger loses the variables. Set here rather than
# in Cargo.toml, so a plain `cargo build` keeps everything.
cargo test --config 'profile.dev.debug="line-tables-only"' \
    --config 'profile.dev.package."*".debug=false' \
    --all-features "$@"
