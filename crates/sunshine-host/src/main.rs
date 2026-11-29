use rustls::pki_types::{CertificateDer, pem::PemObject};
use std::{
    env,
    fs::File,
    io::{self, BufRead, IsTerminal, Read},
    path::Path,
    process::ExitCode,
};
use sunshine_host::{Admin, MAX_PASSWORD_BYTES, SUNSHINE_VERSION};
use zeroize::Zeroizing;

const USAGE: &str = "Usage: sunshine-host <loopback-ip:port> <sunshine-certificate.pem> <username>\n\
    Reads one password line from piped stdin and reports Sunshine's paired clients.";
const MAX_PEM_BYTES: usize = 64 * 1024;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<_> = env::args_os().skip(1).collect();
    if arguments.len() == 1 && arguments[0] == "--help" {
        println!("{USAGE}");
        return Ok(());
    }
    let [address, certificate, username] = arguments.as_slice() else {
        return Err(USAGE.into());
    };
    let address = address
        .to_str()
        .ok_or("Invalid Sunshine address")?
        .parse()?;
    let certificate = read_certificate(Path::new(certificate))?;
    let username = username.to_str().ok_or("Invalid Sunshine username")?;

    let input = io::stdin();
    if input.is_terminal() {
        return Err("Supply the Sunshine password over piped stdin".into());
    }
    let mut password = Zeroizing::new(String::new());
    input
        .lock()
        .take((MAX_PASSWORD_BYTES + 2) as u64)
        .read_line(&mut password)?;
    if password.ends_with('\n') {
        password.pop();
        if password.ends_with('\r') {
            password.pop();
        }
    }

    let clients = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            Admin::connect(address, certificate, username.to_owned(), password)
                .await?
                .clients()
                .await
        })?;
    let report = serde_json::json!({ "version": SUNSHINE_VERSION, "paired_clients": clients });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn read_certificate(path: &Path) -> Result<CertificateDer<'static>, Box<dyn std::error::Error>> {
    let mut pem = Vec::new();
    File::open(path)?
        .take((MAX_PEM_BYTES + 1) as u64)
        .read_to_end(&mut pem)?;
    if pem.len() > MAX_PEM_BYTES {
        return Err("Sunshine certificate file exceeds the size limit".into());
    }
    let mut certificates = CertificateDer::pem_slice_iter(&pem);
    let certificate = certificates
        .next()
        .ok_or("Missing Sunshine certificate")??;
    if certificates.next().is_some() {
        return Err("Supply exactly one Sunshine leaf certificate".into());
    }
    Ok(certificate)
}
