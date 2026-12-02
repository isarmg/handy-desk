use std::{
    collections::BTreeMap,
    env, fs,
    net::SocketAddr,
    path::{Path, PathBuf},
};

#[cfg(test)]
use anyhow::Context;
#[cfg(test)]
use base64::{Engine as _, engine::general_purpose::STANDARD};
#[cfg(test)]
use server_foundation::config::Override;
use server_foundation::config::{ConfigSource, EnvMapping, EnvValueKind};

use crate::crypto::SecretBox;

#[derive(Clone)]
pub struct ServeConfig {
    pub root: PathBuf,
    pub bind: SocketAddr,
    pub database_url: String,
    pub production: bool,
    pub compact_policy: bool,
    pub log_level: String,
    pub static_dir: Option<PathBuf>,
    pub data_dir: PathBuf,
    pub sources: BTreeMap<String, ConfigSource>,
}

impl ServeConfig {
    pub fn from_root_sources(root: &Path, config: &Path) -> anyhow::Result<Self> {
        anyhow::ensure!(
            root.is_absolute()
                && root != Path::new("/")
                && root.components().all(|part| matches!(
                    part,
                    std::path::Component::RootDir | std::path::Component::Normal(_)
                )),
            "root must be a normalized absolute directory"
        );
        let defaults = Settings {
            data_dir: root.join("state"),
            ..Settings::default()
        };

        let config = normalize_config_path(config)?;
        let file = server_foundation::config::read_managed_file(
            &config,
            cfg!(debug_assertions) && crate::release_contract::SOURCE_REVISION == "unbound",
        )?;
        let environment =
            server_foundation::config::read_environment(ENVIRONMENT, |name| env::var(name).ok())?;
        let loaded = server_foundation::config::resolve_validated(
            &defaults,
            Some(&file),
            &environment,
            &[],
            |settings, source| {
                crate::config_definition::validate(
                    settings,
                    root,
                    crate::release_contract::SOURCE_REVISION != "unbound",
                    source,
                )
            },
        )?;
        let settings = loaded.value;
        let data_dir = settings.data_dir;
        let database_url = format!(
            "sqlite://{}",
            data_dir
                .join(crate::database_definition::DATABASE_FILE)
                .display()
        );
        let bind = settings.bind;
        let production = !settings.development;
        let static_dir = settings.development_web_dir.map(PathBuf::from);
        anyhow::ensure!(
            static_dir.is_none()
                || (!production && crate::release_contract::SOURCE_REVISION == "unbound"),
            "directory Web assets require an unbound development build"
        );

        Ok(Self {
            root: root.to_path_buf(),
            bind,
            database_url,
            production,
            compact_policy: settings.compact_policy,
            log_level: settings.log_level,
            static_dir,
            data_dir,
            sources: loaded.sources,
        })
    }
}

use crate::config_definition::Settings;
#[cfg(test)]
use crate::config_definition::validate_intrinsic;

const ENVIRONMENT: &[EnvMapping<'static>] = &[
    EnvMapping {
        variable: "HANDY_DESK_SERVER_DATA_DIR",
        path: "/data_dir",
        kind: EnvValueKind::String,
    },
    EnvMapping {
        variable: "HANDY_DESK_SERVER_BIND",
        path: "/bind",
        kind: EnvValueKind::String,
    },
    EnvMapping {
        variable: "HANDY_DESK_SERVER_DEVELOPMENT",
        path: "/development",
        kind: EnvValueKind::Boolean,
    },
    EnvMapping {
        variable: "HANDY_DESK_SERVER_LOG_LEVEL",
        path: "/log_level",
        kind: EnvValueKind::String,
    },
    EnvMapping {
        variable: "HANDY_DESK_SERVER_DEV_WEB_DIR",
        path: "/development_web_dir",
        kind: EnvValueKind::String,
    },
];

fn development_static_dir(
    value: Option<&str>,
    development: bool,
) -> anyhow::Result<Option<PathBuf>> {
    let Some(value) = value else { return Ok(None) };
    anyhow::ensure!(
        development && crate::release_contract::SOURCE_REVISION == "unbound",
        "directory Web assets are allowed only in an unbound development build"
    );
    Ok(Some(validate_static_dir(value, false)?))
}

fn validate_static_dir(value: &str, production: bool) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        !production,
        "production Web assets are embedded in the binary"
    );
    let root = Path::new(value);
    anyhow::ensure!(
        root.is_absolute(),
        "development Web directory must be absolute"
    );
    server_foundation::web_assets::DirectoryAssets::new(root)?;
    anyhow::ensure!(
        root.join("index.html").is_file() && root.join("assets").is_dir(),
        "development Web directory must contain index.html and assets"
    );
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        anyhow::ensure!(
            matches!(name.to_str(), Some("assets" | "index.html"))
                || name == "fonts" && entry.file_type()?.is_dir(),
            "development Web directory must contain only the declared browser entry and assets"
        );
    }
    Ok(fs::canonicalize(root)?)
}

#[cfg(test)]
fn decode_key(value: &str) -> anyhow::Result<[u8; 32]> {
    let decoded = STANDARD
        .decode(value.trim())
        .context("credential key must be base64")?;
    decoded
        .try_into()
        .map_err(|_| anyhow::anyhow!("credential key must decode to exactly 32 bytes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_accepts_configured_backend_addresses_and_preserves_the_default() {
        assert_eq!(
            Settings::default().bind,
            "127.0.0.1:18104".parse::<SocketAddr>().unwrap()
        );
        for bind in ["10.20.0.12:18104", "0.0.0.0:18104", "[::]:18104"] {
            let file = serde_json::to_vec(&serde_json::json!({"bind": bind})).unwrap();
            let loaded = server_foundation::config::resolve_validated(
                &Settings::default(),
                Some(&file),
                &[],
                &[],
                validate_intrinsic,
            )
            .unwrap();
            assert_eq!(loaded.value.bind, bind.parse::<SocketAddr>().unwrap());
        }
    }

    #[test]
    fn development_accepts_explicit_bind_addresses() {
        assert!(Settings::default().bind.ip().is_loopback());
        for bind in [
            "127.0.0.1:18104",
            "[::1]:18104",
            "0.0.0.0:18104",
            "[::]:18104",
        ] {
            let file = serde_json::to_vec(&serde_json::json!({
                "bind": bind,
                "development": true
            }))
            .unwrap();
            let loaded = server_foundation::config::resolve_validated(
                &Settings::default(),
                Some(&file),
                &[],
                &[],
                validate_intrinsic,
            )
            .unwrap();
            assert!(loaded.value.development);
            assert_eq!(loaded.value.bind, bind.parse::<SocketAddr>().unwrap());
        }
    }

    #[test]
    fn embedded_assets_need_no_external_directory_and_production_rejects_overrides() {
        assert!(development_static_dir(None, false).unwrap().is_none());
        assert!(development_static_dir(Some("/not-needed"), false).is_err());
    }

    #[test]
    fn credential_key_decoding_requires_exactly_32_bytes() {
        assert!(decode_key(&STANDARD.encode([7_u8; 32])).is_ok());
        assert!(decode_key(&STANDARD.encode([7_u8; 31])).is_err());
    }

    #[test]
    fn static_directory_is_absolute_complete_and_contains_no_link_aliases() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("index.html"), "current").unwrap();
        fs::create_dir(directory.path().join("assets")).unwrap();
        fs::write(directory.path().join("assets/app.js"), "current").unwrap();
        fs::create_dir(directory.path().join("fonts")).unwrap();

        assert_eq!(
            validate_static_dir(directory.path().to_str().unwrap(), false).unwrap(),
            directory.path().canonicalize().unwrap()
        );
        assert!(validate_static_dir(directory.path().to_str().unwrap(), true).is_err());
        assert!(validate_static_dir("web/dist", false).is_err());

        fs::remove_file(directory.path().join("index.html")).unwrap();
        assert!(validate_static_dir(directory.path().to_str().unwrap(), false).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn static_directory_rejects_symbolic_and_hard_linked_assets() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let index = directory.path().join("index.html");
        fs::write(&index, "current").unwrap();
        fs::create_dir(directory.path().join("assets")).unwrap();
        fs::write(directory.path().join("assets/app.js"), "current").unwrap();
        let alias = directory.path().join("alias.html");
        fs::hard_link(&index, &alias).unwrap();
        assert!(validate_static_dir(directory.path().to_str().unwrap(), false).is_err());

        fs::remove_file(&alias).unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        symlink(outside.path(), directory.path().join("linked.js")).unwrap();
        assert!(validate_static_dir(directory.path().to_str().unwrap(), false).is_err());
    }
}

#[cfg(test)]
mod precedence_contract_tests {
    use super::*;
    #[test]
    fn a_higher_priority_override_cannot_hide_an_invalid_file_value() {
        let file =
            serde_json::to_vec(&serde_json::json!({"log_level":"private-invalid-secret"})).unwrap();
        let error = server_foundation::config::resolve_validated(
            &Settings::default(),
            Some(&file),
            &[Override::new("/bind", serde_json::json!("127.0.0.1:18104"))],
            &[],
            validate_intrinsic,
        )
        .err()
        .expect("invalid lower layer must fail");
        assert_eq!(error.path, "/log_level");
        assert_eq!(error.source, ConfigSource::File);
        assert!(
            !serde_json::to_string(&error.envelope())
                .unwrap()
                .contains("private-invalid-secret")
        );
    }
}

/// Normalize the required configuration path before private reads and reporting.
pub fn normalize_config_path(path: &Path) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        !path
            .components()
            .any(|part| part == std::path::Component::ParentDir),
        "config path cannot contain parent traversal"
    );
    Ok(std::path::absolute(path)?)
}

#[cfg(test)]
mod deployment_defaults_tests {
    use super::*;
    #[test]
    fn production_is_default_and_old_configuration_names_are_rejected() {
        assert!(!Settings::default().development);
        assert_eq!(
            Settings::default().data_dir,
            PathBuf::from("/opt/isarmg/handy-desk-server/state")
        );
        let mut json = serde_json::to_value(Settings::default()).unwrap();
        json["production"] = serde_json::json!(true);
        assert!(serde_json::from_value::<Settings>(json).is_err());
    }
    #[test]
    fn compact_policy_requires_an_explicit_boolean_in_configuration() {
        let defaults = Settings::default();
        for (file, expected) in [
            (br#"{}"#.as_slice(), Ok(false)),
            (br#"{"compact_policy":false}"#.as_slice(), Ok(false)),
            (br#"{"compact_policy":true}"#.as_slice(), Ok(true)),
            (
                br#"{"compact_policy":"true"}"#.as_slice(),
                Err(ConfigSource::File),
            ),
            (
                br#"{"compact_policy":null}"#.as_slice(),
                Err(ConfigSource::File),
            ),
        ] {
            let actual = server_foundation::config::resolve_validated(
                &defaults,
                Some(file),
                &[],
                &[],
                validate_intrinsic,
            )
            .map(|loaded| loaded.value.compact_policy)
            .map_err(|error| error.source);
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn environment_mappings_are_product_specific_and_have_no_bootstrap_secrets() {
        assert!(
            ENVIRONMENT
                .iter()
                .all(|mapping| mapping.variable.starts_with("HANDY_DESK_SERVER_"))
        );
        assert!(
            !ENVIRONMENT
                .iter()
                .any(|mapping| mapping.variable.contains("BOOTSTRAP")
                    || mapping.variable.contains("PRODUCTION"))
        );
    }
    #[test]
    fn explicit_missing_config_is_not_silently_dropped() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("missing.json");
        assert!(ServeConfig::from_root_sources(directory.path(), &path).is_err());
    }
}

use crate::secret_definition::SecretsDocument;
impl SecretsDocument {
    fn secret_box(self) -> anyhow::Result<SecretBox> {
        let key = self.key()?;
        SecretBox::new(self.credential_key_id, key)
    }
}
impl ServeConfig {
    #[cfg(test)]
    pub fn initialize_secrets(&self) -> anyhow::Result<SecretBox> {
        let document = SecretsDocument {
            version: crate::secret_definition::VERSION,
            credential_key_id: crate::secret_definition::KEY_ID.into(),
            credential_key: STANDARD.encode(server_foundation::server_secrets::generate_key()?),
        };
        server_foundation::server_secrets::initialize(&self.data_dir, &document)?;
        document.secret_box()
    }
    pub fn load_secrets(&self) -> anyhow::Result<SecretBox> {
        server_foundation::server_secrets::load::<SecretsDocument>(&self.data_dir)?.secret_box()
    }
    pub fn validate_runtime_assets(&self) -> anyhow::Result<()> {
        development_static_dir(
            self.static_dir.as_ref().and_then(|p| p.to_str()),
            !self.production,
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod secrets_contract_tests {
    use super::*;
    #[test]
    fn private_document_requires_current_identity_and_canonical_key() {
        for (version, id, key) in [
            (2, "primary", STANDARD.encode([7; 32])),
            (1, "other", STANDARD.encode([7; 32])),
            (1, "primary", STANDARD.encode([7; 31])),
            (1, "primary", format!(" {}", STANDARD.encode([7; 32]))),
        ] {
            assert!(
                SecretsDocument {
                    version,
                    credential_key_id: id.into(),
                    credential_key: key
                }
                .secret_box()
                .is_err()
            );
        }
        assert!(
            SecretsDocument {
                version: crate::secret_definition::VERSION,
                credential_key_id: crate::secret_definition::KEY_ID.into(),
                credential_key: STANDARD.encode([7; 32])
            }
            .secret_box()
            .is_ok()
        );
    }
    #[test]
    fn configuration_rejects_state_secrets_and_database_path_inputs() {
        for field in [
            "credential_key",
            "credential_key_id",
            "database_url",
            "bootstrap_admin_password",
        ] {
            let mut value = serde_json::to_value(Settings::default()).unwrap();
            value[field] = serde_json::json!("not-a-setting");
            assert!(serde_json::from_value::<Settings>(value).is_err());
        }
    }
}
