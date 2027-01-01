#!/bin/sh
# Checks what the frontend's nginx does with the client's address: whom it
# believes, what it passes to the backend, how many connections one client may
# hold, which uploads it lets through and what it writes about them, and what it
# refuses to start with.
#
# Run through `make nginx-check`, which mounts the configuration of this
# checkout in the base image named by frontend/Dockerfile: nothing is built.
# `make prod-check` runs it too, on the image it has just built, given in
# NGINX_CHECK_IMAGE.
#
# The backend is a stand-in that answers with the headers it was sent, and the
# clients are containers on the same network (ops/nginx-check.py). Nothing
# outside the containers and the network it creates is touched, and those are
# removed on exit, failure included. Not in CI.

set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
RUN=pwnforge-nginxcheck-$$
PYTHON=python:3.13-alpine

TMP=$(mktemp -d)

cleanup() {
    status=$?
    trap - EXIT INT TERM
    docker ps -aq --filter "label=$RUN" | xargs -r docker rm -f -v >/dev/null 2>&1 || true
    docker network rm "$RUN" >/dev/null 2>&1 || true
    rm -rf "$TMP"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

if [ -n "${NGINX_CHECK_IMAGE:-}" ]; then
    IMAGE=$NGINX_CHECK_IMAGE
    mounts() { :; }
else
    IMAGE=$(sed -n 's/^FROM \(nginxinc[^ ]*\) AS runtime$/\1/p' "$ROOT/frontend/Dockerfile")
    mounts() {
        printf '%s\n' \
            -v "$ROOT/frontend/nginx.main.conf:/etc/nginx/nginx.conf:ro" \
            -v "$ROOT/frontend/nginx.conf:/etc/nginx/conf.d/default.conf:ro" \
            -v "$ROOT/frontend/40-trusted-proxies.sh:/docker-entrypoint.d/40-trusted-proxies.sh:ro"
    }
fi
[ -n "$IMAGE" ] || { echo "nginx-check: no nginx image in frontend/Dockerfile"; exit 1; }

failed=0
ok() { printf '  ok      %s\n' "$1"; }
ko() {
    printf '  FAILED  %s\n' "$1"
    failed=1
}
# expect NAME WANTED GOT
expect() {
    if [ "$2" = "$3" ]; then ok "$1"; else ko "$1: wanted [$2], got [$3]"; fi
}

helper() {
    docker run -d --label "$RUN" --network "$RUN" --name "$RUN-$1" --network-alias "$1" \
        -v "$ROOT/ops/nginx-check.py:/check.py:ro" "$PYTHON" python -I /check.py "$2" >/dev/null
}
address() {
    docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$RUN-$1"
}

# container NAME [docker options]: as docker-compose.yml runs it, memory aside.
container() {
    name=$1
    shift
    # The paths of the mounts may hold spaces, never a line break.
    (
        IFS='
'
        set -f
        # shellcheck disable=SC2046
        docker run -d --label "$RUN" --network "$RUN" --name "$RUN-$name" \
            --user 1001:1001 --read-only --cap-drop ALL --security-opt no-new-privileges:true \
            --tmpfs /tmp:size=56m --tmpfs /var/cache/nginx:size=32m --tmpfs /var/run \
            $(mounts) "$@" "$IMAGE" >/dev/null
    )
}

running() {
    [ "$(docker inspect -f '{{.State.Running}}' "$RUN-$1")" = true ]
}

# nginx NAME [docker options]: a container, up and serving.
nginx() {
    container "$@"
    for _ in $(seq 50); do
        docker exec "$RUN-$name" wget -q -O /dev/null http://127.0.0.1:8080/ 2>/dev/null && return 0
        running "$name" || break
        sleep 0.1
    done
    echo "nginx-check: $name did not start"
    docker logs "$RUN-$name" 2>&1 | tail -15 | sed 's/^/    /'
    exit 1
}

# seen FROM NGINX [header...]: what the backend is sent, as
# "X-Real-IP values | X-Forwarded-For values".
seen() {
    from=$1
    to=$2
    shift 2
    docker exec "$RUN-$from" python -I /check.py seen "$RUN-$to" "$@"
}

echo "nginx-check: $IMAGE"
docker network create --label "$RUN" "$RUN" >/dev/null
helper backend backend
helper proxy idle
helper second idle
helper client idle
PROXY=$(address proxy)
SECOND=$(address second)
CLIENT=$(address client)
GATEWAY=$(docker network inspect -f '{{(index .IPAM.Config 0).Gateway}}' "$RUN")

nginx site -e HTTP_BIND=0.0.0.0 -e "TRUSTED_PROXIES=$PROXY, $SECOND"

echo "The client's address"
expect "a peer that is not a proxy keeps its own address" \
    "$CLIENT | $CLIENT" \
    "$(seen client site 'X-Forwarded-For: 6.6.6.6' 'X-Real-IP: 7.7.7.7')"
expect "a trusted proxy is believed" \
    "198.51.100.7 | 198.51.100.7" \
    "$(seen proxy site 'X-Forwarded-For: 198.51.100.7')"
expect "what the client sent the proxy is not" \
    "198.51.100.7 | 198.51.100.7" \
    "$(seen proxy site 'X-Forwarded-For: 6.6.6.6, 198.51.100.7' 'X-Real-IP: 7.7.7.7')"
expect "nor in a header of its own" \
    "198.51.100.7 | 198.51.100.7" \
    "$(seen proxy site 'X-Forwarded-For: 6.6.6.6' 'X-Forwarded-For: 198.51.100.7')"
expect "nor through two trusted proxies" \
    "198.51.100.7 | 198.51.100.7" \
    "$(seen proxy site "X-Forwarded-For: 6.6.6.6, 198.51.100.7, $SECOND")"
expect "an unreadable header leaves the proxy's address" \
    "$PROXY | $PROXY" \
    "$(seen proxy site 'X-Forwarded-For: not-an-address')"
for path in /api/v1/avatars/x /api/v1/ws/x; do
    expect "the same on $path" \
        "198.51.100.7 | 198.51.100.7" \
        "$(SEEN_PATH=$path; export SEEN_PATH; docker exec -e SEEN_PATH "$RUN-proxy" \
            python -I /check.py seen "$RUN-site" 'X-Forwarded-For: 6.6.6.6, 198.51.100.7')"
done
if docker logs "$RUN-site" 2>&1 | grep -q "^198\.51\.100\.7 .*peer=$PROXY$"; then
    ok "the access log has the client first and the peer last"
else
    ko "the access log has the client first and the peer last"
fi

# The default: a proxy on this machine, through the port published on it.
nginx host -e HTTP_BIND=127.0.0.1 -p 127.0.0.1::8080
expect "a proxy on this machine is believed by default" \
    "198.51.100.7 | 198.51.100.7" \
    "$(python3 -I "$ROOT/ops/nginx-check.py" seen \
        "$(docker port "$RUN-host" 8080/tcp | head -1)" 'X-Forwarded-For: 6.6.6.6, 198.51.100.7')"
expect "and another container is not" \
    "$CLIENT | $CLIENT" \
    "$(seen client host 'X-Forwarded-For: 6.6.6.6')"

echo "The connections of one client"
crowd() {
    docker exec -e "CROWD_PATH=${CROWD_PATH:-/api/v1/x}" \
        -e "CROWD_SIZE=${CROWD_SIZE:-150}" "$RUN-proxy" \
        python -I /check.py crowd "$RUN-site" "$@"
}
expect "past 100, one client is refused and another is served" \
    "50 got 429, the other client 200" \
    "$(crowd 198.51.100.8 198.51.100.7)"
expect "an IPv4 address in its IPv6 form is the same client" \
    "50 got 429, the other client 200" \
    "$(crowd ::ffff:198.51.100.8 198.51.100.7 ::ffff:198.51.100.7)"
# Another client, then the shapes nginx may write one network in, with `::` in
# a different place in each line.
while read -r other network; do
    # shellcheck disable=SC2086
    expect "the addresses of one IPv6 /64 are one client: $network" \
        "50 got 429, the other client 200" "$(crowd "$other" $network)"
done <<EOF
2001:db8:0:2::1 2001:db8:0:1::1 2001:db8:0:1::2 2001:db8:0:1:a:b:c:d 2001:db8:0:1:f::
2001:db8:2::1 2001:db8:1::5 2001:db8:1:0:1:2:3:4
2001:db8:1::1 2001:db8::1 2001:db8:0:0:1:2:3:4
2002::1 2001::1 2001:0:0:1:2:3:4:5 2001:0:0:1::1
2002::1 ::1:0:0:1 0:0:1:1::1 ::1:1:1:0:0:1
EOF
expect "the next one is not, short forms included" \
    "none refused, the other client 200" \
    "$(crowd 198.51.100.8 2001:db8::1 2001:db8:0:1::1)"

echo "The uploads"
FILES=/api/v1/workspaces/w/challenges/c-1/attachments
MIB=1048576
post() {
    how=$1
    shift
    docker exec "$RUN-client" python -I /check.py "$how" "$RUN-site" "$@"
}
expect "a file of 50 MiB goes through" \
    "200 $((50 * MIB)) 0" "$(post post "$FILES" $((50 * MIB)))"
expect "not one byte more" "413" "$(post post "$FILES" $((50 * MIB + 1)))"
expect "it is passed on as it comes" "answered" "$(post early "$FILES" $((40 * MIB)))"
# The control of the line above.
expect "an avatar is not" "nothing" "$(post early /api/v1/avatars/me $((4 * MIB)))"
CHALLENGES=/api/v1/workspaces/w/challenges
for path in /api/v1/x "$CHALLENGES/search" "$FILES/x" "$FILES/" /api/v1/workspaces/w/attachments \
    "$CHALLENGES/" "$CHALLENGES/c-1/" "$CHALLENGES/c-1/flag" "$CHALLENGES/c-1/tags" \
    "$CHALLENGES/c-1/notes/" "$CHALLENGES/c-1/notes/n/tags" /api/v1/workspaces/w/tags; do
    expect "the rest keeps its 64 KiB: $path" "413" "$(post post "$path" 65537)"
    expect "not one byte less" "200 65536 0" "$(post post "$path" 65536)"
done
while read -r path size; do
    expect "a text of $((size / 1024)) KiB goes through: $path" \
        "200 $size 0" "$(post post "$path" "$size")"
    expect "not one byte more" "413" "$(post post "$path" $((size + 1)))"
    expect "it is not passed on before its end" "nothing" "$(post early "$path" "$size")"
    expect "one client may hold as few" \
        "10 got 429, the other client 200" \
        "$(CROWD_PATH=$path CROWD_SIZE=110 crowd 198.51.100.8 198.51.100.7)"
    expect "the client's address is passed on" \
        "198.51.100.7 | 198.51.100.7" \
        "$(docker exec -e "SEEN_PATH=$path" "$RUN-proxy" \
            python -I /check.py seen "$RUN-site" 'X-Forwarded-For: 6.6.6.6, 198.51.100.7')"
done <<EOF
$CHALLENGES 262144
$CHALLENGES/c-1 262144
$CHALLENGES/search-1 262144
$CHALLENGES/c-1/notes 655360
$CHALLENGES/c-1/notes/n 655360
EOF
expect "the client's address is passed on as elsewhere" \
    "198.51.100.7 | 198.51.100.7" \
    "$(docker exec -e "SEEN_PATH=$FILES" "$RUN-proxy" \
        python -I /check.py seen "$RUN-site" 'X-Forwarded-For: 6.6.6.6, 198.51.100.7')"
# Passed on unfinished, each takes two of the 256 connections of nginx, where
# those above took one: 150 of them would reach that limit instead.
expect "and one client may hold as few" \
    "10 got 429, the other client 200" \
    "$(CROWD_PATH=$FILES CROWD_SIZE=110 crowd 198.51.100.8 198.51.100.7)"
# The longest name the backend takes, 255 characters of four bytes, in its
# header. One line of headers may take 8 KB.
name=$(printf '%%F0%%9F%%94%%92%.0s' $(seq 255))
expect "the longest name goes through" "200 4 3060" "$(post post "$FILES" 4 "X-Filename: $name")"
# As sent to be refused, so that whatever nginx writes about a refusal is there.
expect "a header past 8 KB does not" "400" \
    "$(post post "$FILES" 4 "X-Filename: $name$name$name")"
expect "nor a large file under that name" "413" \
    "$(post post "$FILES" $((50 * MIB + 1)) "X-Filename: $name")"
docker logs "$RUN-site" >"$TMP/log" 2>&1
if ! grep -q "\"POST $FILES HTTP/1.1\" 413 " "$TMP/log" ||
    ! grep -q "client intended to send too large body" "$TMP/log"; then
    ko "the logs hold those requests"
elif grep -qi "%F0%9F\|x-filename" "$TMP/log"; then
    ko "no name of a file is logged"
else
    ok "no name of a file is logged"
fi

echo "Starting"
# script BIND PROXIES: the entry script alone, in the running container.
script() {
    docker exec -e "HTTP_BIND=$1" -e "TRUSTED_PROXIES=$2" "$RUN-site" \
        sh /docker-entrypoint.d/40-trusted-proxies.sh 2>&1
}
# trusts BIND PROXIES WANTED: accepted, and these are the peers written.
trusts() {
    if output=$(script "$1" "$2"); then
        expect "HTTP_BIND=\"$1\" TRUSTED_PROXIES=\"$2\" trusts ${3:-nobody}" "$3" \
            "$(docker exec "$RUN-site" cat /tmp/trusted_proxies.conf |
                sed 's/set_real_ip_from //; s/;$//' | tr '\n' ' ' | sed 's/ $//')"
    else
        ko "HTTP_BIND=\"$1\" TRUSTED_PROXIES=\"$2\" is accepted: $output"
    fi
}
# refuses BIND PROXIES REASON: refused, with both variables, their values and
# the reason in the message.
refuses() {
    title="HTTP_BIND=\"$1\" TRUSTED_PROXIES=\"$2\" is refused"
    if output=$(script "$1" "$2"); then
        ko "$title: it was accepted"
        return
    fi
    for part in "HTTP_BIND=\"$1\"" "TRUSTED_PROXIES=\"$2\"" "$3"; do
        case "$output" in
            *"$part"*) ;;
            *)
                ko "$title: the message lacks [$part]: $output"
                return
                ;;
        esac
    done
    ok "$title"
}
trusts 127.0.0.1 "" "$GATEWAY"
trusts "[::1]" "" "$GATEWAY"
trusts 127.0.0.1 " , " "$GATEWAY"
trusts 0.0.0.0 "" ""
trusts "" "" ""
trusts 192.0.2.10 "" ""
trusts 127.0.0.1 172.30.5.10 "172.30.5.10"
trusts 127.0.0.1 "gateway, 172.30.5.10" "$GATEWAY 172.30.5.10"
trusts 0.0.0.0 "172.30.5.10 198.51.100.0/24,2001:db8:1::/48" "172.30.5.10 198.51.100.0/24 2001:db8:1::/48"
trusts 0.0.0.0 "203.0.0.0/8 2001::/16 ::1" "203.0.0.0/8 2001::/16 ::1"

for bind in 0.0.0.0 "" 192.0.2.10 "[::]"; do
    refuses "$bind" gateway "set HTTP_BIND=127.0.0.1"
done
refuses 0.0.0.0 "$GATEWAY" "trusts Docker's gateway"
refuses 0.0.0.0 "172.30.5.10 ${GATEWAY%.*.*}.0.0/16" "trusts Docker's gateway"
refuses 127.0.0.1 0.0.0.0/0 "an IPv4 range ends in /8 to /32"
refuses 127.0.0.1 10.0.0.0/7 "an IPv4 range ends in /8 to /32"
refuses 127.0.0.1 10.0.0.0/99 "an IPv4 range ends in /8 to /32"
refuses 127.0.0.1 10.0.0.0/ "an IPv4 range ends in /8 to /32"
refuses 127.0.0.1 10.0.0.0/8/8 "an IPv4 range ends in /8 to /32"
refuses 127.0.0.1 ::/0 "an IPv6 range ends in /16 to /128"
refuses 127.0.0.1 2001:db8::/129 "an IPv6 range ends in /16 to /128"
for entry in npm 1.2.3 1.2.3.999 1.2.3.4.5 1:2:3 1::2::3 2001:db8::12345 ::ffff:192.0.2.1 "1.2.3.4;" "*" '$remote_addr'; do
    refuses 127.0.0.1 "$entry" "\"$entry\" is refused, it is not an address"
done

# The whole container, not only the script: nginx must not run after a refusal.
container refused -e HTTP_BIND=0.0.0.0 -e TRUSTED_PROXIES=gateway
for _ in $(seq 50); do
    running refused || break
    sleep 0.1
done
if running refused; then
    ko "a refusal stops the container"
elif docker logs "$RUN-refused" 2>&1 | grep -q "Docker's gateway"; then
    ok "a refusal stops the container"
else
    ko "a refusal stops the container: it stopped for another reason"
    docker logs "$RUN-refused" 2>&1 | tail -5 | sed 's/^/    /'
fi

echo "The published port"
# published [VARIABLE=value...]: the address docker-compose.yml publishes on,
# then the one it tells the entry script.
published() {
    grep -v '^HTTP_BIND=\|^TRUSTED_PROXIES=' "$ROOT/.env.example" >"$TMP/env"
    [ $# -eq 0 ] || printf '%s\n' "$@" >>"$TMP/env"
    env -i PATH="$PATH" HOME="$HOME" ${DOCKER_CONFIG:+DOCKER_CONFIG="$DOCKER_CONFIG"} \
        docker compose -f "$ROOT/docker-compose.yml" --env-file "$TMP/env" config --format json |
        python3 -I -c 'import json, sys
site = json.load(sys.stdin)["services"]["frontend"]
print(*(port.get("host_ip", "everywhere") for port in site["ports"]), site["environment"]["HTTP_BIND"])'
}
expect "this machine only, by default" "127.0.0.1 127.0.0.1" "$(published)"
expect "this machine only, left empty" "127.0.0.1 127.0.0.1" "$(published HTTP_BIND=)"
expect "HTTP_BIND, when it is set" "192.0.2.10 192.0.2.10" "$(published HTTP_BIND=192.0.2.10)"

if [ "$failed" -ne 0 ]; then
    echo "nginx-check: FAILED"
    exit 1
fi
echo "nginx-check: passed"
