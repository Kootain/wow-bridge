#!/usr/bin/env python3
"""Zero-config one-click deploy for Windows & macOS.

Defaults (all enabled automatically):
  1. Prompt once for World of Warcraft directory -> saved to .deploy.local.json (gitignored)
  2. Stop existing wow-domains-daemon / wow-bridge-daemon
  3. Build wow-domains-daemon (cargo --release)
  4. Install Layer 1 (WowBridge) + Layer 2 (WowBridgeDomains_*) into _forever_/Interface/AddOns
  5. Update Python SDKs (wow-bridge + wow-bridge-domains) via uv or pip
  6. Start wow-domains-daemon in background with --focus-on-command enabled
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import shutil
import subprocess
import sys
import time
from pathlib import Path

IS_WINDOWS = platform.system() == "Windows"
IS_MACOS = platform.system() == "Darwin"

FLAVOR = "_forever_"
DOMAINS_ROOT = Path(__file__).resolve().parent.parent
WORKSPACE_ROOT = DOMAINS_ROOT.parent
BRIDGE_ROOT = WORKSPACE_ROOT / "wow-bridge"
LOCAL_CONFIG = DOMAINS_ROOT / ".deploy.local.json"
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


def find_uv() -> str | None:
    uv = shutil.which("uv")
    if uv:
        return uv
    exe = "uv.exe" if IS_WINDOWS else "uv"
    for base in (Path.home() / ".local" / "bin", Path.home() / ".cargo" / "bin"):
        candidate = base / exe
        if candidate.is_file():
            return str(candidate)
    return None


def resolve_addons_dir_from_input(raw: str) -> Path | None:
    """Accept WoW root dir, _forever_ dir, Interface dir, or Interface/AddOns dir."""
    cleaned = raw.strip().strip('"').strip("'")
    if not cleaned:
        return None
    base = Path(cleaned).expanduser()
    candidates = [
        base / FLAVOR / "Interface" / "AddOns",
        base / "Interface" / "AddOns",
        base / "AddOns",
        base,
    ]
    for path in candidates:
        if path.is_dir() and path.name.lower() == "addons":
            return path.resolve()
    # Allow creating Interface/AddOns if user passed a valid WoW root containing _forever_
    flavor_dir = base / FLAVOR
    if flavor_dir.is_dir():
        addons = flavor_dir / "Interface" / "AddOns"
        addons.mkdir(parents=True, exist_ok=True)
        return addons.resolve()
    return None


def guess_wow_dir() -> str:
    if IS_WINDOWS:
        candidates = [
            Path("E:/World of Warcraft"),
            Path("D:/World of Warcraft"),
            Path("C:/Program Files (x86)/World of Warcraft"),
            Path("C:/World of Warcraft"),
            Path("F:/World of Warcraft"),
        ]
    elif IS_MACOS:
        candidates = [
            Path("/Applications/World of Warcraft"),
            Path.home() / "Applications" / "World of Warcraft",
        ]
        volumes = Path("/Volumes")
        if volumes.is_dir():
            for vol in sorted(volumes.iterdir()):
                candidates.append(vol / "World of Warcraft")
    else:
        candidates = [Path.home() / "Games" / "World of Warcraft"]

    for c in candidates:
        if (c / FLAVOR).is_dir():
            return str(c)
    return ""


def load_or_prompt_addons_dir(*, reset: bool) -> Path:
    if not reset and LOCAL_CONFIG.is_file():
        try:
            saved = json.loads(LOCAL_CONFIG.read_text(encoding="utf-8"))
            wow_dir = str(saved.get("wow_dir") or "")
            addons = resolve_addons_dir_from_input(wow_dir)
            if addons is not None:
                log("CONFIG", f"Using saved WoW path ({LOCAL_CONFIG.name}): {addons}")
                return addons
            log("CONFIG", f"Saved WoW path is no longer valid: {wow_dir!r}")
        except (OSError, ValueError):
            log("CONFIG", f"Could not read {LOCAL_CONFIG.name}; re-prompting.")

    suggested = guess_wow_dir()
    example = r"E:\World of Warcraft" if IS_WINDOWS else "/Applications/World of Warcraft"
    print("")
    print(f"首次配置：请输入 World of Warcraft 安装目录（例如 {example}）")
    while True:
        prompt = f"WoW 目录 [回车使用 {suggested}]: " if suggested else "WoW 目录: "
        try:
            entered = input(prompt).strip()
        except EOFError as exc:
            raise SystemExit("ERROR: 非交互终端且未找到 .deploy.local.json，请先交互运行一次配置 WoW 目录。") from exc
        raw = entered or suggested
        addons = resolve_addons_dir_from_input(raw)
        if addons is not None:
            LOCAL_CONFIG.write_text(
                json.dumps({"wow_dir": raw, "addons_dir": str(addons)}, ensure_ascii=False, indent=2) + "\n",
                encoding="utf-8",
            )
            log("CONFIG", f"Saved WoW path to {LOCAL_CONFIG} (ignored by git)")
            return addons
        print(f"未在 `{raw}` 下找到 `{FLAVOR}/Interface/AddOns`，请重新输入正确的 World of Warcraft 目录。")


def stop_existing_daemons(*, dry_run: bool) -> None:
    targets = ["wow-domains-daemon", "wow-bridge-daemon"]
    log("STOP", f"Stopping any running {', '.join(targets)}...")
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


def _install_one_addon(src: Path, dst: Path, *, dry_run: bool) -> int:
    files = sum(1 for p in src.rglob("*") if p.is_file())
    if dry_run:
        log("ADDON", f"[dry-run] {src.name} ({files} files) -> {dst}")
        return files
    if dst.exists() or dst.is_symlink():
        _remove_path(dst)
    shutil.copytree(src, dst)
    log("ADDON", f"Installed {src.name} ({files} files) -> {dst}")
    return files


def install_addons(addons_dir: Path, *, dry_run: bool) -> None:
    installed: list[str] = []

    for legacy in sorted(addons_dir.glob("WowDomains_*")):
        if legacy.is_dir() or legacy.is_symlink():
            log("CLEAN", f"Removing legacy {legacy.name}")
            if not dry_run:
                _remove_path(legacy)

    base_addon = BRIDGE_ROOT / "addon" / "WowBridge"
    if (base_addon / "WowBridge.toc").is_file():
        _install_one_addon(base_addon, addons_dir / "WowBridge", dry_run=dry_run)
        installed.append("WowBridge")

    for entry in sorted((DOMAINS_ROOT / "addon").iterdir()):
        if entry.is_dir() and (entry / f"{entry.name}.toc").is_file():
            _install_one_addon(entry, addons_dir / entry.name, dry_run=dry_run)
            installed.append(entry.name)

    log("ADDON", f"Installed {len(installed)} addons into {addons_dir}: {', '.join(installed)}")


def _sdk_python_targets() -> list[Path]:
    targets: list[Path] = []
    seen: set[Path] = set()

    def add(py: Path) -> None:
        if py.is_file():
            resolved = py.resolve()
            if resolved not in seen:
                seen.add(resolved)
                targets.append(py)

    # Prefer wow-ah-collector venv when present alongside wow-bridge-domains
    ah_venv = WORKSPACE_ROOT / "wow-ah" / "wow-ah-collector" / ".venv"
    add(ah_venv / ("Scripts/python.exe" if IS_WINDOWS else "bin/python"))
    add(Path(sys.executable))
    return targets


def install_python_sdks(*, dry_run: bool) -> None:
    sdks = [p for p in (BRIDGE_ROOT / "sdk" / "python", DOMAINS_ROOT / "sdk" / "python") if p.is_dir()]
    if not sdks:
        return
    uv = find_uv()
    for py in _sdk_python_targets():
        if uv:
            cmd = [uv, "pip", "install", "--python", str(py), "--no-build-isolation"]
        else:
            has_pip = subprocess.run(
                [str(py), "-m", "pip", "--version"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                check=False,
            ).returncode == 0
            if not has_pip:
                log("SDK", f"Skipping {py} (neither uv nor pip available)")
                continue
            cmd = [str(py), "-m", "pip", "install", "--no-build-isolation"]
        for sdk in sdks:
            cmd.extend(["-e", str(sdk)])
        log("SDK", "Running: " + " ".join(cmd))
        if not dry_run:
            subprocess.run(cmd, check=True)


def start_daemon(*, dry_run: bool) -> None:
    if not dry_run and not DAEMON_BIN.is_file():
        raise SystemExit(f"ERROR: Daemon binary not found at {DAEMON_BIN}.")

    cmd = [str(DAEMON_BIN), "--focus-on-command"]
    log("START", f"Launching daemon: {' '.join(cmd)}")
    if dry_run:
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
        log("START", f"Daemon logs -> {out_log}")

    time.sleep(1.2)
    rc = proc.poll()
    if rc is not None:
        raise SystemExit(f"ERROR: wow-domains-daemon exited immediately with code {rc}.")
    log("OK", f"wow-domains-daemon is running (PID {proc.pid}, focus-on-command ON).")


def main() -> int:
    parser = argparse.ArgumentParser(
        description="一键部署 wow-bridge-domains（编译 + 装 _forever_ 插件 + 更新 Python SDK + 自动切前台启动 daemon）。"
    )
    parser.add_argument("--reset-config", action="store_true", help="重新输入并保存 World of Warcraft 目录。")
    parser.add_argument("--skip-build", action="store_true", help="跳过 cargo 编译，仅更新插件/SDK 并重启 daemon。")
    parser.add_argument("--dry-run", action="store_true", help="仅预览执行步骤，不实际修改。")
    args = parser.parse_args()

    log("INFO", f"OS={platform.system()} | Repo={DOMAINS_ROOT}")
    addons_dir = load_or_prompt_addons_dir(reset=args.reset_config)
    stop_existing_daemons(dry_run=args.dry_run)
    if not args.skip_build:
        build_daemon(dry_run=args.dry_run)
    install_addons(addons_dir, dry_run=args.dry_run)
    install_python_sdks(dry_run=args.dry_run)
    start_daemon(dry_run=args.dry_run)
    log("DONE", "部署完成！如 WoW 已开启，请在游戏内输入 /reload 加载最新插件。")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
