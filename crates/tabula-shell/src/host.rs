use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// The port a `Host` without one stands for. The shell speaks plain HTTP.
const DEFAULT_PORT: u16 = 80;

/// Whether `host`, the value of a request's `Host` header, names the server listening on
/// `bound`: the address it is bound to, a loopback address or `localhost`, on its port.
///
/// A browser sends the name it was asked to load, so a page served under some other name whose
/// DNS answer was switched to this machine still announces that name here, and is turned away.
pub(crate) fn names_server(host: &str, bound: SocketAddr) -> bool {
    let (name, port) = match host.rsplit_once(':') {
        // The last colon of a bracketed IPv6 address without a port is inside the brackets.
        Some((name, port)) if !port.ends_with(']') => (name, port.parse().ok()),
        _ => (host, Some(DEFAULT_PORT)),
    };
    if port != Some(bound.port()) {
        return false;
    }

    let address = match name.strip_prefix('[').and_then(|v6| v6.strip_suffix(']')) {
        Some(v6) => v6.parse::<Ipv6Addr>().map(IpAddr::V6).ok(),
        None => name.parse::<Ipv4Addr>().map(IpAddr::V4).ok(),
    };
    match address.map(|address| address.to_canonical()) {
        Some(address) => address.is_loopback() || address == bound.ip().to_canonical(),
        None => name.eq_ignore_ascii_case("localhost"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bound(addr: &str) -> SocketAddr {
        addr.parse().unwrap()
    }

    #[test]
    fn loopback_addresses_and_localhost_are_accepted_on_the_bound_port() {
        let bound = bound("127.0.0.1:4010");
        for host in [
            "127.0.0.1:4010",
            "127.8.9.10:4010",
            "[::1]:4010",
            "[::ffff:127.0.0.1]:4010",
            "localhost:4010",
            "LocalHost:4010",
        ] {
            assert!(names_server(host, bound), "{host}");
        }
    }

    #[test]
    fn any_other_name_is_refused() {
        let bound = bound("127.0.0.1:4010");
        for host in [
            "example.com:4010",
            "localhost.example.com:4010",
            "127.0.0.1.example.com:4010",
            "notlocalhost:4010",
            "localhost.:4010",
            "192.168.1.20:4010",
            "[2001:db8::1]:4010",
            "0.0.0.0:4010",
            "::1:4010",
            "[::1:4010",
            "[localhost]:4010",
            "user@localhost:4010",
            ":4010",
            "",
        ] {
            assert!(!names_server(host, bound), "{host}");
        }
    }

    #[test]
    fn the_port_must_be_the_bound_one() {
        let bound = bound("127.0.0.1:4010");
        for host in [
            "localhost",
            "127.0.0.1",
            "[::1]",
            "localhost:4011",
            "localhost:80",
            "localhost:",
            "localhost:04010x",
            "localhost:70000",
            "127.0.0.1:4010:4010",
        ] {
            assert!(!names_server(host, bound), "{host}");
        }
    }

    #[test]
    fn a_host_without_a_port_means_port_80() {
        let bound = bound("127.0.0.1:80");
        for host in ["localhost", "127.0.0.1", "[::1]", "localhost:80"] {
            assert!(names_server(host, bound), "{host}");
        }
        assert!(!names_server("example.com", bound));
        assert!(!names_server("localhost:4010", bound));
    }

    #[test]
    fn the_bound_address_is_accepted_when_it_is_not_loopback() {
        let lan = bound("192.168.1.20:4010");
        assert!(names_server("192.168.1.20:4010", lan));
        assert!(names_server("localhost:4010", lan));
        assert!(names_server("127.0.0.1:4010", lan));
        assert!(!names_server("192.168.1.21:4010", lan));
        assert!(!names_server("192.168.1.20:4011", lan));

        let v6 = bound("[2001:db8::1]:4010");
        assert!(names_server("[2001:db8::1]:4010", v6));
        assert!(names_server("[2001:DB8:0::1]:4010", v6));
        assert!(!names_server("[2001:db8::2]:4010", v6));
        assert!(!names_server("2001:db8::1:4010", v6));
    }

    #[test]
    fn a_wildcard_bind_answers_only_to_that_literal_address_and_loopback() {
        let any = bound("0.0.0.0:4010");
        assert!(names_server("0.0.0.0:4010", any));
        assert!(names_server("localhost:4010", any));
        assert!(!names_server("192.168.1.20:4010", any));
    }
}
