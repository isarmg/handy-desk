//! The browser client and its immutable inventory are compiled into this binary.

include!(concat!(env!("OUT_DIR"), "/handy-desk-server-web-assets.rs"));

pub fn response(
    directory: Option<&server_foundation::web_assets::DirectoryAssets>,
    path: &str,
    method: &axum::http::Method,
    headers: &axum::http::HeaderMap,
) -> axum::response::Response {
    match directory {
        Some(directory) => directory.response(path, method, headers),
        None => server_foundation::web_assets::response(ASSETS, path, method, headers),
    }
    .map(axum::body::Body::from)
}

/// Check the final executable bytes against its compiled inventory.
pub fn verify() -> anyhow::Result<()> {
    server_foundation::web_assets::verify_embedded(ASSETS, MANIFEST, DIGEST)
}
