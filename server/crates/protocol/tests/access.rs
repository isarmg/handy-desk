use device_management_protocol::*;

#[test]
fn user_addresses_normalize_to_managed_host_and_port() {
    for (endpoint, host, port, display) in [
        (
            " 192.168.2.40 ",
            "192.168.2.40",
            21118,
            "192.168.2.40:21118",
        ),
        (
            "Host.Example.com.:21119",
            "host.example.com",
            21119,
            "host.example.com:21119",
        ),
        ("2001:DB8::3", "2001:db8::3", 21118, "[2001:db8::3]:21118"),
        ("[::1]:21119", "::1", 21119, "[::1]:21119"),
    ] {
        let address = HostAddress::parse(endpoint, 21118).unwrap();
        assert_eq!(
            address,
            HostAddress {
                host: host.into(),
                port,
            }
        );
        assert_eq!(address.to_string(), display);
    }
    for endpoint in [
        "",
        "http://example.com",
        "192.168.2.999",
        "0.0.0.0",
        "host:0",
        "2001:db8::1:21119",
        "[fe80::1%1]:21119",
    ] {
        assert!(HostAddress::parse(endpoint, 21118).is_err(), "{endpoint}");
    }
}

#[test]
fn addresses_accept_only_explicit_canonical_hosts_and_ports() {
    for host in [
        "192.0.2.10",
        "2001:db8::1",
        "host.example.com",
        "xn--fiqs8s.example",
    ] {
        HostAddress {
            host: host.into(),
            port: 21118,
        }
        .validate()
        .unwrap();
    }
    for host in [
        "",
        "https://host.example",
        "host.example:21118",
        "[::1]",
        "EXAMPLE.com",
        "example.com/path",
        "a..b",
        "-host.example",
        "0.0.0.0",
        "::",
        "224.0.0.1",
        "999.2.3.4",
        "127.00.0.1",
        "foo\nbar",
        "主机.example",
    ] {
        assert!(
            HostAddress {
                host: host.into(),
                port: 21118
            }
            .validate()
            .is_err(),
            "{host}"
        );
    }
    assert!(
        HostAddress {
            host: "host.example".into(),
            port: 0
        }
        .validate()
        .is_err()
    );
    let address = HostAddress {
        host: "host.example".into(),
        port: 21118,
    };
    let alternate = HostAddress {
        host: address.host.clone(),
        port: 21119,
    };
    assert!(validate_addresses(&[address.clone(), alternate, address]).is_err());
}

#[test]
fn policy_binds_identity_direction_and_message_bounds() {
    let binding = Binding {
        manager_id: uuid::Uuid::new_v4(),
        device_id: uuid::Uuid::new_v4(),
        installation_id: uuid::Uuid::new_v4(),
    };
    let domain = format!(
        "{}.{}.{}.{}",
        "a".repeat(63),
        "b".repeat(63),
        "c".repeat(63),
        "d".repeat(61)
    );
    let mut policy = AccessPolicy {
        binding: binding.clone(),
        role: InstanceRole::Controller,
        valid_for_ms: ACCESS_LEASE_MS,
        peers: (0..MAX_ACCESS_PEERS)
            .map(|_| AccessPeer {
                binding: Binding {
                    manager_id: binding.manager_id,
                    device_id: uuid::Uuid::new_v4(),
                    installation_id: uuid::Uuid::new_v4(),
                },
                name: "🙂".repeat(32),
                role: InstanceRole::Controlled,
                session_key: SessionKey::from_bytes([7; 32]),
                online: true,
                addresses: (1..=MAX_HOST_ADDRESSES)
                    .map(|port| HostAddress {
                        host: domain.clone(),
                        port: port as u16,
                    })
                    .collect(),
            })
            .collect(),
    };
    policy.validate(&binding).unwrap();
    let frame = serde_json::to_vec(&ManagerMessage::AccessPolicy {
        policy: Box::new(policy.clone()),
    })
    .unwrap();
    assert!(frame.len() < MAX_MESSAGE_BYTES);
    let session_key = policy.peers[0].session_key.clone();
    for malformed in ["A".repeat(64), "g".repeat(64), "a".repeat(63)] {
        policy.peers[0].session_key =
            serde_json::from_value(serde_json::Value::String(malformed)).unwrap();
        assert!(policy.validate(&binding).is_err());
    }
    policy.peers[0].session_key = session_key;
    policy.peers[0].role = InstanceRole::Controller;
    assert!(policy.validate(&binding).is_err());
    policy.peers.clear();
    policy.binding.installation_id = uuid::Uuid::new_v4();
    assert!(policy.validate(&binding).is_err());
}
