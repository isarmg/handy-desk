use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::BTreeMap,
    env,
    path::{Path, PathBuf},
};

fn main() {
    if let Err(error) = run() {
        eprintln!("xcss-web-build: {error:#}");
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
    let options = xcss_web_build::Options {
        root,
        offline: options.contains_key("--offline"),
        dist: value("--dist")
            .map(PathBuf::from)
            .or_else(|| env::var_os("XCSS_WEB_DIST").map(PathBuf::from)),
    };
    match command.as_str() {
        "server" => {
            let output = xcss_web_build::server_build::build(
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
            let dist = xcss_web_build::distribution(
                &options.root,
                options.dist.as_deref().unwrap_or(Path::new("web/dist")),
            )?;
            xcss_web_build::server_build::verify(binary, &dist, receipt)?;
            println!("Verified {}", binary.display());
        }
        "help" | "--help" | "-h" => println!(
            "xcss-web-build server|verify\n  --product-root DIR --offline --dist DIR\n  server: --mode development|release [--web-only|--rust-only] [--source-revision SHA]\n  verify: --binary PATH --receipt PATH"
        ),
        _ => bail!("Unknown command {command:?}; use help"),
    }
    Ok(())
}
