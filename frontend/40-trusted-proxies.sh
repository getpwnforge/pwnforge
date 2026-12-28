#!/bin/sh
# Writes /tmp/trusted_proxies.conf, the peers nginx takes X-Forwarded-For from
# (nginx.main.conf includes it). The base image runs this before nginx, and
# the container stops if it fails.
#
# TRUSTED_PROXIES: addresses and ranges, separated by spaces or commas, or
# `gateway` for Docker's gateway, which is what a proxy running on the host
# has as its address here. Left empty, it is `gateway` when HTTP_BIND, the
# address the port is published on, is a loopback one, and nobody otherwise.
set -euf

out=/tmp/trusted_proxies.conf
bind=${HTTP_BIND:-}
trusted=${TRUSTED_PROXIES:-}

fail() {
    printf 'trusted-proxies: %s\n' "$@" >&2
    exit 1
}

# Prints what is wrong with $ENTRY as an address or a range, or `gateway` if
# it holds $GATEWAY, or nothing.
check() {
    ENTRY=$1 GATEWAY=$2 awk '
        function ipv4(address,    part, i) {
            if (split(address, part, ".") != 4) return 0
            for (i = 1; i <= 4; i++)
                if (part[i] !~ /^[0-9]+$/ || length(part[i]) > 3 || part[i] + 0 > 255) return 0
            return 1
        }
        function groups(half,    part, n, i) {
            if (half == "") return 0
            n = split(half, part, ":")
            for (i = 1; i <= n; i++)
                if (part[i] !~ /^[0-9a-fA-F]+$/ || length(part[i]) > 4) return 99
            return n
        }
        function ipv6(address,    half, n) {
            n = split(address, half, "::")
            if (n == 1) return groups(address) == 8
            return n == 2 && groups(half[1]) + groups(half[2]) <= 7
        }
        function number(address,    part) {
            split(address, part, ".")
            return ((part[1] * 256 + part[2]) * 256 + part[3]) * 256 + part[4]
        }
        BEGIN {
            entry = ENVIRON["ENTRY"]; gateway = ENVIRON["GATEWAY"]
            slash = index(entry, "/")
            address = slash ? substr(entry, 1, slash - 1) : entry
            if (ipv4(address)) { kind = "IPv4"; widest = 8; bits = 32 }
            else if (ipv6(address)) { kind = "IPv6"; widest = 16; bits = 128 }
            else { print "it is not an address, a range or the word gateway"; exit }
            if (slash) {
                length_ = substr(entry, slash + 1)
                if (length_ !~ /^[0-9]+$/ || length_ + 0 < widest || length_ + 0 > bits) {
                    printf "an %s range ends in /%d to /%d\n", kind, widest, bits
                    exit
                }
                bits = length_ + 0
            }
            if (kind == "IPv4" && gateway != "") {
                size = 2 ^ (32 - bits)
                if (int(number(address) / size) == int(number(gateway) / size)) print "gateway"
            }
        }' </dev/null
}

gateway=$(ip -4 route show default | awk '{ print $3; exit }')

case "$bind" in
    127.* | ::1 | "[::1]") public=0 ;;
    *) public=1 ;;
esac

list=$(printf '%s' "$trusted" | tr ',' ' ')
if [ "$public" = 0 ] && [ -z "$(printf '%s' "$list" | tr -d '[:space:]')" ]; then
    list=gateway
fi

: >"$out"
for entry in $list; do
    address=$entry
    if [ "$entry" = gateway ]; then
        [ -n "$gateway" ] || fail \
            "TRUSTED_PROXIES=\"$trusted\", HTTP_BIND=\"$bind\": this container has no default gateway to trust." \
            "Set TRUSTED_PROXIES to the address of the proxy."
        address=$gateway
    fi
    problem=$(check "$address" "$gateway")
    # Docker relays some clients under its gateway's address: those who come
    # by IPv6, and possibly all of them when it runs without root. Trusted,
    # each of them would pick the address it is counted under. Only a port
    # that nobody but the host reaches makes the gateway mean the host.
    if [ "$problem" = gateway ]; then
        [ "$public" = 0 ] || fail \
            "TRUSTED_PROXIES=\"$trusted\" trusts Docker's gateway ($gateway) while HTTP_BIND=\"$bind\" publishes the port beyond this machine." \
            "Docker gives that address to clients from outside too: they could pass for anyone." \
            "If the proxy runs on this machine, set HTTP_BIND=127.0.0.1 and leave TRUSTED_PROXIES empty." \
            "Otherwise, list only the proxy's own address in TRUSTED_PROXIES."
    elif [ -n "$problem" ]; then
        fail \
            "TRUSTED_PROXIES=\"$trusted\" (with HTTP_BIND=\"$bind\"): \"$entry\" is refused, $problem." \
            "Give the address of each proxy, as in TRUSTED_PROXIES=\"172.30.5.10\", or a range, as in \"172.30.5.0/24\"."
    fi
    printf 'set_real_ip_from %s;\n' "$address" >>"$out"
done

echo "trusted-proxies: HTTP_BIND=\"$bind\" TRUSTED_PROXIES=\"$trusted\", trusting: $(sed 's/set_real_ip_from //; s/;//' "$out" | tr '\n' ' ')"
