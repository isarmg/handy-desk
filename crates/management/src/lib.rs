//! Embedded RustDesk management client. The host owns Tokio, credentials, storage and shutdown.
pub mod engine;
pub mod host;
pub mod transport;
pub use device_management_protocol as protocol;
