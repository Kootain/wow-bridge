//! Single-binary singleton daemon (`wow-domains-daemon.exe`) combining Layer 1 `wb-daemon`
//! with the Layer 2 `WowDomainsExtension`.

use std::process::ExitCode;

use tokio::sync::oneshot;
use tracing::{error, info, warn};
use wb_daemon::logging::{init_logging, resolve_log_dir};
use wb_daemon::{
    parse_args, run_daemon_with_extension, usage_text, CliAction, DaemonConfig,
};
use wb_ipc::resolve_discovery_path;
use wb_tray::{create_native_tray, HeadlessTray};
use wb_types::tray::TrayController;
use wd_core::WowDomainsExtension;

fn run_headless(config: DaemonConfig) -> ExitCode {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("failed to start tokio runtime: {e}");
            return ExitCode::FAILURE;
        }
    };

    let result = rt.block_on(async move {
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                info!("Ctrl+C received");
                let _ = shutdown_tx.send(());
            }
        });
        run_daemon_with_extension(
            config,
            Box::new(HeadlessTray),
            None,
            shutdown_rx,
            None,
            Some(Box::new(WowDomainsExtension::new())),
        )
        .await
    });

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!(error = %e, "daemon exited with error");
            eprintln!("wow-domains-daemon error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_with_tray(config: DaemonConfig) -> ExitCode {
    match create_native_tray() {
        Ok((native_tray, tray_loop, tray_rx)) => {
            let tray_box: Box<dyn TrayController> = Box::new(native_tray);
            let worker = std::thread::Builder::new()
                .name("wd-daemon-runtime".into())
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_multi_thread()
                        .enable_all()
                        .build()
                        .expect("tokio runtime");
                    rt.block_on(async move {
                        let (shutdown_tx, shutdown_rx) = oneshot::channel();
                        tokio::spawn(async move {
                            if tokio::signal::ctrl_c().await.is_ok() {
                                let _ = shutdown_tx.send(());
                            }
                        });
                        if let Err(e) = run_daemon_with_extension(
                            config,
                            tray_box,
                            Some(tray_rx),
                            shutdown_rx,
                            None,
                            Some(Box::new(WowDomainsExtension::new())),
                        )
                        .await
                        {
                            error!(error = %e, "daemon runtime exited with error");
                        }
                    });
                });

            if let Err(e) = worker {
                eprintln!("failed to spawn daemon thread: {e}");
                return ExitCode::FAILURE;
            }

            if let Err(e) = tray_loop.run() {
                error!(error = %e, "native tray loop failed");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            warn!(error = %e, "native tray unavailable; falling back to HeadlessTray");
            run_headless(config)
        }
    }
}

/// Normalize `--synthetic` shorthand into `--capture synthetic` before delegating to `wb_daemon::parse_args`.
fn normalize_args(args: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for arg in args {
        if arg == "--synthetic" {
            out.push("--capture".to_string());
            out.push("synthetic".to_string());
        } else {
            out.push(arg);
        }
    }
    out
}

fn main() -> ExitCode {
    let norm = normalize_args(std::env::args());
    let config = match parse_args(norm) {
        Ok(CliAction::Run(cfg)) => cfg,
        Ok(CliAction::PrintHelp) => {
            println!(
                "{}\n    --synthetic                        Shorthand for --capture synthetic",
                usage_text().replace("wow-bridge-daemon", "wow-domains-daemon")
            );
            return ExitCode::SUCCESS;
        }
        Ok(CliAction::PrintVersion) => {
            println!("wow-domains-daemon {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(msg) => {
            eprintln!(
                "argument error: {msg}\n\n{}",
                usage_text().replace("wow-bridge-daemon", "wow-domains-daemon")
            );
            return ExitCode::from(2);
        }
    };

    let disc_path = config
        .discovery_path
        .clone()
        .or_else(|| resolve_discovery_path().ok());
    let log_dir = disc_path.as_deref().map(resolve_log_dir);
    init_logging(&config.log_level, log_dir.as_deref());

    if config.no_tray {
        run_headless(config)
    } else {
        run_with_tray(config)
    }
}
