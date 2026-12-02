use super::{
    check_device_capacity, check_peer_capacity, manager_id, now_micros, policy_consumers,
    token_hash,
};
use crate::{
    AppError, AppResult,
    crypto::SecretBox,
    db::{audit, random_authorization_code, random_token},
};
use device_management_protocol::{Binding, HostActivation, InstanceRole};
use sqlx::SqlitePool;
use uuid::Uuid;

const ACTIVATION_LIFETIME_MICROS: i64 = 120_000_000;

pub(crate) async fn issue_host_activation(
    pool: &SqlitePool,
    controller_credential: &[u8; 32],
    host_installation_id: Uuid,
    host_credential: &[u8; 32],
) -> AppResult<HostActivation> {
    let manager_id = manager_id(pool).await?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let (controller, installation): (String, String) = sqlx::query_as(
        "SELECT d.device_id,d.installation_id FROM devices d \
         JOIN account_devices a USING(device_id) WHERE d.credential_hash=? \
         AND d.role='controller' AND d.backend='rustdesk' \
         AND d.revoked_at_micros IS NULL AND d.installation_id IS NOT NULL",
    )
    .bind(controller_credential.as_slice())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::Unauthorized)?;
    if controller_credential == host_credential || installation == host_installation_id.to_string()
    {
        return Err(AppError::BadRequest(
            "被控服务必须使用独立的安装身份和凭据".into(),
        ));
    }
    let binding = binding(manager_id, &controller, &installation)?;
    let ticket = random_token();
    sqlx::query(
        "INSERT INTO desktop_host_activations(controller_id,controller_credential_hash,ticket_hash, \
         host_installation_id,host_credential_hash,expires_at_micros) VALUES(?,?,?,?,?,?) \
         ON CONFLICT(controller_id) DO UPDATE SET \
         controller_credential_hash=excluded.controller_credential_hash,ticket_hash=excluded.ticket_hash,\
         host_installation_id=excluded.host_installation_id,host_credential_hash=excluded.host_credential_hash,\
         expires_at_micros=excluded.expires_at_micros,consumed=0",
    )
    .bind(&controller)
    .bind(controller_credential.as_slice())
    .bind(token_hash(&ticket).as_slice())
    .bind(host_installation_id.to_string())
    .bind(host_credential.as_slice())
    .bind(now_micros()? + ACTIVATION_LIFETIME_MICROS)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(HostActivation { ticket, binding })
}

#[derive(sqlx::FromRow)]
struct Activation {
    controller_id: String,
    controller_installation_id: String,
    name: String,
    account_id: String,
    consumed: bool,
}

#[derive(sqlx::FromRow)]
struct HostScope {
    device_id: String,
    installation_id: Option<String>,
    credential_hash: Option<Vec<u8>>,
}

pub(crate) async fn redeem_host_activation(
    pool: &SqlitePool,
    secrets: &SecretBox,
    ticket: &str,
    host_installation_id: Uuid,
    host_credential: &str,
) -> AppResult<(Binding, Vec<String>)> {
    let manager_id = manager_id(pool).await?;
    let installation = host_installation_id.to_string();
    let credential = token_hash(host_credential);
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let now = now_micros()?;
    let proof = token_hash(ticket);
    let activation: Activation = sqlx::query_as(
        "SELECT a.controller_id,d.installation_id AS controller_installation_id,d.name,ad.account_id,a.consumed \
         FROM desktop_host_activations a JOIN devices d ON d.device_id=a.controller_id \
         JOIN account_devices ad ON ad.device_id=d.device_id \
         WHERE a.ticket_hash=? AND a.host_installation_id=? AND a.host_credential_hash=? \
         AND a.expires_at_micros>? AND d.credential_hash=a.controller_credential_hash \
         AND d.revoked_at_micros IS NULL AND d.installation_id IS NOT NULL",
    )
    .bind(proof.as_slice())
    .bind(&installation)
    .bind(credential.as_slice())
    .bind(now)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::Unauthorized)?;
    let public_binding = binding(
        manager_id,
        &activation.controller_id,
        &activation.controller_installation_id,
    )?;
    let existing: Option<HostScope> = sqlx::query_as(
        "SELECT device_id,installation_id,credential_hash FROM devices WHERE desktop_controller_id=?",
    )
    .bind(&activation.controller_id)
    .fetch_optional(&mut *tx)
    .await?;
    let unchanged = existing.as_ref().is_some_and(|host| {
        host.installation_id.as_deref() == Some(installation.as_str())
            && host.credential_hash.as_deref() == Some(credential.as_slice())
    });
    if activation.consumed {
        return if unchanged {
            Ok((public_binding, Vec::new()))
        } else {
            Err(AppError::Unauthorized)
        };
    }

    let mut affected = Vec::new();
    if !unchanged {
        let occupied: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM devices d WHERE d.desktop_controller_id IS NOT ?1 \
             AND (d.installation_id=?2 OR d.credential_hash=?3) \
             UNION ALL SELECT 1 FROM account_devices a JOIN devices d USING(device_id) \
             WHERE a.account_id=?4 AND a.installation_id=?2 AND d.desktop_controller_id IS NOT ?1)",
        )
        .bind(&activation.controller_id)
        .bind(&installation)
        .bind(credential.as_slice())
        .bind(&activation.account_id)
        .fetch_one(&mut *tx)
        .await?;
        if occupied {
            return Err(AppError::Conflict("此安装身份或凭据已绑定其他设备".into()));
        }
        let host_id = if let Some(host) = existing {
            affected = policy_consumers(&mut tx, &host.device_id, true).await?;
            let changed = sqlx::query(
                "UPDATE devices SET installation_id=?,credential_hash=?,session_id=NULL, \
                 last_seen_at_micros=NULL,health_at_micros=NULL,capabilities_json=NULL, \
                 diagnostics_json=NULL,addresses_json=NULL,addresses_at_micros=NULL,updated_at_micros=? \
                 WHERE device_id=? AND revoked_at_micros IS NULL",
            )
            .bind(&installation)
            .bind(credential.as_slice())
            .bind(now)
            .bind(&host.device_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if changed != 1 {
                return Err(AppError::Unauthorized);
            }
            sqlx::query("UPDATE account_devices SET installation_id=? WHERE device_id=?")
                .bind(&installation)
                .bind(&host.device_id)
                .execute(&mut *tx)
                .await?;
            host.device_id
        } else {
            check_device_capacity(&mut tx).await?;
            let id = Uuid::new_v4().to_string();
            let code = secrets.encrypt_client_authorization(&id, &random_authorization_code())?;
            sqlx::query(
                "INSERT INTO devices(device_id,name,role,desktop_controller_id,installation_id,credential_hash,\
                 authorization_code_enc,created_at_micros,updated_at_micros) VALUES(?,?,'controlled',?,?,?,?,?,?)",
            )
            .bind(&id)
            .bind(&activation.name)
            .bind(&activation.controller_id)
            .bind(&installation)
            .bind(credential.as_slice())
            .bind(code)
            .bind(now)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            sqlx::query("INSERT INTO account_devices VALUES(?,?,?)")
                .bind(&id)
                .bind(&activation.account_id)
                .bind(&installation)
                .execute(&mut *tx)
                .await?;
            id
        };
        check_peer_capacity(&mut tx, &host_id, InstanceRole::Controlled).await?;
        audit(
            &mut tx,
            "account.host.activate",
            &activation.controller_id,
            &activation.account_id,
            None,
        )
        .await?;
    }
    sqlx::query("UPDATE desktop_host_activations SET consumed=1 WHERE controller_id=?")
        .bind(&activation.controller_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((public_binding, affected))
}

fn binding(manager_id: Uuid, device_id: &str, installation_id: &str) -> AppResult<Binding> {
    Ok(Binding {
        manager_id,
        device_id: Uuid::parse_str(device_id).map_err(anyhow::Error::from)?,
        installation_id: Uuid::parse_str(installation_id).map_err(anyhow::Error::from)?,
    })
}
