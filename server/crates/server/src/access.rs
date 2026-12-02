//! Live directed permissions for account devices and provisioned instances.
use crate::{
    db::{self, Device, accounts::account_access_sql},
    error::{AppError, AppResult},
};
use device_management_protocol::{
    ACCESS_LEASE_MS, AccessPeer, AccessPolicy, Backend, Binding, DiagnosticSnapshot, HostAddress,
    InstanceRole, MAX_ACCESS_PEERS, compact_access::PeerFreshness, validate_addresses,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Sqlite, SqlitePool, Transaction};

pub fn role(device: &Device) -> AppResult<InstanceRole> {
    stored_role(&device.role)
}
fn stored_role(role: &str) -> AppResult<InstanceRole> {
    match role {
        "controller" => Ok(InstanceRole::Controller),
        "controlled" => Ok(InstanceRole::Controlled),
        _ => Err(AppError::Internal(anyhow::anyhow!(
            "invalid stored instance role"
        ))),
    }
}
pub(crate) fn stored_addresses(
    json: Option<&str>,
    role: InstanceRole,
) -> AppResult<Vec<HostAddress>> {
    let addresses = match json {
        Some(json) if json.len() <= 2048 => {
            serde_json::from_str(json).map_err(|e| AppError::Internal(e.into()))?
        }
        Some(_) => {
            return Err(AppError::Internal(anyhow::anyhow!(
                "stored address report too large"
            )));
        }
        None => Vec::new(),
    };
    validate_addresses(&addresses).map_err(|e| AppError::Internal(e.into()))?;
    if role == InstanceRole::Controller && !addresses.is_empty() {
        return Err(AppError::Internal(anyhow::anyhow!(
            "controller has host addresses"
        )));
    }
    Ok(addresses)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccessRules {
    pub peer_ids: Vec<String>,
    pub revision: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateAccessRules {
    pub peer_ids: Vec<String>,
    pub expected_revision: String,
}
async fn rules_in(tx: &mut Transaction<'_, Sqlite>, id: &str) -> AppResult<AccessRules> {
    let ids: Vec<String> = sqlx::query_scalar("SELECT CASE WHEN controller_id=? THEN controlled_id ELSE controller_id END AS peer_id FROM device_access WHERE controller_id=? OR controlled_id=? ORDER BY peer_id")
        .bind(id).bind(id).bind(id).fetch_all(&mut **tx).await?;
    let revision = hex::encode(Sha256::digest(
        serde_json::to_vec(&ids).map_err(|e| AppError::Internal(e.into()))?,
    ));
    Ok(AccessRules {
        peer_ids: ids,
        revision,
    })
}
pub async fn rules(pool: &SqlitePool, id: &str) -> AppResult<AccessRules> {
    let mut tx = pool.begin().await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM devices WHERE device_id=? AND desktop_controller_id IS NULL)",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if !exists {
        return Err(AppError::NotFound("实例不存在".into()));
    }
    let result = rules_in(&mut tx, id).await?;
    tx.commit().await?;
    Ok(result)
}
pub async fn replace_rules(
    pool: &SqlitePool,
    id: &str,
    request: UpdateAccessRules,
    actor: &str,
) -> AppResult<AccessRules> {
    replace_rules_with_previous_peers(pool, id, request, actor)
        .await
        .map(|(rules, _)| rules)
}

pub(crate) async fn replace_rules_with_previous_peers(
    pool: &SqlitePool,
    id: &str,
    mut request: UpdateAccessRules,
    actor: &str,
) -> AppResult<(AccessRules, Vec<String>)> {
    if request.peer_ids.len() > MAX_ACCESS_PEERS {
        return Err(AppError::BadRequest(format!(
            "每个实例最多允许 {MAX_ACCESS_PEERS} 个对端"
        )));
    }
    request.peer_ids.sort();
    if request.peer_ids.windows(2).any(|p| p[0] == p[1]) || request.peer_ids.iter().any(|p| p == id)
    {
        return Err(AppError::BadRequest("授权对端不能重复或包含自身".into()));
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let own: Device = sqlx::query_as("SELECT * FROM devices WHERE device_id=?")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| AppError::NotFound("实例不存在".into()))?;
    if own.revoked_at_micros.is_some() {
        return Err(AppError::Conflict("已撤销实例不能设置授权".into()));
    }
    let previous = rules_in(&mut tx, id).await?;
    if previous.revision != request.expected_revision {
        return Err(AppError::Conflict(
            "授权已被其他页面修改，请重新读取后保存".into(),
        ));
    }
    let own_role = role(&own)?;
    if account_owned(&mut tx, id).await? {
        return Err(AppError::Conflict("此设备的授权由账号设置管理".into()));
    }
    sqlx::query("DELETE FROM device_access WHERE controller_id=? OR controlled_id=?")
        .bind(id)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    for peer_id in &request.peer_ids {
        let peer: Device = sqlx::query_as("SELECT * FROM devices WHERE device_id=?")
            .bind(peer_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| AppError::BadRequest("授权对端不存在".into()))?;
        if role(&peer)? == own_role
            || peer.revoked_at_micros.is_some()
            || account_owned(&mut tx, peer_id).await?
        {
            return Err(AppError::BadRequest(
                "只能授权未撤销且角色相反的配对实例".into(),
            ));
        }
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM device_access WHERE controller_id=? OR controlled_id=?",
        )
        .bind(peer_id)
        .bind(peer_id)
        .fetch_one(&mut *tx)
        .await?;
        if count >= MAX_ACCESS_PEERS as i64 {
            return Err(AppError::Conflict("对端授权数量已达上限".into()));
        }
        let (controller, controlled) = if own_role == InstanceRole::Controller {
            (id, peer_id.as_str())
        } else {
            (peer_id.as_str(), id)
        };
        sqlx::query("INSERT INTO device_access(controller_id,controlled_id) VALUES(?,?)")
            .bind(controller)
            .bind(controlled)
            .execute(&mut *tx)
            .await?;
    }
    let result = rules_in(&mut tx, id).await?;
    db::audit(
        &mut tx,
        "device.access.replace",
        id,
        actor,
        Some(&serde_json::to_string(&request.peer_ids).map_err(|e| AppError::Internal(e.into()))?),
    )
    .await?;
    tx.commit().await?;
    Ok((result, previous.peer_ids))
}

async fn account_owned(tx: &mut Transaction<'_, Sqlite>, id: &str) -> AppResult<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM account_devices WHERE device_id=?)")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?,
    )
}

/// Persist one validated heartbeat atomically, fencing superseded or revoked sessions.
/// The role and backend were checked against immutable instance fields at Hello.
pub(crate) async fn record_heartbeat(
    pool: &SqlitePool,
    binding: &Binding,
    session: &str,
    role: InstanceRole,
    backend: Backend,
    diagnostics: Option<&DiagnosticSnapshot>,
    addresses: &[HostAddress],
) -> AppResult<i64> {
    validate_addresses(addresses).map_err(|_| {
        AppError::BadRequest("主机地址必须是有效的 IP/域名和非零端口，最多四个且不能重复".into())
    })?;
    if role == InstanceRole::Controller && !addresses.is_empty() {
        return Err(AppError::BadRequest("控制端不能上报被控地址".into()));
    }
    if let Some(snapshot) = diagnostics {
        crate::operations::validate_diagnostics(snapshot)?;
        if snapshot.backend != backend {
            return Err(AppError::BadRequest("Client 诊断类型与实例不匹配".into()));
        }
    }
    let diagnostics = diagnostics
        .map(serde_json::to_string)
        .transpose()
        .map_err(|error| AppError::Internal(error.into()))?;
    let addresses =
        serde_json::to_string(addresses).map_err(|error| AppError::Internal(error.into()))?;
    let controlled = role == InstanceRole::Controlled;
    let now = db::now_micros()?;
    let changed = sqlx::query(
        "UPDATE devices SET last_seen_at_micros=?,health_at_micros=?, \
         diagnostics_json=COALESCE(?,diagnostics_json), \
         addresses_json=CASE WHEN ? THEN ? ELSE addresses_json END, \
         addresses_at_micros=CASE WHEN ? THEN ? ELSE addresses_at_micros END \
         WHERE device_id=? AND installation_id=? AND session_id=? AND revoked_at_micros IS NULL",
    )
    .bind(now)
    .bind(now)
    .bind(diagnostics)
    .bind(controlled)
    .bind(addresses)
    .bind(controlled)
    .bind(now)
    .bind(binding.device_id.to_string())
    .bind(binding.installation_id.to_string())
    .bind(session)
    .execute(pool)
    .await?
    .rows_affected();
    if changed != 1 {
        return Err(AppError::Unauthorized);
    }
    Ok(now)
}

// Policy refreshes do not read authorization ciphertext, capabilities or diagnostic
// snapshots. Those belong to other boundaries and can be substantially larger.
#[derive(sqlx::FromRow)]
struct PolicyDevice {
    endpoint_id: String,
    device_id: String,
    name: String,
    role: String,
    installation_id: Option<String>,
    credential_hash: Option<Vec<u8>>,
    revoked_at_micros: Option<i64>,
    session_id: Option<String>,
    last_seen_at_micros: Option<i64>,
    addresses_json: Option<String>,
    addresses_at_micros: Option<i64>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PolicyShape {
    binding: Binding,
    role: InstanceRole,
    peers: Vec<PolicyPeer>,
}

#[derive(Clone, PartialEq, Eq)]
struct PolicyPeer {
    endpoint_id: String,
    binding: Binding,
    name: String,
    role: InstanceRole,
    credential: Vec<u8>,
    online: bool,
    addresses: Vec<HostAddress>,
}

pub(crate) struct PolicyProjection {
    pub shape: PolicyShape,
    pub freshness: Vec<PeerFreshness>,
}

impl PolicyShape {
    pub(crate) fn online_endpoints(&self) -> impl Iterator<Item = &str> {
        self.peers
            .iter()
            .filter(|peer| peer.online)
            .map(|peer| peer.endpoint_id.as_str())
    }

    pub(crate) fn materialize(
        self,
        secrets: &crate::crypto::SecretBox,
        authenticated: &Device,
    ) -> AppResult<AccessPolicy> {
        let own_credential = authenticated
            .credential_hash
            .as_deref()
            .ok_or(AppError::Unauthorized)?;
        let mut peers = Vec::with_capacity(self.peers.len());
        for peer in self.peers {
            let session_key = if self.role == InstanceRole::Controller {
                secrets.session_key(
                    &self.binding,
                    &peer.binding,
                    own_credential,
                    &peer.credential,
                )?
            } else {
                secrets.session_key(
                    &peer.binding,
                    &self.binding,
                    &peer.credential,
                    own_credential,
                )?
            };
            peers.push(AccessPeer {
                binding: peer.binding,
                session_key,
                name: peer.name,
                role: peer.role,
                online: peer.online,
                addresses: peer.addresses,
            });
        }
        let policy = AccessPolicy {
            binding: self.binding,
            role: self.role,
            valid_for_ms: ACCESS_LEASE_MS,
            peers,
        };
        policy
            .validate(&policy.binding)
            .map_err(|e| AppError::Internal(e.into()))?;
        Ok(policy)
    }
}

pub async fn policy(
    pool: &SqlitePool,
    secrets: &crate::crypto::SecretBox,
    authenticated: &Device,
    session: Option<&str>,
) -> AppResult<AccessPolicy> {
    let (installation, credential) = policy_authentication(authenticated)?;
    let mut tx = pool.begin().await?;
    let view = read_policy(
        &mut tx,
        &authenticated.device_id,
        installation,
        credential,
        session,
        false,
    )
    .await?;
    let full = view.shape.materialize(secrets, authenticated)?;
    tx.commit().await?;
    Ok(full)
}

pub(crate) async fn policy_projection(
    pool: &SqlitePool,
    authenticated: &Device,
    session: &str,
) -> AppResult<PolicyProjection> {
    let (installation, credential) = policy_authentication(authenticated)?;
    let mut tx = pool.begin().await?;
    let view = read_policy(
        &mut tx,
        &authenticated.device_id,
        installation,
        credential,
        Some(session),
        true,
    )
    .await?;
    tx.commit().await?;
    Ok(view)
}

fn policy_authentication(authenticated: &Device) -> AppResult<(&str, &[u8])> {
    Ok((
        authenticated
            .installation_id
            .as_deref()
            .ok_or(AppError::Unauthorized)?,
        authenticated
            .credential_hash
            .as_deref()
            .ok_or(AppError::Unauthorized)?,
    ))
}

fn freshness_remaining_ms(seen: Option<i64>, now: i64) -> u16 {
    let Some(seen) = seen else {
        return 0;
    };
    let age = now.saturating_sub(seen).max(0);
    let remaining = db::SESSION_FRESH_WINDOW_MICROS.saturating_sub(age).max(0);
    u16::try_from(remaining / 1_000).unwrap_or(0)
}

async fn read_policy(
    tx: &mut Transaction<'_, Sqlite>,
    device_id: &str,
    installation_id: &str,
    own_credential: &[u8],
    session: Option<&str>,
    measure_freshness: bool,
) -> AppResult<PolicyProjection> {
    let (own_role, managed_by_account, public_id, public_installation): (String, bool, String, String) =
        sqlx::query_as(
        "SELECT d.role,EXISTS(SELECT 1 FROM account_devices a WHERE a.device_id=d.device_id), \
         COALESCE(c.device_id,d.device_id),COALESCE(c.installation_id,d.installation_id) \
         FROM devices d LEFT JOIN devices c ON c.device_id=d.desktop_controller_id \
         WHERE d.device_id=?1 AND d.installation_id=?2 AND d.credential_hash=?3 \
         AND d.revoked_at_micros IS NULL AND (?4 IS NULL OR d.session_id=?4) \
         AND (d.desktop_controller_id IS NULL OR \
              (c.installation_id IS NOT NULL AND c.credential_hash IS NOT NULL AND c.revoked_at_micros IS NULL))",
    )
    .bind(device_id)
    .bind(installation_id)
    .bind(own_credential)
    .bind(session)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(AppError::Unauthorized)?;
    let manager_id: String =
        sqlx::query_scalar("SELECT manager_id FROM manager_identity WHERE singleton=1")
            .fetch_one(&mut **tx)
            .await?;
    let manager_id =
        uuid::Uuid::parse_str(&manager_id).map_err(|e| AppError::Internal(e.into()))?;
    let binding_of = |device_id: &str, installation_id: &str| -> AppResult<Binding> {
        Ok(Binding {
            manager_id,
            device_id: uuid::Uuid::parse_str(device_id)
                .map_err(|e| AppError::Internal(e.into()))?,
            installation_id: uuid::Uuid::parse_str(installation_id)
                .map_err(|e| AppError::Internal(e.into()))?,
        })
    };
    let now = db::now_micros()?;
    let own_binding = binding_of(&public_id, &public_installation)?;
    let own_role = stored_role(&own_role)?;
    let rows: Vec<PolicyDevice> = sqlx::query_as(account_access_sql!(
        "SELECT d.device_id AS endpoint_id,COALESCE(c.device_id,d.device_id) AS device_id, \
         COALESCE(c.name,d.name) AS name,d.role, \
         COALESCE(c.installation_id,d.installation_id) AS installation_id,d.credential_hash,d.revoked_at_micros, \
         d.session_id,d.last_seen_at_micros,d.addresses_json,d.addresses_at_micros \
         FROM devices d LEFT JOIN devices c ON c.device_id=d.desktop_controller_id \
         WHERE d.revoked_at_micros IS NULL AND d.installation_id IS NOT NULL \
         AND (d.desktop_controller_id IS NULL OR \
              (c.installation_id IS NOT NULL AND c.credential_hash IS NOT NULL AND c.revoked_at_micros IS NULL)) \
         AND d.device_id IN ( \
             SELECT CASE WHEN a.controller_id=?1 THEN a.controlled_id ELSE a.controller_id END \
             FROM device_access a WHERE NOT ?2 AND (a.controller_id=?1 OR a.controlled_id=?1) \
             UNION ALL SELECT controlled_id FROM account_device_access WHERE ?2 AND ?3 AND controller_id=?1 \
             UNION ALL SELECT controller_id FROM account_device_access WHERE ?2 AND NOT ?3 AND controlled_id=?1 \
         ) AND (?2 OR NOT EXISTS(SELECT 1 FROM account_devices a WHERE a.device_id=d.device_id)) \
         ORDER BY COALESCE(c.device_id,d.device_id)"
    ))
    .bind(device_id)
    .bind(managed_by_account)
    .bind(own_role == InstanceRole::Controller)
    .fetch_all(&mut **tx)
    .await?;
    let mut peers = Vec::with_capacity(rows.len());
    let mut freshness = Vec::new();
    for device in rows {
        let peer_installation = device.installation_id.as_deref().ok_or_else(|| {
            AppError::Internal(anyhow::anyhow!("policy row lost installation id"))
        })?;
        let peer_binding = binding_of(&device.device_id, peer_installation)?;
        let credential = device.credential_hash.ok_or_else(|| {
            AppError::Internal(anyhow::anyhow!("policy row lost peer credential"))
        })?;
        let peer_role = stored_role(&device.role)?;
        let addresses = stored_addresses(device.addresses_json.as_deref(), peer_role)?;
        let online = db::session_is_online(
            device.revoked_at_micros,
            device.session_id.as_deref(),
            device.last_seen_at_micros,
            now,
        );
        let fresh = device
            .addresses_at_micros
            .is_some_and(|at| now >= at && now - at < db::SESSION_FRESH_WINDOW_MICROS);
        if measure_freshness {
            let online_for_ms = if online {
                freshness_remaining_ms(device.last_seen_at_micros, now)
            } else {
                0
            };
            let addresses_for_ms = if online && fresh && !addresses.is_empty() {
                freshness_remaining_ms(device.addresses_at_micros, now).min(online_for_ms)
            } else {
                0
            };
            freshness.push(PeerFreshness {
                device_id: peer_binding.device_id,
                online_for_ms,
                addresses_for_ms,
            });
        }
        peers.push(PolicyPeer {
            endpoint_id: device.endpoint_id,
            binding: peer_binding,
            credential,
            name: device.name,
            role: peer_role,
            online,
            addresses: if online && fresh {
                addresses
            } else {
                Vec::new()
            },
        });
    }
    let shape = PolicyShape {
        binding: own_binding,
        role: own_role,
        peers,
    };
    Ok(PolicyProjection { shape, freshness })
}

#[cfg(test)]
mod tests {
    use super::*;
    use device_management_protocol::Backend;

    async fn session(role: InstanceRole) -> (SqlitePool, Binding) {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        db::initialize_empty(&pool).await.unwrap();
        let ticket = db::create_device(
            &pool,
            &crate::crypto::SecretBox::new("test", [7; 32]).unwrap(),
            "Heartbeat",
            role,
            "admin",
        )
        .await
        .unwrap();
        let binding = db::enroll(
            &pool,
            &ticket.device.id,
            uuid::Uuid::new_v4(),
            &ticket.token,
            &db::random_token(),
        )
        .await
        .unwrap();
        sqlx::query(
            "UPDATE devices SET session_id='current',last_seen_at_micros=1 WHERE device_id=?",
        )
        .bind(&ticket.device.id)
        .execute(&pool)
        .await
        .unwrap();
        (pool, binding)
    }

    #[tokio::test]
    async fn heartbeat_is_atomic_and_preserves_absent_diagnostics() {
        let (pool, binding) = session(InstanceRole::Controlled).await;
        let snapshot = DiagnosticSnapshot::awaiting_integration();
        let addresses = vec![HostAddress {
            host: "host.example.com".into(),
            port: 21118,
        }];
        record_heartbeat(
            &pool,
            &binding,
            "current",
            InstanceRole::Controlled,
            Backend::Rustdesk,
            Some(&snapshot),
            &addresses,
        )
        .await
        .unwrap();
        let first = db::get_device(&pool, &binding.device_id.to_string())
            .await
            .unwrap();
        assert_eq!(first.last_seen_at_micros, first.health_at_micros);
        assert_eq!(first.last_seen_at_micros, first.addresses_at_micros);
        assert_eq!(
            stored_addresses(first.addresses_json.as_deref(), InstanceRole::Controlled).unwrap(),
            addresses
        );
        record_heartbeat(
            &pool,
            &binding,
            "current",
            InstanceRole::Controlled,
            Backend::Rustdesk,
            None,
            &[],
        )
        .await
        .unwrap();
        let second = db::get_device(&pool, &binding.device_id.to_string())
            .await
            .unwrap();
        assert_eq!(second.diagnostics_json, first.diagnostics_json);
        assert_eq!(second.addresses_json.as_deref(), Some("[]"));
        assert_eq!(second.last_seen_at_micros, second.addresses_at_micros);
    }

    #[tokio::test]
    async fn heartbeat_and_liveness_fence_stale_installations_sessions_and_revocation() {
        let (pool, binding) = session(InstanceRole::Controlled).await;
        let mut previous_installation = binding.clone();
        previous_installation.installation_id = uuid::Uuid::new_v4();
        for (identity, owner) in [
            (&binding, "superseded"),
            (&previous_installation, "current"),
        ] {
            assert!(matches!(
                record_heartbeat(
                    &pool,
                    identity,
                    owner,
                    InstanceRole::Controlled,
                    Backend::Rustdesk,
                    None,
                    &[]
                )
                .await,
                Err(AppError::Unauthorized)
            ));
            assert!(!db::touch_session(&pool, identity, owner).await.unwrap());
            assert!(!db::current_session(&pool, identity, owner).await.unwrap());
        }
        let invalid_address = [HostAddress {
            host: "host.example.com".into(),
            port: 0,
        }];
        assert!(matches!(
            record_heartbeat(
                &pool,
                &binding,
                "current",
                InstanceRole::Controlled,
                Backend::Rustdesk,
                None,
                &invalid_address
            )
            .await,
            Err(AppError::BadRequest(_))
        ));
        let before = db::get_device(&pool, &binding.device_id.to_string())
            .await
            .unwrap();
        assert_eq!(before.last_seen_at_micros, Some(1));
        assert!(before.health_at_micros.is_none());
        assert!(before.addresses_json.is_none());
        assert!(
            db::current_session(&pool, &binding, "current")
                .await
                .unwrap()
        );
        assert!(db::touch_session(&pool, &binding, "current").await.unwrap());
        db::revoke(&pool, &binding.device_id.to_string(), "admin")
            .await
            .unwrap();
        let revoked = db::get_device(&pool, &binding.device_id.to_string())
            .await
            .unwrap();
        assert!(matches!(
            record_heartbeat(
                &pool,
                &binding,
                "current",
                InstanceRole::Controlled,
                Backend::Rustdesk,
                None,
                &[]
            )
            .await,
            Err(AppError::Unauthorized)
        ));
        assert!(!db::touch_session(&pool, &binding, "current").await.unwrap());
        assert!(
            !db::current_session(&pool, &binding, "current")
                .await
                .unwrap()
        );
        let after = db::get_device(&pool, &binding.device_id.to_string())
            .await
            .unwrap();
        assert_eq!(revoked.last_seen_at_micros, after.last_seen_at_micros);
        assert_eq!(revoked.health_at_micros, after.health_at_micros);
    }

    #[tokio::test]
    async fn controller_heartbeat_never_advertises_host_addresses_or_wrong_backend() {
        let (pool, binding) = session(InstanceRole::Controller).await;
        let addresses = [HostAddress {
            host: "host.example.com".into(),
            port: 21118,
        }];
        assert!(matches!(
            record_heartbeat(
                &pool,
                &binding,
                "current",
                InstanceRole::Controller,
                Backend::Rustdesk,
                None,
                &addresses
            )
            .await,
            Err(AppError::BadRequest(_))
        ));
        let snapshot = DiagnosticSnapshot::awaiting_integration();
        assert!(matches!(
            record_heartbeat(
                &pool,
                &binding,
                "current",
                InstanceRole::Controller,
                Backend::OneKvm,
                Some(&snapshot),
                &[]
            )
            .await,
            Err(AppError::BadRequest(_))
        ));
        record_heartbeat(
            &pool,
            &binding,
            "current",
            InstanceRole::Controller,
            Backend::Rustdesk,
            Some(&snapshot),
            &[],
        )
        .await
        .unwrap();
        let current = db::get_device(&pool, &binding.device_id.to_string())
            .await
            .unwrap();
        assert!(current.addresses_json.is_none());
        assert!(current.addresses_at_micros.is_none());
        assert_eq!(current.health_at_micros, current.last_seen_at_micros);
    }
}
