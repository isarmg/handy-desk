use std::{env, ffi::OsStr, path::PathBuf, process::Command};

fn run(command: &mut Command, stage: &str) {
    let status = command
        .status()
        .unwrap_or_else(|error| panic!("{stage}: {error}"));
    assert!(status.success(), "{stage} failed with {status}");
}

fn define(command: &mut Command, variable: &str, value: impl AsRef<OsStr>) {
    let mut argument = std::ffi::OsString::from(format!("-D{variable}="));
    argument.push(value);
    command.arg(argument);
}

fn configure_target(command: &mut Command) {
    let target = env::var("TARGET").expect("Cargo sets TARGET");
    let host = env::var("HOST").expect("Cargo sets HOST");
    let os = env::var("CARGO_CFG_TARGET_OS").expect("Cargo sets the target OS");
    let arch = env::var("CARGO_CFG_TARGET_ARCH").expect("Cargo sets the target architecture");
    let toolchain = env::var_os("CMAKE_TOOLCHAIN_FILE").map(PathBuf::from);
    if let Some(toolchain) = &toolchain {
        define(command, "CMAKE_TOOLCHAIN_FILE", toolchain);
    }

    let system = match os.as_str() {
        "android" => {
            assert_eq!(arch, "aarch64", "The Android package targets ARM64");
            if toolchain.is_none() {
                let ndk = env::var_os("ANDROID_NDK_HOME")
                    .or_else(|| env::var_os("ANDROID_NDK_ROOT"))
                    .expect("Set ANDROID_NDK_HOME to the Android NDK for Moonlight");
                let ndk_toolchain = PathBuf::from(ndk).join("build/cmake/android.toolchain.cmake");
                assert!(
                    ndk_toolchain.is_file(),
                    "Android NDK CMake toolchain not found at {}",
                    ndk_toolchain.display()
                );
                define(command, "CMAKE_TOOLCHAIN_FILE", ndk_toolchain);
            }
            define(command, "ANDROID_ABI", "arm64-v8a");
            define(command, "ANDROID_PLATFORM", "android-35");
            "Android"
        }
        "ios" | "macos" => {
            assert!(
                host.ends_with("-apple-darwin"),
                "Building Moonlight for {target} requires a macOS build host with the Xcode SDK"
            );
            let architecture = match arch.as_str() {
                "aarch64" => "arm64",
                "x86_64" => "x86_64",
                _ => panic!("Unexpected Apple architecture {arch}"),
            };
            define(command, "CMAKE_OSX_ARCHITECTURES", architecture);
            if os == "ios" {
                let sdk = match target.as_str() {
                    "aarch64-apple-ios" => "iphoneos",
                    "aarch64-apple-ios-sim" | "x86_64-apple-ios" => "iphonesimulator",
                    _ => panic!("Unsupported Moonlight iOS target {target}"),
                };
                define(command, "CMAKE_SYSTEM_NAME", "iOS");
                define(command, "CMAKE_OSX_SYSROOT", sdk);
                define(
                    command,
                    "CMAKE_OSX_DEPLOYMENT_TARGET",
                    env::var_os("IPHONEOS_DEPLOYMENT_TARGET").unwrap_or_else(|| "26.0".into()),
                );
                "iOS"
            } else {
                if let Some(deployment_target) = env::var_os("MACOSX_DEPLOYMENT_TARGET") {
                    define(command, "CMAKE_OSX_DEPLOYMENT_TARGET", deployment_target);
                }
                "Darwin"
            }
        }
        "windows" => {
            assert!(
                host.ends_with("-windows-msvc") && target.ends_with("-windows-msvc"),
                "Building Moonlight for Windows requires an MSVC toolchain"
            );
            let generator = env::var("CMAKE_GENERATOR").unwrap_or_default();
            if generator.is_empty() || generator.starts_with("Visual Studio") {
                let platform = match arch.as_str() {
                    "x86_64" => "x64",
                    "aarch64" => "ARM64",
                    "x86" => "Win32",
                    _ => panic!("Unexpected Windows architecture {arch}"),
                };
                command.args(["-A", platform]);
            }
            let runtime = if env::var("CARGO_CFG_TARGET_FEATURE")
                .unwrap_or_default()
                .split(',')
                .any(|feature| feature == "crt-static")
            {
                "MultiThreaded"
            } else {
                "MultiThreadedDLL"
            };
            define(command, "CMAKE_MSVC_RUNTIME_LIBRARY", runtime);
            "Windows"
        }
        "linux" => {
            assert!(
                host == target || toolchain.is_some(),
                "Set CMAKE_TOOLCHAIN_FILE to build Moonlight for {target} from {host}"
            );
            "Linux"
        }
        _ => panic!("Unsupported Moonlight target {target}"),
    };
    define(command, "MOONLIGHT_TARGET_SYSTEM", system);
}

fn main() {
    println!("cargo:rerun-if-changed=CMakeLists.txt");
    println!("cargo:rerun-if-changed=src/bridge.c");
    println!("cargo:rerun-if-changed=upstream/moonlight-common-c");
    for variable in [
        "CMAKE",
        "CMAKE_GENERATOR",
        "CMAKE_TOOLCHAIN_FILE",
        "ANDROID_NDK_HOME",
        "ANDROID_NDK_ROOT",
        "IPHONEOS_DEPLOYMENT_TARGET",
        "MACOSX_DEPLOYMENT_TARGET",
        "DEP_OPENSSL_INCLUDE",
    ] {
        println!("cargo:rerun-if-env-changed={variable}");
    }

    let cmake = env::var_os("CMAKE").unwrap_or_else(|| "cmake".into());
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let build = out.join("native");
    let archives = out.join("lib");
    let mut configure = Command::new(&cmake);
    configure.args(["-S", ".", "-B"]).arg(&build);
    define(&mut configure, "CMAKE_BUILD_TYPE", "Release");
    define(&mut configure, "CMAKE_ARCHIVE_OUTPUT_DIRECTORY", &archives);
    define(
        &mut configure,
        "CMAKE_ARCHIVE_OUTPUT_DIRECTORY_RELEASE",
        &archives,
    );
    define(
        &mut configure,
        "MOONLIGHT_OPENSSL_INCLUDE_DIR",
        env::var_os("DEP_OPENSSL_INCLUDE").expect("openssl-sys supplies target OpenSSL headers"),
    );
    configure_target(&mut configure);
    run(&mut configure, "Configuring Moonlight");
    run(
        Command::new(&cmake).arg("--build").arg(&build).args([
            "--config",
            "Release",
            "--target",
            "moonlight_bridge",
        ]),
        "Building Moonlight",
    );
    println!("cargo:rustc-link-search=native={}", archives.display());
    for library in ["moonlight_bridge", "moonlight-common-c", "enet"] {
        println!("cargo:rustc-link-lib=static={library}");
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rustc-link-lib=ws2_32");
        println!("cargo:rustc-link-lib=winmm");
    }
}
