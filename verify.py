# -*- coding: utf-8 -*-
"""边界场景验证：最小化 / 最大化窗口、撤销、热键注册、尺寸口径

直接跑：python verify.py
"""
import os
import queue
import sys
import time
import tkinter as tk

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import wincenter as wc

wc.enable_dpi_awareness()

TITLE = "WinCenterEdgeCase"
root = tk.Tk()
root.title(TITLE)
root.geometry("640x480+200+150")
root.update()
time.sleep(0.4)
root.update()

hwnd = wc.win32gui.FindWindow(None, TITLE)
assert hwnd
area = wc.get_monitor_work_area(hwnd)
print("工作区 =", area)
left, top, right, bottom = area
aw, ah = right - left, bottom - top


def find():
    for w in wc.enum_windows(hide_system=False, exclude_own=False):
        if w["hwnd"] == hwnd:
            return w
    return None


def pump(seconds=0.5):
    end = time.time() + seconds
    while time.time() < end:
        root.update()
        time.sleep(0.03)


print("\n--- 场景 1：窗口最小化后读取到的尺寸 ---")
root.iconify()
pump(1.0)
info = find()
print("   state=%s  w=%d h=%d  rect=%s" % (info["state"], info["w"], info["h"], info["rect"]))
print("   预期：尺寸接近 640x480 而不是 160x28 ->",
      "通过" if info["w"] > 300 and info["h"] > 200 else "失败")

print("\n--- 场景 2：对最小化的窗口执行居中+改尺寸 ---")
w, h = 900, 620
x = left + (aw - w) // 2
y = top + (ah - h) // 2
wc.apply_geometry(hwnd, x, y, w, h)
pump(1.2)
r = wc.get_window_rect(hwnd)
print("   实际 rect=%s 尺寸=%dx%d" % (r, r[2] - r[0], r[3] - r[1]))
print("   预期：被唤醒并变成 900x620 且居中 ->",
      "通过" if (r[2] - r[0], r[3] - r[1]) == (900, 620) else "失败")

print("\n--- 场景 3：窗口被系统最大化后读取到的尺寸 ---")
wc.win32gui.ShowWindow(hwnd, wc.SW_MAXIMIZE)
pump(1.0)
info = find()
print("   state=%s  w=%d h=%d  (系统实际 rect=%s)"
      % (info["state"], info["w"], info["h"], wc.get_window_rect(hwnd)))
print("   预期：读到还原尺寸 900x620，而不是整屏 ->",
      "通过" if (info["w"], info["h"]) == (900, 620) else "失败")

print("\n--- 场景 4：对最大化的窗口执行居中+改尺寸 ---")
w2, h2 = 1100, 700
x2 = left + (aw - w2) // 2
y2 = top + (ah - h2) // 2
wc.apply_geometry(hwnd, x2, y2, w2, h2)
pump(1.2)
r = wc.get_window_rect(hwnd)
cx, cy = (r[0] + r[2]) // 2, (r[1] + r[3]) // 2
print("   实际 rect=%s 尺寸=%dx%d 中心=(%d,%d) 期望中心=(%d,%d)"
      % (r, r[2] - r[0], r[3] - r[1], cx, cy, (left + right) // 2, (top + bottom) // 2))
print("   预期：取消最大化并变成 1100x700 居中 ->",
      "通过" if (r[2] - r[0], r[3] - r[1]) == (1100, 700) and abs(cx - (left + right) // 2) <= 1 else "失败")

print("\n--- 场景 5：撤销回最初的位置尺寸 ---")
wc.apply_geometry(hwnd, 200, 150, 640, 480)
pump(1.0)
r = wc.get_window_rect(hwnd)
print("   撤销后 rect=%s 尺寸=%dx%d" % (r, r[2] - r[0], r[3] - r[1]))
print("   预期：回到 640x480 @(200,150) ->",
      "通过" if (r[0], r[1], r[2] - r[0], r[3] - r[1]) == (200, 150, 640, 480) else "失败")

print("\n--- 场景 6：热键注册 ---")
q = queue.Queue()
th = wc.HotkeyThread([(99, wc.MOD_CONTROL | wc.MOD_ALT | wc.MOD_SHIFT, 0x7B)], q)  # Ctrl+Alt+Shift+F12
th.start()
time.sleep(0.8)
try:
    kind, val = q.get_nowait()
    print("   结果：", kind, val, "-> 失败（被占用）" if kind == "conflict" else "")
except queue.Empty:
    print("   结果：注册成功（无冲突消息）-> 通过")
th.stop()
time.sleep(0.4)

print("\n--- 场景 7：搜索过滤逻辑 ---")
allw = wc.enum_windows(hide_system=False)
sysw = wc.enum_windows(hide_system=True)
print("   含系统窗口 %d 个 / 隐藏后 %d 个" % (len(allw), len(sysw)))
print("   预期：隐藏后数量 <= 全部 ->", "通过" if len(sysw) <= len(allw) else "失败")

print("\n--- 场景 8：可见尺寸（不含隐形边框）---")
# Windows 给带标准边框的窗口加了一圈看不见的可拖拽边框，
# GetWindowRect 算它，截图不算。这里验证按「看得见的尺寸」算是否准确。
bl, bt, br, bb = wc.get_frame_borders(hwnd, "normal")
print("   隐形边框(左/上/右/下) =", (bl, bt, br, bb))
want_w, want_h = 1000, 700
geo = (left + (aw - want_w) // 2 - bl,
       top + (ah - want_h) // 2 - bt,
       want_w + bl + br,
       want_h + bt + bb)
wc.apply_geometry(hwnd, *geo)
root.update()
time.sleep(0.35)
root.update()
vis = wc.get_visible_rect(hwnd)
vw, vh = vis[2] - vis[0], vis[3] - vis[1]
print("   目标可见 %dx%d -> 实际可见 %dx%d" % (want_w, want_h, vw, vh))
print("   预期：一致 ->", "通过" if (vw, vh) == (want_w, want_h) else "失败")

root.destroy()
print("\nEDGE_OK")
