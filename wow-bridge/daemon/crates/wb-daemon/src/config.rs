use std::path::PathBuf;

use wb_input::InputMethod;
use wb_types::capture::{CaptureBackendKind, DEFAULT_WINDOW_TITLE};
use wb_types::input::UplinkMode;
use wb_types::ipc::DEFAULT_IPC_PORT;

/// Runtime configuration for `wow-bridge-daemon`.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub capture_kind: CaptureBackendKind,
    pub window_title: String,
    pub ipc_port: u16,
    pub discovery_path: Option<PathBuf>,
    pub uplink_mode: UplinkMode,
    pub input_method: InputMethod,
    pub focus_on_command: bool,
    pub no_tray: bool,
    pub no_lock: bool,
    pub target_fps: u32,
    pub log_level: String,
    /// Used in `--capture synthetic` mode to simulate packet drop + SACK recovery.
    pub synthetic_drop_chunk: bool,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            capture_kind: CaptureBackendKind::Auto,
            window_title: DEFAULT_WINDOW_TITLE.to_string(),
            ipc_port: DEFAULT_IPC_PORT,
            discovery_path: None,
            // Safety default: NEVER inject keyboard/mouse unless explicitly opted in.
            uplink_mode: UplinkMode::ReadOnly,
            // Default to kernel-atomic single-SendInput Unicode on Windows (immune to modifier
            // remappers like PowerToys LCtrl<->LAlt & clipboard tools); Clipboard (RCtrl+V) stays available.
            input_method: if cfg!(target_os = "windows") {
                InputMethod::Unicode
            } else {
                InputMethod::Clipboard
            },
            focus_on_command: false,
            no_tray: false,
            no_lock: false,
            target_fps: 60,
            log_level: "info".to_string(),
            synthetic_drop_chunk: false,
        }
    }
}

pub enum CliAction {
    Run(DaemonConfig),
    PrintHelp,
    PrintVersion,
}

pub fn usage_text() -> &'static str {
    "wow-bridge-daemon — Cross-platform World of Warcraft optical bridge daemon

USAGE:
    wow-bridge-daemon [OPTIONS]

OPTIONS:
    --capture <auto|native|synthetic>  Capture backend (default: auto)
    --window-title <TITLE>             Target WoW window title (default: \"World of Warcraft\")
    --port <PORT>                      Preferred localhost IPC port (default: 19730)
    --discovery-file <PATH>            Override daemon.json discovery file path
    --interactive                      Start in Interactive uplink mode (default: ReadOnly)
    --focus-on-command                 Bring WoW forward before sending game commands (default: off)
    --readonly                         Start in ReadOnly mode (default)
    --input-method <unicode|clipboard> Uplink text injection method (default: unicode on Windows, clipboard on macOS)
    --no-tray                          Disable system tray / menu bar UI (headless mode)
    --no-lock                          Disable single-instance lock file
    --fps <1..240>                     Target optical capture polling FPS (default: 60)
    --synthetic-drop-chunk             In synthetic mode, drop one chunk on demo:large to test SACK
    --log-level <LEVEL>                Log filter (error|warn|info|debug|trace, default: info)
    -h, --help                         Print help information
    -V, --version                      Print version"
}

pub fn parse_args<I, S>(args: I) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut cfg = DaemonConfig::default();
    let mut iter = args.into_iter().map(Into::into);
    let _program = iter.next();

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(CliAction::PrintHelp),
            "-V" | "--version" => return Ok(CliAction::PrintVersion),
            "--capture" => {
                let v = iter
                    .next()
                    .ok_or_else(|| "--capture requires a value (auto|native|synthetic)".to_string())?;
                cfg.capture_kind = match v.to_ascii_lowercase().as_str() {
                    "auto" => CaptureBackendKind::Auto,
                    "native" => CaptureBackendKind::Native,
                    "synthetic" => CaptureBackendKind::Synthetic,
                    other => {
                        return Err(format!(
                            "invalid --capture '{other}', expected auto|native|synthetic"
                        ));
                    }
                };
            }
            "--window-title" => {
                cfg.window_title = iter
                    .next()
                    .ok_or_else(|| "--window-title requires a value".to_string())?;
            }
            "--port" => {
                let v = iter
                    .next()
                    .ok_or_else(|| "--port requires a port number".to_string())?;
                cfg.ipc_port = v
                    .parse::<u16>()
                    .map_err(|_| format!("invalid --port '{v}'"))?;
            }
            "--discovery-file" => {
                let v = iter
                    .next()
                    .ok_or_else(|| "--discovery-file requires a path".to_string())?;
                cfg.discovery_path = Some(PathBuf::from(v));
            }
            "--interactive" => cfg.uplink_mode = UplinkMode::Interactive,
            "--focus-on-command" => cfg.focus_on_command = true,
            "--readonly" => cfg.uplink_mode = UplinkMode::ReadOnly,
            "--input-method" => {
                let v = iter.next().ok_or_else(|| {
                    "--input-method requires a value (clipboard|unicode)".to_string()
                })?;
                cfg.input_method = match v.to_ascii_lowercase().as_str() {
                    "clipboard" => InputMethod::Clipboard,
                    "unicode" => InputMethod::Unicode,
                    other => {
                        return Err(format!(
                            "invalid --input-method '{other}', expected clipboard|unicode"
                        ));
                    }
                };
            }
            "--no-tray" => cfg.no_tray = true,
            "--no-lock" => cfg.no_lock = true,
            "--synthetic-drop-chunk" => cfg.synthetic_drop_chunk = true,
            "--fps" => {
                let v = iter
                    .next()
                    .ok_or_else(|| "--fps requires an integer".to_string())?;
                let fps = v
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --fps '{v}'"))?;
                if fps == 0 || fps > 240 {
                    return Err("--fps must be between 1 and 240".to_string());
                }
                cfg.target_fps = fps;
            }
            "--log-level" => {
                cfg.log_level = iter
                    .next()
                    .ok_or_else(|| "--log-level requires a level".to_string())?;
            }
            other => {
                return Err(format!("unknown argument '{other}' (use --help for usage)"));
            }
        }
    }

    Ok(CliAction::Run(cfg))
}
