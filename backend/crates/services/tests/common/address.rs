//! Client addresses for the tests of the per-IP rate limits. Same as in
//! `api/src/test_support.rs`, which this crate's tests cannot reach.
//!
//! Included with `#[path]` by the tests that use it; see `scratch.rs`.

use std::net::{IpAddr, Ipv6Addr};
use uuid::Uuid;

/// A documentation address (RFC 3849) in a /64 of its own per call, so that no
/// two tests, nor two runs, share a rate-limit bucket: the /64 is what is
/// counted. Its two groups come from the end of the uuid, which is random; the
/// start of a v7 is the clock, and the group after it mostly its version.
pub fn fresh_ip() -> IpAddr {
    let id = Uuid::now_v7().as_u128();
    IpAddr::V6(Ipv6Addr::new(
        0x2001,
        0x0db8,
        (id >> 16) as u16,
        id as u16,
        (id >> 80) as u16,
        (id >> 64) as u16,
        (id >> 48) as u16,
        (id >> 32) as u16,
    ))
}

/// How the per-IP rate limits name `ip`, written out here so that a drift in
/// it shows: an IPv6 address by its /64.
pub fn ip_bucket(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(address) => address.to_string(),
        IpAddr::V6(address) => {
            let network = address.to_bits() & !u128::from(u64::MAX);
            format!("{}/64", Ipv6Addr::from_bits(network))
        }
    }
}
