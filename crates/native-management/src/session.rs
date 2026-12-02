use device_management::protocol::{Binding, SessionKey, validate_revision};
use hmac::{Hmac, KeyInit, Mac};
use rand::{TryRng, rngs::SysRng};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, thiserror::Error)]
#[error("managed session authorization failed")]
pub struct SessionError;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SessionPermit {
    pub controller: Binding,
    pub controlled: Binding,
    pub epoch: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transcript {
    pub permit: SessionPermit,
    pub client_nonce: String,
    pub host_nonce: String,
    pub transport_host_key: String,
}
impl Transcript {
    fn validate(&self) -> Result<(), SessionError> {
        let c = &self.permit.controller;
        let h = &self.permit.controlled;
        if c.manager_id != h.manager_id
            || c.device_id == h.device_id
            || c.installation_id == h.installation_id
            || [
                c.manager_id,
                c.device_id,
                c.installation_id,
                h.device_id,
                h.installation_id,
            ]
            .iter()
            .any(uuid::Uuid::is_nil)
        {
            return Err(SessionError);
        }
        for value in [
            &self.permit.epoch,
            &self.client_nonce,
            &self.host_nonce,
            &self.transport_host_key,
        ] {
            validate_revision(value).map_err(|_| SessionError)?;
        }
        Ok(())
    }
    fn mac(&self, key: &SessionKey, role: &[u8]) -> Result<Hmac<Sha256>, SessionError> {
        self.validate()?;
        if !matches_epoch(key, &self.permit.epoch) {
            return Err(SessionError);
        }
        let bytes = key.bytes().map_err(|_| SessionError)?;
        let mut mac =
            <Hmac<Sha256> as KeyInit>::new_from_slice(&bytes).map_err(|_| SessionError)?;
        mac.update(b"xscc:managed-direct-session:v1\0");
        mac.update(role);
        mac.update(&serde_json::to_vec(self).map_err(|_| SessionError)?);
        Ok(mac)
    }
    pub fn proof(&self, key: &SessionKey, host: bool) -> Result<String, SessionError> {
        Ok(hex::encode(
            self.mac(key, if host { b"host\0" } else { b"controller\0" })?
                .finalize()
                .into_bytes(),
        ))
    }
    pub fn verify(&self, key: &SessionKey, host: bool, proof: &str) -> Result<(), SessionError> {
        validate_revision(proof).map_err(|_| SessionError)?;
        let bytes = hex::decode(proof).map_err(|_| SessionError)?;
        self.mac(key, if host { b"host\0" } else { b"controller\0" })?
            .verify_slice(&bytes)
            .map_err(|_| SessionError)
    }
}
pub fn epoch(key: &SessionKey) -> String {
    hex::encode(epoch_digest(key))
}
pub(crate) fn matches_epoch(key: &SessionKey, epoch: &str) -> bool {
    let mut expected = [0; 64];
    hex::encode_to_slice(epoch_digest(key), &mut expected)
        .expect("invariant: SHA-256 hex encoding is 64 bytes");
    epoch.as_bytes() == expected
}
fn epoch_digest(key: &SessionKey) -> [u8; 32] {
    Sha256::digest(key.as_hex().as_bytes()).into()
}
pub fn nonce() -> Result<String, SessionError> {
    let mut bytes = [0; 32];
    SysRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| SessionError)?;
    Ok(hex::encode(bytes))
}

pub const MAX_SUNSHINE_OUTPUTS: usize = 8;

pub fn is_valid_sunshine_output(name: &str) -> bool {
    !name.is_empty() && name.len() <= 256 && !name.chars().any(char::is_control)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionBackend {
    Sunshine,
    OneKvm,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum WireMessage {
    Hello {
        permit: SessionPermit,
        client_nonce: String,
    },
    Challenge {
        host_nonce: String,
        proof: String,
    },
    Proof {
        proof: String,
    },
    Accepted {
        backend: SessionBackend,
    },
    SunshineClient {
        certificate_pem: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    SunshineOutputsRequest {},
    SunshineOutputs {
        names: Vec<String>,
    },
    SunshineVirtualDisplayRequest {
        count: Option<u32>,
    },
    SunshineVirtualDisplayState {
        state: serde_json::Value,
    },
    SunshineVirtualDisplayError {
        message: String,
    },
    SunshineReady {
        certificate_pem: String,
        https_port: u16,
        rtsp_port: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    SunshineHeartbeat {},
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_display_query_is_distinct_from_removing_displays() {
        for count in [None, Some(0)] {
            let packet =
                serde_json::to_vec(&WireMessage::SunshineVirtualDisplayRequest { count }).unwrap();
            let WireMessage::SunshineVirtualDisplayRequest { count: decoded } =
                serde_json::from_slice(&packet).unwrap()
            else {
                panic!("Expected a virtual display request");
            };
            assert_eq!(decoded, count);
        }
    }

    #[test]
    fn sunshine_default_messages_keep_the_original_wire_shape() {
        let original_request = serde_json::json!({
            "type": "sunshine_client",
            "certificate_pem": "fixture",
        });
        let request: WireMessage = serde_json::from_value(original_request.clone()).unwrap();
        assert!(matches!(
            request,
            WireMessage::SunshineClient { output: None, .. }
        ));
        assert_eq!(serde_json::to_value(request).unwrap(), original_request);
        let picked = WireMessage::SunshineClient {
            certificate_pem: "fixture".into(),
            output: Some("Display 2".into()),
        };
        assert_eq!(serde_json::to_value(picked).unwrap()["output"], "Display 2");

        let original_response = serde_json::json!({
            "type": "sunshine_ready",
            "certificate_pem": "fixture",
            "https_port": 47984,
            "rtsp_port": 48010,
        });
        let response: WireMessage = serde_json::from_value(original_response.clone()).unwrap();
        assert!(matches!(
            response,
            WireMessage::SunshineReady { output: None, .. }
        ));
        assert_eq!(serde_json::to_value(response).unwrap(), original_response);
    }

    #[test]
    fn accepted_sessions_require_an_explicit_backend() {
        assert!(serde_json::from_str::<WireMessage>(r#"{"type":"accepted"}"#).is_err());
        for (wire, expected) in [
            ("sunshine", SessionBackend::Sunshine),
            ("one_kvm", SessionBackend::OneKvm),
        ] {
            let json = format!(r#"{{"type":"accepted","backend":"{wire}"}}"#);
            assert!(
                matches!(serde_json::from_str::<WireMessage>(&json).unwrap(), WireMessage::Accepted { backend } if backend == expected)
            );
        }
    }

    #[test]
    fn permit_epoch_matches_only_the_current_canonical_key_digest() {
        let key = SessionKey::from_bytes([7; 32]);
        let rotated = SessionKey::from_bytes([8; 32]);
        let expected = "1967c0fdaed0b8f2618d3b1f4a9f8541ed315505acc26f5a41f382da8bdd9954";
        assert_eq!(epoch(&key), expected);
        assert!(matches_epoch(&key, expected));
        assert!(!matches_epoch(&rotated, expected));
        assert!(!matches_epoch(&key, &expected.to_ascii_uppercase()));
        assert!(!matches_epoch(&key, &expected[..63]));
    }

    #[test]
    fn proofs_bind_both_installations_channel_nonces_and_direction() {
        let key = SessionKey::from_bytes([7; 32]);
        let manager = uuid::Uuid::new_v4();
        let binding = || Binding {
            manager_id: manager,
            device_id: uuid::Uuid::new_v4(),
            installation_id: uuid::Uuid::new_v4(),
        };
        let t = Transcript {
            permit: SessionPermit {
                controller: binding(),
                controlled: binding(),
                epoch: epoch(&key),
            },
            client_nonce: nonce().unwrap(),
            host_nonce: nonce().unwrap(),
            transport_host_key: "a".repeat(64),
        };
        let proof = t.proof(&key, true).unwrap();
        t.verify(&key, true, &proof).unwrap();
        assert!(t.verify(&key, false, &proof).is_err());
        let mut changed = t.clone();
        changed.host_nonce = nonce().unwrap();
        assert!(changed.verify(&key, true, &proof).is_err());
        changed = t.clone();
        changed.transport_host_key = "b".repeat(64);
        assert!(changed.verify(&key, true, &proof).is_err());
        changed = t;
        changed.permit.controlled.installation_id = uuid::Uuid::new_v4();
        assert!(changed.verify(&key, true, &proof).is_err());
    }
}
