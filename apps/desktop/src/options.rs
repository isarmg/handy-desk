use std::path::PathBuf;

pub struct Options {
    pub diagnostic: bool,
    pub host: bool,
    pub virtual_display: Option<crate::virtual_display_cli::Command>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub seconds: Option<u64>,
    pub ivf: Option<PathBuf>,
    pub report: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
}
impl Options {
    pub fn parse() -> Result<Self, Box<dyn std::error::Error>> {
        Self::from_args(std::env::args().skip(1))
    }

    fn from_args(
        arguments: impl IntoIterator<Item = String>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut result = Self::default();
        let arguments: Vec<_> = arguments.into_iter().collect();
        if let Some(command) = crate::virtual_display_cli::Command::parse(&arguments)? {
            if !crate::virtual_display_cli::SUPPORTED_BUILD {
                return Err(
                    "Virtual display management requires a supported Handy Desk Host build".into(),
                );
            }
            result.virtual_display = Some(command);
            return Ok(result);
        }
        let mut arguments = arguments.into_iter();
        while let Some(key) = arguments.next() {
            if key == "--help" {
                println!("{}", help_text());
                std::process::exit(0);
            }
            if key == "--diagnostic" {
                result.diagnostic = true;
                continue;
            }
            if key == "--host" && cfg!(feature = "native-host") {
                result.host = true;
                continue;
            }
            let value = arguments.next().ok_or("each option requires a value")?;
            match key.as_str() {
                "--width" => result.width = value.parse()?,
                "--height" => result.height = value.parse()?,
                "--fps" => result.fps = value.parse()?,
                "--seconds" => result.seconds = Some(value.parse()?),
                "--ivf" => result.ivf = Some(value.into()),
                "--report" => result.report = Some(value.into()),
                "--state-dir" => result.state_dir = Some(value.into()),
                _ => return Err(format!("unknown option: {key}").into()),
            }
        }
        if result.width == 0
            || result.width > 3840
            || result.height == 0
            || result.height > 2160
            || !(1..=120).contains(&result.fps)
            || result
                .seconds
                .is_some_and(|seconds| !(1..=600).contains(&seconds))
        {
            return Err("invalid dimensions, FPS, or duration".into());
        }
        result.diagnostic |= result.seconds.is_some()
            || result.ivf.is_some()
            || result.report.is_some()
            || result.state_dir.is_some();
        if result.host && result.diagnostic {
            return Err("Host settings and local diagnostics require separate launches".into());
        }
        if result.diagnostic && result.seconds.is_none() {
            result.seconds = Some(15);
        }
        Ok(result)
    }
}

impl Default for Options {
    fn default() -> Self {
        Self {
            diagnostic: false,
            host: false,
            virtual_display: None,
            width: 1280,
            height: 720,
            fps: 60,
            seconds: None,
            ivf: None,
            report: None,
            state_dir: None,
        }
    }
}

fn help_text() -> String {
    let (name, normal) = if cfg!(feature = "native-host") {
        let normal = if cfg!(windows) {
            "handy-desk.exe opens the controller. Open host settings from its home screen or use --host with administrator approval.\n  --virtual-display-status\n  --virtual-display-configure JSON (count, modes, persistent)\nHost settings use the installed SYSTEM service."
        } else if crate::virtual_display_cli::SUPPORTED_BUILD {
            "handy-desk opens the controller. Open host settings from its home screen or use --host.\n  --virtual-display-status\n  --virtual-display-configure JSON (count, modes, persistent=false)"
        } else {
            "handy-desk opens the controller. Open host settings from its home screen or use --host."
        };
        ("Handy Desk Desktop", normal)
    } else if cfg!(feature = "live-session") {
        (
            "Handy Desk Controller Beta",
            "handy-desk-controller.exe\nBind a controller instance, then connect only to hosts on its server-authorized list.",
        )
    } else {
        ("Handy Desk GPUI diagnostics", "handy-desk --diagnostic")
    };
    format!(
        "{name}\n\nNormal use:\n  {normal}\n\nDiagnostics (local test frames, not a remote session):\n  --diagnostic [--width N] [--height N] [--fps 1..120] [--seconds 1..600]\n  [--ivf VP9.ivf] [--state-dir /absolute/private/path] [--report new.json]\nDebug and diagnostic-only builds retain console output; release application output can be redirected to a pipe.\n  --help  Show this help"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Options, Box<dyn std::error::Error>> {
        Options::from_args(args.iter().map(|arg| (*arg).to_owned()))
    }

    #[test]
    fn help_distinguishes_normal_use_from_local_diagnostics() {
        let help = help_text();
        assert!(help.contains("Normal use:"));
        assert!(help.contains("not a remote session"));
        assert!(help.find("Normal use:").unwrap() < help.find("Diagnostics (").unwrap());
        assert_eq!(
            help.contains("--virtual-display-status"),
            crate::virtual_display_cli::SUPPORTED_BUILD
        );
        if cfg!(feature = "native-host") {
            assert!(help.contains("Handy Desk Desktop"));
            assert!(help.contains("--host"));
        } else if cfg!(feature = "live-session") {
            assert!(help.contains("Handy Desk Controller Beta"));
        }
    }

    #[test]
    fn virtual_management_is_host_only_and_does_not_start_diagnostics() {
        let result = parse(&["--virtual-display-status"]);
        if crate::virtual_display_cli::SUPPORTED_BUILD {
            let options = result.unwrap();
            assert!(matches!(
                options.virtual_display,
                Some(crate::virtual_display_cli::Command::Status)
            ));
            assert!(!options.diagnostic);
            assert_eq!(options.seconds, None);
        } else {
            assert!(result.is_err());
        }
    }

    #[test]
    fn default_launch_is_idle_and_persistent() {
        let options = parse(&[]).unwrap();
        assert!(!options.diagnostic);
        assert!(!options.host);
        assert_eq!(options.seconds, None);
    }

    #[test]
    #[cfg(feature = "native-host")]
    fn host_settings_share_the_desktop_executable() {
        assert!(parse(&["--host"]).unwrap().host);
        assert!(parse(&["--host", "--diagnostic"]).is_err());
        assert!(parse(&["--host", "--state-dir", "/tmp/handy-desk-isolated"]).is_err());
    }

    #[test]
    fn isolated_state_directory_selects_bounded_diagnostics() {
        let path = "/tmp/handy-desk-isolated";
        let options = parse(&["--state-dir", path]).unwrap();
        assert!(options.diagnostic);
        assert_eq!(options.state_dir, Some(path.into()));
        assert_eq!(options.seconds, Some(15));
    }

    #[test]
    fn explicit_diagnostics_keep_bounded_ci_runs() {
        let options = parse(&["--diagnostic"]).unwrap();
        assert!(options.diagnostic);
        assert_eq!(options.seconds, Some(15));
        let options = parse(&["--seconds", "30"]).unwrap();
        assert!(options.diagnostic);
        assert_eq!(options.seconds, Some(30));
        assert!(parse(&["--seconds", "0"]).is_err());
        assert!(parse(&["--seconds", "601"]).is_err());
    }
}
