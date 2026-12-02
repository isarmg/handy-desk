use device_management::protocol::{HostAddress, validate_addresses};

pub fn parse(input: &str, listen_port: u16) -> Result<Vec<HostAddress>, String> {
    let addresses = input
        .split(|character: char| character == ',' || character == '，' || character.is_whitespace())
        .filter(|value| !value.is_empty())
        .map(|value| {
            HostAddress::parse(value, listen_port)
                .map_err(|_| format!("地址无效：{value}。请填写域名或 IP，可包含端口。"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    validate_addresses(&addresses).map_err(|_| {
        format!(
            "地址不能重复，最多可设置 {} 个地址。",
            device_management::protocol::MAX_HOST_ADDRESSES
        )
    })?;
    Ok(addresses)
}

pub fn parse_listen_port(input: &str) -> Result<u16, String> {
    input
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| "监听端口须为 1 到 65535 的整数。".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::direct_transport::client::DIRECT_PORT;

    #[test]
    fn retains_address_order_and_uses_listening_port_when_omitted() {
        assert!(parse("  ", DIRECT_PORT).unwrap().is_empty());
        let addresses = parse(
            "Host.Example.com:32118，192.168.1.10 [2001:DB8::1]:443",
            40118,
        )
        .unwrap();
        assert_eq!(addresses.len(), 3);
        assert_eq!(addresses[0].host, "host.example.com");
        assert_eq!(addresses[0].port, 32118);
        assert_eq!(addresses[1].host, "192.168.1.10");
        assert_eq!(addresses[1].port, 40118);
        assert_eq!(addresses[2].host, "2001:db8::1");
        assert_eq!(addresses[2].port, 443);
    }

    #[test]
    fn rejects_invalid_and_duplicate_entries() {
        for input in [
            "https://example.com",
            "999.0.0.1",
            "host:0",
            "host:65536",
            "host:abc",
            "host.example.com HOST.EXAMPLE.COM:21118",
        ] {
            assert!(parse(input, DIRECT_PORT).is_err(), "accepted {input}");
        }
    }

    #[test]
    fn listening_port_is_required_and_must_fit_tcp_port_range() {
        assert_eq!(parse_listen_port(" 1 ").unwrap(), 1);
        assert_eq!(parse_listen_port("65535").unwrap(), 65535);
        for input in ["0", "65536", "", "abc"] {
            assert!(parse_listen_port(input).is_err(), "accepted {input}");
        }
    }
}
