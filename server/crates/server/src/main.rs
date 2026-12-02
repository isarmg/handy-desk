use clap::Parser;
use management_server::{
    ServeConfig, db,
    http::{WorkerState, router},
    runtime_lock::ApplicationLock,
};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "handy-desk-server",
    version,
    about = "Handy Desk device management service"
)]
struct Cli {
    #[arg(long)]
    root: PathBuf,
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    let config_path = cli.root.join("config/config.json");
    let result = match ServeConfig::from_root_sources(&cli.root, &config_path) {
        Ok(config) => serve_with_config(config).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("handy-desk-server could not start: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn serve_with_config(config: ServeConfig) -> anyhow::Result<()> {
    initialize_logging(&config.log_level)?;
    let signals = server_foundation::server_runtime::ProcessSignals::install()?;
    let listeners = server_foundation::server_runtime::BoundListeners::bind([config.bind])?;
    let transport = server_foundation::server_runtime::HttpServer::new(listeners, signals);
    // Hold instance ownership and the verified database location throughout
    // runtime. Administrative tools control their own operation lifecycle.
    management_server::runtime_validation::validate_runtime_inputs(&config)?;
    let directory = server_foundation::state_file::PrivateStateDirectory::open(&config.data_dir)?;
    let _common_lock = directory.try_instance_lock()?;
    let application_lock = ApplicationLock::acquire(&config.database_url)?;
    let secrets = management_server::runtime_validation::validate_state(&config).await?;
    enable_runtime_logging(&config.root)?;
    tracing::info!(event = "common.config.loaded");
    let pool = management_server::database_schema::open_validated_location(
        &application_lock.database_url(),
    )
    .await?;
    let state = WorkerState::new(pool, secrets, config.production, config.static_dir)?;
    let state = if config.compact_policy {
        state.with_compact_policy()
    } else {
        state
    };
    let recovered = state.operation_manager().recover_startup().await?;
    if let Err(error) = state.operation_manager().deliver_outbox().await {
        tracing::warn!(%error, "initial audit outbox delivery failed; background retry will continue");
    }
    let health_pool = state.pool.clone();
    let operation_manager = state.operation_manager().clone();
    let audit_pool = state.pool.clone();
    let operations_pool = state.pool.clone();
    let runtime = server_foundation::server_runtime::ServerRuntime::builder(
        server_foundation::server_runtime::ProductDescriptor {
            id: "handy-desk-server".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            common_revision: env!("HANDY_DESK_SERVER_SOURCE_REVISION").to_owned(),
            profile: "server-control-plane".to_owned(),
            capabilities: vec![
                "embedded-web".into(),
                "admin-persistent".to_owned(),
                "server-runtime".to_owned(),
                "server-health".to_owned(),
                "durable-operations".to_owned(),
                "secret-envelope".to_owned(),
            ],
        },
    )
    .with_schema_identity(management_server::database_schema::current_schema_identity())
    .register_metric(
        server_foundation::server_runtime::DiagnosticMetric::AuditBacklog,
        move || {
            let store =
                server_foundation::operations::SqliteOperationStore::new(audit_pool.clone());
            async move { store.pending_audit_count().await.ok() }
        },
    )
    .register_metric(
        server_foundation::server_runtime::DiagnosticMetric::OperationBacklog,
        move || {
            let store =
                server_foundation::operations::SqliteOperationStore::new(operations_pool.clone());
            async move { store.active_operation_count().await.ok() }
        },
    )
    .register_health_check(
        "database",
        server_foundation::server_runtime::health_check(move || {
            let pool = health_pool.clone();
            async move { db::ready(&pool).await }
        }),
    )
    .register_background_task(
        "durable-operations",
        server_foundation::server_runtime::TaskCriticality::Critical,
        move |shutdown| operation_manager.run_until(shutdown),
    )
    .register_background_task(
        "shutdown-log",
        server_foundation::server_runtime::TaskCriticality::Degrading,
        |mut shutdown| async move {
            if !*shutdown.borrow() {
                let _ = shutdown.changed().await;
            }
            tracing::info!(event = "common.runtime.shutdown_started");
            Ok(())
        },
    )
    .build()
    .await?;
    let runtime_handle = runtime.handle();
    tracing::info!(event = "common.runtime.started");
    tracing::info!(
        bind = %config.bind,
        schema = db::SCHEMA,
        recovered_running_operations = recovered,
        "handy-desk-server ready"
    );
    runtime
        .serve(
            transport,
            router(state, runtime_handle)?.layer(axum::middleware::from_fn_with_state(
                "handy-desk-server".to_owned(),
                server_foundation::server_cli::service_identity_middleware,
            )),
        )
        .await?;
    tracing::info!(event = "common.runtime.stopped");
    Ok(())
}

fn initialize_logging(log_level: &str) -> anyhow::Result<()> {
    use tracing_subscriber::{layer::SubscriberExt as _, util::SubscriberInitExt as _};
    let layer = server_foundation::log::StructuredLogLayer::new("handy-desk-server")?;
    tracing_subscriber::registry()
        .with(tracing_subscriber::EnvFilter::try_new(log_level)?)
        .with(layer)
        .try_init()?;
    Ok(())
}
fn enable_runtime_logging(root: &std::path::Path) -> anyhow::Result<()> {
    server_foundation::state_file::PrivateStateDirectory::open(root.join("logs"))?;
    let file = server_foundation::log::RotatingLogFile::open(
        root.join("logs"),
        "handy-desk-server",
        server_foundation::log::LogRetention::default(),
    )?;
    server_foundation::log::install_rotating_file(file)?;
    Ok(())
}
