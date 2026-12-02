//! Launch the pinned Sunshine desktop after Handy Desk authorizes and provisions the peer.

use crate::PinnedLeaf;
use reqwest::{Client, RequestBuilder, StatusCode, header, redirect, retry};
use ring::rand::{SecureRandom, SystemRandom};
use rustls::{
    ClientConfig, crypto::ring as tls_provider, pki_types::CertificateDer, pki_types::PrivateKeyDer,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::CString,
    net::{IpAddr, SocketAddr},
    num::{NonZeroI32, NonZeroU16},
    sync::Arc,
    time::Duration,
};
use zeroize::Zeroizing;

const MAX_RESPONSE_BYTES: usize = 16 * 1024;
const H264_CODEC_MODE: i32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Sunshine requires an authorized unicast HTTPS endpoint")]
    Endpoint,
    #[error("Could not configure Sunshine client TLS identity")]
    Tls(#[from] rustls::Error),
    #[error("Sunshine HTTPS request failed")]
    Request(#[source] reqwest::Error),
    #[error("Sunshine returned HTTP {0}")]
    HttpStatus(StatusCode),
    #[error("Sunshine returned an oversized launch response")]
    ResponseSize,
    #[error("Sunshine returned an invalid launch response")]
    Response,
    #[error("Sunshine did not offer H.264")]
    Codec,
    #[error("Sunshine returned an unexpected encrypted RTSP endpoint")]
    RtspEndpoint,
    #[error("Could not generate fresh Sunshine stream keys")]
    Random,
}

impl From<reqwest::Error> for Error {
    fn from(error: reqwest::Error) -> Self {
        Self::Request(error.without_url())
    }
}

pub struct StreamControl {
    client: Client,
    https: SocketAddr,
    rtsp: SocketAddr,
}

#[derive(Clone, Copy)]
pub struct VideoMode {
    pub width: NonZeroU16,
    pub height: NonZeroU16,
    pub fps: NonZeroU16,
}

pub struct PreparedStream {
    pub video_mode: VideoMode,
    pub host: IpAddr,
    pub app_version: CString,
    pub gfe_version: CString,
    pub rtsp_url: CString,
    pub server_codec_modes: NonZeroI32,
    pub input_key: Zeroizing<[u8; 16]>,
    pub input_iv: [u8; 16],
}

#[derive(Serialize)]
struct LaunchRequest<'a> {
    width: u16,
    height: u16,
    fps: u16,
    key_hex: &'a str,
    key_id: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchResponse {
    app_version: String,
    gfe_version: String,
    rtsp_url: String,
    codec_modes: i32,
}

impl StreamControl {
    /// Endpoints and host leaf must come from the authenticated Handy Desk control session.
    /// The caller provisions the controller leaf and keeps the current Handy Desk lease.
    pub fn new(
        https: SocketAddr,
        rtsp_port: NonZeroU16,
        host_leaf: CertificateDer<'static>,
        controller_leaf: CertificateDer<'static>,
        controller_key: PrivateKeyDer<'static>,
    ) -> Result<Self, Error> {
        if https.port() == 0
            || https.ip().is_unspecified()
            || https.ip().is_multicast()
            || matches!(https, SocketAddr::V6(address) if address.scope_id() != 0)
        {
            return Err(Error::Endpoint);
        }
        let provider = Arc::new(tls_provider::default_provider());
        let verifier = PinnedLeaf {
            certificate: host_leaf,
            algorithms: provider.signature_verification_algorithms,
        };
        let mut tls = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_client_auth_cert(vec![controller_leaf], controller_key)?;
        // Authenticate the controller leaf on every new socket. The host does not
        // configure an OpenSSL session ID context for certificate-authenticated resumption.
        tls.resumption = rustls::client::Resumption::disabled();
        let client = Client::builder()
            .use_preconfigured_tls(tls)
            .https_only(true)
            .http1_only()
            .no_proxy()
            .redirect(redirect::Policy::none())
            .retry(retry::never())
            .pool_max_idle_per_host(0)
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            client,
            https,
            rtsp: SocketAddr::new(https.ip(), rtsp_port.get()),
        })
    }

    /// Prepare a desktop stream over the Handy Desk control endpoint.
    pub async fn launch(&self, mode: VideoMode) -> Result<PreparedStream, Error> {
        let rng = SystemRandom::new();
        let mut input_key = Zeroizing::new([0; 16]);
        let mut iv_prefix = [0; 4];
        rng.fill(&mut input_key[..]).map_err(|_| Error::Random)?;
        rng.fill(&mut iv_prefix).map_err(|_| Error::Random)?;
        let mut input_iv = [0; 16];
        input_iv[..4].copy_from_slice(&iv_prefix);
        let key_hex = Zeroizing::new(hex_key(&input_key));
        let request = self
            .client
            .post(format!("https://{}/managed/stream", self.https))
            .header(header::CONNECTION, "close")
            .json(&LaunchRequest {
                width: mode.width.get(),
                height: mode.height.get(),
                fps: mode.fps.get(),
                key_hex: key_hex.as_str(),
                key_id: i32::from_be_bytes(iv_prefix),
            });
        drop(key_hex);
        let response = launch_response(request).await?;
        Ok(PreparedStream {
            video_mode: mode,
            host: self.rtsp.ip(),
            app_version: version(&response.app_version, true)?,
            gfe_version: version(&response.gfe_version, false)?,
            rtsp_url: encrypted_rtsp(&response.rtsp_url, self.rtsp)?,
            server_codec_modes: NonZeroI32::new(response.codec_modes)
                .filter(|value| value.get() > 0 && value.get() & H264_CODEC_MODE != 0)
                .ok_or(Error::Codec)?,
            input_key,
            input_iv,
        })
    }
}

fn hex_key(key: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    key.iter()
        .flat_map(|&byte| {
            [
                char::from(HEX[usize::from(byte >> 4)]),
                char::from(HEX[usize::from(byte & 0x0f)]),
            ]
        })
        .collect()
}

async fn launch_response(request: RequestBuilder) -> Result<LaunchResponse, Error> {
    let mut response = request.send().await?;
    if !response.status().is_success() {
        return Err(Error::HttpStatus(response.status()));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(Error::ResponseSize);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
            return Err(Error::ResponseSize);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| Error::Response)
}

fn version(value: &str, sunshine: bool) -> Result<CString, Error> {
    let mut parts = value.split('.');
    for _ in 0..3 {
        parts
            .next()
            .and_then(|part| part.parse::<u32>().ok())
            .filter(|part| i32::try_from(*part).is_ok())
            .ok_or(Error::Response)?;
    }
    let revision = parts
        .next()
        .and_then(|part| part.parse::<i32>().ok())
        .ok_or(Error::Response)?;
    if parts.next().is_some() || sunshine != (revision < 0) {
        return Err(Error::Response);
    }
    CString::new(value).map_err(|_| Error::Response)
}

fn encrypted_rtsp(value: &str, expected: SocketAddr) -> Result<CString, Error> {
    let endpoint = value
        .strip_prefix("rtspenc://")
        .and_then(|authority| authority.parse::<SocketAddr>().ok());
    if endpoint != Some(expected) {
        return Err(Error::RtspEndpoint);
    }
    CString::new(format!("rtspenc://{expected}")).map_err(|_| Error::RtspEndpoint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::generate_simple_self_signed;
    use rustls::{
        RootCertStore, ServerConfig, pki_types::PrivatePkcs8KeyDer, server::WebPkiClientVerifier,
    };
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
        task::JoinHandle,
    };
    use tokio_rustls::TlsAcceptor;

    const RTSP: &str = "rtspenc://127.0.0.1:48010";
    const LAUNCH_RESPONSE: &str = r#"{
        "app_version":"7.1.431.-1",
        "gfe_version":"3.23.0.74",
        "rtsp_url":"rtspenc://127.0.0.1:48010",
        "codec_modes":1
    }"#;

    fn mode() -> VideoMode {
        VideoMode {
            width: NonZeroU16::new(2560).unwrap(),
            height: NonZeroU16::new(1440).unwrap(),
            fps: NonZeroU16::new(60).unwrap(),
        }
    }

    async fn fixture(
        status: &'static str,
        truncated: bool,
    ) -> (StreamControl, JoinHandle<serde_json::Value>) {
        let host = generate_simple_self_signed(vec!["host.example.test".into()]).unwrap();
        let controller =
            generate_simple_self_signed(vec!["controller.example.test".into()]).unwrap();
        let host_leaf = host.cert.der().clone();
        let controller_leaf = controller.cert.der().clone();
        let mut roots = RootCertStore::empty();
        roots.add(controller_leaf.clone()).unwrap();
        let config =
            ServerConfig::builder_with_provider(Arc::new(tls_provider::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_client_cert_verifier(
                    WebPkiClientVerifier::builder(Arc::new(roots))
                        .build()
                        .unwrap(),
                )
                .with_single_cert(
                    vec![host_leaf.clone()],
                    PrivatePkcs8KeyDer::from(host.key_pair.serialize_der()).into(),
                )
                .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let https = listener.local_addr().unwrap();
        let client = StreamControl::new(
            https,
            NonZeroU16::new(48010).unwrap(),
            host_leaf,
            controller_leaf.clone(),
            PrivatePkcs8KeyDer::from(controller.key_pair.serialize_der()).into(),
        )
        .unwrap();
        let task = tokio::spawn(async move {
            let (connection, _) = listener.accept().await.unwrap();
            let tls = acceptor.accept(connection).await.unwrap();
            assert_eq!(
                tls.get_ref().1.peer_certificates().unwrap(),
                std::slice::from_ref(&controller_leaf)
            );
            let mut stream = BufReader::new(tls);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert_eq!(line, "POST /managed/stream HTTP/1.1\r\n");
            let mut length = None;
            let mut content_type = None;
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = Some(value.trim().parse::<usize>().unwrap());
                    } else if name.eq_ignore_ascii_case("content-type") {
                        content_type = Some(value.trim().to_owned());
                    }
                }
            }
            assert_eq!(content_type.as_deref(), Some("application/json"));
            let mut request = vec![0; length.unwrap()];
            stream.read_exact(&mut request).await.unwrap();
            let length = LAUNCH_RESPONSE.len() + usize::from(truncated);
            let response = format!(
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\n\
                Content-Length: {length}\r\n\r\n{LAUNCH_RESPONSE}"
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
            serde_json::from_slice(&request).unwrap()
        });
        (client, task)
    }

    #[tokio::test]
    async fn launches_over_mtls_with_matching_fresh_media_keys() {
        let (client, request) = fixture("200 OK", false).await;
        let prepared = client.launch(mode()).await.unwrap();
        let request = request.await.unwrap();
        assert_eq!(
            request,
            serde_json::json!({
                "width": 2560,
                "height": 1440,
                "fps": 60,
                "key_hex": hex_key(&prepared.input_key),
                "key_id": i32::from_be_bytes(prepared.input_iv[..4].try_into().unwrap()),
            })
        );
        assert_eq!(prepared.video_mode.width.get(), 2560);
        assert_eq!(prepared.video_mode.height.get(), 1440);
        assert_eq!(&prepared.input_iv[4..], &[0; 12]);
        assert_eq!(prepared.app_version.to_str().unwrap(), "7.1.431.-1");
        assert_eq!(prepared.rtsp_url.to_str().unwrap(), RTSP);
    }

    #[tokio::test]
    async fn launch_body_read_failure_omits_the_url() {
        let (client, request) = fixture("200 OK", true).await;
        let result = client.launch(mode()).await;
        assert!(
            matches!(result, Err(Error::Request(ref error)) if error.is_decode() && error.url().is_none())
        );
        request.await.unwrap();
    }

    #[tokio::test]
    async fn a_revoked_lease_cannot_prepare_a_stream() {
        let (client, request) = fixture("401 Unauthorized", false).await;
        assert!(matches!(
            client.launch(mode()).await,
            Err(Error::HttpStatus(StatusCode::UNAUTHORIZED))
        ));
        request.await.unwrap();
    }

    #[test]
    fn rejects_wrong_or_plaintext_rtsp_authorities_and_ambiguous_json_fields() {
        let expected = "127.0.0.1:48010".parse().unwrap();
        for wrong in [
            "rtsp://127.0.0.1:48010",
            "rtspenc://127.0.0.2:48010",
            "rtspenc://127.0.0.1:48011",
            "rtspenc://localhost:48010",
            "rtspenc://127.0.0.1:48010/session",
        ] {
            assert!(matches!(
                encrypted_rtsp(wrong, expected),
                Err(Error::RtspEndpoint)
            ));
        }
        let ambiguous =
            LAUNCH_RESPONSE.replace("\"codec_modes\":1", "\"codec_modes\":1,\"codec_modes\":2");
        assert!(serde_json::from_str::<LaunchResponse>(&ambiguous).is_err());
        assert!(serde_json::from_str::<LaunchResponse>("<root/>").is_err());
    }
}
