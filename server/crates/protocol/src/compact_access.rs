//! Shared validation for compact confirmations on a separately opted-in socket.
//! Kept separate from the v4 decoder.

use crate::{
    ACCESS_LEASE_MS, AccessPolicy, Binding, InstanceRole, InvalidTask, MAX_ACCESS_PEERS,
    MAX_MESSAGE_BYTES,
};
use serde::{Deserialize, Serialize};
use std::{
    num::NonZeroU64,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub const COMPACT_WEBSOCKET_SUBPROTOCOL: &str = "device-management.v5";
pub const MANAGEMENT_SUBPROTOCOL_HEADER: &str = "x-device-management-subprotocol";
const MAX_PEER_FRESHNESS_MS: u16 = 45_000;
pub const MIN_PROOF_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenewalRequest {
    pub challenge: Uuid,
    pub snapshot: NonZeroU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerFreshness {
    pub device_id: Uuid,
    pub online_for_ms: u16,
    pub addresses_for_ms: u16,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum RenewalMessage {
    PolicySnapshot {
        snapshot: NonZeroU64,
        policy: Box<AccessPolicy>,
    },
    ProvePolicy {
        request: RenewalRequest,
    },
    PolicyRenewed {
        request: RenewalRequest,
        peers: Vec<PeerFreshness>,
    },
}

impl RenewalMessage {
    pub fn decode(bytes: &[u8]) -> Result<Self, InvalidTask> {
        if bytes.len() > MAX_MESSAGE_BYTES {
            return Err(InvalidTask);
        }
        let message: Self = serde_json::from_slice(bytes).map_err(|_| InvalidTask)?;
        message.validate_shape()?;
        Ok(message)
    }

    fn validate_shape(&self) -> Result<(), InvalidTask> {
        let request = match self {
            // The endpoint validates binding/role on constructing a KnownSnapshot.
            Self::PolicySnapshot { .. } => return Ok(()),
            Self::ProvePolicy { request } => request,
            Self::PolicyRenewed { request, peers } => {
                if peers.len() > MAX_ACCESS_PEERS
                    || peers.iter().any(|peer| {
                        peer.device_id.is_nil()
                            || peer.online_for_ms > MAX_PEER_FRESHNESS_MS
                            || peer.addresses_for_ms > peer.online_for_ms
                    })
                {
                    return Err(InvalidTask);
                }
                request
            }
        };
        if request.challenge.is_nil() {
            return Err(InvalidTask);
        }
        Ok(())
    }
}

/// The current full snapshot on the authenticated socket. Construct only after
/// receiving a full policy. A reduction or close invalidates pending proof.
/// Cached shape alone never establishes authority on any socket.
pub struct KnownSnapshot {
    id: NonZeroU64,
    policy: AccessPolicy,
}

impl KnownSnapshot {
    pub fn new(
        id: NonZeroU64,
        policy: AccessPolicy,
        binding: &Binding,
        role: InstanceRole,
    ) -> Result<Self, InvalidTask> {
        policy.validate(binding)?;
        if policy.role != role {
            return Err(InvalidTask);
        }
        Ok(Self { id, policy })
    }

    pub fn id(&self) -> NonZeroU64 {
        self.id
    }

    pub fn policy(&self) -> &AccessPolicy {
        &self.policy
    }
}

/// A one-shot check begun at the local monotonic send time, not receipt time.
pub struct PendingRenewal {
    request: RenewalRequest,
    binding: Binding,
    role: InstanceRole,
    sent_at: Instant,
}

impl PendingRenewal {
    pub fn start(snapshot: &KnownSnapshot, sent_at: Instant) -> Self {
        Self {
            request: RenewalRequest {
                challenge: Uuid::new_v4(),
                snapshot: snapshot.id,
            },
            binding: snapshot.policy.binding.clone(),
            role: snapshot.policy.role,
            sent_at,
        }
    }

    pub fn request(&self) -> RenewalRequest {
        self.request
    }

    /// Accept only an authenticated response to this request, against the still
    /// current snapshot. The manager must verify the authoritative grant and
    /// presence before responding. The returned deadlines do not grant new peers.
    pub fn accept(
        self,
        response: RenewalMessage,
        current: &KnownSnapshot,
        now: Instant,
    ) -> Result<RenewalDeadlines, InvalidTask> {
        response.validate_shape()?;
        let RenewalMessage::PolicyRenewed { request, peers } = response else {
            return Err(InvalidTask);
        };
        let valid_until = self
            .sent_at
            .checked_add(Duration::from_millis(ACCESS_LEASE_MS))
            .ok_or(InvalidTask)?;
        if request != self.request
            || request.snapshot != current.id
            || current.policy.binding != self.binding
            || current.policy.role != self.role
            || now < self.sent_at
            || now >= valid_until
            || peers.len() != current.policy.peers.len()
        {
            return Err(InvalidTask);
        }
        let deadline = |ms| {
            self.sent_at
                .checked_add(Duration::from_millis(u64::from(ms).min(ACCESS_LEASE_MS)))
                .ok_or(InvalidTask)
        };
        let peers = peers
            .into_iter()
            .zip(&current.policy.peers)
            .map(|(freshness, known)| {
                if freshness.device_id != known.binding.device_id
                    || (freshness.addresses_for_ms != 0 && known.addresses.is_empty())
                {
                    return Err(InvalidTask);
                }
                Ok(PeerDeadlines {
                    device_id: freshness.device_id,
                    online_until: deadline(freshness.online_for_ms)?,
                    addresses_until: deadline(freshness.addresses_for_ms)?,
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(RenewalDeadlines { valid_until, peers })
    }
}

#[derive(Clone)]
pub struct RenewalDeadlines {
    pub valid_until: Instant,
    pub peers: Vec<PeerDeadlines>,
}

#[derive(Clone)]
pub struct PeerDeadlines {
    pub device_id: Uuid,
    pub online_until: Instant,
    pub addresses_until: Instant,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccessPeer, HostAddress, ManagerMessage, SessionKey, decode_manager_message};

    fn sample_policy() -> AccessPolicy {
        let manager_id = Uuid::from_u128(1);
        AccessPolicy {
            binding: Binding {
                manager_id,
                device_id: Uuid::from_u128(2),
                installation_id: Uuid::from_u128(3),
            },
            role: InstanceRole::Controller,
            valid_for_ms: ACCESS_LEASE_MS,
            peers: [4_u128, 6]
                .into_iter()
                .map(|id| AccessPeer {
                    binding: Binding {
                        manager_id,
                        device_id: Uuid::from_u128(id),
                        installation_id: Uuid::from_u128(id + 1),
                    },
                    name: "Synthetic peer".into(),
                    role: InstanceRole::Controlled,
                    online: true,
                    addresses: if id == 4 {
                        vec![HostAddress {
                            host: "synthetic.invalid".into(),
                            port: 1234,
                        }]
                    } else {
                        Vec::new()
                    },
                    session_key: SessionKey::from_bytes([3; 32]),
                })
                .collect(),
        }
    }

    fn snapshot(policy: &AccessPolicy, id: NonZeroU64) -> KnownSnapshot {
        KnownSnapshot::new(
            id,
            policy.clone(),
            &policy.binding,
            InstanceRole::Controller,
        )
        .unwrap()
    }

    fn renewal(pending: &PendingRenewal, peers: Vec<PeerFreshness>) -> RenewalMessage {
        RenewalMessage::PolicyRenewed {
            request: pending.request(),
            peers,
        }
    }

    fn freshness() -> Vec<PeerFreshness> {
        vec![
            PeerFreshness {
                device_id: Uuid::from_u128(4),
                online_for_ms: 16_000,
                addresses_for_ms: 5_000,
            },
            PeerFreshness {
                device_id: Uuid::from_u128(6),
                online_for_ms: 45_000,
                addresses_for_ms: 0,
            },
        ]
    }

    #[test]
    fn compact_codec_is_strict_and_separate_from_v4() {
        let request = RenewalRequest {
            challenge: Uuid::from_u128(7),
            snapshot: NonZeroU64::MIN,
        };
        let compact = RenewalMessage::PolicyRenewed {
            request,
            peers: freshness(),
        };
        let bytes = serde_json::to_vec(&compact).unwrap();
        assert_eq!(RenewalMessage::decode(&bytes).unwrap(), compact);
        assert!(decode_manager_message(&bytes).is_err());
        let probe = RenewalMessage::ProvePolicy { request };
        let bytes = serde_json::to_vec(&probe).unwrap();
        assert_eq!(RenewalMessage::decode(&bytes).unwrap(), probe);
        let legacy = br#"{"type":"revoked"}"#;
        assert!(RenewalMessage::decode(legacy).is_err());
        assert_eq!(
            decode_manager_message(legacy).unwrap(),
            ManagerMessage::Revoked {}
        );
        let legacy_policy = ManagerMessage::AccessPolicy {
            policy: Box::new(sample_policy()),
        };
        let bytes = serde_json::to_vec(&legacy_policy).unwrap();
        assert_eq!(decode_manager_message(&bytes).unwrap(), legacy_policy);
        assert!(RenewalMessage::decode(&bytes).is_err());
        assert!(RenewalMessage::decode(&vec![b' '; MAX_MESSAGE_BYTES + 1]).is_err());
        for invalid in [
            serde_json::json!({
                "type": "prove_policy",
                "request": {"challenge": request.challenge, "snapshot": 0}
            }),
            serde_json::json!({
                "type": "prove_policy",
                "request": {"challenge": Uuid::nil(), "snapshot": 1}
            }),
            serde_json::json!({
                "type": "prove_policy",
                "request": {"challenge": request.challenge, "snapshot": 1, "unknown": true}
            }),
        ] {
            assert!(RenewalMessage::decode(&serde_json::to_vec(&invalid).unwrap()).is_err());
        }
    }

    #[test]
    fn deadlines_use_send_time_and_independent_peer_freshness() {
        let policy = sample_policy();
        assert!(
            KnownSnapshot::new(
                NonZeroU64::MIN,
                policy.clone(),
                &policy.binding,
                InstanceRole::Controlled,
            )
            .is_err()
        );
        let snapshot = snapshot(&policy, NonZeroU64::MIN);
        let sent = Instant::now();
        let pending = PendingRenewal::start(&snapshot, sent);
        let response = renewal(&pending, freshness());
        let deadlines = pending
            .accept(response, &snapshot, sent + Duration::from_secs(2))
            .unwrap();
        assert_eq!(deadlines.valid_until, sent + Duration::from_secs(30));
        assert_eq!(
            deadlines.peers[0].online_until,
            sent + Duration::from_secs(16)
        );
        assert_eq!(
            deadlines.peers[0].addresses_until,
            sent + Duration::from_secs(5)
        );
        assert_eq!(deadlines.peers[1].online_until, deadlines.valid_until);
        assert_eq!(deadlines.peers[1].addresses_until, sent);
    }

    #[test]
    fn old_confirmation_cannot_renew_a_replacement_or_expired_snapshot() {
        let policy = sample_policy();
        let current = snapshot(&policy, NonZeroU64::MIN);
        let replacement = snapshot(&policy, NonZeroU64::new(2).unwrap());
        let mut other_policy = policy.clone();
        other_policy.binding.device_id = Uuid::from_u128(8);
        other_policy.binding.installation_id = Uuid::from_u128(9);
        let other_binding = snapshot(&other_policy, NonZeroU64::MIN);
        let sent = Instant::now();
        for (active, now) in [
            (&current, sent + Duration::from_millis(ACCESS_LEASE_MS)),
            (&replacement, sent),
            (&other_binding, sent),
        ] {
            let pending = PendingRenewal::start(&current, sent);
            let response = renewal(&pending, freshness());
            assert!(pending.accept(response, active, now).is_err());
        }

        let old = PendingRenewal::start(&current, sent).request();
        let new = PendingRenewal::start(&current, sent);
        let wrong = RenewalMessage::PolicyRenewed {
            request: old,
            peers: freshness(),
        };
        assert!(new.accept(wrong, &current, sent).is_err());
    }

    #[test]
    fn retain_cannot_introduce_peer_or_address_or_extend_dynamic_bounds() {
        let policy = sample_policy();
        let current = snapshot(&policy, NonZeroU64::MIN);
        let sent = Instant::now();
        let mut reordered = freshness();
        reordered.reverse();
        let mut new_address = freshness();
        new_address[1].addresses_for_ms = 1;
        let mut long_presence = freshness();
        long_presence[0].online_for_ms = MAX_PEER_FRESHNESS_MS + 1;
        let mut inconsistent = freshness();
        inconsistent[0].addresses_for_ms = inconsistent[0].online_for_ms + 1;
        for peers in [
            reordered,
            new_address,
            long_presence,
            inconsistent,
            Vec::new(),
            vec![freshness()[0]; MAX_ACCESS_PEERS + 1],
        ] {
            let pending = PendingRenewal::start(&current, sent);
            let proof = renewal(&pending, peers);
            assert!(pending.accept(proof, &current, sent).is_err());
        }
    }
}
