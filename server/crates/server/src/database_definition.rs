//! One current database identity shared by runtime checks and material emission.

pub const APPLICATION: &str = "handy-desk-server";
pub const DATABASE_FILE: &str = "management.sqlite3";
pub const DATABASE_LOCK_SUFFIX: &str = ".instance.lock";
pub const SCHEMA_APPLICATION_VERSION: &str = "v7";
pub const SCHEMA_REVISION: i64 = 7;
pub const SCHEMA_SHA256: &str = "ec22b536fa0a18502aae8fb38ec3d7346cc65869e9f8de68fe988352f55f5ddf";
