"""Remember the WoW window that the daemon observed in the foreground."""

from __future__ import annotations

import ctypes
import ntpath
import os
import sys
from ctypes import wintypes

_IS_WIN = sys.platform == "win32"
_IS_MAC = sys.platform == "darwin"
_WOW_BUNDLE_ID = "com.blizzard.worldofwarcraft"
_WOW_EXECUTABLES = {"wow.exe", "wowclassic.exe", "wowt.exe", "wowclassict.exe", "wow-64.exe"}
_PROCESS_QUERY_LIMITED_INFORMATION = 0x1000

if _IS_MAC:
    from AppKit import NSRunningApplication, NSWorkspace

if _IS_WIN:
    _user32 = ctypes.WinDLL("user32")
    _kernel32 = ctypes.WinDLL("kernel32")

    _get_foreground = _user32.GetForegroundWindow
    _get_foreground.argtypes = ()
    _get_foreground.restype = wintypes.HWND

    _set_foreground = _user32.SetForegroundWindow
    _set_foreground.argtypes = (wintypes.HWND,)
    _set_foreground.restype = wintypes.BOOL

    _get_window_thread_process_id = _user32.GetWindowThreadProcessId
    _get_window_thread_process_id.argtypes = (wintypes.HWND, ctypes.POINTER(wintypes.DWORD))
    _get_window_thread_process_id.restype = wintypes.DWORD

    _open_process = _kernel32.OpenProcess
    _open_process.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
    _open_process.restype = wintypes.HANDLE

    _query_process_image = _kernel32.QueryFullProcessImageNameW
    _query_process_image.argtypes = (
        wintypes.HANDLE, wintypes.DWORD, wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD),
    )
    _query_process_image.restype = wintypes.BOOL

    _close_handle = _kernel32.CloseHandle
    _close_handle.argtypes = (wintypes.HANDLE,)
    _close_handle.restype = wintypes.BOOL


def _window_pid(hwnd: int) -> int:
    pid = wintypes.DWORD()
    if _get_window_thread_process_id(hwnd, ctypes.byref(pid)):
        return pid.value
    return 0


def _is_wow_process(pid: int) -> bool:
    if not pid:
        return False
    process = _open_process(_PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
    if not process:
        return False
    try:
        path = ctypes.create_unicode_buffer(32768)
        length = wintypes.DWORD(len(path))
        if not _query_process_image(process, 0, path, ctypes.byref(length)):
            return False
        return ntpath.basename(path.value).casefold() in _WOW_EXECUTABLES
    finally:
        _close_handle(process)


class WowForeground:
    """Track an exact game window and return focus only from this overlay."""

    def __init__(self) -> None:
        self._target: tuple[int, int] | None = None

    def observe(self, foreground_ok: bool) -> None:
        """Remember a foreground game window confirmed by daemon telemetry."""
        if not _IS_WIN or not foreground_ok:
            return
        hwnd = _get_foreground()
        if not hwnd:
            return
        pid = _window_pid(hwnd)
        if (hwnd, pid) != self._target and _is_wow_process(pid) and _get_foreground() == hwnd:
            self._target = (hwnd, pid)

    def is_foreground(self) -> bool:
        """Check which application will receive keyboard input."""
        if _IS_MAC:
            front = NSWorkspace.sharedWorkspace().frontmostApplication()
            return front is not None and front.bundleIdentifier() == _WOW_BUNDLE_ID
        if not _IS_WIN:
            return True
        if self._target is None:
            return False
        hwnd, pid = self._target
        return _get_foreground() == hwnd and _window_pid(hwnd) == pid

    def restore(self, overlay_hwnd: int) -> bool:
        """Return focus to WoW only while this overlay owns the foreground."""
        if _IS_MAC:
            workspace = NSWorkspace.sharedWorkspace()
            games = NSRunningApplication.runningApplicationsWithBundleIdentifier_(_WOW_BUNDLE_ID)
            front = workspace.frontmostApplication()
            if len(games) != 1 or front is None or front.processIdentifier() != os.getpid():
                return False
            return bool(games[0].activateWithOptions_(0))
        if not _IS_WIN or self._target is None or not overlay_hwnd:
            return False
        if _get_foreground() != overlay_hwnd or _window_pid(overlay_hwnd) != os.getpid():
            return False

        hwnd, pid = self._target
        if _window_pid(hwnd) != pid or not _is_wow_process(pid):
            return False
        if _get_foreground() != overlay_hwnd:
            return False
        return bool(_set_foreground(hwnd))
