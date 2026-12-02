pub(crate) mod accounts;

use crate::{
    crypto::SecretBox,
    error::{AppError, AppResult},
    model::{DeviceView, validate_instance_name},
};
use device_management_protocol::{
    AUTHORIZATION_CODE_LENGTH, Backend, Binding, Capabilities, DiagnosticSnapshot, InstanceRole,
    is_valid_authorization_code,
};
use rand::TryRng;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{Sqlite, SqlitePool, Transaction};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;
pub const SCHEMA: &str = "handy-desk-server";
pub use crate::database_schema::open_existing;
#[cfg(test)]
pub use crate::database_schema::{initialize_empty, open_or_initialize};

type PairingStateRow = (Option<Vec<u8>>, Option<String>, Option<i64>);

// Rebinding and unbinding both retire every observation tied to the old session.
macro_rules! reset_session_state_sql {
    ($identity_assignments:literal, $predicate:literal) => {
        concat!(
            "UPDATE devices SET ", $identity_assignments,
            ",session_id=NULL,last_seen_at_micros=NULL,health_at_micros=NULL,capabilities_json=NULL,",
            "diagnostics_json=NULL,addresses_json=NULL,addresses_at_micros=NULL,updated_at_micros=? ",
            $predicate,
        )
    };
}
pub(crate) use reset_session_state_sql;

#[derive(Clone, sqlx::FromRow)]
pub struct Device {
    pub device_id: String,
    pub name: String,
    pub role: String,
    pub backend: String,
    pub installation_id: Option<String>,
    pub credential_hash: Option<Vec<u8>>,
    pub enrollment_hash: Option<Vec<u8>>,
    pub authorization_code_enc: String,
    pub revoked_at_micros: Option<i64>,
    pub session_id: Option<String>,
    pub last_seen_at_micros: Option<i64>,
    pub health_at_micros: Option<i64>,
    pub capabilities_json: Option<String>,
    pub diagnostics_json: Option<String>,
    pub addresses_json: Option<String>,
    pub addresses_at_micros: Option<i64>,
    pub created_at_micros: i64,
    pub updated_at_micros: i64,
    #[sqlx(default)]
    account_managed: bool,
}
impl Device {
    pub fn backend(&self) -> AppResult<Backend> {
        stored_backend(&self.backend)
    }
    pub(crate) fn is_online(&self, now: i64) -> bool {
        session_is_online(
            self.revoked_at_micros,
            self.session_id.as_deref(),
            self.last_seen_at_micros,
            now,
        )
    }
    pub fn view(&self, now: i64) -> AppResult<DeviceView> {
        let backend = self.backend()?;
        for json in [&self.diagnostics_json, &self.capabilities_json]
            .into_iter()
            .flatten()
        {
            if json.len() > device_management_protocol::MAX_REPORT_BYTES {
                return Err(AppError::Internal(anyhow::anyhow!(
                    "stored Client JSON exceeds byte boundary"
                )));
            }
        }
        let diagnostics: Option<DiagnosticSnapshot> = self
            .diagnostics_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|error| AppError::Internal(error.into()))?;
        if let Some(snapshot) = &diagnostics {
            snapshot
                .validate()
                .map_err(|error| AppError::Internal(error.into()))?;
            if snapshot.backend != backend {
                return Err(AppError::Internal(anyhow::anyhow!(
                    "stored diagnostics backend does not match instance"
                )));
            }
        }
        let capabilities: Option<Capabilities> = self
            .capabilities_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|error| AppError::Internal(error.into()))?;
        if let Some(value) = &capabilities {
            value
                .validate()
                .map_err(|error| AppError::Internal(error.into()))?;
            if value.backend != backend || value.role != crate::access::role(self)? {
                return Err(AppError::Internal(anyhow::anyhow!(
                    "stored capabilities identity does not match instance"
                )));
            }
        }
        let role = crate::access::role(self)?;
        Ok(DeviceView {
            id: self.device_id.clone(),
            name: self.name.clone(),
            role,
            backend,
            account_managed: self.account_managed,
            addresses: crate::access::stored_addresses(self.addresses_json.as_deref(), role)?,
            addresses_at_micros: self.addresses_at_micros,
            registered: self.installation_id.is_some(),
            pairing_pending: self.enrollment_hash.is_some()
                && self.installation_id.is_none()
                && self.revoked_at_micros.is_none(),
            revoked: self.revoked_at_micros.is_some(),
            client_online: self.is_online(now),
            diagnostics,
            capabilities,
            last_seen_at_micros: self.last_seen_at_micros,
        })
    }
}
pub(crate) const SESSION_FRESH_WINDOW_MICROS: i64 = 45_000_000;

pub(crate) fn session_is_online(
    revoked_at_micros: Option<i64>,
    session: Option<&str>,
    last_seen_at_micros: Option<i64>,
    now: i64,
) -> bool {
    revoked_at_micros.is_none()
        && session.is_some()
        && last_seen_at_micros
            .is_some_and(|seen| now.saturating_sub(seen) < SESSION_FRESH_WINDOW_MICROS)
}

pub(crate) async fn current_session(
    pool: &SqlitePool,
    binding: &Binding,
    session: &str,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM devices WHERE device_id=? AND installation_id=? AND session_id=? AND revoked_at_micros IS NULL)",
    ).bind(binding.device_id.to_string()).bind(binding.installation_id.to_string())
        .bind(session).fetch_one(pool).await?)
}

/// One conditional write checks the current session and records its liveness.
pub(crate) async fn touch_session(
    pool: &SqlitePool,
    binding: &Binding,
    session: &str,
) -> AppResult<bool> {
    touch_session_at(pool, binding, session, now_micros()?).await
}

pub(crate) async fn touch_session_at(
    pool: &SqlitePool,
    binding: &Binding,
    session: &str,
    observed_at: i64,
) -> AppResult<bool> {
    Ok(sqlx::query(
        "UPDATE devices SET last_seen_at_micros=? WHERE device_id=? AND installation_id=? AND session_id=? AND revoked_at_micros IS NULL",
    ).bind(observed_at).bind(binding.device_id.to_string()).bind(binding.installation_id.to_string())
        .bind(session).execute(pool).await?.rows_affected() == 1)
}

#[derive(Serialize)]
pub struct EnrollmentTicket {
    pub device: DeviceView,
    pub manager_id: Uuid,
    pub token: String,
}
pub async fn manager_id(pool: &SqlitePool) -> AppResult<Uuid> {
    let id: String =
        sqlx::query_scalar("SELECT manager_id FROM manager_identity WHERE singleton=1")
            .fetch_one(pool)
            .await?;
    Uuid::parse_str(&id)
        .map_err(|_| AppError::Internal(anyhow::anyhow!("invalid Manager identity")))
}
pub async fn get_device(pool: &SqlitePool, id: &str) -> AppResult<Device> {
    sqlx::query_as(
        "SELECT d.*,EXISTS(SELECT 1 FROM account_devices a WHERE a.device_id=d.device_id) AS account_managed \
         FROM devices d WHERE d.device_id=? AND d.desktop_controller_id IS NULL",
    )
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| AppError::NotFound("设备不存在".into()))
}
pub async fn list_devices(pool: &SqlitePool) -> AppResult<Vec<DeviceView>> {
    let now = now_micros()?;
    sqlx::query_as::<_, Device>(
        "SELECT d.*,EXISTS(SELECT 1 FROM account_devices a WHERE a.device_id=d.device_id) AS account_managed \
         FROM devices d WHERE d.desktop_controller_id IS NULL ORDER BY name COLLATE NOCASE,name,device_id",
    )
        .fetch_all(pool)
        .await?
        .iter()
        .map(|device| device.view(now))
        .collect()
}
pub async fn create_device(
    pool: &SqlitePool,
    secrets: &SecretBox,
    name: &str,
    role: device_management_protocol::InstanceRole,
    actor: &str,
) -> AppResult<EnrollmentTicket> {
    create_device_with_backend(pool, secrets, name, role, Backend::Rustdesk, actor).await
}

pub async fn create_device_with_backend(
    pool: &SqlitePool,
    secrets: &SecretBox,
    name: &str,
    role: device_management_protocol::InstanceRole,
    backend: Backend,
    actor: &str,
) -> AppResult<EnrollmentTicket> {
    validate_instance_name(name)?;
    let id = Uuid::new_v4().to_string();
    let now = now_micros()?;
    let token = random_authorization_code();
    let authorization_code_enc = secrets.encrypt_client_authorization(&id, &token)?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM devices")
        .fetch_one(&mut *tx)
        .await?;
    if count >= 4096 {
        return Err(AppError::Conflict("设备容量已满".into()));
    }
    sqlx::query("INSERT INTO devices(device_id,name,role,backend,enrollment_hash,authorization_code_enc,created_at_micros,updated_at_micros) VALUES(?,?,?,?,?,?,?,?)")
        .bind(&id).bind(name).bind(role.as_str()).bind(backend.as_str()).bind(token_hash(&token).as_slice()).bind(authorization_code_enc).bind(now).bind(now).execute(&mut *tx).await?;
    audit(&mut tx, "device.create", &id, actor, None).await?;
    tx.commit().await?;
    Ok(EnrollmentTicket {
        device: get_device(pool, &id).await?.view(now)?,
        manager_id: manager_id(pool).await?,
        token,
    })
}
pub async fn get_authorization(
    pool: &SqlitePool,
    secrets: &SecretBox,
    id: &str,
) -> AppResult<String> {
    let encrypted: Option<String> = sqlx::query_scalar(
        "SELECT authorization_code_enc FROM devices WHERE device_id=? \
             AND NOT EXISTS(SELECT 1 FROM account_devices a WHERE a.device_id=devices.device_id)",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    secrets.decrypt_client_authorization(
        id,
        &encrypted.ok_or_else(|| AppError::NotFound("设备不存在".into()))?,
    )
}
pub async fn rotate_authorization(
    pool: &SqlitePool,
    secrets: &SecretBox,
    id: &str,
    authorization_code: &str,
    actor: &str,
) -> AppResult<String> {
    rotate_authorization_affected(pool, secrets, id, authorization_code, actor, false)
        .await
        .map(|(code, _)| code)
}

pub(crate) async fn rotate_authorization_affected(
    pool: &SqlitePool,
    secrets: &SecretBox,
    id: &str,
    authorization_code: &str,
    actor: &str,
    collect: bool,
) -> AppResult<(String, Vec<String>)> {
    validate_authorization_code(authorization_code)?;
    let encrypted = secrets.encrypt_client_authorization(id, authorization_code)?;
    let now = now_micros()?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let affected = policy_consumers(&mut tx, id, collect).await?;
    let changed = sqlx::query(reset_session_state_sql!(
        "enrollment_hash=?,authorization_code_enc=?,installation_id=NULL,credential_hash=NULL",
        "WHERE device_id=? AND revoked_at_micros IS NULL \
         AND NOT EXISTS(SELECT 1 FROM account_devices a WHERE a.device_id=devices.device_id)"
    ))
    .bind(token_hash(authorization_code).as_slice())
    .bind(encrypted)
    .bind(now)
    .bind(id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if changed != 1 {
        tx.rollback().await?;
        get_device(pool, id).await?;
        return Err(AppError::Conflict(
            "账号设备或已撤销的实例不能更换配对密码".into(),
        ));
    }
    retire_operations_for_invalidation(&mut tx, id, now, "authorization_rotated").await?;
    audit(&mut tx, "device.authorization.rotate", id, actor, None).await?;
    tx.commit().await?;
    Ok((authorization_code.to_owned(), affected))
}

async fn retire_operations_for_invalidation(
    tx: &mut Transaction<'_, Sqlite>,
    device_id: &str,
    now: i64,
    reason: &str,
) -> AppResult<()> {
    // Credential invalidation fences delivery in the same write transaction that clears the
    // old credential. Pending work did not run; running work needs review.
    let (start, end) = crate::operations::device_namespace_range(device_id);
    // The active-state predicate selects SQLite's partial index for the running branch.
    let operations: Vec<(String, String)> = sqlx::query_as(
        "SELECT operation_id,state FROM _common_operations \
         WHERE target_key=?1 AND namespace>=?2 AND namespace<?3 AND state='pending' \
         UNION ALL SELECT operation_id,state FROM _common_operations \
         WHERE target_key=?1 AND namespace>=?2 AND namespace<?3 AND state='running' \
           AND state IN ('running','unknown') ORDER BY operation_id",
    )
    .bind(device_id)
    .bind(start)
    .bind(end)
    .fetch_all(&mut **tx)
    .await?;
    for (operation_id, from) in operations {
        let to = if from == "pending" {
            "failed"
        } else {
            "unknown"
        };
        let changed = sqlx::query(
            "UPDATE _common_operations SET state=?,error_code=?,\
             lease_owner=NULL,lease_expiry_micros=NULL,updated_at_micros=? \
             WHERE operation_id=? AND state=?",
        )
        .bind(to)
        .bind(reason)
        .bind(now)
        .bind(&operation_id)
        .bind(&from)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        if changed != 1 {
            return Err(AppError::Internal(anyhow::anyhow!(
                "operation changed during credential invalidation"
            )));
        }
        sqlx::query(
            "INSERT INTO _common_operation_audit_outbox \
             (event_id,operation_id,from_state,to_state,payload_json,created_at_micros) \
             VALUES(?,?,?,?,?,?)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(&operation_id)
        .bind(&from)
        .bind(to)
        .bind(serde_json::json!({"from":from,"to":to}).to_string())
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}
pub async fn resolve_pairing(
    pool: &SqlitePool,
    token: &str,
) -> AppResult<device_management_protocol::PairingResponse> {
    validate_authorization_code(token).map_err(|_| AppError::Unauthorized)?;
    let (id, role, backend): (String, String, String) = sqlx::query_as(
        "SELECT device_id,role,backend FROM devices WHERE enrollment_hash=? AND installation_id IS NULL \
         AND revoked_at_micros IS NULL AND desktop_controller_id IS NULL \
         AND NOT EXISTS(SELECT 1 FROM account_devices a WHERE a.device_id=devices.device_id)",
    )
    .bind(token_hash(token).as_slice())
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::Unauthorized)?;
    Ok(device_management_protocol::PairingResponse {
        manager_id: manager_id(pool).await?,
        device_id: Uuid::parse_str(&id).map_err(anyhow::Error::from)?,
        role: crate::access::stored_role(&role)?,
        backend: stored_backend(&backend)?,
    })
}
pub async fn cancel_pairing(pool: &SqlitePool, id: &str, actor: &str) -> AppResult<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let row: Option<PairingStateRow> = sqlx::query_as(
        "SELECT enrollment_hash,installation_id,revoked_at_micros FROM devices \
         WHERE device_id=? AND desktop_controller_id IS NULL",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((enrollment_hash, installation_id, revoked_at)) = row else {
        return Err(AppError::NotFound("设备不存在".into()));
    };
    if enrollment_hash.is_none() && installation_id.is_none() && revoked_at.is_none() {
        tx.commit().await?;
        return Ok(());
    }
    let changed = sqlx::query("UPDATE devices SET enrollment_hash=NULL,updated_at_micros=? WHERE device_id=? AND installation_id IS NULL AND revoked_at_micros IS NULL AND enrollment_hash IS NOT NULL")
        .bind(now_micros()?).bind(id).execute(&mut *tx).await?.rows_affected();
    if changed != 1 {
        return Err(AppError::Conflict("配对码已使用".into()));
    }
    audit(&mut tx, "device.pairing.cancel", id, actor, None).await?;
    tx.commit().await?;
    Ok(())
}
pub async fn rename(pool: &SqlitePool, id: &str, name: &str, actor: &str) -> AppResult<DeviceView> {
    validate_instance_name(name)?;
    let mut tx = pool.begin().await?;
    if sqlx::query("UPDATE devices SET name=?,updated_at_micros=? WHERE device_id=? AND desktop_controller_id IS NULL")
        .bind(name)
        .bind(now_micros()?)
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
        != 1
    {
        return Err(AppError::NotFound("设备不存在".into()));
    }
    audit(&mut tx, "device.rename", id, actor, None).await?;
    tx.commit().await?;
    get_device(pool, id).await?.view(now_micros()?)
}
pub async fn revoke(pool: &SqlitePool, id: &str, actor: &str) -> AppResult<()> {
    revoke_with_affected_devices(pool, id, actor, false)
        .await
        .map(|_| ())
}

pub(crate) async fn revoke_with_affected_devices(
    pool: &SqlitePool,
    id: &str,
    actor: &str,
    collect: bool,
) -> AppResult<Vec<String>> {
    let now = now_micros()?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let mut affected = policy_consumers(&mut tx, id, collect).await?;
    if sqlx::query("UPDATE devices SET revoked_at_micros=?,credential_hash=NULL,enrollment_hash=NULL,session_id=NULL,updated_at_micros=? WHERE device_id=? AND desktop_controller_id IS NULL")
        .bind(now).bind(now).bind(id).execute(&mut *tx).await?.rows_affected()!=1 { return Err(AppError::NotFound("设备不存在".into())); }
    retire_operations_for_invalidation(&mut tx, id, now, "device_revoked").await?;
    affected.extend(clear_desktop_host(&mut tx, id, now, collect).await?);
    audit(&mut tx, "device.revoke", id, actor, None).await?;
    tx.commit().await?;
    Ok(affected)
}
/// Select the installed target and the exactly corresponding policy peers.
pub(crate) async fn policy_consumers(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    collect: bool,
) -> AppResult<Vec<String>> {
    if !collect {
        return Ok(Vec::new());
    }
    let affected = sqlx::query_scalar(accounts::account_access_sql!(
        ", revoke_target AS ( \
             SELECT d.device_id,d.role,EXISTS(SELECT 1 FROM account_devices a WHERE a.device_id=d.device_id) AS account_managed \
             FROM devices d WHERE d.device_id=?1 AND d.revoked_at_micros IS NULL AND d.installation_id IS NOT NULL \
         ) \
         SELECT device_id FROM revoke_target \
         UNION SELECT p.device_id FROM revoke_target t \
         JOIN device_access a ON a.controller_id=t.device_id OR a.controlled_id=t.device_id \
         JOIN devices p ON p.device_id=CASE WHEN a.controller_id=t.device_id THEN a.controlled_id ELSE a.controller_id END \
         WHERE NOT t.account_managed AND p.revoked_at_micros IS NULL AND p.installation_id IS NOT NULL \
           AND NOT EXISTS(SELECT 1 FROM account_devices a WHERE a.device_id=p.device_id) \
         UNION SELECT controlled_id FROM account_device_access WHERE controller_id=?1 \
           AND EXISTS(SELECT 1 FROM revoke_target WHERE account_managed AND role='controller') \
         UNION SELECT controller_id FROM account_device_access WHERE controlled_id=?1 \
           AND EXISTS(SELECT 1 FROM revoke_target WHERE account_managed AND role='controlled')"
    ))
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(affected)
}

pub async fn delete_device(pool: &SqlitePool, id: &str, actor: &str) -> AppResult<()> {
    delete_device_affected(pool, id, actor, false)
        .await
        .map(|_| ())
}

pub(crate) async fn delete_device_affected(
    pool: &SqlitePool,
    id: &str,
    actor: &str,
    collect: bool,
) -> AppResult<Vec<String>> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM devices WHERE device_id=? AND desktop_controller_id IS NULL)",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if !exists {
        return Err(AppError::NotFound("设备不存在".into()));
    }
    let mut affected = policy_consumers(&mut tx, id, collect).await?;
    affected.extend(clear_desktop_host(&mut tx, id, now_micros()?, collect).await?);
    audit(
        &mut tx,
        "device.delete",
        id,
        actor,
        Some("instance permanently deleted; credentials invalidated"),
    )
    .await?;
    sqlx::query("DELETE FROM devices WHERE device_id=?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(affected)
}
pub async fn enroll(
    pool: &SqlitePool,
    id: &str,
    installation: Uuid,
    token: &str,
    credential: &str,
) -> AppResult<Binding> {
    validate_authorization_code(token)?;
    validate_token(credential)?;
    if installation.is_nil() {
        return Err(AppError::BadRequest("安装身份无效".into()));
    }
    let now = now_micros()?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let changed = sqlx::query(
        "UPDATE devices SET installation_id=?,credential_hash=?,updated_at_micros=? \
         WHERE device_id=? AND installation_id IS NULL AND revoked_at_micros IS NULL AND enrollment_hash=? \
         AND NOT EXISTS(SELECT 1 FROM account_devices a WHERE a.device_id=devices.device_id)",
    )
        .bind(installation.to_string()).bind(token_hash(credential).as_slice()).bind(now).bind(id).bind(token_hash(token).as_slice()).execute(&mut *tx).await?.rows_affected();
    if changed != 1 {
        return Err(AppError::Unauthorized);
    }
    audit(&mut tx, "device.enroll", id, "client", None).await?;
    tx.commit().await?;
    Ok(Binding {
        manager_id: manager_id(pool).await?,
        device_id: Uuid::parse_str(id).map_err(|_| AppError::Unauthorized)?,
        installation_id: installation,
    })
}
// A credential lookup carries only immutable identity and the verified digest.
pub struct AuthenticatedDevice {
    pub device_id: String,
    pub(crate) installation_id: String,
    pub(crate) desktop_controller_id: Option<String>,
    pub(crate) role: InstanceRole,
    pub(crate) backend: Backend,
    pub(crate) credential_hash: [u8; 32],
}

#[derive(sqlx::FromRow)]
struct EndpointIdentity {
    device_id: String,
    installation_id: String,
    desktop_controller_id: Option<String>,
    role: String,
    backend: String,
}

fn stored_backend(value: &str) -> AppResult<Backend> {
    match value {
        "rustdesk" => Ok(Backend::Rustdesk),
        "one_kvm" => Ok(Backend::OneKvm),
        _ => Err(AppError::Internal(anyhow::anyhow!(
            "invalid stored instance backend"
        ))),
    }
}

pub async fn authenticate_device(
    pool: &SqlitePool,
    credential: &str,
) -> AppResult<AuthenticatedDevice> {
    validate_token(credential).map_err(|_| AppError::Unauthorized)?;
    let credential_hash = token_hash(credential);
    let identity: EndpointIdentity = sqlx::query_as(
        "SELECT device_id,installation_id,desktop_controller_id,role,backend FROM devices \
         WHERE credential_hash=? AND revoked_at_micros IS NULL AND installation_id IS NOT NULL",
    )
    .bind(credential_hash.as_slice())
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::DeviceCredentialRejected)?;
    Ok(AuthenticatedDevice {
        device_id: identity.device_id,
        installation_id: identity.installation_id,
        desktop_controller_id: identity.desktop_controller_id,
        role: crate::access::stored_role(&identity.role)?,
        backend: stored_backend(&identity.backend)?,
        credential_hash,
    })
}

impl AuthenticatedDevice {
    pub(crate) fn endpoint_binding(&self, manager_id: Uuid) -> AppResult<Binding> {
        stored_binding(manager_id, &self.device_id, &self.installation_id)
    }

    pub(crate) async fn open_session(
        &self,
        pool: &SqlitePool,
        session: &str,
        capabilities: &Capabilities,
    ) -> AppResult<i64> {
        let now = now_micros()?;
        let capabilities_json = serde_json::to_string(capabilities).map_err(anyhow::Error::from)?;
        let changed = sqlx::query(
            "UPDATE devices SET session_id=?,last_seen_at_micros=?,capabilities_json=?, \
             addresses_json=NULL,addresses_at_micros=NULL WHERE device_id=? AND installation_id=? \
             AND revoked_at_micros IS NULL AND credential_hash=?",
        )
        .bind(session)
        .bind(now)
        .bind(capabilities_json)
        .bind(&self.device_id)
        .bind(&self.installation_id)
        .bind(self.credential_hash.as_slice())
        .execute(pool)
        .await?
        .rows_affected();
        if changed != 1 {
            return Err(AppError::Unauthorized);
        }
        Ok(now)
    }

    pub(crate) async fn close_session(&self, pool: &SqlitePool, session: &str) -> AppResult<bool> {
        let result =
            sqlx::query("UPDATE devices SET session_id=NULL WHERE device_id=? AND session_id=?")
                .bind(&self.device_id)
                .bind(session)
                .execute(pool)
                .await?;
        Ok(result.rows_affected() == 1)
    }
}

pub async fn unbind(pool: &SqlitePool, device: &AuthenticatedDevice) -> AppResult<()> {
    unbind_affected(pool, device, false).await.map(|_| ())
}

pub(crate) async fn unbind_affected(
    pool: &SqlitePool,
    device: &AuthenticatedDevice,
    collect: bool,
) -> AppResult<Vec<String>> {
    let now = now_micros()?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let mut affected = policy_consumers(&mut tx, &device.device_id, collect).await?;
    let changed = sqlx::query(reset_session_state_sql!(
        "installation_id=NULL,credential_hash=NULL",
        "WHERE device_id=? AND installation_id=? AND credential_hash=? AND revoked_at_micros IS NULL"
    ))
    .bind(now)
    .bind(&device.device_id)
    .bind(&device.installation_id)
    .bind(device.credential_hash.as_slice())
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if changed != 1 {
        return Err(AppError::Unauthorized);
    }
    retire_operations_for_invalidation(&mut tx, &device.device_id, now, "device_unbound").await?;
    if let Some(controller) = device.desktop_controller_id.as_deref() {
        delete_host_activation(&mut tx, controller).await?;
        audit(&mut tx, "account.host.unbind", controller, "client", None).await?;
    } else {
        affected.extend(clear_desktop_host(&mut tx, &device.device_id, now, collect).await?);
        audit(&mut tx, "device.unbind", &device.device_id, "client", None).await?;
    }
    tx.commit().await?;
    Ok(affected)
}

async fn delete_host_activation(
    tx: &mut Transaction<'_, Sqlite>,
    controller_id: &str,
) -> AppResult<()> {
    sqlx::query("DELETE FROM desktop_host_activations WHERE controller_id=?")
        .bind(controller_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn clear_desktop_host(
    tx: &mut Transaction<'_, Sqlite>,
    controller_id: &str,
    now: i64,
    collect: bool,
) -> AppResult<Vec<String>> {
    delete_host_activation(tx, controller_id).await?;
    let host: Option<String> = sqlx::query_scalar(
        "SELECT device_id FROM devices WHERE desktop_controller_id=? AND credential_hash IS NOT NULL",
    )
    .bind(controller_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(host) = host else {
        return Ok(Vec::new());
    };
    let affected = policy_consumers(tx, &host, collect).await?;
    sqlx::query(reset_session_state_sql!(
        "installation_id=NULL,credential_hash=NULL",
        "WHERE device_id=?"
    ))
    .bind(now)
    .bind(&host)
    .execute(&mut **tx)
    .await?;
    retire_operations_for_invalidation(tx, &host, now, "device_unbound").await?;
    Ok(affected)
}
pub async fn binding(pool: &SqlitePool, device: &AuthenticatedDevice) -> AppResult<Binding> {
    let manager_id = manager_id(pool).await?;
    let Some(controller_id) = device.desktop_controller_id.as_deref() else {
        return device.endpoint_binding(manager_id);
    };
    let installation: String = sqlx::query_scalar(
        "SELECT installation_id FROM devices WHERE device_id=? AND installation_id IS NOT NULL \
         AND credential_hash IS NOT NULL AND revoked_at_micros IS NULL",
    )
    .bind(controller_id)
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::DeviceCredentialRejected)?;
    stored_binding(manager_id, controller_id, &installation)
}

fn stored_binding(manager_id: Uuid, device_id: &str, installation_id: &str) -> AppResult<Binding> {
    Ok(Binding {
        manager_id,
        device_id: Uuid::parse_str(device_id).map_err(anyhow::Error::from)?,
        installation_id: Uuid::parse_str(installation_id).map_err(anyhow::Error::from)?,
    })
}
pub fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::SysRng
        .try_fill_bytes(&mut bytes)
        .expect("operating system entropy is available");
    hex::encode(bytes)
}
pub fn random_authorization_code() -> String {
    const ALPHABET: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut value = String::with_capacity(AUTHORIZATION_CODE_LENGTH);
    let mut bytes = [0_u8; 64];
    while value.len() < AUTHORIZATION_CODE_LENGTH {
        rand::rngs::SysRng
            .try_fill_bytes(&mut bytes)
            .expect("operating system entropy is available");
        for byte in bytes {
            if byte < 252 {
                value.push(ALPHABET[usize::from(byte % 36)] as char);
                if value.len() == AUTHORIZATION_CODE_LENGTH {
                    break;
                }
            }
        }
    }
    value
}
pub fn token_hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}
pub fn validate_token(token: &str) -> AppResult<()> {
    if token.len() != 64
        || !token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Err(AppError::BadRequest("设备凭据格式无效".into()))
    } else {
        Ok(())
    }
}
pub fn validate_authorization_code(value: &str) -> AppResult<()> {
    if !is_valid_authorization_code(value) {
        Err(AppError::BadRequest("实例密码格式无效".into()))
    } else {
        Ok(())
    }
}
pub async fn audit(
    tx: &mut Transaction<'_, Sqlite>,
    action: &str,
    target: &str,
    actor: &str,
    detail: Option<&str>,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO audit_logs(action,target,actor,detail,created_at_micros) VALUES(?,?,?,?,?)",
    )
    .bind(action)
    .bind(target)
    .bind(actor)
    .bind(detail)
    .bind(now_micros()?)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
pub fn now_micros() -> anyhow::Result<i64> {
    Ok(i64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros(),
    )?)
}
pub async fn ready(pool: &SqlitePool) -> bool {
    crate::database_schema::is_current(pool).await
}
pub async fn require_current_runtime_state(
    pool: &SqlitePool,
    secrets: &SecretBox,
) -> anyhow::Result<()> {
    server_foundation::sqlite::integrity_check(pool).await?;
    server_foundation::sqlite::foreign_key_check(pool).await?;
    manager_id(pool).await?;
    use futures_util::TryStreamExt as _;
    let now = now_micros()?;
    let mut devices =
        sqlx::query_as::<_, Device>("SELECT * FROM devices ORDER BY device_id").fetch(pool);
    while let Some(device) = devices.try_next().await? {
        device.view(now)?;
        let code = secrets
            .decrypt_client_authorization(&device.device_id, &device.authorization_code_enc)
            .map_err(|_| anyhow::anyhow!("stored client authorization is unreadable"))?;
        validate_authorization_code(&code)
            .map_err(|_| anyhow::anyhow!("stored client authorization is invalid"))?;
        if let Some(stored_hash) = device.enrollment_hash {
            anyhow::ensure!(
                stored_hash == token_hash(&code),
                "stored client authorization digest does not match its encrypted value"
            );
        }
    }
    drop(devices);
    let store = server_foundation::operations::SqliteOperationStore::new(pool.clone());
    let mut cursor = String::new();
    loop {
        let ids:Vec<String>=sqlx::query_scalar("SELECT operation_id FROM _common_operations WHERE operation_id>? ORDER BY operation_id LIMIT 128").bind(&cursor).fetch_all(pool).await?;
        if ids.is_empty() {
            break;
        }
        for id in &ids {
            let stored = store
                .get(id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("operation disappeared"))?;
            crate::operations::decode_task(secrets, &stored)?;
        }
        cursor = ids.last().expect("non-empty batch").clone();
    }
    Ok(())
}

#[cfg(test)]
mod authorization_code_tests {
    use super::*;

    #[test]
    fn generated_authorization_codes_have_the_shared_format() {
        for _ in 0..64 {
            let value = random_authorization_code();
            assert_eq!(value.len(), AUTHORIZATION_CODE_LENGTH);
            assert!(is_valid_authorization_code(&value));
            validate_authorization_code(&value).unwrap();
        }
    }
}
