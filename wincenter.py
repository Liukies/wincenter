# -*- coding: utf-8 -*-
"""WinCenter - 窗口居中与尺寸工具

功能
  * 列出当前所有可见窗口，支持按标题 / 进程名搜索
  * 把选中窗口居中到它所在显示器的工作区（自动避开任务栏）
  * 手动输入宽高（例如 1200 x 800），或拖动比例滑块
  * 撤销上一步操作
  * 可自定义的全局热键

依赖：pywin32
"""

from __future__ import annotations

import ctypes
import json
import os
import queue
import sys
import threading
import time
import winreg
from ctypes import wintypes

import tkinter as tk
from tkinter import ttk
from tkinter import font as tkfont

try:
    import win32con
    import win32gui
    import win32process
except ImportError:  # pragma: no cover
    _msg = "缺少依赖 pywin32。\n\n请先运行：\n    pip install pywin32"
    try:
        ctypes.windll.user32.MessageBoxW(None, _msg, "WinCenter", 0x10)
    except Exception:
        sys.stderr.write(_msg + "\n")
    raise SystemExit(1)

try:
    import pystray
    from PIL import Image as PILImage

    HAS_TRAY = True
except Exception:  # 托盘不是核心功能，缺了也要能跑
    pystray = None
    PILImage = None
    HAS_TRAY = False


APP_NAME = "WinCenter"
APP_TITLE = "窗口居中与尺寸工具"

# 比例滑块的范围（100% = 满工作区）
SCALE_MIN = 10
SCALE_MAX = 100
# 右栏固定宽度：多出来的宽度全给窗口列表，列表才是主体
RIGHT_COL_W = 320
# 拖动时最快多久应用一次（秒）。20fps 足够顺滑，又不至于把 SetWindowPos 打爆
SCALE_APPLY_INTERVAL = 0.05

# --------------------------------------------------------------------------
# Win32 常量
# --------------------------------------------------------------------------
SW_RESTORE = 9
SW_MAXIMIZE = 3
SW_MINIMIZE = 6

SWP_NOZORDER = 0x0004
SWP_NOACTIVATE = 0x0010

MONITOR_DEFAULTTOPRIMARY = 1
MONITOR_DEFAULTTONEAREST = 2

DWMWA_CLOAKED = 14
DWMWA_EXTENDED_FRAME_BOUNDS = 9

PROCESS_QUERY_LIMITED_INFORMATION = 0x1000

GWL_EXSTYLE = -20
WS_EX_TOOLWINDOW = 0x00000080

WM_HOTKEY = 0x0312
WM_QUIT = 0x0012

MOD_ALT = 0x0001
MOD_CONTROL = 0x0002
MOD_SHIFT = 0x0004
MOD_WIN = 0x0008
MOD_NOREPEAT = 0x4000

# 这些窗口类属于系统外壳，列出来只会干扰
SYSTEM_CLASSES = {
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "Windows.UI.Core.CoreWindow",
    "Windows.Internal.Shell.TabProxyWindow",
    "XamlExplorerHostIslandWindow",
    "MultitaskingViewFrame",
    "ForegroundStaging",
    "TaskListThumbnailWnd",
    "NarratorHelperWindow",
    "EdgeUiInputTopWndClass",
    "IME",
    "MSCTFIME UI",
    "Default IME",
    "Windows.UI.Composition.DesktopWindowContentBridge",
    "Windows.UI.Input.InputSite.WindowClass",
    "SysShadow",
    "tooltips_class32",
}

SYSTEM_TITLES = {
    "Program Manager",
    "Windows 输入体验",
    "Microsoft Text Input Application",
    "Windows Shell Experience Host",
    "Windows Default Lock Screen",
}

# --------------------------------------------------------------------------
# DPI：不声明感知等级的话，高缩放屏上算出来的坐标会整体偏移
# --------------------------------------------------------------------------
def enable_dpi_awareness() -> None:
    try:
        ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
        return
    except Exception:
        pass
    try:
        ctypes.windll.shcore.SetProcessDpiAwareness(2)
        return
    except Exception:
        pass
    try:
        ctypes.windll.user32.SetProcessDPIAware()
    except Exception:
        pass


user32 = ctypes.WinDLL("user32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
dwmapi = ctypes.WinDLL("dwmapi", use_last_error=True)

HMONITOR = ctypes.c_void_p


class MONITORINFO(ctypes.Structure):
    _fields_ = [
        ("cbSize", wintypes.DWORD),
        ("rcMonitor", wintypes.RECT),
        ("rcWork", wintypes.RECT),
        ("dwFlags", wintypes.DWORD),
    ]


user32.MonitorFromWindow.argtypes = [wintypes.HWND, wintypes.DWORD]
user32.MonitorFromWindow.restype = HMONITOR
user32.IsIconic.argtypes = [wintypes.HWND]
user32.IsIconic.restype = wintypes.BOOL
user32.IsZoomed.argtypes = [wintypes.HWND]
user32.IsZoomed.restype = wintypes.BOOL
user32.GetMonitorInfoW.argtypes = [HMONITOR, ctypes.POINTER(MONITORINFO)]
user32.GetMonitorInfoW.restype = wintypes.BOOL
user32.SetWindowPos.argtypes = [
    wintypes.HWND, wintypes.HWND, ctypes.c_int, ctypes.c_int,
    ctypes.c_int, ctypes.c_int, wintypes.UINT,
]
user32.SetWindowPos.restype = wintypes.BOOL
user32.RegisterHotKey.argtypes = [wintypes.HWND, ctypes.c_int, wintypes.UINT, wintypes.UINT]
user32.RegisterHotKey.restype = wintypes.BOOL
user32.UnregisterHotKey.argtypes = [wintypes.HWND, ctypes.c_int]
user32.UnregisterHotKey.restype = wintypes.BOOL
user32.GetMessageW.argtypes = [
    ctypes.POINTER(wintypes.MSG), wintypes.HWND, wintypes.UINT, wintypes.UINT,
]
user32.GetMessageW.restype = ctypes.c_int
user32.PeekMessageW.argtypes = [
    ctypes.POINTER(wintypes.MSG), wintypes.HWND, wintypes.UINT, wintypes.UINT, wintypes.UINT,
]
user32.PostThreadMessageW.argtypes = [wintypes.DWORD, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]

kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
kernel32.OpenProcess.restype = wintypes.HANDLE
kernel32.QueryFullProcessImageNameW.argtypes = [
    wintypes.HANDLE, wintypes.DWORD, wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD),
]
kernel32.QueryFullProcessImageNameW.restype = wintypes.BOOL
kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
kernel32.GetCurrentThreadId.restype = wintypes.DWORD

dwmapi.DwmGetWindowAttribute.argtypes = [
    wintypes.HWND, wintypes.DWORD, ctypes.c_void_p, wintypes.DWORD,
]


# --------------------------------------------------------------------------
# 热键按键表
# --------------------------------------------------------------------------
_CANON_KEYS = [
    ("Space", 0x20), ("Enter", 0x0D), ("Tab", 0x09), ("Esc", 0x1B),
    ("Backspace", 0x08), ("Delete", 0x2E), ("Insert", 0x2D),
    ("Home", 0x24), ("End", 0x23), ("PageUp", 0x21), ("PageDown", 0x22),
    ("Left", 0x25), ("Up", 0x26), ("Right", 0x27), ("Down", 0x28),
    ("PrtSc", 0x2C), ("Pause", 0x13),
    ("-", 0xBD), ("=", 0xBB), ("[", 0xDB), ("]", 0xDD), ("\\", 0xDC),
    (";", 0xBA), ("'", 0xDE), (",", 0xBC), (".", 0xBE), ("/", 0xBF), ("`", 0xC0),
]
for _c in "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789":
    _CANON_KEYS.append((_c, ord(_c)))
for _i in range(1, 13):
    _CANON_KEYS.append(("F%d" % _i, 0x70 + _i - 1))

VK_TO_LABEL = {vk: label for label, vk in _CANON_KEYS}
LABEL_TO_VK = {label.lower(): vk for label, vk in _CANON_KEYS}

_KEYSYM_ALIAS = {
    "Return": "Enter", "KP_Enter": "Enter", "Escape": "Esc",
    "BackSpace": "Backspace", "Prior": "PageUp", "Next": "PageDown",
    "Print": "PrtSc", "Scroll_Lock": "Pause", "Sys_Req": "PrtSc",
    "minus": "-", "equal": "=", "bracketleft": "[", "bracketright": "]",
    "backslash": "\\", "semicolon": ";", "apostrophe": "'", "comma": ",",
    "period": ".", "slash": "/", "grave": "`",
    "KP_Add": "=", "KP_Subtract": "-",
}

_MOD_NAMES = [("ctrl", MOD_CONTROL), ("alt", MOD_ALT), ("shift", MOD_SHIFT), ("win", MOD_WIN)]


def format_hotkey(mods: int, vk: int) -> str:
    parts = [name for name, bit in _MOD_NAMES if mods & bit]
    parts.append(VK_TO_LABEL.get(vk, "?%02X" % vk))
    return "+".join(parts)


def parse_hotkey(text: str):
    """'ctrl+alt+c' -> (mods, vk)；解析失败返回 None"""
    if not text:
        return None
    mods = 0
    vk = None
    for raw in text.split("+"):
        token = raw.strip().lower()
        if not token:
            continue
        hit = False
        for name, bit in _MOD_NAMES:
            if token == name:
                mods |= bit
                hit = True
                break
        if hit:
            continue
        if token in LABEL_TO_VK:
            vk = LABEL_TO_VK[token]
        else:
            return None
    if vk is None or mods == 0:
        return None
    return mods, vk


def keysym_to_vk(keysym: str):
    label = _KEYSYM_ALIAS.get(keysym, keysym)
    if len(label) == 1:
        label = label.upper()
    return LABEL_TO_VK.get(label.lower())


def state_to_mods(state: int) -> int:
    mods = 0
    if state & 0x0001:
        mods |= MOD_SHIFT
    if state & 0x0004:
        mods |= MOD_CONTROL
    if state & 0x0008 or state & 0x20000:
        mods |= MOD_ALT
    return mods


# --------------------------------------------------------------------------
# 窗口 / 显示器工具函数
# --------------------------------------------------------------------------
_pid_name_cache: dict[int, str] = {}


def get_process_name(hwnd: int) -> str:
    try:
        _, pid = win32process.GetWindowThreadProcessId(hwnd)
    except Exception:
        return ""
    if not pid:
        return ""
    cached = _pid_name_cache.get(pid)
    if cached is not None:
        return cached
    name = ""
    handle = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
    if handle:
        try:
            buf = ctypes.create_unicode_buffer(512)
            size = wintypes.DWORD(len(buf))
            if kernel32.QueryFullProcessImageNameW(handle, 0, buf, ctypes.byref(size)):
                name = os.path.basename(buf.value)
        finally:
            kernel32.CloseHandle(handle)
    _pid_name_cache[pid] = name
    return name


def is_cloaked(hwnd: int) -> bool:
    """UWP 应用未激活时会留在屏幕上但被 DWM 遮蔽，必须过滤"""
    value = ctypes.c_int(0)
    try:
        res = dwmapi.DwmGetWindowAttribute(
            hwnd, DWMWA_CLOAKED, ctypes.byref(value), ctypes.sizeof(value)
        )
        if res != 0:
            return False
        return value.value != 0
    except Exception:
        return False


def get_window_rect(hwnd: int):
    try:
        return win32gui.GetWindowRect(hwnd)
    except Exception:
        return None


def get_window_state(hwnd: int) -> str:
    """normal / max / min

    注意：pywin32 的 win32gui 里没有 IsZoomed，只有 IsIconic。
    两者都从 user32 直接调，避免被 try/except 悄悄吞掉错误。
    """
    try:
        if user32.IsIconic(hwnd):
            return "min"
        if user32.IsZoomed(hwnd):
            return "max"
    except Exception:
        pass
    return "normal"


def get_monitor_work_area(hwnd: int, nearest: bool = True):
    flag = MONITOR_DEFAULTTONEAREST if nearest else MONITOR_DEFAULTTOPRIMARY
    handle = user32.MonitorFromWindow(hwnd or None, flag)
    if not handle:
        return None
    info = MONITORINFO()
    info.cbSize = ctypes.sizeof(MONITORINFO)
    if not user32.GetMonitorInfoW(handle, ctypes.byref(info)):
        return None
    r = info.rcWork
    return r.left, r.top, r.right, r.bottom


def get_normal_rect(hwnd: int):
    """取窗口「还原后」的矩形。

    最小化时 GetWindowRect 会返回 (-32000,-32000) 和 160x28 这种假数据，
    最大化时返回的是铺满屏幕的尺寸。两种情况都要用 GetWindowPlacement
    里的 rcNormalPosition 才是窗口真实的尺寸。
    """
    try:
        placement = win32gui.GetWindowPlacement(hwnd)
        normal = placement[4]
        if normal[2] > normal[0] and normal[3] > normal[1]:
            return normal
    except Exception:
        pass
    return None


# --------------------------------------------------------------------------
# 隐形边框
#
# Windows 会给「带标准边框」的窗口加一圈看不见的可拖拽边框（约 7~8 像素）。
# GetWindowRect 把它算进尺寸里，但截图和肉眼看到的都没有它，
# 于是同一个窗口有了两个尺寸：
#     程序读到 1220x810  /  实际看得见 1204x802   （差 16x8）
# 无边框窗口（很多自绘标题栏的应用，比如 WorkBuddy）这一圈是 0，所以两边一致。
#
# 用户关心的是「看得见的尺寸」——他截图下来能对上的那个。
# 所以列表里显示、以及用户填写的，一律按可见尺寸算。
# --------------------------------------------------------------------------
_border_cache: dict[int, tuple] = {}


def get_visible_rect(hwnd: int):
    """DWM 认定的可见边界，也就是截图能截到的范围。拿不到返回 None"""
    rect = wintypes.RECT()
    try:
        res = dwmapi.DwmGetWindowAttribute(
            hwnd, DWMWA_EXTENDED_FRAME_BOUNDS,
            ctypes.byref(rect), ctypes.sizeof(rect),
        )
    except Exception:
        return None
    if res != 0:
        return None
    if rect.right <= rect.left or rect.bottom <= rect.top:
        return None
    return (rect.left, rect.top, rect.right, rect.bottom)


def get_frame_borders(hwnd: int, state: str = None):
    """返回隐形边框 (左, 上, 右, 下)；无边框窗口返回 (0,0,0,0)。

    只在窗口处于正常状态时才测量并缓存——最大化时外框和可见边界都是整屏，
    测出来是 0，会把正确的缓存值冲掉。
    """
    if state is None:
        state = get_window_state(hwnd)
    if state == "normal":
        outer = get_window_rect(hwnd)
        visible = get_visible_rect(hwnd)
        if outer and visible:
            borders = (
                visible[0] - outer[0],
                visible[1] - outer[1],
                outer[2] - visible[2],
                outer[3] - visible[3],
            )
            if min(borders) >= 0 and max(borders) <= 64:
                _border_cache[hwnd] = borders
                return borders
    return _border_cache.get(hwnd, (0, 0, 0, 0))


def current_outer_rect(hwnd: int):
    """取窗口当前有意义的外框和状态。

    最小化 / 最大化时 GetWindowRect 给的不是真实尺寸，
    这里统一换成「还原后」的矩形，顺便把状态带出去。
    """
    state = get_window_state(hwnd)
    rect = get_window_rect(hwnd)
    if state in ("min", "max"):
        normal = get_normal_rect(hwnd)
        if normal:
            rect = normal
    return rect, state


def visible_size_of(rect, borders):
    """外框矩形 + 隐形边框 -> 看得见的尺寸"""
    bl, bt, br, bb = borders
    return (rect[2] - rect[0]) - bl - br, (rect[3] - rect[1]) - bt - bb


def enum_windows(hide_system: bool = True, exclude_own: bool = True):
    """返回当前所有可见的顶层窗口（按 Z 序，最前面的在前）"""
    own_pid = os.getpid()
    result = []

    def callback(hwnd, _):
        try:
            if not win32gui.IsWindowVisible(hwnd):
                return True
            if win32gui.GetParent(hwnd):
                return True
            title = win32gui.GetWindowText(hwnd)
            if not title or not title.strip():
                return True
            ex_style = win32gui.GetWindowLong(hwnd, GWL_EXSTYLE)
            if ex_style & WS_EX_TOOLWINDOW:
                return True
            if is_cloaked(hwnd):
                return True
            if hide_system:
                try:
                    cls = win32gui.GetClassName(hwnd)
                except Exception:
                    cls = ""
                if cls in SYSTEM_CLASSES or title in SYSTEM_TITLES:
                    return True
            _, pid = win32process.GetWindowThreadProcessId(hwnd)
            if exclude_own and pid == own_pid:
                return True
            rect, state = current_outer_rect(hwnd)
            if not rect:
                return True
            # rect 是外框（含那圈隐形边框）。对外显示、以及用户填写的，
            # 一律换算成「看得见的尺寸」——这样和截图软件的读数对得上。
            w, h = visible_size_of(rect, get_frame_borders(hwnd, state))
            if w <= 0 or h <= 0:
                return True
            result.append({
                "hwnd": hwnd,
                "title": title,
                "proc": get_process_name(hwnd),
                "rect": rect,
                "w": w,
                "h": h,
                "state": state,
            })
        except Exception:
            pass
        return True

    win32gui.EnumWindows(callback, None)

    # 缓存剪枝。
    # _border_cache 按 hwnd 缓存隐形边框，而 Windows 不会复用已销毁窗口的 hwnd，
    # 实测每开关一轮窗口就多几十条、只涨不降。跑到一定程度就按"当前还活着的窗口"清一遍。
    # _pid_name_cache 正常情况有界（受进程数限制），但 pid 长期会回收复用，也给个上限。
    if len(_border_cache) > 400:
        alive = {w["hwnd"] for w in result}
        for hwnd in [h for h in _border_cache if h not in alive]:
            del _border_cache[hwnd]
    if len(_pid_name_cache) > 1500:
        _pid_name_cache.clear()

    return result


def apply_geometry(hwnd: int, x: int, y: int, w: int, h: int) -> bool:
    """先把窗口从最小化 / 最大化状态还原，再定位改尺寸"""
    state = get_window_state(hwnd)
    if state in ("min", "max"):
        try:
            win32gui.ShowWindow(hwnd, SW_RESTORE)
        except Exception:
            pass
        # 还原动画需要一点时间，立刻 SetWindowPos 会被系统覆盖回去
        time.sleep(0.06)
    ok = bool(user32.SetWindowPos(
        hwnd, None, int(x), int(y), int(w), int(h), SWP_NOZORDER | SWP_NOACTIVATE
    ))
    return ok


# --------------------------------------------------------------------------
# 全局热键：独立线程跑消息循环，结果通过队列回传主线程
# --------------------------------------------------------------------------
class HotkeyThread(threading.Thread):
    def __init__(self, bindings, out_queue: "queue.Queue"):
        super().__init__(daemon=True)
        self.bindings = bindings
        self.out_queue = out_queue
        self.thread_id = None

    def run(self):
        self.thread_id = kernel32.GetCurrentThreadId()
        # 先碰一次消息队列，确保 RegisterHotKey(NULL, ...) 有归属线程
        msg = wintypes.MSG()
        user32.PeekMessageW(ctypes.byref(msg), None, 0, 0, 0)

        registered = []
        for hid, mods, vk in self.bindings:
            if user32.RegisterHotKey(None, hid, mods | MOD_NOREPEAT, vk):
                registered.append(hid)
            else:
                self.out_queue.put(("conflict", hid))

        while True:
            ret = user32.GetMessageW(ctypes.byref(msg), None, 0, 0)
            if ret in (0, -1):
                break
            if msg.message == WM_HOTKEY:
                self.out_queue.put(("hotkey", int(msg.wParam)))

        for hid in registered:
            user32.UnregisterHotKey(None, hid)

    def stop(self):
        if self.thread_id:
            user32.PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0)


# --------------------------------------------------------------------------
# 热键录入对话框
# --------------------------------------------------------------------------
class HotkeyDialog(tk.Toplevel):
    def __init__(self, master, current: str):
        super().__init__(master)
        self.title("设置热键")
        self.resizable(False, False)
        self.transient(master)
        self.result = None

        body = ttk.Frame(self, padding=18)
        body.pack(fill="both", expand=True)

        ttk.Label(body, text="请按下你想使用的组合键").pack(anchor="w")
        self.combo_var = tk.StringVar(value=current or "尚未设置")
        self.combo_label = ttk.Label(
            body, textvariable=self.combo_var,
            font=("Microsoft YaHei UI", 14),
            anchor="center", padding=(0, 16),
        )
        self.combo_label.pack(fill="x")

        ttk.Label(
            body,
            text="需至少包含一个修饰键（Ctrl / Alt / Shift）。\n按 Esc 取消，按 Backspace 清除。",
            foreground="#888780",
            justify="left",
        ).pack(anchor="w")

        row = ttk.Frame(body)
        row.pack(fill="x", pady=(14, 0))
        ttk.Button(row, text="取消", command=self._cancel).pack(side="right")
        ttk.Button(row, text="确定", command=self._confirm).pack(side="right", padx=(0, 8))

        self._mods = 0
        self._vk = None
        self.bind("<KeyPress>", self._on_key)
        self.protocol("WM_DELETE_WINDOW", self._cancel)
        self.after(60, self._grab)

    def _grab(self):
        self.focus_force()
        self.grab_set()

    def _on_key(self, event):
        keysym = event.keysym
        if keysym == "Escape":
            self._cancel()
            return
        if keysym == "BackSpace" and not state_to_mods(event.state):
            self._mods, self._vk = 0, None
            self.combo_var.set("尚未设置")
            return
        if keysym in ("Shift_L", "Shift_R", "Control_L", "Control_R",
                      "Alt_L", "Alt_R", "Super_L", "Super_R", "Caps_Lock"):
            return
        vk = keysym_to_vk(keysym)
        if vk is None:
            self.combo_var.set("不支持的按键：%s" % keysym)
            return
        mods = state_to_mods(event.state)
        if mods == 0:
            self.combo_var.set("需要至少一个修饰键")
            self._mods, self._vk = 0, None
            return
        self._mods, self._vk = mods, vk
        self.combo_var.set(format_hotkey(mods, vk))

    def _confirm(self):
        if self._vk is None:
            self.result = ""
        else:
            self.result = format_hotkey(self._mods, self._vk).lower()
        self.grab_release()
        self.destroy()

    def _cancel(self):
        self.result = None
        try:
            self.grab_release()
        except Exception:
            pass
        self.destroy()


# --------------------------------------------------------------------------
# 主程序
# --------------------------------------------------------------------------
HOTKEY_ACTIONS = [
    (1, "center", "居中当前窗口（保持尺寸）", "ctrl+alt+c"),
    (2, "center_size", "居中并应用设定尺寸", "ctrl+alt+d"),
    (3, "undo", "撤销上一步", "ctrl+alt+z"),
]

DEFAULT_CONFIG = {
    "hotkeys": {"center": "ctrl+alt+c", "center_size": "ctrl+alt+d", "undo": "ctrl+alt+z"},
    "hotkeys_enabled": True,
    "width": 1200,
    "height": 800,
    "scale_percent": 80,
    "center_on_current_monitor": True,
    "shrink_to_workarea": True,
    "hide_system_windows": True,
    "minimize_to_tray": True,
}


def config_path() -> str:
    """配置文件永远放在程序（或 exe）旁边，不能放进打包临时目录"""
    if getattr(sys, "frozen", False):
        base = os.path.dirname(sys.executable)
    else:
        base = os.path.dirname(os.path.abspath(__file__))
    return os.path.join(base, "config.json")


def resource_path(name: str) -> str:
    """只读资源（图标等），打包后要从 _MEIPASS 里找"""
    if getattr(sys, "frozen", False):
        base = getattr(sys, "_MEIPASS", os.path.dirname(sys.executable))
    else:
        base = os.path.dirname(os.path.abspath(__file__))
    return os.path.join(base, name)


ERROR_ALREADY_EXISTS = 183
_single_instance_mutex = None


def acquire_single_instance() -> bool:
    """用命名互斥体保证只跑一个实例。

    否则重复双击会开出两个窗口，第二个还会因为热键被占用而静默失效，
    用户看到的现象是"热键时好时坏"，很难排查。
    """
    global _single_instance_mutex
    try:
        kernel32.CreateMutexW.argtypes = [ctypes.c_void_p, wintypes.BOOL, wintypes.LPCWSTR]
        kernel32.CreateMutexW.restype = wintypes.HANDLE
        _single_instance_mutex = kernel32.CreateMutexW(None, True, "WinCenter.SingleInstance")
        if not _single_instance_mutex:
            return True
        return ctypes.get_last_error() != ERROR_ALREADY_EXISTS
    except Exception:
        # 拿不到互斥体就不要拦住用户
        return True


def focus_existing_instance() -> bool:
    try:
        hwnd = win32gui.FindWindow(None, APP_TITLE)
        if not hwnd:
            return False
        win32gui.ShowWindow(hwnd, SW_RESTORE)
        win32gui.SetForegroundWindow(hwnd)
        return True
    except Exception:
        return False


# --------------------------------------------------------------------------
# 开机自启：写 HKCU 的 Run 键，不需要管理员权限
# --------------------------------------------------------------------------
RUN_KEY = r"Software\Microsoft\Windows\CurrentVersion\Run"
RUN_VALUE = "WinCenter"


def autostart_command() -> str:
    """自启时要执行的命令行。启动时带 --minimized，免得开机就弹窗挡路"""
    if getattr(sys, "frozen", False):
        exe = sys.executable
        return '"%s" --minimized' % exe
    # 源码运行：用 pythonw 避免弹控制台
    pyw = os.path.join(os.path.dirname(sys.executable), "pythonw.exe")
    if not os.path.exists(pyw):
        pyw = sys.executable
    return '"%s" "%s" --minimized' % (pyw, os.path.abspath(__file__))


def read_autostart() -> str:
    """返回已登记的自启命令；没登记返回空字符串"""
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN_KEY, 0, winreg.KEY_READ) as key:
            value, _ = winreg.QueryValueEx(key, RUN_VALUE)
            return str(value or "")
    except OSError:
        return ""


def set_autostart(enable: bool) -> bool:
    try:
        key = winreg.CreateKeyEx(winreg.HKEY_CURRENT_USER, RUN_KEY, 0, winreg.KEY_SET_VALUE)
        with key:
            if enable:
                winreg.SetValueEx(key, RUN_VALUE, 0, winreg.REG_SZ, autostart_command())
            else:
                try:
                    winreg.DeleteValue(key, RUN_VALUE)
                except FileNotFoundError:
                    pass
        return True
    except OSError:
        return False


def registered_exe_path(command: str) -> str:
    """从自启命令里抠出可执行文件的路径"""
    text = (command or "").strip()
    if text.startswith('"'):
        end = text.find('"', 1)
        if end > 1:
            return text[1:end]
    return text.split(" ")[0]


def sync_autostart_path() -> None:
    """自启项里登记的 exe 如果已经不在原处（被挪走或删了），改成当前路径。

    只在原路径**确实不存在**时才动它。
    否则你随手跑一次单文件版，自启就会被悄悄改成那个版本——
    启动慢十几倍，而且你完全不知道发生过什么。
    """
    current = read_autostart()
    if not current:
        return
    exe = registered_exe_path(current)
    if exe and not os.path.exists(exe):
        set_autostart(True)


# --------------------------------------------------------------------------
# 界面配色与字体（浅色）
#
# 蓝色的使用是有纪律的：只给「选中行」和「主按钮」，别的地方一律中性色。
# 到处是蓝等于没有重点。
# --------------------------------------------------------------------------
UI = {
    "bg": "#F0F0F0",
    "card": "#FFFFFF",
    "hover": "#F4F8FD",
    "sel": "#E6F1FB",
    "border": "#D6D6D6",
    "line": "#EAEAEA",
    "text": "#1A1A1A",
    "text2": "#5F5E5A",
    "text3": "#8A8A85",
    "accent": "#185FA5",
    "muted": "#A8A8A3",
}

FONT_TITLE = ("Microsoft YaHei UI", 10)
FONT_TITLE_B = ("Microsoft YaHei UI", 10, "bold")
FONT_META = ("Microsoft YaHei UI", 9)
FONT_SECTION = ("Microsoft YaHei UI", 10, "bold")
FONT_KEYCAP = ("Consolas", 9)

STATE_TAG = {"min": "最小化", "max": "最大化"}


def ui_tag(master, text, bg=None):
    """列表行右侧的小标签（前台 / 最小化 / 最大化）"""
    bg = bg or UI["card"]
    return tk.Label(master, text=text, bg=bg, fg=UI["text2"], font=FONT_META,
                    bd=1, relief="solid", padx=6, pady=0, highlightthickness=0)


class WindowRow(tk.Frame):
    """窗口列表里的一行：两行式（标题 / 进程 · 尺寸），右侧挂状态标签。

    用自己拼的控件而不是 ttk.Treeview —— Treeview 一行只能放一行字，
    而两行式对长标题更友好，宽度利用率也高。
    """

    def __init__(self, master, on_select):
        super().__init__(master, bg=UI["card"], cursor="hand2")
        self.columnconfigure(0, weight=1)
        self._on_select = on_select
        self.hwnd = 0
        self.selected = False

        self.title_lbl = tk.Label(self, anchor="w", bg=UI["card"], fg=UI["text"],
                                  font=FONT_TITLE)
        self.title_lbl.grid(row=0, column=0, sticky="ew", padx=(10, 8), pady=(7, 0))

        self.meta_lbl = tk.Label(self, anchor="w", bg=UI["card"], fg=UI["text3"],
                                 font=FONT_META)
        self.meta_lbl.grid(row=1, column=0, sticky="ew", padx=(10, 8), pady=(1, 7))

        self.tags = tk.Frame(self, bg=UI["card"])
        self.tags.grid(row=0, column=1, rowspan=2, sticky="ne", padx=(0, 10), pady=(9, 0))
        self._tag_widgets = []

        self.sep = tk.Frame(self, height=1, bg=UI["line"])
        self.sep.grid(row=2, column=0, columnspan=2, sticky="ew")

        self._paintables = [self, self.title_lbl, self.meta_lbl, self.tags]
        for w in self._paintables:
            w.bind("<Button-1>", self._clicked)
            w.bind("<Double-Button-1>", self._double)
            w.bind("<Enter>", self._enter)
            w.bind("<Leave>", self._leave)

    def _clicked(self, _e=None):
        if self.hwnd:
            self._on_select(self.hwnd)

    def _double(self, _e=None):
        if self.hwnd:
            self._on_select(self.hwnd)
            self.event_generate("<<RowDouble>>")

    def _enter(self, _e=None):
        if not self.selected:
            self._paint(UI["hover"])

    def _leave(self, _e=None):
        if not self.selected:
            self._paint(UI["card"])

    def _paint(self, bg):
        for w in self._paintables:
            w.configure(bg=bg)
        for t in self._tag_widgets:
            t.configure(bg=bg)

    def render(self, win, selected, is_fg, last=False):
        self.hwnd = win["hwnd"]
        self.selected = selected
        bg = UI["sel"] if selected else UI["card"]

        title = win["title"] or "(无标题)"
        self.title_lbl.configure(text=title,
                                 font=FONT_TITLE_B if selected else FONT_TITLE)
        self.meta_lbl.configure(
            text="%s　·　%d × %d" % (win["proc"] or "?", win["w"], win["h"]),
            fg=UI["text2"] if selected else UI["text3"])

        for t in self._tag_widgets:
            t.destroy()
        self._tag_widgets = []
        for text in filter(None, ("前台" if is_fg else "", STATE_TAG.get(win["state"], ""))):
            tag = ui_tag(self.tags, text, bg)
            tag.pack(side="left", padx=(6, 0))
            tag.bind("<Button-1>", self._clicked)
            tag.bind("<Double-Button-1>", self._double)
            self._tag_widgets.append(tag)

        self._paint(bg)
        if last:
            self.sep.grid_remove()
        else:
            self.sep.grid()


class WindowList(tk.Frame):
    """可滚动的窗口列表。行控件按需增删，不每次重建，免得闪烁。"""

    def __init__(self, master, on_select, on_double=None):
        super().__init__(master, bg=UI["card"], highlightthickness=1,
                         highlightbackground=UI["border"], highlightcolor=UI["border"])
        self._on_select = on_select
        self._rows = []
        self._windows = []
        self._selected = 0
        self._fg = 0

        self.canvas = tk.Canvas(self, bg=UI["card"], highlightthickness=0, bd=0)
        self.canvas.pack(side="left", fill="both", expand=True)
        self.vbar = ttk.Scrollbar(self, orient="vertical", command=self.canvas.yview)
        self.vbar.pack(side="right", fill="y")
        self.canvas.configure(yscrollcommand=self.vbar.set)

        self.inner = tk.Frame(self.canvas, bg=UI["card"])
        self._win = self.canvas.create_window((0, 0), window=self.inner, anchor="nw")
        self.inner.bind("<Configure>", lambda e: self.canvas.configure(
            scrollregion=self.canvas.bbox("all")))
        self.canvas.bind("<Configure>", lambda e: self.canvas.itemconfigure(
            self._win, width=e.width))
        self.bind("<MouseWheel>", self._on_wheel)
        self.canvas.bind("<MouseWheel>", self._on_wheel)
        self.inner.bind("<MouseWheel>", self._on_wheel)

    def _on_wheel(self, event):
        self.canvas.yview_scroll(int(-event.delta / 120), "units")

    def _bind_wheel(self, widget):
        widget.bind("<MouseWheel>", self._on_wheel)
        for child in widget.winfo_children():
            self._bind_wheel(child)

    def render(self, windows, selected_hwnd, fg_hwnd):
        try:
            yview = self.canvas.yview()
        except Exception:
            yview = None

        while len(self._rows) < len(windows):
            self._rows.append(WindowRow(self.inner, self._on_select))
        while len(self._rows) > len(windows):
            self._rows.pop().destroy()

        self._windows = list(windows)
        self._selected = selected_hwnd
        self._fg = fg_hwnd

        for i, (row, win) in enumerate(zip(self._rows, windows)):
            row.grid(row=i, column=0, sticky="ew")
            row.render(win, win["hwnd"] == selected_hwnd, win["hwnd"] == fg_hwnd,
                       last=(i == len(windows) - 1))
        self.inner.columnconfigure(0, weight=1)
        self._bind_wheel(self.inner)
        if yview:
            self.canvas.yview_moveto(yview[0])

    def set_foreground(self, fg_hwnd):
        """前台窗口变了只重画受影响的两行，不整表重来"""
        if fg_hwnd == self._fg:
            return
        old, self._fg = self._fg, fg_hwnd
        last = len(self._windows) - 1
        for i, win in enumerate(self._windows):
            if i >= len(self._rows):
                break
            if win["hwnd"] in (old, fg_hwnd):
                self._rows[i].render(win, win["hwnd"] == self._selected,
                                     win["hwnd"] == fg_hwnd, last=(i == last))

    def clear(self):
        for row in self._rows:
            row.destroy()
        self._rows = []


class SettingsDialog(tk.Toplevel):
    """程序设置。这些开关是「程序怎么运行」，不属于单次操作，所以从主界面挪出来。"""

    def __init__(self, master, app):
        super().__init__(master)
        self.app = app
        self.title("设置")
        self.transient(master)
        self.resizable(False, False)
        self.configure(bg=UI["bg"])

        box = ttk.Frame(self, padding=(18, 16, 18, 16))
        box.pack(fill="both", expand=True)

        ttk.Label(box, text="启动与托盘", font=FONT_SECTION).pack(anchor="w")

        # 自启状态以注册表为准，每次打开都重新读一遍
        app.autostart_var.set(bool(read_autostart()))
        ttk.Checkbutton(box, text="开机自动启动（启动后缩到托盘）",
                        variable=app.autostart_var,
                        command=app._on_autostart_toggle).pack(anchor="w", pady=(8, 0))

        ttk.Checkbutton(box, text="点关闭按钮时最小化到托盘，而不是退出",
                        variable=app.minimize_to_tray_var,
                        command=app.save_config).pack(anchor="w", pady=(6, 0))

        ttk.Separator(box, orient="horizontal").pack(fill="x", pady=14)
        ttk.Label(box, text="热键", font=FONT_SECTION).pack(anchor="w")
        ttk.Checkbutton(box, text="启用全局热键",
                        variable=app.hotkeys_enabled_var,
                        command=app._on_hotkeys_toggle).pack(anchor="w", pady=(8, 0))
        ttk.Label(box, text="单个热键的改法：点主界面底部的键帽即可重录。",
                  foreground=UI["text3"], font=FONT_META).pack(anchor="w", pady=(6, 0))

        ttk.Separator(box, orient="horizontal").pack(fill="x", pady=14)
        ttk.Label(box, text="窗口", font=FONT_SECTION).pack(anchor="w")
        ttk.Checkbutton(box, text="尺寸超出工作区时自动收缩",
                        variable=app.shrink_var,
                        command=app.save_config).pack(anchor="w", pady=(8, 0))
        ttk.Checkbutton(box, text="居中到窗口所在的显示器",
                        variable=app.center_current_var,
                        command=app.save_config).pack(anchor="w", pady=(6, 0))

        ttk.Button(box, text="关闭", command=self.destroy).pack(anchor="e", pady=(18, 0))

        self.update_idletasks()
        px = master.winfo_rootx() + (master.winfo_width() - self.winfo_width()) // 2
        py = master.winfo_rooty() + 90
        self.geometry("+%d+%d" % (max(0, px), max(0, py)))


class RatioSlider(tk.Canvas):
    """比例滑块。

    为什么不用 ttk.Scale：
    实测 ttk.Scale 在自动化环境下收得到正确的鼠标坐标（x=0/280/560），
    但算出来的值只从 48 挪到 45 —— 没法验证它到底工作不工作。
    Canvas 的鼠标事件可以被完整驱动和验证，所以宁可自己画。
    """

    HEIGHT = 26
    PAD = 10          # 左右留白，滑块贴到两端时也不出界
    TRACK = "#D3DBE4"
    ACCENT = "#185FA5"
    THUMB_R = 8

    def __init__(self, master, minimum, maximum, value,
                 on_change=None, on_press=None, on_release=None, **kw):
        style = ttk.Style()
        bg = style.lookup("TFrame", "background") or master.cget("bg")
        super().__init__(master, height=self.HEIGHT, highlightthickness=0,
                         bd=0, bg=bg, takefocus=True, **kw)
        self.minimum = minimum
        self.maximum = maximum
        self._value = max(minimum, min(maximum, value))
        self._dragging = False
        self._custom = False          # 「自定义」状态：输入框的值对不上任何整数百分比
        self._on_change = on_change
        self._on_press = on_press
        self._on_release = on_release

        self.bind("<ButtonPress-1>", self._on_button_press)
        self.bind("<B1-Motion>", self._on_motion)
        self.bind("<ButtonRelease-1>", self._on_button_release)
        self.bind("<Configure>", lambda e: self._redraw())
        # 键盘也能调，方向键一次 1%，配合 Shift 一次 5%
        self.bind("<Left>", lambda e: self._nudge(-1, e))
        self.bind("<Right>", lambda e: self._nudge(1, e))

    # ---- 取值 ----
    def get(self):
        return self._value

    def set(self, value, notify=False):
        value = max(self.minimum, min(self.maximum, value))
        if value == self._value and notify is False:
            self._redraw()
            return
        self._value = value
        self._redraw()
        if notify and self._on_change:
            self._on_change(value)

    def set_custom(self, flag):
        """切到「自定义」时整条变中性色，表示这个值不是滑块定的"""
        if self._custom == flag:
            return
        self._custom = flag
        self._redraw()

    # ---- 坐标换算 ----
    def _span(self):
        return max(1, self.winfo_width() - 2 * self.PAD)

    def _value_to_x(self, value):
        frac = (value - self.minimum) / float(self.maximum - self.minimum)
        return self.PAD + self._span() * frac

    def _x_to_value(self, x):
        frac = (x - self.PAD) / float(self._span())
        frac = max(0.0, min(1.0, frac))
        return self.minimum + (self.maximum - self.minimum) * frac

    # ---- 绘制 ----
    def _redraw(self):
        self.delete("all")
        w = self.winfo_width()
        if w <= 1:
            return
        cy = self.HEIGHT // 2
        tx = self._value_to_x(self._value)
        x1, x2 = self.PAD, w - self.PAD
        accent = "#9A9A95" if self._custom else self.ACCENT

        self.create_rectangle(x1, cy - 3, x2, cy + 3,
                              fill=self.TRACK, outline="")
        if tx > x1:
            self.create_rectangle(x1, cy - 3, tx, cy + 3,
                                  fill=accent, outline="")
        r = self.THUMB_R
        self.create_oval(tx - r, cy - r, tx + r, cy + r,
                         fill=accent, outline="white", width=2)

    # ---- 交互 ----
    def _on_button_press(self, event):
        self.focus_set()
        self._dragging = True
        if self._on_press:
            self._on_press()
        self.set(self._x_to_value(event.x), notify=True)

    def _on_motion(self, event):
        if self._dragging:
            self.set(self._x_to_value(event.x), notify=True)

    def _on_button_release(self, event):
        if not self._dragging:
            return
        self._dragging = False
        self.set(self._x_to_value(event.x), notify=True)
        if self._on_release:
            self._on_release()

    def _nudge(self, direction, event):
        step = 5 if (event.state & 0x0001) else 1
        self.set(self._value + direction * step, notify=True)
        if self._on_release:
            self._on_release()
        return "break"


class App:
    def __init__(self, root: tk.Tk, start_minimized: bool = False):
        self.root = root
        self.config = self._load_config()
        self.windows = []
        self.undo_stack = []
        self.last_external_fg = 0
        self.hotkey_thread = None
        self.hotkey_queue: "queue.Queue" = queue.Queue()
        self._transient_msg = ""
        self.tray_icon = None
        self._quitting = False
        self.selected_hwnd = 0
        # 比例滑块的状态
        self._scale_dragging = False
        self._scale_last_apply = 0.0
        self._drag_hwnd = 0

        root.title(APP_TITLE)
        self._setup_style()
        self._setup_geometry()
        self._build_ui()

        self.refresh()
        self._restart_hotkeys()
        self._poll_queue()
        self._poll_foreground()
        self._auto_refresh()
        self._setup_tray()

        # 窗口显示出来之后再校准一次高度（这时候才量得到标题栏占了多少）
        if not start_minimized:
            self.root.after(120, lambda: self._fit_visible_height(640))

        # exe 挪过位置的话，把自启项里的路径同步过来
        sync_autostart_path()

        root.protocol("WM_DELETE_WINDOW", self.on_close)

        if start_minimized:
            self.hide_to_tray(announce=False)

    # ---------------- 配置 ----------------
    def _load_config(self) -> dict:
        cfg = json.loads(json.dumps(DEFAULT_CONFIG))
        try:
            with open(config_path(), "r", encoding="utf-8") as f:
                cfg.update(json.load(f))
        except Exception:
            pass
        return cfg

    def save_config(self) -> None:
        try:
            with open(config_path(), "w", encoding="utf-8") as f:
                json.dump(self.config, f, ensure_ascii=False, indent=2)
        except Exception:
            pass

    # ---------------- 界面 ----------------
    def _setup_style(self):
        try:
            icon = resource_path("wincenter.ico")
            if os.path.exists(icon):
                self.root.iconbitmap(icon)
        except Exception:
            pass
        style = ttk.Style()
        for theme in ("vista", "winnative", "clam"):
            if theme in style.theme_names():
                style.theme_use(theme)
                break
        # 自定义控件要跟着主题底色走，不然和 ttk 控件拼在一起会看出色块
        bg = style.lookup("TFrame", "background")
        if bg:
            UI["bg"] = bg
        try:
            default = tkfont.nametofont("TkDefaultFont")
            default.configure(family="Microsoft YaHei UI", size=10)
            tkfont.nametofont("TkTextFont").configure(family="Microsoft YaHei UI", size=10)
        except Exception:
            pass

    def _setup_geometry(self):
        self.root.update_idletasks()
        sh = self.root.winfo_screenheight()
        h = min(640, max(560, sh - 200))
        self.root.geometry("900x%d" % h)
        self.root.minsize(800, 560)

    def _fit_visible_height(self, target):
        """把「看得见的高度」调成 target。

        Tk 的 geometry 设的是客户区，加上标题栏和边框会比目标高三十来像素。
        这个工具整天在讲"可见尺寸"，窗口自己也得对上。
        """
        try:
            self.root.update_idletasks()
            hwnd = win32gui.GetParent(self.root.winfo_id()) or self.root.winfo_id()
            vis = get_visible_rect(hwnd)
            if not vis:
                return
            delta = (vis[3] - vis[1]) - self.root.winfo_height()
            if delta > 0:
                self.root.geometry("900x%d" % max(480, target - delta))
        except Exception:
            pass

    # ---------------- 界面骨架 ----------------
    def _build_ui(self):
        root = self.root
        root.configure(bg=UI["bg"])
        root.columnconfigure(0, weight=1)
        root.rowconfigure(0, weight=1)

        body = ttk.Frame(root, padding=(12, 12, 12, 0))
        body.grid(row=0, column=0, sticky="nsew")
        body.columnconfigure(0, weight=1)
        body.columnconfigure(1, minsize=RIGHT_COL_W, weight=0)
        body.rowconfigure(0, weight=1)

        self._build_left(body)
        self._build_right(body)
        self._build_bottom(root)

        # 这几个开关放在「设置」里，但状态要先建好——退出、托盘、热键逻辑都要用
        self.autostart_var = tk.BooleanVar(value=bool(read_autostart()))
        self.minimize_to_tray_var = tk.BooleanVar(
            value=self.config.get("minimize_to_tray", True))
        self.hotkeys_enabled_var = tk.BooleanVar(
            value=self.config.get("hotkeys_enabled", True))

    def _build_left(self, parent):
        left = ttk.Frame(parent)
        left.grid(row=0, column=0, sticky="nsew", padx=(0, 12))
        left.columnconfigure(0, weight=1)
        left.rowconfigure(2, weight=1)

        ttk.Label(left, text="窗口", font=FONT_SECTION).grid(
            row=0, column=0, sticky="w", pady=(0, 8))

        srow = ttk.Frame(left)
        srow.grid(row=1, column=0, sticky="ew", pady=(0, 8))
        srow.columnconfigure(0, weight=1)

        box = tk.Frame(srow, bg=UI["card"], highlightthickness=1,
                       highlightbackground=UI["border"], highlightcolor=UI["border"])
        box.grid(row=0, column=0, sticky="ew")
        box.columnconfigure(0, weight=1)

        self.search_var = tk.StringVar()
        self.search_var.trace_add("write", lambda *_: self._on_search_changed())
        self.search_entry = tk.Entry(box, textvariable=self.search_var, bd=0, relief="flat",
                                     bg=UI["card"], fg=UI["text"], font=FONT_TITLE,
                                     insertbackground=UI["text"], highlightthickness=0)
        self.search_entry.grid(row=0, column=0, sticky="ew", padx=(9, 4), pady=5)
        self.search_ph = tk.Label(box, text="搜索标题或进程", bg=UI["card"],
                                  fg=UI["text3"], font=FONT_TITLE)
        self.search_ph.place(x=10, rely=0.5, anchor="w")
        self.search_ph.bind("<Button-1>", lambda e: self.search_entry.focus_set())
        self.search_entry.bind("<FocusIn>", lambda e: self._update_search_ph())
        self.search_entry.bind("<FocusOut>", lambda e: self._update_search_ph())

        self.search_clear = tk.Label(box, text="✕", bg=UI["card"], fg=UI["text3"],
                                     font=FONT_META, cursor="hand2")
        self.search_clear.grid(row=0, column=1, padx=(0, 9))
        self.search_clear.bind("<Button-1>", lambda e: self.search_var.set(""))

        self.hide_system_var = tk.BooleanVar(value=self.config.get("hide_system_windows", True))
        ttk.Checkbutton(srow, text="系统窗口", variable=self.hide_system_var,
                        command=self.refresh).grid(row=0, column=1, padx=(8, 0))
        ttk.Button(srow, text="刷新", width=6,
                   command=self.refresh).grid(row=0, column=2, padx=(8, 0))

        self.win_list = WindowList(left, self._on_select)
        self.win_list.grid(row=2, column=0, sticky="nsew")
        self.win_list.bind("<<RowDouble>>", lambda e: self.action_center_only())

        self.count_var = tk.StringVar(value="")
        ttk.Label(left, textvariable=self.count_var, foreground=UI["text3"],
                  font=FONT_META).grid(row=3, column=0, sticky="w", pady=(8, 0))

    def _build_right(self, parent):
        right = ttk.Frame(parent)
        right.grid(row=0, column=1, sticky="nsew")
        right.columnconfigure(0, weight=1)

        ttk.Label(right, text="尺寸", font=FONT_SECTION).grid(
            row=0, column=0, sticky="w", pady=(0, 8))

        # ---- 尺寸卡 ----
        card = tk.Frame(right, bg=UI["card"], highlightthickness=1,
                        highlightbackground=UI["border"])
        card.grid(row=1, column=0, sticky="ew")
        card.columnconfigure(0, weight=1)

        pad = tk.Frame(card, bg=UI["card"])
        pad.grid(row=0, column=0, sticky="ew", padx=12, pady=12)
        pad.columnconfigure(0, weight=1)

        tk.Label(pad, text="目标尺寸　·　可见区域", bg=UI["card"], fg=UI["text3"],
                 font=FONT_META).grid(row=0, column=0, sticky="w", pady=(0, 9))

        srow = tk.Frame(pad, bg=UI["card"])
        srow.grid(row=1, column=0, sticky="w")
        vcmd = (self.root.register(self._validate_digits), "%P")
        tk.Label(srow, text="宽", bg=UI["card"], fg=UI["text2"],
                 font=FONT_META).grid(row=0, column=0, padx=(0, 6))
        self.width_var = tk.StringVar(value=str(self.config.get("width", 1200)))
        tk.Entry(srow, textvariable=self.width_var, width=7, justify="center",
                 font=FONT_TITLE, bd=1, relief="solid", highlightthickness=0,
                 validate="key", validatecommand=vcmd).grid(row=0, column=1, ipady=3)
        tk.Label(srow, text="×", bg=UI["card"], fg=UI["text3"],
                 font=FONT_META).grid(row=0, column=2, padx=7)
        tk.Label(srow, text="高", bg=UI["card"], fg=UI["text2"],
                 font=FONT_META).grid(row=0, column=3, padx=(0, 6))
        self.height_var = tk.StringVar(value=str(self.config.get("height", 800)))
        tk.Entry(srow, textvariable=self.height_var, width=7, justify="center",
                 font=FONT_TITLE, bd=1, relief="solid", highlightthickness=0,
                 validate="key", validatecommand=vcmd).grid(row=0, column=4, ipady=3)

        # 手改数字后要重新判断滑块该显示百分比还是「自定义」
        self.width_var.trace_add("write", lambda *_: self._on_size_typed())
        self.height_var.trace_add("write", lambda *_: self._on_size_typed())

        self.btn_take = ttk.Button(pad, text="取选中窗口", command=self.take_current_size)
        self.btn_take.grid(row=2, column=0, sticky="ew", pady=(10, 0))

        srow2 = tk.Frame(pad, bg=UI["card"])
        srow2.grid(row=3, column=0, sticky="ew", pady=(14, 0))
        srow2.columnconfigure(0, weight=1)
        tk.Label(srow2, text="相对工作区", bg=UI["card"], fg=UI["text2"],
                 font=FONT_META).grid(row=0, column=0, sticky="w")
        tk.Label(srow2, text="%d%% — %d%%" % (SCALE_MIN, SCALE_MAX), bg=UI["card"],
                 fg=UI["text3"], font=FONT_META).grid(row=0, column=1, sticky="e")

        self.scale = RatioSlider(
            pad, SCALE_MIN, SCALE_MAX, self.config.get("scale_percent", 80),
            on_change=self._on_scale,
            on_press=self._scale_press,
            on_release=self._scale_release,
        )
        self.scale.grid(row=4, column=0, sticky="ew", pady=(6, 0))

        self.scale_label_var = tk.StringVar()
        tk.Label(pad, textvariable=self.scale_label_var, bg=UI["card"], fg=UI["text2"],
                 font=FONT_META, anchor="w").grid(row=5, column=0, sticky="ew", pady=(6, 0))

        # ---- 将作用于 ----
        target = tk.Frame(right, bg="#F6F7F8")
        target.grid(row=2, column=0, sticky="ew", pady=(10, 0))
        target.columnconfigure(0, weight=1)
        tk.Label(target, text="将作用于", bg="#F6F7F8", fg=UI["text3"], font=FONT_META).grid(
            row=0, column=0, sticky="w", padx=12, pady=(9, 0))
        self.target_name_var = tk.StringVar(value="未选中窗口")
        tk.Label(target, textvariable=self.target_name_var, bg="#F6F7F8", fg=UI["text"],
                 font=FONT_TITLE, anchor="w").grid(row=1, column=0, sticky="ew", padx=12, pady=(3, 0))
        self.target_size_var = tk.StringVar(value="先在左边选一个窗口")
        tk.Label(target, textvariable=self.target_size_var, bg="#F6F7F8", fg=UI["text2"],
                 font=FONT_META, anchor="w").grid(row=2, column=0, sticky="ew", padx=12, pady=(2, 9))

        # ---- 主按钮 ----
        self.btn_main = tk.Button(
            right, text="居中并应用尺寸", command=self.action_center_resize,
            bg=UI["muted"], fg="#FFFFFF", activebackground=UI["accent"],
            activeforeground="#FFFFFF", relief="flat", bd=0, font=FONT_TITLE,
            cursor="arrow", pady=8, highlightthickness=0)
        self.btn_main.grid(row=3, column=0, sticky="ew", pady=(12, 0))

        sec = tk.Frame(right, bg=UI["bg"])
        sec.grid(row=4, column=0, sticky="ew", pady=(8, 0))
        sec.columnconfigure(0, weight=1)
        sec.columnconfigure(1, weight=1)
        self.btn_center = ttk.Button(sec, text="仅居中", command=self.action_center_only)
        self.btn_center.grid(row=0, column=0, sticky="ew", padx=(0, 4))
        self.btn_resize = ttk.Button(sec, text="仅改尺寸", command=self.action_resize_only)
        self.btn_resize.grid(row=0, column=1, sticky="ew", padx=(4, 4))
        self.btn_undo = ttk.Button(sec, text="撤销 · 0", width=9,
                                   command=self.action_undo, state="disabled")
        self.btn_undo.grid(row=0, column=2, sticky="e")

        opts = ttk.Frame(right)
        opts.grid(row=5, column=0, sticky="ew", pady=(14, 0))
        self.center_current_var = tk.BooleanVar(
            value=self.config.get("center_on_current_monitor", True))
        ttk.Checkbutton(opts, text="居中到窗口所在的显示器", variable=self.center_current_var,
                        command=self.save_config).pack(anchor="w")
        self.shrink_var = tk.BooleanVar(value=self.config.get("shrink_to_workarea", True))
        ttk.Checkbutton(opts, text="超出工作区时自动收缩", variable=self.shrink_var,
                        command=self.save_config).pack(anchor="w", pady=(5, 0))

    def _build_bottom(self, root):
        bar = ttk.Frame(root, padding=(12, 10, 12, 0))
        bar.grid(row=1, column=0, sticky="ew")

        tk.Label(bar, text="热键", bg=UI["bg"], fg=UI["text3"],
                 font=FONT_META).pack(side="left", padx=(0, 10))

        self.hotkey_vars = {}
        self.hotkey_caps = {}
        for _hid, key, label, default in HOTKEY_ACTIONS:
            item = tk.Frame(bar, bg=UI["bg"])
            item.pack(side="left", padx=(0, 14))
            var = tk.StringVar(value=self.config["hotkeys"].get(key, default))
            self.hotkey_vars[key] = var
            cap = tk.Label(item, textvariable=var, bg=UI["card"], fg=UI["text"],
                           font=FONT_KEYCAP, bd=1, relief="solid", padx=7, pady=1,
                           cursor="hand2")
            cap.pack(side="left")
            cap.bind("<Button-1>", lambda e, k=key: self.edit_hotkey(k))
            self.hotkey_caps[key] = cap
            tk.Label(item, text=label, bg=UI["bg"], fg=UI["text2"],
                     font=FONT_META).pack(side="left", padx=(6, 0))

        ttk.Button(bar, text="设置", width=6,
                   command=self.open_settings).pack(side="right")

        self.hotkey_hint_var = tk.StringVar(value="")
        tk.Label(bar, textvariable=self.hotkey_hint_var, bg=UI["bg"], fg="#A32D2D",
                 font=FONT_META).pack(side="left", padx=(4, 0))

        status = ttk.Frame(root, padding=(12, 0, 12, 10))
        status.grid(row=2, column=0, sticky="ew")
        self.status_var = tk.StringVar(value="")
        tk.Label(status, textvariable=self.status_var, bg=UI["bg"], fg=UI["text2"],
                 font=FONT_META, anchor="w").pack(side="left", fill="x", expand=True)

    def open_settings(self):
        if getattr(self, "_settings_win", None) is not None:
            try:
                if self._settings_win.winfo_exists():
                    self._settings_win.lift()
                    self._settings_win.focus_set()
                    return
            except Exception:
                pass
        self._settings_win = SettingsDialog(self.root, self)

    def _update_search_ph(self):
        show = not self.search_var.get() and self.search_entry.focus_get() is not self.search_entry
        if show:
            self.search_ph.place(x=10, rely=0.5, anchor="w")
        else:
            self.search_ph.place_forget()

    def _on_search_changed(self):
        self._update_search_ph()
        self._render_list()

    def _on_size_typed(self):
        if self._scale_dragging:
            return
        self._sync_slider_state()
        self._update_target()

    @staticmethod
    def _validate_digits(value: str) -> bool:
        return value == "" or (value.isdigit() and len(value) <= 5)

    # ---------------- 列表 ----------------
    def refresh(self):
        self.config["hide_system_windows"] = self.hide_system_var.get()
        self.windows = enum_windows(self.hide_system_var.get())
        # 选中的窗口如果已经关掉了，清掉选择
        if self.selected_hwnd and not any(w["hwnd"] == self.selected_hwnd for w in self.windows):
            self.selected_hwnd = 0
        self._render_list()
        self._update_target()
        self._sync_slider_state()
        self.save_config()

    def _filtered_windows(self):
        keyword = self.search_var.get().strip().lower()
        if not keyword:
            return list(self.windows)
        return [w for w in self.windows
                if keyword in (w["title"] + " " + w["proc"]).lower()]

    def _render_list(self):
        rows = self._filtered_windows()
        self.win_list.render(rows, self.selected_hwnd, win32gui.GetForegroundWindow())
        total = len(self.windows)
        if len(rows) != total:
            self.count_var.set("显示 %d / 共 %d 个窗口" % (len(rows), total))
        else:
            self.count_var.set("共 %d 个窗口" % total)
        self._update_action_state()

    def _highlight_foreground(self, fg: int):
        # 只更新前后两个受影响的行，不整表重画
        self.win_list.set_foreground(fg)

    def selected_window(self):
        if not self.selected_hwnd:
            return None
        for win in self.windows:
            if win["hwnd"] == self.selected_hwnd:
                return win
        return None

    def _on_select(self, hwnd=None):
        # 拖动滑块时列表会刷新，别让它把滑块值顶回窗口当前尺寸，
        # 否则会形成"拖动 → 改尺寸 → 刷新 → 值被顶回去"的打架循环。
        if self._scale_dragging:
            return
        if isinstance(hwnd, int) and hwnd:
            if hwnd == self.selected_hwnd:
                return
            self.selected_hwnd = hwnd
        win = self.selected_window()
        self._render_list()
        self._update_target()
        if win:
            self.take_current_size(win)

    def _update_target(self):
        """把「将作用于」写清楚——按钮打的是列表选中项，和前台窗口不是一回事"""
        win = self.selected_window()
        if not win:
            self.target_name_var.set("未选中窗口")
            self.target_size_var.set("先在左边点一个窗口")
            return
        self.target_name_var.set(win["title"] or "(无标题)")
        size = self._read_size()
        if size:
            self.target_size_var.set("%d × %d　→　%d × %d"
                                     % (win["w"], win["h"], size[0], size[1]))
        else:
            self.target_size_var.set("当前 %d × %d" % (win["w"], win["h"]))

    def _update_action_state(self):
        """没选中窗口时主按钮禁用，别让用户点了没反应还不知道为什么"""
        enabled = self.selected_window() is not None
        self.btn_main.configure(
            bg=UI["accent"] if enabled else UI["muted"],
            cursor="hand2" if enabled else "arrow",
            activebackground=UI["accent"] if enabled else UI["muted"],
        )
        state = "normal" if enabled else "disabled"
        for btn in (self.btn_center, self.btn_resize, self.btn_take):
            try:
                btn.configure(state=state)
            except Exception:
                pass
        self._update_undo_button()

    def take_current_size(self, win=None):
        win = win or self.selected_window()
        if not win:
            return
        self.width_var.set(str(win["w"]))
        self.height_var.set(str(win["h"]))
        self._sync_slider_state()
        self._update_target()

    # ---------------- 比例滑块 ----------------
    def _scale_area(self):
        """滑块按哪块屏幕算——跟着选中窗口走；拖动中固定用拖动开始时那个"""
        hwnd = self._drag_hwnd if self._scale_dragging else 0
        if not hwnd:
            win = self.selected_window()
            hwnd = win["hwnd"] if win else 0
        return get_monitor_work_area(hwnd, nearest=self.center_current_var.get())

    def _sync_slider_state(self):
        """输入框是唯一结果。

        手改数字后如果对不上整数百分比，滑块就切到「自定义」，
        而不是继续显示另一个尺寸跟输入框打架。
        """
        size = self._read_size()
        area = self._scale_area()
        if not size or not area:
            return
        aw, ah = area[2] - area[0], area[3] - area[1]
        if aw <= 0 or ah <= 0:
            return
        pw, ph = size[0] * 100.0 / aw, size[1] * 100.0 / ah
        pct = int(round(pw))
        matched = (abs(pw - pct) <= 0.6 and abs(ph - pct) <= 0.6
                   and SCALE_MIN <= pct <= SCALE_MAX)
        if matched:
            self.scale.set_custom(False)
            self.scale.set(pct, notify=False)
            self.scale_label_var.set("%d%%" % pct)
        else:
            self.scale.set_custom(True)
            self.scale_label_var.set("自定义")

    def _update_scale_label(self, percent=None):
        self._sync_slider_state()

    def _on_scale(self, value):
        """滑块每次变动都会走到这里，拖动过程中会高频触发"""
        try:
            percent = int(round(float(value)))
        except (TypeError, ValueError):
            return
        percent = max(SCALE_MIN, min(SCALE_MAX, percent))
        area = self._scale_area()
        if not area:
            return
        aw, ah = area[2] - area[0], area[3] - area[1]
        w = max(1, int(aw * percent / 100))
        h = max(1, int(ah * percent / 100))
        self.scale.set_custom(False)
        self.width_var.set(str(w))
        self.height_var.set(str(h))
        self.scale_label_var.set("%d%%" % percent)
        self._update_target()
        if self._scale_dragging:
            self._scale_live_apply(w, h)

    def _scale_live_apply(self, w, h):
        """拖动过程中的实时调整，节流到 20fps"""
        now = time.monotonic()
        if now - self._scale_last_apply < SCALE_APPLY_INTERVAL:
            return
        self._scale_last_apply = now
        hwnd = self._drag_hwnd
        if not hwnd or not win32gui.IsWindow(hwnd):
            return
        geo = self._compute_geometry(hwnd, w, h)
        if geo:
            apply_geometry(hwnd, *geo)

    def _scale_press(self, _event=None):
        """按下时记一次撤销点——整段拖动只算一步，撤销能一次退回原样"""
        win = self.selected_window()
        self._drag_hwnd = win["hwnd"] if win else 0
        self._scale_dragging = True
        self._scale_last_apply = 0.0
        if self._drag_hwnd and win32gui.IsWindow(self._drag_hwnd):
            self._push_undo(win)

    def _scale_release(self, _event=None):
        if not self._scale_dragging:
            return
        self._scale_dragging = False
        percent = int(round(self.scale.get()))
        self._on_scale(percent)
        size = self._read_size()
        hwnd = self._drag_hwnd
        if not size or not hwnd or not win32gui.IsWindow(hwnd):
            self._drag_hwnd = 0
            self.root.after(150, self.refresh)
            return
        geo = self._compute_geometry(hwnd, size[0], size[1])
        if geo and apply_geometry(hwnd, *geo):
            rec = self._find_window(hwnd)
            name = rec["title"][:22] if rec else ("窗口 %d" % hwnd)
            self._say("已居中：%s　→　%d × %d（%d%%）"
                      % (name, size[0], size[1], percent))
            self.config["width"], self.config["height"] = size
            self.config["scale_percent"] = percent
            self.save_config()
        self._drag_hwnd = 0
        self.root.after(150, self.refresh)

    # ---------------- 尺寸计算 ----------------
    def _read_size(self):
        try:
            w = int(self.width_var.get())
            h = int(self.height_var.get())
        except ValueError:
            return None
        if w < 1 or h < 1:
            return None
        return w, h

    def _compute_geometry(self, hwnd, vw, vh):
        """参数是「看得见的尺寸」，返回实际要设给窗口的外框 (x, y, w, h)

        Windows 的 SetWindowPos 设的是外框，比可见尺寸多一圈隐形边框，
        所以这里要把两者换算一下，否则用户填 1200 只会得到 1186。
        """
        area = get_monitor_work_area(hwnd, nearest=self.center_current_var.get())
        if not area:
            return None
        left, top, right, bottom = area
        aw, ah = right - left, bottom - top
        if self.shrink_var.get():
            vw = min(vw, aw)
            vh = min(vh, ah)
        bl, bt, br, bb = get_frame_borders(hwnd)
        outer_w = vw + bl + br
        outer_h = vh + bt + bb
        # 让「看得见的部分」在工作区里居中，再倒推出外框左上角
        vis_x = left + (aw - vw) // 2
        vis_y = top + (ah - vh) // 2
        return int(vis_x - bl), int(vis_y - bt), int(outer_w), int(outer_h)

    def _push_undo(self, win):
        self.undo_stack.append({
            "hwnd": win["hwnd"],
            "title": win["title"],
            "rect": win["rect"],
            "state": win["state"],
        })
        if len(self.undo_stack) > 30:
            self.undo_stack.pop(0)
        self._update_undo_button()

    def _update_undo_button(self):
        n = len(self.undo_stack)
        if n:
            self.btn_undo.configure(text="撤销 · %d" % n, state="normal")
        else:
            self.btn_undo.configure(text="撤销 · 0", state="disabled")

    # ---------------- 动作 ----------------
    def action_center_resize(self):
        win = self.selected_window()
        if not win:
            self._warn("请先在列表里选中一个窗口")
            return
        size = self._read_size()
        if not size:
            self._warn("宽高需要是正整数")
            return
        self._do(win, size, center=True)

    def action_center_only(self):
        win = self.selected_window()
        if not win:
            self._warn("请先在列表里选中一个窗口")
            return
        self._do(win, (win["w"], win["h"]), center=True)

    def action_resize_only(self):
        win = self.selected_window()
        if not win:
            self._warn("请先在列表里选中一个窗口")
            return
        size = self._read_size()
        if not size:
            self._warn("宽高需要是正整数")
            return
        self._do(win, size, center=False)

    def _do(self, win, size, center: bool):
        hwnd = win["hwnd"]
        if not win32gui.IsWindow(hwnd):
            self._warn("这个窗口已经关闭了")
            self.refresh()
            return
        w, h = size
        if center:
            geo = self._compute_geometry(hwnd, w, h)
            if not geo:
                self._warn("无法获取显示器工作区")
                return
            x, y, w, h = geo
        else:
            x, y = win["rect"][0], win["rect"][1]

        self._push_undo(win)
        if apply_geometry(hwnd, x, y, w, h):
            verb = "已居中" if center else "已改尺寸"
            self._say("%s：%s　→　%d × %d" % (verb, win["title"][:22], size[0], size[1]))
            self.config["width"], self.config["height"] = size
            self.save_config()
        else:
            self.undo_stack.pop()
            self._update_undo_button()
            self._warn(
                "操作失败。目标窗口可能以管理员权限运行，\n"
                "这种情况下本工具也需要以管理员身份启动。"
            )
        self.root.after(120, self.refresh)

    def action_undo(self):
        if not self.undo_stack:
            return
        entry = self.undo_stack.pop()
        self._update_undo_button()
        hwnd = entry["hwnd"]
        if not win32gui.IsWindow(hwnd):
            self._say("窗口已关闭，跳过撤销")
            return
        left, top, right, bottom = entry["rect"]
        if apply_geometry(hwnd, left, top, right - left, bottom - top):
            if entry["state"] == "max":
                try:
                    win32gui.ShowWindow(hwnd, SW_MAXIMIZE)
                except Exception:
                    pass
            elif entry["state"] == "min":
                try:
                    win32gui.ShowWindow(hwnd, SW_MINIMIZE)
                except Exception:
                    pass
            self._say("已撤销：%s" % entry["title"][:26])
        else:
            self._warn("撤销失败，窗口可能已无权限操作")
        self.root.after(120, self.refresh)

    def _say(self, message: str):
        """状态栏提示。用独立字段存住，避免被自动刷新冲掉"""
        self._transient_msg = message.replace("\n", " ")
        self.status_var.set(self._transient_msg)
        self.root.after(4500, self._clear_transient)

    def _clear_transient(self):
        self._transient_msg = ""
        self.status_var.set("")

    def _warn(self, message: str):
        self._say(message)

    # ---------------- 热键 ----------------
    def edit_hotkey(self, key: str):
        dlg = HotkeyDialog(self.root, self.hotkey_vars[key].get())
        self.root.wait_window(dlg)
        if dlg.result is None:
            return
        if dlg.result:
            self.hotkey_vars[key].set(dlg.result)
        else:
            self.hotkey_vars[key].set("")
        self.config["hotkeys"] = {k: v.get() for k, v in self.hotkey_vars.items()}
        self.save_config()
        self._restart_hotkeys()

    def _on_hotkeys_toggle(self):
        self.config["hotkeys_enabled"] = self.hotkeys_enabled_var.get()
        self.save_config()
        self._restart_hotkeys()

    def _restart_hotkeys(self):
        if self.hotkey_thread is not None:
            self.hotkey_thread.stop()
            self.hotkey_thread = None
        while not self.hotkey_queue.empty():
            try:
                self.hotkey_queue.get_nowait()
            except queue.Empty:
                break
        try:
            self.hotkey_hint_var.set("")
        except Exception:
            pass
        if not self.hotkeys_enabled_var.get():
            return

        bindings = []
        for hid, key, _label, default in HOTKEY_ACTIONS:
            text = self.hotkey_vars[key].get() if key in self.hotkey_vars else default
            parsed = parse_hotkey(text)
            if parsed:
                bindings.append((hid, parsed[0], parsed[1]))
        if not bindings:
            return
        self.hotkey_thread = HotkeyThread(bindings, self.hotkey_queue)
        self.hotkey_thread.start()

    def _poll_queue(self):
        try:
            while True:
                kind, value = self.hotkey_queue.get_nowait()
                if kind == "hotkey":
                    self._run_hotkey_action(value)
                elif kind == "conflict":
                    label = next((a[2] for a in HOTKEY_ACTIONS if a[0] == value), str(value))
                    # 热键冲突要在热键那一行直接说，别只塞进状态栏
                    self.hotkey_hint_var.set("「%s」被别的程序占用了" % label)
                    self.root.after(8000, lambda: self.hotkey_hint_var.set(""))
        except queue.Empty:
            pass
        self.root.after(120, self._poll_queue)

    def _run_hotkey_action(self, hid: int):
        if hid == 1:
            target = self._hotkey_target()
            if target:
                win = self._find_window(target)
                if win:
                    self._do(win, (win["w"], win["h"]), center=True)
                else:
                    self._center_raw(target)
        elif hid == 2:
            size = self._read_size()
            target = self._hotkey_target()
            if target and size:
                win = self._find_window(target)
                if win:
                    self._do(win, size, center=True)
                else:
                    geo = self._compute_geometry(target, size[0], size[1])
                    rect, state = current_outer_rect(target)
                    if geo and rect:
                        self._push_undo({
                            "hwnd": target,
                            "title": "窗口 %d" % target,
                            "rect": rect,
                            "state": state,
                        })
                        apply_geometry(target, *geo)
                        self.root.after(120, self.refresh)
        elif hid == 3:
            self.action_undo()

    def _hotkey_target(self) -> int:
        """热键触发时，如果前台是我们自己的窗口，就退回上一次的外部窗口"""
        fg = win32gui.GetForegroundWindow()
        if fg and not self._is_own_window(fg):
            return fg
        return self.last_external_fg

    def _find_window(self, hwnd: int):
        for win in self.windows:
            if win["hwnd"] == hwnd:
                return win
        return None

    def _center_raw(self, hwnd: int):
        """热键作用在一个不在列表里的窗口上时的兜底路径"""
        rect, state = current_outer_rect(hwnd)
        if not rect:
            return
        vw, vh = visible_size_of(rect, get_frame_borders(hwnd, state))
        if vw <= 0 or vh <= 0:
            return
        geo = self._compute_geometry(hwnd, vw, vh)
        if not geo:
            return
        self._push_undo({
            "hwnd": hwnd, "title": "窗口 %d" % hwnd,
            "rect": rect, "state": state,
        })
        apply_geometry(hwnd, *geo)
        self.root.after(120, self.refresh)

    # ---------------- 定时任务 ----------------
    @staticmethod
    def _is_own_window(hwnd: int) -> bool:
        try:
            _, pid = win32process.GetWindowThreadProcessId(hwnd)
            return pid == os.getpid()
        except Exception:
            return False

    def _poll_foreground(self):
        try:
            fg = win32gui.GetForegroundWindow()
            if fg and not self._is_own_window(fg):
                self.last_external_fg = fg
            self._highlight_foreground(fg)
        except Exception:
            pass
        self.root.after(500, self._poll_foreground)

    def _auto_refresh(self):
        try:
            # 拖动滑块时窗口尺寸一直在变，刷新会把列表重建、还会把滑块值顶回去，
            # 所以这段时间直接不刷新，松手后再补一次。
            if not self._scale_dragging and not self.search_var.get().strip():
                def snap(items):
                    return tuple((w["hwnd"], w["w"], w["h"], w["state"]) for w in items)

                current = snap(enum_windows(self.hide_system_var.get()))
                known = snap(self.windows)
                if current != known:
                    self.refresh()
        except Exception:
            pass
        self.root.after(3000, self._auto_refresh)

    # ---------------- 托盘 / 开机自启 ----------------
    def _setup_tray(self):
        if not HAS_TRAY:
            return
        try:
            image = PILImage.open(resource_path("wincenter.ico"))
            menu = pystray.Menu(
                pystray.MenuItem("显示主界面", self._tray_show, default=True),
                pystray.MenuItem(
                    "开机自动启动",
                    self._tray_toggle_autostart,
                    checked=lambda item: bool(read_autostart()),
                ),
                pystray.Menu.SEPARATOR,
                pystray.MenuItem("退出", self._tray_quit),
            )
            self.tray_icon = pystray.Icon("WinCenter", image, APP_TITLE, menu)
            self.tray_icon.run_detached()
        except Exception:
            self.tray_icon = None

    def _tray_show(self, *_):
        self.root.after(0, self.show_window)

    def _tray_toggle_autostart(self, *_):
        self.root.after(0, lambda: self._apply_autostart(not read_autostart()))

    def _tray_quit(self, *_):
        self.root.after(0, self.quit_app)

    def show_window(self):
        try:
            self.root.deiconify()
            self.root.state("normal")
            self.root.lift()
            self.root.focus_force()
            # 短暂置顶一下，确保能从别的窗口底下冒出来
            self.root.attributes("-topmost", True)
            self.root.after(250, lambda: self.root.attributes("-topmost", False))
        except Exception:
            pass

    def hide_to_tray(self, announce: bool = True):
        if self.tray_icon is None:
            # 没有托盘就别藏起来，否则用户找不到窗口
            try:
                self.root.iconify()
            except Exception:
                pass
            return
        try:
            self.root.withdraw()
        except Exception:
            pass
        if announce:
            self._say("已缩到托盘，热键照常可用；双击托盘图标可重新打开")

    def _on_autostart_toggle(self):
        self._apply_autostart(self.autostart_var.get())

    def _apply_autostart(self, enable: bool):
        ok = set_autostart(enable)
        # 无论成功与否，都以注册表的真实状态回填勾选框
        actual = bool(read_autostart())
        self.autostart_var.set(actual)
        if ok:
            self._say("已开启开机自动启动（启动后缩在托盘里）" if enable else "已关闭开机自动启动")
        else:
            self._say("设置开机自启失败，可能被安全软件拦截了")
        if self.tray_icon is not None:
            try:
                self.tray_icon.update_menu()
            except Exception:
                pass

    # ---------------- 退出 ----------------
    def _save_state(self):
        size = self._read_size()
        if size:
            self.config["width"], self.config["height"] = size
        self.config["hide_system_windows"] = self.hide_system_var.get()
        self.config["center_on_current_monitor"] = self.center_current_var.get()
        self.config["shrink_to_workarea"] = self.shrink_var.get()
        self.config["minimize_to_tray"] = self.minimize_to_tray_var.get()
        self.config["hotkeys_enabled"] = self.hotkeys_enabled_var.get()
        self.config["hotkeys"] = {k: v.get() for k, v in self.hotkey_vars.items()}
        self.save_config()

    def on_close(self):
        """点 X：按设置决定是缩到托盘还是真的退出"""
        if self.minimize_to_tray_var.get() and self.tray_icon is not None:
            self._save_state()
            self.hide_to_tray()
            return
        self.quit_app()

    def quit_app(self):
        if self._quitting:
            return
        self._quitting = True
        self._save_state()
        if self.hotkey_thread is not None:
            self.hotkey_thread.stop()
        if self.tray_icon is not None:
            try:
                self.tray_icon.stop()
            except Exception:
                pass
        # 托盘线程偶尔不肯乖乖退出，兜一个强制结束
        watchdog = threading.Timer(2.5, lambda: os._exit(0))
        watchdog.daemon = True
        watchdog.start()
        try:
            self.root.destroy()
        except Exception:
            pass


def main():
    enable_dpi_awareness()

    # 开机自启时带这个参数：启动后直接缩到托盘，不弹窗挡路
    start_minimized = "--minimized" in sys.argv

    if not acquire_single_instance():
        # 已经有实例在跑。自启场景下静默退出就行，别把用户正在用的窗口顶上来
        if not start_minimized:
            focus_existing_instance()
        return

    root = tk.Tk()
    app = App(root, start_minimized=start_minimized)
    if "--selftest" in sys.argv:
        root.update_idletasks()
        root.update()
        sel = app.selected_window()
        print("selftest ok | 可见窗口 %d 个 | 选中 %s | 托盘 %s | 自启 %s | 自启命令 %s" % (
            len(app.windows),
            sel["title"] if sel else "无",
            "已启用" if app.tray_icon is not None else "不可用",
            "已开启" if read_autostart() else "未开启",
            read_autostart() or "-",
        ))
        app.quit_app()
        return
    root.mainloop()


if __name__ == "__main__":
    try:
        main()
    except Exception:
        import traceback

        detail = traceback.format_exc()
        try:
            ctypes.windll.user32.MessageBoxW(
                None, detail[-1600:], "WinCenter 运行出错", 0x10
            )
        except Exception:
            sys.stderr.write(detail)
