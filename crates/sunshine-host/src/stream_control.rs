//! Launch the pinned Sunshine desktop after XSCC authorizes and provisions the peer.

use crate::PinnedLeaf;
use reqwest::{Client, RequestBuilder, StatusCode, redirect, retry};
use ring::rand::{SecureRandom, SystemRandom};
use roxmltree::{Document, Node, ParsingOptions};
use rustls::{
    ClientConfig, crypto::ring as tls_provider, pki_types::CertificateDer, pki_types::PrivateKeyDer,
};
use std::{
    ffi::CString,
    net::{IpAddr, SocketAddr},
    num::{NonZeroI32, NonZeroU16},
    sync::Arc,
    time::Duration,
};
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_XML_BYTES: usize = 16 * 1024;
const DESKTOP_APP_ID: &str = "1";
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
    #[error("Sunshine returned GameStream status {0}")]
    StreamStatus(u16),
    #[error("Sunshine returned an oversized GameStream response")]
    ResponseSize,
    #[error("Sunshine returned an invalid GameStream response")]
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
        // GameStream sends the session encryption key in the launch query.
        Self::Request(error.without_url())
    }
}

pub struct StreamControl {
    client: Client,
    https: SocketAddr,
    rtsp: SocketAddr,
    controller: String,
}

#[derive(Clone, Copy)]
pub struct VideoMode {
    pub width: NonZeroU16,
    pub height: NonZeroU16,
    pub fps: NonZeroU16,
}

pub struct PreparedStream {
    pub host: IpAddr,
    pub app_version: CString,
    pub gfe_version: CString,
    pub rtsp_url: CString,
    pub server_codec_modes: NonZeroI32,
    pub input_key: Zeroizing<[u8; 16]>,
    pub input_iv: [u8; 16],
}

impl StreamControl {
    /// Endpoints and host leaf must come from the authenticated XSCC control session.
    /// The caller provisions the controller leaf and keeps the current XSCC lease.
    pub fn new(
        https: SocketAddr,
        rtsp_port: NonZeroU16,
        controller_id: Uuid,
        host_leaf: CertificateDer<'static>,
        controller_leaf: CertificateDer<'static>,
        controller_key: PrivateKeyDer<'static>,
    ) -> Result<Self, Error> {
        if https.port() == 0
            || https.ip().is_unspecified()
            || https.ip().is_multicast()
            || matches!(https, SocketAddr::V6(address) if address.scope_id() != 0)
            || controller_id.is_nil()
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
            // Sunshine closes each GameStream XML response without a Connection header.
            .pool_max_idle_per_host(0)
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            client,
            https,
            rtsp: SocketAddr::new(https.ip(), rtsp_port.get()),
            controller: controller_id.simple().to_string(),
        })
    }

    /// Start a desktop stream directly, without discovery or GameStream pairing.
    pub async fn launch(&self, mode: VideoMode) -> Result<PreparedStream, Error> {
        let info = response_xml(self.get("serverinfo")).await?;
        let document = parse_xml(&info)?;
        let root = success_root(&document)?;
        let app_version = version(field(root, "appversion")?, true)?;
        let gfe_version = version(field(root, "GfeVersion")?, false)?;
        let server_codec_modes = field(root, "ServerCodecModeSupport")?
            .parse::<NonZeroI32>()
            .ok()
            .filter(|value| value.get() > 0 && value.get() & H264_CODEC_MODE != 0)
            .ok_or(Error::Codec)?;

        let rng = SystemRandom::new();
        let mut input_key = Zeroizing::new([0; 16]);
        let mut iv_prefix = [0; 4];
        rng.fill(&mut input_key[..]).map_err(|_| Error::Random)?;
        rng.fill(&mut iv_prefix).map_err(|_| Error::Random)?;
        let mut input_iv = [0; 16];
        input_iv[..4].copy_from_slice(&iv_prefix);
        let key_id = i32::from_be_bytes(iv_prefix).to_string();
        let mode = format!("{}x{}x{}", mode.width, mode.height, mode.fps);
        let key_hex = Zeroizing::new(hex_key(&input_key));
        let response = response_xml(self.get("launch").query(&[
            ("appid", DESKTOP_APP_ID),
            ("mode", &mode),
            ("rikey", key_hex.as_str()),
            ("rikeyid", key_id.as_str()),
            ("localAudioPlayMode", "0"),
            // The pinned Moonlight core advertises encrypted RTSP as corever=1.
            ("corever", "1"),
        ]))
        .await?;
        let document = parse_xml(&response)?;
        let root = success_root(&document)?;
        if field(root, "gamesession")? != "1" {
            return Err(Error::Response);
        }
        let rtsp_url = encrypted_rtsp(field(root, "sessionUrl0")?, self.rtsp)?;
        Ok(PreparedStream {
            host: self.rtsp.ip(),
            app_version,
            gfe_version,
            rtsp_url,
            server_codec_modes,
            input_key,
            input_iv,
        })
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.client
            .get(format!("https://{}/{path}", self.https))
            .query(&[("uniqueid", &self.controller)])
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

async fn response_xml(request: RequestBuilder) -> Result<String, Error> {
    let mut response = request.send().await?;
    if !response.status().is_success() {
        return Err(Error::HttpStatus(response.status()));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_XML_BYTES as u64)
    {
        return Err(Error::ResponseSize);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > MAX_XML_BYTES - body.len() {
            return Err(Error::ResponseSize);
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).map_err(|_| Error::Response)
}

fn parse_xml(value: &str) -> Result<Document<'_>, Error> {
    Document::parse_with_options(
        value,
        ParsingOptions {
            nodes_limit: 128,
            ..ParsingOptions::default()
        },
    )
    .map_err(|_| Error::Response)
}

fn success_root<'a, 'input>(document: &'a Document<'input>) -> Result<Node<'a, 'input>, Error> {
    let root = document.root_element();
    if !root.has_tag_name("root") {
        return Err(Error::Response);
    }
    let status = root
        .attribute("status_code")
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or(Error::Response)?;
    if status != 200 {
        return Err(Error::StreamStatus(status));
    }
    Ok(root)
}

fn field<'a>(root: Node<'a, '_>, name: &str) -> Result<&'a str, Error> {
    let mut fields = root.children().filter(|node| node.has_tag_name(name));
    match (fields.next(), fields.next()) {
        (Some(node), None) if node.children().count() == 1 => node.text().ok_or(Error::Response),
        _ => Err(Error::Response),
    }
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
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
        task::JoinHandle,
    };
    use tokio_rustls::TlsAcceptor;

    const SERVER_INFO: &str = "<root status_code=\"200\"><appversion>7.1.431.-1</appversion>\
        <GfeVersion>3.23.0.74</GfeVersion><ServerCodecModeSupport>1</ServerCodecModeSupport></root>";
    const RTSP: &str = "rtspenc://127.0.0.1:48010";
    const LAUNCH_RESPONSE: &str = "<root status_code=\"200\"><gamesession>1</gamesession>\
        <sessionUrl0>rtspenc://127.0.0.1:48010</sessionUrl0></root>";

    fn mode() -> VideoMode {
        VideoMode {
            width: NonZeroU16::new(1280).unwrap(),
            height: NonZeroU16::new(720).unwrap(),
            fps: NonZeroU16::new(60).unwrap(),
        }
    }

    async fn fixture(truncated: bool) -> (StreamControl, JoinHandle<Vec<reqwest::Url>>) {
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
            Uuid::from_u128(7),
            host_leaf,
            controller_leaf.clone(),
            PrivatePkcs8KeyDer::from(controller.key_pair.serialize_der()).into(),
        )
        .unwrap();
        let task = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (index, body) in [SERVER_INFO, LAUNCH_RESPONSE].into_iter().enumerate() {
                let (connection, _) = listener.accept().await.unwrap();
                let tls = acceptor.accept(connection).await.unwrap();
                assert_eq!(
                    tls.get_ref().1.peer_certificates().unwrap(),
                    std::slice::from_ref(&controller_leaf)
                );
                let mut stream = BufReader::new(tls);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let requested = line.split_ascii_whitespace().nth(1).unwrap();
                requests.push(reqwest::Url::parse(&format!("https://{https}{requested}")).unwrap());
                loop {
                    line.clear();
                    let size = stream.read_line(&mut line).await.unwrap();
                    if size == 0 || line == "\r\n" {
                        break;
                    }
                }
                let length = body.len() + usize::from(truncated && index == 1);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n{body}"
                );
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.shutdown().await.unwrap();
            }
            requests
        });
        (client, task)
    }

    #[tokio::test]
    async fn launches_over_mtls_with_matching_fresh_media_keys() {
        let (client, requests) = fixture(false).await;
        let prepared = client.launch(mode()).await.unwrap();
        let requests = requests.await.unwrap();
        assert_eq!(requests[0].path(), "/serverinfo");
        assert_eq!(requests[1].path(), "/launch");
        let query = requests[1]
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(query["appid"], "1");
        assert_eq!(query["mode"], "1280x720x60");
        assert_eq!(query["corever"], "1");
        assert_eq!(query["rikey"], hex_key(&prepared.input_key));
        let key_id = query["rikeyid"].parse::<i32>().unwrap();
        assert_eq!(&prepared.input_iv[..4], &key_id.to_be_bytes());
        assert_eq!(&prepared.input_iv[4..], &[0; 12]);
        assert_eq!(prepared.app_version.to_str().unwrap(), "7.1.431.-1");
        assert_eq!(prepared.rtsp_url.to_str().unwrap(), RTSP);
    }

    #[tokio::test]
    async fn launch_body_read_failure_omits_the_secret_url() {
        let (client, requests) = fixture(true).await;
        let result = client.launch(mode()).await;
        assert!(
            matches!(result, Err(Error::Request(ref error)) if error.is_decode() && error.url().is_none())
        );
        requests.await.unwrap();
    }

    #[test]
    fn rejects_wrong_or_plaintext_rtsp_authorities_and_ambiguous_xml_fields() {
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
        let ambiguous = parse_xml("<root status_code=\"200\"><gamesession>1</gamesession><gamesession>0</gamesession></root>").unwrap();
        assert!(matches!(
            field(success_root(&ambiguous).unwrap(), "gamesession"),
            Err(Error::Response)
        ));
        assert!(parse_xml("<!DOCTYPE root [<!ENTITY x '1'>]><root>&x;</root>").is_err());
    }
}
