use std::{env, fs, path::PathBuf, process::Command};

fn run(command: &mut Command, stage: &str) {
    let status = command
        .status()
        .unwrap_or_else(|error| panic!("{stage}: {error}"));
    assert!(status.success(), "{stage} failed with {status}");
}

fn main() {
    println!("cargo:rerun-if-changed=CMakeLists.txt");
    println!("cargo:rerun-if-changed=src/bridge.c");
    println!("cargo:rerun-if-changed=upstream/moonlight-common-c");
    println!("cargo:rerun-if-env-changed=CMAKE");
    println!("cargo:rerun-if-env-changed=CMAKE_TOOLCHAIN_FILE");
    println!("cargo:rerun-if-env-changed=OPENSSL_ROOT_DIR");

    let cmake = env::var_os("CMAKE").unwrap_or_else(|| "cmake".into());
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let build = out.join("native");
    let archives = out.join("lib");
    run(
        Command::new(&cmake)
            .args(["-S", ".", "-B"])
            .arg(&build)
            .arg("-DCMAKE_BUILD_TYPE=Release")
            .arg(format!(
                "-DCMAKE_ARCHIVE_OUTPUT_DIRECTORY={}",
                archives.display()
            ))
            .arg(format!(
                "-DCMAKE_ARCHIVE_OUTPUT_DIRECTORY_RELEASE={}",
                archives.display()
            )),
        "Configuring Moonlight",
    );
    run(
        Command::new(&cmake).arg("--build").arg(&build).args([
            "--config",
            "Release",
            "--target",
            "xscc_moonlight_bridge",
        ]),
        "Building Moonlight",
    );
    println!("cargo:rustc-link-search=native={}", archives.display());
    for library in ["xscc_moonlight_bridge", "moonlight-common-c", "enet"] {
        println!("cargo:rustc-link-lib=static={library}");
    }
    let crypto_path =
        fs::read_to_string(build.join("libcrypto-Release.txt")).expect("CMake resolved libcrypto");
    let crypto = PathBuf::from(crypto_path.trim_end());
    let crypto_dir = crypto.parent().expect("libcrypto has a parent directory");
    let crypto_file = crypto.file_name().expect("libcrypto has a file name");
    let kind = match crypto.extension().and_then(|extension| extension.to_str()) {
        Some("a") => "static",
        _ => "dylib",
    };
    println!("cargo:rustc-link-search=native={}", crypto_dir.display());
    println!(
        "cargo:rustc-link-lib={kind}:+verbatim={}",
        crypto_file.to_string_lossy()
    );
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rustc-link-lib=ws2_32");
        println!("cargo:rustc-link-lib=winmm");
    }
}
