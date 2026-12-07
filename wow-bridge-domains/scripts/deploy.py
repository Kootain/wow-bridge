#!/usr/bin/env python3
"""One-click build, WoW addon install, and daemon launcher for Windows & macOS.

Typical usage:
    python scripts/deploy.py                   # Stop old daemon -> cargo build -> install addons -> start daemon
    python scripts/deploy.py --foreground      # Run daemon in the current console (--no-tray)
    python scripts/deploy.py --skip-build      # Re-install addons & restart daemon without rebuilding
    python scripts/deploy.py --no-start        # Build & install addons only
    python scripts/deploy.py --include-demo    # Also install WowBridgeDemo & WowBridgeDomains_DemoApp
    python scripts/deploy.py -- --focus-on-command   # Pass extra flags to wow-domains-daemon
"""

from __future__ import annotations

import argparse
import os
import platform
import shutil
import subprocess
import sys
import time
from pathlib import Path

IS_WINDOWS = platform.system() == "Windows"
IS_MACOS = platform.system() == "Darwin"

DOMAINS_ROOT = Path(__file__).resolve().parent.parent
BRIDGE_ROOT = DOMAINS_ROOT.parent / "wow-bridge"
DAEMON_MANIFEST = DOMAINS_ROOT / "daemon" / "Cargo.toml"
DAEMON_BIN_NAME = "wow-domains-daemon.exe" if IS_WINDOWS else "wow-domains-daemon"
DAEMON_BIN = DOMAINS_ROOT / "daemon" / "target" / "release" / DAEMON_BIN_NAME


def log(tag: str, message: str) -> None:
    print(f"[{tag}] {message}", flush=True)


def find_cargo() -> str:
    cargo = shutil.which("cargo")
    if cargo:
        return cargo
    fallback = Path.home() / ".cargo" / "bin" / ("cargo.exe" if IS_WINDOWS else "cargo")
    if fallback.is_file():
        return str(fallback)
    raise SystemExit("ERROR: `cargo` not found. Install Rust toolchain first (https://rustup.rs).")


def find_addons_dir(explicit: str, flavor: str) -> Path:
    if explicit:
        path = Path(explicit).expanduser()
        if not path.is_dir():
            raise SystemExit(f"ERROR: Specified --addons-dir does not exist: {path}")
        return path

    env_dir = os.environ.get("WOW_ADDONS_DIR", "").strip()
    if env_dir:
        path = Path(env_dir).expanduser()
        if path.is_dir():
            return path

    candidates: list[Path] = []
    if IS_WINDOWS:
        for base in (
            Path("E:/World of Warcraft"),
            Path("D:/World of Warcraft"),
            Path("C:/Program Files (x86)/World of Warcraft"),
            Path("C:/World of Warcraft"),
            Path("F:/World of Warcraft"),
        ):
            candidates.append(base / flavor / "Interface" / "AddOns")
    elif IS_MACOS:
        candidates.extend(
            [
                Path("/Applications/World of Warcraft") / flavor / "Interface" / "AddOns",
                Path.home() / "Applications" / "World of Warcraft" / flavor / "Interface" / "AddOns",
            ]
        )
        volumes = Path("/Volumes")
        if volumes.is_dir():
            for vol in sorted(volumes.iterdir()):
                candidates.append(vol / "World of Warcraft" / flavor / "Interface" / "AddOns")
    else:
        candidates.append(Path.home() / "Games" / "World of Warcraft" / flavor / "Interface" / "AddOns")

    for candidate in candidates:
        if candidate.is_dir():
            return candidate

    checked = "\n  - ".join(str(c) for c in candidates)
    raise SystemExit(
        f"ERROR: Could not auto-detect World of Warcraft AddOns directory for flavor '{flavor}'.\n"
        f"Checked:\n  - {checked}\n"
        f"Pass --addons-dir <path> or set WOW_ADDONS_DIR."
    )


def stop_existing_daemons(*, dry_run: bool) -> None:
    targets = ["wow-domains-daemon", "wow-bridge-daemon"]
    log("STOP", f"Stopping any running {', '.join(targets)} processes...")
    if dry_run:
        return

    if IS_WINDOWS:
        for name in targets:
            exe = f"{name}.exe"
            res = subprocess.run(
                ["taskkill", "/IM", exe, "/F"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                check=False,
            )
            if res.returncode == 0:
                log("STOP", f"Stopped {exe}")
    else:
        for name in targets:
            res = subprocess.run(["pkill", "-x", name], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
            if res.returncode == 0:
                log("STOP", f"Sent SIGTERM to {name}")
        time.sleep(0.6)
        for name in targets:
            subprocess.run(["pkill", "-9", "-x", name], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
    time.sleep(0.5)


def build_daemon(*, dry_run: bool) -> None:
    cargo = find_cargo()
    cmd = [
        cargo,
        "build",
        "--manifest-path",
        str(DAEMON_MANIFEST),
        "--release",
        "--bin",
        "wow-domains-daemon",
    ]
    log("BUILD", "Running: " + " ".join(cmd))
    if dry_run:
        return
    subprocess.run(cmd, cwd=str(DOMAINS_ROOT), check=True)
    if not DAEMON_BIN.is_file():
        raise SystemExit(f"ERROR: Build finished but binary not found at {DAEMON_BIN}")
    log("BUILD", f"Built {DAEMON_BIN}")


def _remove_path(path: Path) -> None:
    if path.is_symlink() or path.is_file():
        path.unlink()
    elif path.is_dir():
        shutil.rmtree(path)


def _install_one_addon(src: Path, dst: Path, *, use_symlink: bool, dry_run: bool) -> int:
    files = sum(1 for p in src.rglob("*") if p.is_file())
    mode = "SYMLINK" if use_symlink else "COPY"
    if dry_run:
        log("ADDON", f"[dry-run {mode}] {src.name} ({files} files) -> {dst}")
        return files
    if dst.exists() or dst.is_symlink():
        _remove_path(dst)
    if use_symlink:
        os.symlink(src, dst, target_is_directory=True)
    else:
        shutil.copytree(src, dst)
    log("ADDON", f"[{mode}] {src.name} ({files} files) -> {dst}")
    return files


def install_addons(addons_dir: Path, *, include_demo: bool, use_symlink: bool, dry_run: bool) -> list[str]:
    installed: list[str] = []

    # Clean legacy WowDomains_* directories to avoid duplicate entries in WoW
    for legacy in sorted(addons_dir.glob("WowDomains_*")):
        if legacy.is_dir() or legacy.is_symlink():
            log("CLEAN", f"Removing legacy {legacy.name}")
            if not dry_run:
                _remove_path(legacy)

    # 1. Layer 1 base addon: WowBridge
    base_addon = BRIDGE_ROOT / "addon" / "WowBridge"
    if (base_addon / "WowBridge.toc").is_file():
        _install_one_addon(base_addon, addons_dir / "WowBridge", use_symlink=use_symlink, dry_run=dry_run)
        installed.append("WowBridge")
    else:
        log("WARN", f"Layer 1 base addon not found at {base_addon}; skipping WowBridge.")

    if include_demo:
        demo_l1 = BRIDGE_ROOT / "examples" / "WowBridgeDemo"
        if (demo_l1 / "WowBridgeDemo.toc").is_file():
            _install_one_addon(demo_l1, addons_dir / "WowBridgeDemo", use_symlink=use_symlink, dry_run=dry_run)
            installed.append("WowBridgeDemo")

    # 2. Layer 2 domain addons (every folder in addon/ containing <name>.toc)
    domain_addon_root = DOMAINS_ROOT / "addon"
    for entry in sorted(domain_addon_root.iterdir()):
        if not entry.is_dir():
            continue
        toc = entry / f"{entry.name}.toc"
        if toc.is_file():
            _install_one_addon(entry, addons_dir / entry.name, use_symlink=use_symlink, dry_run=dry_run)
            installed.append(entry.name)

    if include_demo:
        demo_l2 = DOMAINS_ROOT / "examples" / "WowBridgeDomains_DemoApp"
        if (demo_l2 / "WowBridgeDomains_DemoApp.toc").is_file():
            _install_one_addon(
                demo_l2, addons_dir / "WowBridgeDomains_DemoApp", use_symlink=use_symlink, dry_run=dry_run
            )
            installed.append("WowBridgeDomains_DemoApp")

    log("ADDON", f"Installed {len(installed)} addons into {addons_dir}: {', '.join(installed)}")
    return installed


def install_python_sdks(*, dry_run: bool) -> None:
    targets: list[Path] = []
    if (BRIDGE_ROOT / "sdk" / "python").is_dir():
        targets.append(BRIDGE_ROOT / "sdk" / "python")
    if (DOMAINS_ROOT / "sdk" / "python").is_dir():
        targets.append(DOMAINS_ROOT / "sdk" / "python")
    if not targets:
        log("SDK", "No Python SDK directories found; skipping.")
        return
    cmd = [sys.executable, "-m", "pip", "install", "--no-build-isolation"]
    for t in targets:
        cmd.extend(["-e", str(t)])
    log("SDK", "Running: " + " ".join(cmd))
    if not dry_run:
        subprocess.run(cmd, check=True)


def start_daemon(*, foreground: bool, daemon_args: list[str], dry_run: bool) -> None:
    if not dry_run and not DAEMON_BIN.is_file():
        raise SystemExit(
            f"ERROR: Daemon binary not found at {DAEMON_BIN}. Run without --skip-build first."
        )

    args = list(daemon_args)
    if foreground and "--no-tray" not in args:
        args.insert(0, "--no-tray")

    cmd = [str(DAEMON_BIN), *args]
    mode_label = "foreground" if foreground else "background"
    log("START", f"Launching daemon ({mode_label}): {' '.join(cmd)}")
    if dry_run:
        return

    if foreground:
        subprocess.run(cmd, cwd=str(DOMAINS_ROOT), check=False)
        return

    if IS_WINDOWS:
        creationflags = (
            getattr(subprocess, "DETACHED_PROCESS", 0)
            | getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)
            | getattr(subprocess, "CREATE_NO_WINDOW", 0)
        )
        proc = subprocess.Popen(
            cmd,
            cwd=str(DOMAINS_ROOT),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            creationflags=creationflags,
            close_fds=True,
        )
    else:
        log_dir = Path.home() / "Library" / "Logs" / "wow-bridge"
        log_dir.mkdir(parents=True, exist_ok=True)
        out_log = log_dir / "wow-domains-daemon.out.log"
        handle = open(out_log, "ab")
        proc = subprocess.Popen(
            cmd,
            cwd=str(DOMAINS_ROOT),
            stdin=subprocess.DEVNULL,
            stdout=handle,
            stderr=subprocess.STDOUT,
            start_new_session=True,
            close_fds=True,
        )
        handle.close()
        log("START", f"Daemon stdout/stderr redirected to {out_log}")

    time.sleep(1.2)
    rc = proc.poll()
    if rc is not None:
        raise SystemExit(f"ERROR: wow-domains-daemon exited immediately with code {rc}.")
    log("OK", f"wow-domains-daemon is running (PID {proc.pid}).")


def parse_cli(argv: list[str]) -> tuple[argparse.Namespace, list[str]]:
    if "--" in argv:
        split = argv.index("--")
        own_argv, daemon_args = argv[:split], argv[split + 1 :]
    else:
        own_argv, daemon_args = argv, []

    parser = argparse.ArgumentParser(
        description="Build wow-domains-daemon, install WoW addons (WowBridge + WowBridgeDomains_*), and launch daemon on Windows & macOS."
    )
    parser.add_argument("--flavor", default="_forever_", help="WoW flavor folder (default: _forever_, e.g. _retail_, _classic_).")
    parser.add_argument("--addons-dir", default="", help="Explicit path to WoW Interface/AddOns (auto-detected if omitted).")
    parser.add_argument("--include-demo", action="store_true", help="Also install WowBridgeDemo and WowBridgeDomains_DemoApp.")
    parser.add_argument("--symlink", action="store_true", help="Symlink addon folders instead of copying (for active Lua dev).")
    parser.add_argument("--skip-build", action="store_true", help="Skip cargo release build.")
    parser.add_argument("--skip-addons", action="store_true", help="Skip installing WoW addons.")
    parser.add_argument("--install-sdk", action="store_true", help="Also pip install -e the Python SDKs into the active Python.")
    parser.add_argument("--no-stop", action="store_true", help="Do not stop existing daemon processes first.")
    parser.add_argument("--no-start", action="store_true", help="Build and install without launching the daemon.")
    parser.add_argument("--foreground", action="store_true", help="Run daemon in the foreground console (adds --no-tray).")
    parser.add_argument("--dry-run", action="store_true", help="Show planned actions without modifying files or processes.")
    parsed, extra_args = parser.parse_known_args(own_argv)
    return parsed, [*extra_args, *daemon_args]


def main() -> int:
    args, daemon_args = parse_cli(sys.argv[1:])
    log("INFO", f"OS={platform.system()} | Repo={DOMAINS_ROOT}")

    addons_dir = None if args.skip_addons else find_addons_dir(args.addons_dir, args.flavor)

    if not args.no_stop and (not args.skip_build or not args.no_start):
        stop_existing_daemons(dry_run=args.dry_run)

    if not args.skip_build:
        build_daemon(dry_run=args.dry_run)

    if addons_dir is not None:
        install_addons(
            addons_dir,
            include_demo=args.include_demo,
            use_symlink=args.symlink,
            dry_run=args.dry_run,
        )

    if args.install_sdk:
        install_python_sdks(dry_run=args.dry_run)

    if not args.no_start:
        start_daemon(foreground=args.foreground, daemon_args=daemon_args, dry_run=args.dry_run)

    if addons_dir is not None:
        log("DONE", "If WoW is already running, type /reload in-game to load the updated addons.")
    else:
        log("DONE", "Deployment complete.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
