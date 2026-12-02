use anyhow::{Context, Result, bail, ensure};
use server_web_build::{Options, WEB_DIST_ENV, distribution, server_build};
use std::{
    collections::BTreeMap,
    env,
    path::{Path, PathBuf},
};

fn main() {
    if let Err(error) = run() {
        eprintln!("server-web-build: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let mut args = env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "help".into());
    let mut options = BTreeMap::new();
    while let Some(key) = args.next() {
        let value = match key.as_str() {
            "--offline" | "--web-only" | "--rust-only" => String::new(),
            "--product-root" | "--dist" | "--config" | "--mode" | "--source-revision"
            | "--binary" | "--receipt" => args
                .next()
                .with_context(|| format!("{key} requires a value"))?,
            _ => bail!("Unknown option {key:?}"),
        };
        ensure!(
            options.insert(key.clone(), value).is_none(),
            "Duplicate option {key}"
        );
    }
    let value = |name: &str| options.get(name).map(String::as_str);
    let root = value("--product-root")
        .map(PathBuf::from)
        .unwrap_or(env::current_dir()?)
        .canonicalize()?;
    let options = Options {
        root,
        offline: options.contains_key("--offline"),
        dist: value("--dist")
            .map(PathBuf::from)
            .or_else(|| env::var_os(WEB_DIST_ENV).map(PathBuf::from)),
    };
    match command.as_str() {
        "server" => {
            let output = server_build::build(
                &options,
                value("--config"),
                value("--mode").unwrap_or("development"),
                value("--web-only").is_some(),
                value("--rust-only").is_some(),
                value("--source-revision"),
            )?;
            println!("{}", output.display());
        }
        "verify" => {
            let binary = Path::new(value("--binary").context("verify requires --binary")?);
            let receipt = Path::new(value("--receipt").context("verify requires --receipt")?);
            let dist = distribution(
                &options.root,
                options.dist.as_deref().unwrap_or(Path::new("web/dist")),
            )?;
            server_build::verify(binary, &dist, receipt)?;
            println!("Verified {}", binary.display());
        }
        "help" | "--help" | "-h" => println!(
            "server-web-build server|verify\n  --product-root DIR --offline --dist DIR\n  server: --config PATH --mode development|release [--web-only|--rust-only] [--source-revision SHA]\n  verify: --binary PATH --receipt PATH"
        ),
        _ => bail!("Unknown command {command:?}; use help"),
    }
    Ok(())
}
