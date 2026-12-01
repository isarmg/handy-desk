use super::{
    Device, audit, manager_id, now_micros, policy_consumers, random_authorization_code,
    random_token, retire_operations_for_invalidation, token_hash,
};
use crate::{AppError, AppResult, crypto::SecretBox, model::DeviceView};
use chrono::{DateTime, Utc};
use device_management_protocol::{Binding, InstanceRole, MAX_ACCESS_PEERS};
use serde::Serialize;
use sqlx::{Sqlite, SqlitePool, Transaction};
use std::collections::BTreeSet;
use uuid::Uuid;

const MAX_ACCOUNTS: i64 = 4096;
const MAX_DEVICES: i64 = 4096;
const SESSION_DURATION_MICROS: i64 = 12 * 60 * 60 * 1_000_000;
const MAX_SESSIONS_PER_ACCOUNT: i64 = 16;

macro_rules! account_access_sql {
    ($body:literal) => {
        concat!(
            "WITH account_controlled_devices AS NOT MATERIALIZED ( \
                 SELECT a.account_id,a.device_id FROM account_devices a JOIN devices d USING(device_id) \
                 WHERE d.role='controlled' AND d.revoked_at_micros IS NULL AND d.installation_id IS NOT NULL \
                 UNION ALL SELECT g.recipient_id,g.device_id FROM account_device_grants g JOIN devices d USING(device_id) \
                 WHERE d.role='controlled' AND d.revoked_at_micros IS NULL AND d.installation_id IS NOT NULL \
             ), account_device_access AS NOT MATERIALIZED ( \
                 SELECT c.device_id AS controller_id,h.device_id AS controlled_id \
                 FROM account_devices c JOIN devices d USING(device_id) \
                 JOIN account_controlled_devices h ON h.account_id=c.account_id \
                 WHERE d.role='controller' AND d.revoked_at_micros IS NULL AND d.installation_id IS NOT NULL \
             ) ",
            $body
        )
    };
}
pub(crate) use account_access_sql;

#[derive(sqlx::FromRow)]
pub(crate) struct PasswordRecord {
    pub account_id: String,
    pub password_hash: String,
}

#[derive(sqlx::FromRow, Serialize)]
pub(crate) struct Account {
    #[serde(skip)]
    pub account_id: String,
    pub username: String,
}

#[derive(Serialize)]
pub(crate) struct User {
    pub account_id: Uuid,
    pub username: String,
    pub created_at: DateTime<Utc>,
}

fn created_at(micros: i64) -> AppResult<DateTime<Utc>> {
    DateTime::from_timestamp_micros(micros)
        .ok_or_else(|| anyhow::anyhow!("invalid account creation timestamp").into())
}

pub(crate) async fn list_users(pool: &SqlitePool) -> AppResult<Vec<User>> {
    sqlx::query_as::<_, (String, String, i64)>(
        "SELECT account_id,username,created_at_micros FROM accounts ORDER BY username",
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|(account_id, username, micros)| {
        Ok(User {
            account_id: Uuid::parse_str(&account_id).map_err(anyhow::Error::from)?,
            username,
            created_at: created_at(micros)?,
        })
    })
    .collect()
}

pub(crate) async fn password_record(
    pool: &SqlitePool,
    username: &str,
) -> AppResult<Option<PasswordRecord>> {
    Ok(
        sqlx::query_as("SELECT account_id,password_hash FROM accounts WHERE username=?")
            .bind(username)
            .fetch_optional(pool)
            .await?,
    )
}

pub(crate) async fn register(
    pool: &SqlitePool,
    username: String,
    encoded: &str,
    administrator: Option<&str>,
) -> AppResult<User> {
    let now = now_micros()?;
    let user = User {
        account_id: Uuid::new_v4(),
        username,
        created_at: created_at(now)?,
    };
    let account_id = user.account_id.to_string();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM accounts")
        .fetch_one(&mut *tx)
        .await?;
    if count >= MAX_ACCOUNTS {
        return Err(AppError::Conflict("账号容量已满".into()));
    }
    let created = sqlx::query(
        "INSERT INTO accounts(account_id,username,password_hash,created_at_micros) VALUES(?,?,?,?) \
         ON CONFLICT(username) DO NOTHING",
    )
    .bind(&account_id)
    .bind(&user.username)
    .bind(encoded)
    .bind(now)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if created == 0 {
        return Err(AppError::Conflict("账号名已存在".into()));
    }
    let actor = administrator.unwrap_or(&user.username);
    audit(&mut tx, "account.register", &account_id, actor, None).await?;
    tx.commit().await?;
    Ok(user)
}

pub(crate) async fn delete_user(
    pool: &SqlitePool,
    account_id: Uuid,
    actor: &str,
) -> AppResult<BTreeSet<String>> {
    let account_id = account_id.to_string();
    let now = now_micros()?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let devices: Vec<String> =
        sqlx::query_scalar("SELECT device_id FROM account_devices WHERE account_id=?")
            .bind(&account_id)
            .fetch_all(&mut *tx)
            .await?;
    let mut affected = BTreeSet::new();
    for id in devices {
        affected.extend(policy_consumers(&mut tx, &id, true).await?);
        retire_operations_for_invalidation(&mut tx, &id, now, "device_revoked").await?;
    }
    sqlx::query(
        "DELETE FROM devices WHERE device_id IN (SELECT device_id FROM account_devices WHERE account_id=?)",
    )
    .bind(&account_id)
    .execute(&mut *tx)
    .await?;
    let deleted = sqlx::query("DELETE FROM accounts WHERE account_id=?")
        .bind(&account_id)
        .execute(&mut *tx)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err(AppError::NotFound("账号不存在".into()));
    }
    audit(&mut tx, "account.delete", &account_id, actor, None).await?;
    tx.commit().await?;
    Ok(affected)
}

pub(crate) async fn start_session(pool: &SqlitePool, account_id: &str) -> AppResult<String> {
    let token = random_token();
    let now = now_micros()?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query("DELETE FROM account_sessions WHERE expires_at_micros<=?")
        .bind(now)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "DELETE FROM account_sessions WHERE token_hash IN (SELECT token_hash FROM account_sessions \
         WHERE account_id=? ORDER BY created_at_micros DESC,token_hash LIMIT -1 OFFSET ?)",
    )
    .bind(account_id)
    .bind(MAX_SESSIONS_PER_ACCOUNT - 1)
    .execute(&mut *tx)
    .await?;
    let created = sqlx::query(
        "INSERT INTO account_sessions(token_hash,account_id,created_at_micros,expires_at_micros) \
         SELECT ?,account_id,?,? FROM accounts WHERE account_id=?",
    )
    .bind(token_hash(&token).as_slice())
    .bind(now)
    .bind(now + SESSION_DURATION_MICROS)
    .bind(account_id)
    .execute(&mut *tx)
    .await?;
    if created.rows_affected() == 0 {
        return Err(AppError::Unauthorized);
    }
    tx.commit().await?;
    Ok(token)
}

pub(crate) async fn end_session(pool: &SqlitePool, token: &[u8; 32]) -> AppResult<()> {
    sqlx::query("DELETE FROM account_sessions WHERE token_hash=?")
        .bind(token.as_slice())
        .execute(pool)
        .await?;
    Ok(())
}

pub(crate) async fn session(
    tx: &mut Transaction<'_, Sqlite>,
    token: &[u8; 32],
) -> AppResult<Account> {
    sqlx::query_as(
        "SELECT a.account_id,a.username FROM account_sessions s JOIN accounts a USING(account_id) \
         WHERE s.token_hash=? AND s.expires_at_micros>?",
    )
    .bind(token.as_slice())
    .bind(now_micros()?)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(AppError::Unauthorized)
}

pub(crate) async fn list_devices(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
) -> AppResult<Vec<DeviceView>> {
    let now = now_micros()?;
    sqlx::query_as::<_, Device>(
        "SELECT d.*,1 AS account_managed FROM account_devices a JOIN devices d USING(device_id) WHERE a.account_id=? \
         ORDER BY d.name COLLATE NOCASE,d.name,d.device_id",
    )
    .bind(account_id)
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(|device| device.view(now))
    .collect()
}

pub(crate) struct Enrollment<'a> {
    pub installation_id: Uuid,
    pub name: &'a str,
    pub role: InstanceRole,
    pub credential: &'a str,
}

#[derive(sqlx::FromRow)]
struct PreviousDevice {
    device_id: String,
    role: String,
    name: String,
    credential_hash: Option<Vec<u8>>,
    revoked_at_micros: Option<i64>,
}

#[cfg(test)]
pub(crate) async fn enroll(
    pool: &SqlitePool,
    secrets: &SecretBox,
    account_id: &str,
    value: Enrollment<'_>,
) -> AppResult<Binding> {
    enroll_affected(pool, secrets, account_id, value, false)
        .await
        .map(|(binding, _)| binding)
}

pub(crate) async fn enroll_affected(
    pool: &SqlitePool,
    secrets: &SecretBox,
    account_id: &str,
    value: Enrollment<'_>,
    collect: bool,
) -> AppResult<(Binding, Vec<String>)> {
    let manager_id = manager_id(pool).await?;
    let installation_id = value.installation_id.to_string();
    let credential_hash = token_hash(value.credential);
    let now = now_micros()?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let account_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM accounts WHERE account_id=?)")
            .bind(account_id)
            .fetch_one(&mut *tx)
            .await?;
    if !account_exists {
        return Err(AppError::Unauthorized);
    }
    let previous: Option<PreviousDevice> = sqlx::query_as(
        "SELECT d.device_id,d.role,d.name,d.credential_hash,d.revoked_at_micros FROM account_devices a \
         JOIN devices d USING(device_id) WHERE a.account_id=? AND a.installation_id=?",
    )
    .bind(account_id)
    .bind(&installation_id)
    .fetch_optional(&mut *tx)
    .await?;
    let occupied: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM devices d WHERE d.installation_id=? \
         AND NOT EXISTS(SELECT 1 FROM account_devices a \
         WHERE a.device_id=d.device_id AND a.account_id=?))",
    )
    .bind(&installation_id)
    .bind(account_id)
    .fetch_one(&mut *tx)
    .await?;
    if occupied {
        return Err(AppError::Conflict("此安装已绑定其他账号".into()));
    }

    let mut affected = Vec::new();
    let device_id = if let Some(previous) = previous {
        if previous.role != value.role.as_str() || previous.revoked_at_micros.is_some() {
            return Err(AppError::Conflict("此安装的角色不匹配或设备已撤销".into()));
        }
        let device_id = Uuid::parse_str(&previous.device_id)
            .map_err(|source| AppError::Internal(source.into()))?;
        if previous.credential_hash.as_deref() != Some(credential_hash.as_slice()) {
            affected = policy_consumers(&mut tx, &previous.device_id, collect).await?;
            sqlx::query(
                "UPDATE devices SET name=?,installation_id=?,credential_hash=?,session_id=NULL, \
                 last_seen_at_micros=NULL,health_at_micros=NULL,capabilities_json=NULL, \
                 diagnostics_json=NULL,addresses_json=NULL,addresses_at_micros=NULL,updated_at_micros=? \
                 WHERE device_id=?",
            )
            .bind(value.name)
            .bind(&installation_id)
            .bind(credential_hash.as_slice())
            .bind(now)
            .bind(&previous.device_id)
            .execute(&mut *tx)
            .await?;
            retire_operations_for_invalidation(&mut tx, &previous.device_id, now, "device_unbound")
                .await?;
            check_peer_capacity(&mut tx, &previous.device_id, value.role).await?;
            audit(
                &mut tx,
                "account.device.enroll",
                &previous.device_id,
                account_id,
                None,
            )
            .await?;
        } else if previous.name != value.name {
            sqlx::query("UPDATE devices SET name=?,updated_at_micros=? WHERE device_id=?")
                .bind(value.name)
                .bind(now)
                .bind(&previous.device_id)
                .execute(&mut *tx)
                .await?;
            audit(
                &mut tx,
                "device.rename",
                &previous.device_id,
                account_id,
                None,
            )
            .await?;
        }
        device_id
    } else {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM devices")
            .fetch_one(&mut *tx)
            .await?;
        if count >= MAX_DEVICES {
            return Err(AppError::Conflict("设备容量已满".into()));
        }
        let device_id = Uuid::new_v4();
        let id = device_id.to_string();
        let code = secrets.encrypt_client_authorization(&id, &random_authorization_code())?;
        sqlx::query(
            "INSERT INTO devices(device_id,name,role,installation_id,credential_hash,authorization_code_enc,created_at_micros,updated_at_micros) \
             VALUES(?,?,?,?,?,?,?,?)",
        )
        .bind(&id)
        .bind(value.name)
        .bind(value.role.as_str())
        .bind(&installation_id)
        .bind(credential_hash.as_slice())
        .bind(code)
        .bind(now)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO account_devices(device_id,account_id,installation_id) VALUES(?,?,?)",
        )
        .bind(&id)
        .bind(account_id)
        .bind(&installation_id)
        .execute(&mut *tx)
        .await?;
        check_peer_capacity(&mut tx, &id, value.role).await?;
        audit(&mut tx, "account.device.enroll", &id, account_id, None).await?;
        device_id
    };
    tx.commit().await?;
    Ok((
        Binding {
            manager_id,
            device_id,
            installation_id: value.installation_id,
        },
        affected,
    ))
}

async fn check_peer_capacity(
    tx: &mut Transaction<'_, Sqlite>,
    device_id: &str,
    role: InstanceRole,
) -> AppResult<()> {
    let sql = match role {
        InstanceRole::Controller => account_access_sql!(
            "SELECT EXISTS(SELECT 1 FROM account_device_access WHERE controller_id=?1 GROUP BY controller_id HAVING COUNT(*)>?2 \
             UNION ALL SELECT 1 FROM account_device_access WHERE controlled_id IN \
             (SELECT controlled_id FROM account_device_access WHERE controller_id=?1) GROUP BY controlled_id HAVING COUNT(*)>?2)"
        ),
        // A controller inherits its account's bound hosts, including at first sign-in.
        InstanceRole::Controlled => account_access_sql!(
            "SELECT EXISTS(SELECT 1 FROM account_device_access WHERE controlled_id=?1 GROUP BY controlled_id HAVING COUNT(*)>?2 \
             UNION ALL SELECT 1 FROM account_controlled_devices WHERE account_id IN \
             (SELECT account_id FROM account_controlled_devices WHERE device_id=?1) GROUP BY account_id HAVING COUNT(*)>?2)"
        ),
    };
    let over_capacity: bool = sqlx::query_scalar(sql)
        .bind(device_id)
        .bind(MAX_ACCESS_PEERS as i64)
        .fetch_one(&mut **tx)
        .await?;
    if over_capacity {
        return Err(AppError::Conflict(format!(
            "设备允许的对端数量最多为 {MAX_ACCESS_PEERS}"
        )));
    }
    Ok(())
}

#[derive(Serialize)]
pub(crate) struct Grant {
    username: String,
    device_ids: Vec<String>,
}

pub(crate) async fn list_grants(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
) -> AppResult<Vec<Grant>> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT recipient.username,g.device_id FROM account_device_grants g \
         JOIN account_devices owner ON owner.device_id=g.device_id \
         JOIN accounts recipient ON recipient.account_id=g.recipient_id WHERE owner.account_id=? \
         ORDER BY recipient.username,g.device_id",
    )
    .bind(account_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut grants: Vec<Grant> = Vec::new();
    for (username, device_id) in rows {
        match grants.last_mut() {
            Some(grant) if grant.username == username => grant.device_ids.push(device_id),
            _ => grants.push(Grant {
                username,
                device_ids: vec![device_id],
            }),
        }
    }
    Ok(grants)
}

pub(crate) async fn replace_grants(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
    recipient: &str,
    device_ids: Vec<Uuid>,
    collect: bool,
) -> AppResult<BTreeSet<String>> {
    let recipient_id = grant_recipient(tx, account_id, recipient).await?;
    let mut affected: BTreeSet<String> = if collect {
        sqlx::query_scalar::<_, String>(
            "DELETE FROM account_device_grants WHERE recipient_id=? AND device_id IN \
             (SELECT device_id FROM account_devices WHERE account_id=?) RETURNING device_id",
        )
        .bind(&recipient_id)
        .bind(account_id)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .collect()
    } else {
        sqlx::query(
            "DELETE FROM account_device_grants WHERE recipient_id=? AND device_id IN \
             (SELECT device_id FROM account_devices WHERE account_id=?)",
        )
        .bind(&recipient_id)
        .bind(account_id)
        .execute(&mut **tx)
        .await?;
        BTreeSet::new()
    };
    for device_id in device_ids {
        let device_id = device_id.to_string();
        let changed = sqlx::query(
            "INSERT INTO account_device_grants(device_id,recipient_id) \
             SELECT a.device_id,? FROM account_devices a JOIN devices d USING(device_id) \
             WHERE a.device_id=? AND a.account_id=? AND d.role='controlled' AND d.revoked_at_micros IS NULL",
        )
        .bind(&recipient_id)
        .bind(&device_id)
        .bind(account_id)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        if changed != 1 {
            return Err(AppError::BadRequest(
                "只能共享当前账号下未撤销的被控设备".into(),
            ));
        }
        check_grant_capacity(tx, &device_id).await?;
        if collect && !affected.remove(&device_id) {
            affected.insert(device_id);
        }
    }
    if !affected.is_empty() {
        affected.extend(account_controllers(tx, &recipient_id).await?);
    }
    audit(
        tx,
        "account.grants.replace",
        &recipient_id,
        account_id,
        None,
    )
    .await?;
    Ok(affected)
}

async fn grant_recipient(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &str,
    username: &str,
) -> AppResult<String> {
    let recipient: String = sqlx::query_scalar("SELECT account_id FROM accounts WHERE username=?")
        .bind(username)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| AppError::NotFound("账号不存在".into()))?;
    if owner == recipient {
        return Err(AppError::BadRequest("同一账号的设备已允许互访".into()));
    }
    Ok(recipient)
}

async fn check_grant_capacity(tx: &mut Transaction<'_, Sqlite>, host: &str) -> AppResult<()> {
    let recipients: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM account_device_grants WHERE device_id=?")
            .bind(host)
            .fetch_one(&mut **tx)
            .await?;
    if recipients > MAX_ACCESS_PEERS as i64 {
        return Err(AppError::Conflict(format!(
            "每个设备最多可共享给 {MAX_ACCESS_PEERS} 个账号"
        )));
    }
    check_peer_capacity(tx, host, InstanceRole::Controlled).await
}

async fn account_controllers(
    tx: &mut Transaction<'_, Sqlite>,
    account: &str,
) -> AppResult<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT d.device_id FROM account_devices a JOIN devices d USING(device_id) \
         WHERE a.account_id=? AND d.role='controller' \
         AND d.installation_id IS NOT NULL AND d.revoked_at_micros IS NULL",
    )
    .bind(account)
    .fetch_all(&mut **tx)
    .await?)
}

async fn sharing_host(
    tx: &mut Transaction<'_, Sqlite>,
    credential: &[u8; 32],
) -> AppResult<(String, String)> {
    let (device, role, owner): (String, String, Option<String>) = sqlx::query_as(
        "SELECT d.device_id,d.role,a.account_id FROM devices d \
         LEFT JOIN account_devices a ON a.device_id=d.device_id AND a.installation_id=d.installation_id \
         WHERE d.credential_hash=? AND d.revoked_at_micros IS NULL AND d.installation_id IS NOT NULL",
    )
    .bind(credential.as_slice())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(AppError::DeviceCredentialRejected)?;
    let owner = owner
        .filter(|_| role == "controlled")
        .ok_or_else(|| AppError::Forbidden("只能管理本账号的被控设备共享".into()))?;
    Ok((device, owner))
}

pub(crate) async fn host_grants(
    pool: &SqlitePool,
    credential: &[u8; 32],
) -> AppResult<Vec<String>> {
    let mut tx = pool.begin().await?;
    let (host, _) = sharing_host(&mut tx, credential).await?;
    let users = sqlx::query_scalar(
        "SELECT a.username FROM account_device_grants g \
         JOIN accounts a ON a.account_id=g.recipient_id WHERE g.device_id=? ORDER BY a.username",
    )
    .bind(&host)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(users)
}

pub(crate) async fn set_host_grant(
    pool: &SqlitePool,
    credential: &[u8; 32],
    username: &str,
    allowed: bool,
) -> AppResult<Vec<String>> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let (host, owner) = sharing_host(&mut tx, credential).await?;
    let recipient = grant_recipient(&mut tx, &owner, username).await?;
    let sql = if allowed {
        "INSERT INTO account_device_grants(device_id,recipient_id) VALUES(?,?) \
         ON CONFLICT(device_id,recipient_id) DO NOTHING"
    } else {
        "DELETE FROM account_device_grants WHERE device_id=? AND recipient_id=?"
    };
    let changed = sqlx::query(sql)
        .bind(&host)
        .bind(&recipient)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if changed == 0 {
        tx.commit().await?;
        return Ok(Vec::new());
    }
    if allowed {
        check_grant_capacity(&mut tx, &host).await?;
    }
    let mut affected = account_controllers(&mut tx, &recipient).await?;
    let action = if allowed {
        "account.device.share"
    } else {
        "account.device.unshare"
    };
    audit(&mut tx, action, &host, &owner, Some(&recipient)).await?;
    tx.commit().await?;
    affected.push(host);
    Ok(affected)
}
