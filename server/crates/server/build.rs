#[path = "src/config_definition.rs"]
mod config_definition;
#[path = "src/database_definition.rs"]
mod database_definition;
#[path = "src/installation_definition.rs"]
mod installation_definition;
#[path = "src/persistent_crypto_definition.rs"]
mod persistent_crypto_definition;
#[path = "src/secret_definition.rs"]
mod secret_definition;
#[path = "../../scripts/server-target-gate.rs"]
mod target_gate;
use std::{env, fs};

fn verify_local_foundation(lockfile: &str, source_revision: &str) {
    let packages = lockfile
        .split("[[package]]")
        .filter(|package| {
            package
                .lines()
                .any(|line| line.trim() == r#"name = "server-foundation""#)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        packages.len(),
        1,
        "one product-owned foundation is required"
    );
    assert!(
        !packages[0]
            .lines()
            .any(|line| line.trim().starts_with("source =")),
        "the product foundation must resolve from its workspace path"
    );
    if source_revision == "unbound" {
        assert_eq!(
            env::var("PROFILE").as_deref(),
            Ok("debug"),
            "release builds require a source-bound product foundation"
        );
        assert!(
            env::var_os("XSSI_BUILD_METADATA_DIR").is_none(),
            "release metadata requires a source-bound product foundation"
        );
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=XSSI_BUILD_METADATA_DIR");
    target_gate::main();
    let product_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("server crate belongs to the product workspace");
    let web_root = env::var_os("HANDY_DESK_SERVER_WEB_DIST")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| product_root.join("web/dist"));
    server_foundation::web_assets::build::generate(&web_root)
        .expect("generate embedded Web assets");
    println!("cargo:rerun-if-env-changed=HANDY_DESK_SERVER_WEB_DIST");
    let source_revision =
        env::var("HANDY_DESK_SERVER_SOURCE_REVISION").unwrap_or_else(|_| "unbound".to_owned());
    assert!(
        source_revision == "unbound"
            || (source_revision.len() == 40
                && source_revision
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))),
        "HANDY_DESK_SERVER_SOURCE_REVISION must be a full lowercase 40-hex Git commit"
    );
    println!("cargo:rustc-env=HANDY_DESK_SERVER_SOURCE_REVISION={source_revision}");
    let lockfile = fs::read_to_string(product_root.join("Cargo.lock")).expect("read Cargo.lock");
    verify_local_foundation(&lockfile, &source_revision);
    println!("cargo:rerun-if-env-changed=HANDY_DESK_SERVER_SOURCE_REVISION");
    println!(
        "cargo:rerun-if-changed={}",
        product_root.join("Cargo.lock").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        product_root.join("release.json").display()
    );
    emit_installation_metadata();
}

fn emit_installation_metadata() {
    use server_foundation::contracts::{
        StateContract, StateResource, StateResourceKind, StateSchemaIdentity,
    };
    use sha2::{Digest, Sha256};
    let Some(destination) = std::env::var_os("XSSI_BUILD_METADATA_DIR") else {
        return;
    };
    let destination = std::path::PathBuf::from(destination);
    assert!(
        destination.is_absolute() && destination.is_dir(),
        "explicit metadata destination must exist and be absolute"
    );
    let revision = std::env::var("HANDY_DESK_SERVER_SOURCE_REVISION")
        .expect("release metadata requires a source-bound build");
    let hash = database_definition::SCHEMA_SHA256;
    let schema = server_foundation::contracts::SchemaIdentity::new(
        database_definition::APPLICATION,
        database_definition::SCHEMA_APPLICATION_VERSION,
        u64::try_from(database_definition::SCHEMA_REVISION)
            .expect("schema revision is non-negative"),
        hash,
    )
    .expect("schema identity");
    let contract = StateContract {
        contract_version: server_foundation::contracts::STATE_CONTRACT_VERSION,
        application: database_definition::APPLICATION.into(),
        application_version: std::env::var("CARGO_PKG_VERSION").unwrap(),
        source_revision: revision.clone(),
        schema: Some(StateSchemaIdentity {
            revision: u64::try_from(database_definition::SCHEMA_REVISION)
                .expect("schema revision is non-negative"),
            sha256: hash.into(),
        }),
        maintenance_locks: vec![".state-instance.lock".into()],
        resources: vec![
            StateResource {
                name: "state".into(),
                kind: StateResourceKind::DataTree,
                required: true,
            },
            StateResource {
                name: "config".into(),
                kind: StateResourceKind::Configuration,
                required: true,
            },
        ],
        external_requirements: vec![],
        companion_contracts: vec![],
    };
    contract.validate().expect("current state contract");
    let bytes = serde_json::to_vec(&contract).unwrap();
    let digest = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let identity = server_foundation::contracts::ReleaseIdentity {
        product: database_definition::APPLICATION.into(),
        version: std::env::var("CARGO_PKG_VERSION").unwrap(),
        source_revision: revision,
        target: server_foundation::server_target::SERVER_TARGET_TRIPLE.into(),
        state_contract_sha256: digest,
    };
    identity.validate().expect("release identity");
    std::fs::write(
        destination.join("handy-desk-server-identity.json"),
        serde_json::to_vec(&identity).unwrap(),
    )
    .unwrap();
    std::fs::write(
        destination.join("handy-desk-server-schema.json"),
        serde_json::to_vec(&schema).unwrap(),
    )
    .unwrap();
    std::fs::write(
        destination.join("handy-desk-server-state-contract.json"),
        bytes,
    )
    .unwrap();
    let generated = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap())
        .join("handy-desk-server-web-assets.rs.manifest.json");
    std::fs::copy(
        generated,
        destination.join("handy-desk-server-web-assets.json"),
    )
    .expect("copy exact embedded Web manifest");
    installation_definition::emit(
        &destination,
        &identity,
        &schema,
        include_str!("../../schema/generated/current_schema.sql"),
    );
}
