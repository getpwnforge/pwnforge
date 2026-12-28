// crates/api/src/middleware/client_ip.rs
use crate::state::AppState;
use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::HeaderMap;
use axum::http::request::Parts;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Once;

/// The header the bundled nginx sets on every request it passes on, in place
/// of any the client sent. It holds one address, the client's.
const CLIENT_ADDRESS_HEADER: &str = "x-real-ip";

/// The client's IP address, as the bundled nginx found it.
///
/// Which proxies to believe is decided there and nowhere else (see
/// `frontend/nginx.main.conf`): this only reads the answer. `X-Forwarded-For`
/// is never looked at.
///
/// Without `behind_nginx`, nothing in front of the backend vouches for the
/// header, so it is ignored and the client is the TCP peer.
///
/// `None` when nginx should have given an address and did not: a missing
/// address is honest, a forged one is not. The rate limits then count on the
/// TCP peer, which groups clients and never lets one pick its own bucket.
///
/// The address is whole: the grouping of IPv6 clients belongs to the rate
/// limits, not to what is recorded.
pub struct ClientIp(pub Option<IpAddr>);

impl FromRequestParts<AppState> for ClientIp {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let ip =
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .and_then(|ConnectInfo(remote)| {
                    resolve(&parts.headers, remote.ip(), state.config.behind_nginx)
                });

        Ok(ClientIp(ip))
    }
}

/// Pure resolution logic, kept separate from the extractor so it can be
/// tested without spinning up an HTTP request.
///
/// Behind nginx, exactly one header holding exactly one address counts. Two
/// of them, or a list, did not come from our nginx, and choosing one would be
/// letting whoever sent them choose.
///
/// `::ffff:192.0.2.1` and `192.0.2.1` are the same client, and come out as
/// the second.
fn resolve(headers: &HeaderMap, remote: IpAddr, behind_nginx: bool) -> Option<IpAddr> {
    let mut sent = headers.get_all(CLIENT_ADDRESS_HEADER).iter();
    let (first, second) = (sent.next(), sent.next());

    if !behind_nginx {
        if first.is_some() {
            warn_header_ignored();
        }
        return Some(remote.to_canonical());
    }

    let address = match (first, second) {
        (Some(only), None) => only
            .to_str()
            .ok()
            .and_then(|value| value.parse::<IpAddr>().ok()),
        _ => None,
    };
    if address.is_none() {
        warn_no_address();
    }
    address.map(|ip| ip.to_canonical())
}

/// Flags a proxy in front of a backend that was not told about it: every
/// client then has that proxy's address, and one of them exhausting the login
/// window locks everyone out.
///
/// Logged once per process, not per request: a client who can set the header
/// could otherwise flood the log. A warning rather than a refusal to start:
/// the header comes with requests, so nothing can be said at startup, and
/// stopping a running instance over it would hand that client a kill switch.
fn warn_header_ignored() {
    static ONCE: Once = Once::new();

    ONCE.call_once(|| {
        tracing::warn!(
            "requests carry X-Real-IP but BEHIND_NGINX is not true: the header \
             is ignored and clients are told apart by TCP peer alone. Expected \
             if a client sent it. If the bundled nginx is in front, set \
             BEHIND_NGINX=true, as docker-compose.yml does."
        );
    });
}

/// Flags requests that did not come through the bundled nginx, though the
/// backend was told they would. Once, for the same reason.
fn warn_no_address() {
    static ONCE: Once = Once::new();

    ONCE.call_once(|| {
        tracing::warn!(
            "BEHIND_NGINX is true but a request came without a single valid \
             X-Real-IP: no address is recorded for such requests, and they \
             share the rate limits of their TCP peer. Something reaches the \
             backend without going through the bundled nginx."
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderName, HeaderValue};

    const PEER: &str = "172.20.0.5";

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn resolved(
        headers: &[(&'static str, &str)],
        peer: &str,
        behind_nginx: bool,
    ) -> Option<IpAddr> {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.append(
                HeaderName::from_static(name),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        resolve(&map, ip(peer), behind_nginx)
    }

    #[test]
    fn behind_nginx_the_client_is_the_one_it_names() {
        for address in ["203.0.113.42", "2001:db8:1:2:3:4:5:6"] {
            assert_eq!(
                resolved(&[("x-real-ip", address)], PEER, true),
                Some(ip(address))
            );
        }
    }

    /// Never the peer either: it is nginx, and recording it as the client
    /// would be worse than recording nothing.
    #[test]
    fn behind_nginx_anything_but_one_address_is_no_address() {
        let cases: [&[(&str, &str)]; 7] = [
            &[],
            &[("x-real-ip", "")],
            &[("x-real-ip", "not-an-address")],
            &[("x-real-ip", "203.0.113.42, 198.51.100.7")],
            &[("x-real-ip", "203.0.113.42:4711")],
            &[("x-real-ip", "203.0.113.42"), ("x-real-ip", "198.51.100.7")],
            &[("x-real-ip", "203.0.113.42"), ("x-real-ip", "203.0.113.42")],
        ];
        for headers in cases {
            assert_eq!(resolved(headers, PEER, true), None, "{headers:?}");
        }
    }

    #[test]
    fn x_forwarded_for_is_never_read() {
        let forged = ("x-forwarded-for", "6.6.6.6");
        assert_eq!(resolved(&[forged], PEER, true), None);
        assert_eq!(resolved(&[forged], PEER, false), Some(ip(PEER)));
        assert_eq!(
            resolved(&[forged, ("x-real-ip", "203.0.113.42")], PEER, true),
            Some(ip("203.0.113.42"))
        );
    }

    #[test]
    fn without_nginx_the_header_is_ignored() {
        assert_eq!(
            resolved(&[("x-real-ip", "6.6.6.6")], "198.51.100.7", false),
            Some(ip("198.51.100.7"))
        );
    }

    #[test]
    fn an_ipv4_client_has_one_address_however_it_is_written() {
        let mapped = "::ffff:192.0.2.1";
        assert_eq!(
            resolved(&[("x-real-ip", mapped)], PEER, true),
            Some(ip("192.0.2.1"))
        );
        assert_eq!(resolved(&[], mapped, false), Some(ip("192.0.2.1")));
    }
}
