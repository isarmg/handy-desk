//! One current database identity shared by runtime checks and material emission.

pub const DATABASE_FILE: &str = "management.sqlite3";
pub const DATABASE_LOCK_SUFFIX: &str = ".instance.lock";

pub const APPLICATION: &str = "handy-desk-server";
pub const SCHEMA_APPLICATION_VERSION: &str = "v6";
pub const SCHEMA_REVISION: i64 = 6;
pub const SCHEMA_SHA256: &str = "36b2de15119017ad4bed668004349d83a6d14eef8f6f4896c2168b0ff2cde711";
