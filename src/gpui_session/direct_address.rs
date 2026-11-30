use base::direct_transport::client::DIRECT_PORT;
use device_management::protocol::{HostAddress, InstanceRole};
use hbb_common::{ResultType, anyhow::Context, bail};
use xscc_native_management::manager::Status;

pub fn parse_direct_address(endpoint: &str) -> ResultType<HostAddress> {
    HostAddress::parse(endpoint, DIRECT_PORT)
        .context("Enter a valid IP address or hostname with an optional port")
}

/// Resolve a manual endpoint without making an unauthenticated network request.
pub fn direct_device(status: &Status, endpoint: &str) -> ResultType<uuid::Uuid> {
    let address = parse_direct_address(endpoint)?;
    let mut matching = status.peers.iter().filter(|peer| {
        peer.role == InstanceRole::Controlled && peer.online && peer.addresses.contains(&address)
    });
    let peer = matching
        .next()
        .context("No authorized online device advertises this address")?;
    if matching.next().is_some() {
        bail!("Multiple devices advertise this address. Select a device from the list.");
    }
    Ok(peer.binding.device_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use device_management::protocol::Binding;
    use xscc_native_management::manager::PeerView;

    #[test]
    fn endpoint_must_identify_one_online_authorized_device() {
        let mut status = Status {
            configured: true,
            server: None,
            account: Some("tester1@example.test".into()),
            phase: "online".into(),
            binding: None,
            role: Some(InstanceRole::Controller),
            addresses: Vec::new(),
            peers: Vec::new(),
        };
        let endpoint = "host.example.com";
        assert!(direct_device(&status, endpoint).is_err());
        let mut peer = PeerView {
            binding: Binding {
                manager_id: uuid::Uuid::new_v4(),
                device_id: uuid::Uuid::new_v4(),
                installation_id: uuid::Uuid::new_v4(),
            },
            name: "Device".into(),
            role: InstanceRole::Controlled,
            online: false,
            addresses: vec![parse_direct_address(endpoint).unwrap()],
        };
        status.peers.push(peer.clone());
        assert!(direct_device(&status, endpoint).is_err());
        status.peers[0].online = true;
        assert_eq!(
            direct_device(&status, "HOST.example.com:21118").unwrap(),
            peer.binding.device_id
        );
        peer.binding.device_id = uuid::Uuid::new_v4();
        peer.online = true;
        status.peers.push(peer);
        assert!(direct_device(&status, endpoint).is_err());
    }
}
