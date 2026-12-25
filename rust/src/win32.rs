//! Win32 平台核心封装：窗口枚举、几何调整与核验、显示器、全局热键与开机自启。
//!
//! 对外统一使用「可见像素」尺寸与位置（扣除 DWM 隐形边框），与截图读数一致。

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, SetLastError, BOOL, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND,
    ERROR_PATH_NOT_FOUND, HANDLE, HWND, LPARAM, RECT,
};
use windows_sys::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HMONITOR, MONITORINFO,
    MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_EXPAND_SZ, REG_SZ,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetMessageW, GetParent, GetWindowLongPtrW,
    GetWindowPlacement, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, IsZoomed, PeekMessageW,
    PostThreadMessageW, SetProcessDPIAware, SetWindowPos, ShowWindowAsync,
    GWL_EXSTYLE, MONITORINFOF_PRIMARY, MSG, PM_NOREMOVE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOWNOACTIVATE, WM_APP, WM_HOTKEY, WM_QUIT,
    WINDOWPLACEMENT, WS_EX_TOOLWINDOW,
};

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const MOD_NOREPEAT: u32 = 0x4000;

const WM_HOTKEYS_STOP: u32 = WM_APP + 0x101;

// 补充声明当前 windows-sys 特性未直接导出的系统函数。
#[link(name = "user32")]
extern "system" {
    fn RegisterHotKey(hwnd: HWND, id: i32, fsmodifiers: u32, vk: u32) -> BOOL;
    fn UnregisterHotKey(hwnd: HWND, id: i32) -> BOOL;
    fn SetProcessDpiAwarenessContext(value: *mut c_void) -> BOOL;
}

#[link(name = "advapi32")]
extern "system" {
    fn RegCreateKeyExW(
        hkey: HKEY,
        lpsubkey: *const u16,
        reserved: u32,
        lpclass: *mut u16,
        dwoptions: u32,
        samdesired: u32,
        lpsecurityattributes: *const c_void,
        phkresult: *mut HKEY,
        lpdwdisposition: *mut u32,
    ) -> u32;
}

const SYSTEM_CLASSES: &[&str] = &[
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
];

const SYSTEM_TITLES: &[&str] = &[
    "Program Manager",
    "Windows 输入体验",
    "Microsoft Text Input Application",
    "Windows Shell Experience Host",
    "Windows Default Lock Screen",
];

// ---------------------------------------------------------------------------
// 公开数据类型
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

impl Size {
    pub fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self { x, y, width, height }
    }

    pub fn right(self) -> i32 {
        self.x.saturating_add(self.width)
    }

    pub fn bottom(self) -> i32 {
        self.y.saturating_add(self.height)
    }

    pub fn is_valid(self) -> bool {
        self.width > 0 && self.height > 0
    }

    pub fn size(self) -> Size {
        Size {
            width: self.width.max(0) as u32,
            height: self.height.max(0) as u32,
        }
    }

    fn from_win32(rect: RECT) -> Self {
        Self {
            x: rect.left,
            y: rect.top,
            width: rect.right - rect.left,
            height: rect.bottom - rect.top,
        }
    }

}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowState {
    #[default]
    Normal,
    Minimized,
    Maximized,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub title: String,
    pub process: String,
    pub process_path: String,
    pub rect: Rect,
    pub visible_rect: Rect,
    pub state: WindowState,
    pub monitor_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorInfo {
    pub device: String,
    pub work: Rect,
    pub primary: bool,
    pub label: String,
    pub rect: Rect,
}

impl Default for MonitorInfo {
    fn default() -> Self {
        Self {
            device: String::new(),
            work: Rect::default(),
            primary: false,
            label: String::new(),
            rect: Rect::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Center,
    Resize,
    CenterResize,
    Restore,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WindowIdentity {
    pub pid: u32,
    pub tid: u32,
    pub class_name: String,
    pub process_path: String,
}

/// 操作前保存的快照，撤销 / 重做时用于恢复外框、可见尺寸、所在屏幕与窗口状态。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Snapshot {
    pub hwnd: isize,
    pub identity: WindowIdentity,
    pub title: String,
    pub process: String,
    pub process_path: String,
    pub rect: Rect,
    pub visible_rect: Rect,
    /// 隐形边框厚度：(左, 上, 右, 下)。
    pub borders: [i32; 4],
    pub state: WindowState,
    pub monitor_device: String,
    pub monitor_label: String,
}

impl Snapshot {
    pub fn visible_size(&self) -> Size {
        self.visible_rect.size()
    }

    pub fn same_window(&self) -> bool {
        same_window(self)
    }
}

// ---------------------------------------------------------------------------
// 基础小工具与缓存
// ---------------------------------------------------------------------------

fn wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn utf16_slice_to_string(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

fn hwnd_raw(hwnd: isize) -> HWND {
    hwnd as HWND
}

fn border_cache() -> &'static Mutex<HashMap<isize, [i32; 4]>> {
    static CACHE: OnceLock<Mutex<HashMap<isize, [i32; 4]>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn process_path_cache() -> &'static Mutex<HashMap<u32, String>> {
    static CACHE: OnceLock<Mutex<HashMap<u32, String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn last_external_fg() -> &'static Mutex<(isize, WindowIdentity)> {
    static LAST: OnceLock<Mutex<(isize, WindowIdentity)>> = OnceLock::new();
    LAST.get_or_init(|| Mutex::new((0, WindowIdentity::default())))
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
}

/// 启用 Per-Monitor V2 DPI 感知；旧系统不支持时退回系统级 DPI 感知。
pub fn enable_dpi_awareness() {
    unsafe {
        if SetProcessDpiAwarenessContext(-4isize as *mut c_void) != 0 {
            return;
        }
        SetProcessDPIAware();
    }
}

fn api_error_text(code: u32) -> String {
    if code == ERROR_ACCESS_DENIED {
        return "无权限操作目标窗口；目标可能以管理员身份运行，请使用同等权限重试".to_string();
    }
    format!("系统拒绝了操作（错误码 {code}），窗口可能已关闭、不支持调整或权限不足")
}

// ---------------------------------------------------------------------------
// 进程、标题、窗口类、状态与边框
// ---------------------------------------------------------------------------

pub fn window_title(hwnd: isize) -> String {
    if hwnd == 0 || unsafe { IsWindow(hwnd_raw(hwnd)) } == 0 {
        return String::new();
    }
    unsafe {
        let len = GetWindowTextLengthW(hwnd_raw(hwnd));
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 2];
        let copied = GetWindowTextW(hwnd_raw(hwnd), buf.as_mut_ptr(), buf.len() as i32);
        if copied <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

fn window_class(hwnd: isize) -> String {
    if hwnd == 0 || unsafe { IsWindow(hwnd_raw(hwnd)) } == 0 {
        return String::new();
    }
    let mut buf = [0u16; 256];
    let copied = unsafe { GetClassNameW(hwnd_raw(hwnd), buf.as_mut_ptr(), buf.len() as i32) };
    if copied <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

fn process_identity(hwnd: isize) -> (u32, u32) {
    if hwnd == 0 {
        return (0, 0);
    }
    let mut pid = 0u32;
    let tid = unsafe { GetWindowThreadProcessId(hwnd_raw(hwnd), &mut pid) };
    (pid, tid)
}

pub fn get_process_path(hwnd: isize) -> String {
    let (pid, _) = process_identity(hwnd);
    process_path_for_pid(pid)
}

fn process_path_for_pid(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    if let Ok(cache) = process_path_cache().lock() {
        if let Some(cached) = cache.get(&pid) {
            return cached.clone();
        }
    }
    let path = query_process_path(pid);
    if let Ok(mut cache) = process_path_cache().lock() {
        if cache.len() > 1500 {
            cache.clear();
        }
        cache.insert(pid, path.clone());
    }
    path
}

fn query_process_path(pid: u32) -> String {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return String::new();
        }
        let _guard = HandleGuard(handle);
        let mut buf = vec![0u16; 32768];
        let mut size = buf.len() as u32;
        if QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size) == 0 {
            return String::new();
        }
        let raw = String::from_utf16_lossy(&buf[..size as usize]);
        normalize_path(&raw)
    }
}

fn normalize_path(raw: &str) -> String {
    let replaced = raw.trim().replace('/', "\\");
    let mut parts: Vec<&str> = Vec::new();
    for part in replaced.split('\\') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    let mut out = String::new();
    if replaced.starts_with('\\') {
        out.push('\\');
    }
    out.push_str(&parts.join("\\"));
    out.to_lowercase()
}

pub fn get_process_name(hwnd: isize) -> String {
    process_name_from_path(&get_process_path(hwnd))
}

fn process_name_from_path(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| path.rsplit('\\').next().unwrap_or(path).to_string())
}

fn window_state(hwnd: isize) -> WindowState {
    unsafe {
        if IsIconic(hwnd_raw(hwnd)) != 0 {
            WindowState::Minimized
        } else if IsZoomed(hwnd_raw(hwnd)) != 0 {
            WindowState::Maximized
        } else {
            WindowState::Normal
        }
    }
}

fn is_cloaked(hwnd: isize) -> bool {
    let mut cloaked: i32 = 0;
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd_raw(hwnd),
            DWMWA_CLOAKED as u32,
            &mut cloaked as *mut i32 as *mut c_void,
            size_of::<i32>() as u32,
        )
    };
    hr == 0 && cloaked != 0
}

fn dwm_visible_rect(hwnd: isize) -> Option<Rect> {
    let mut rect: RECT = unsafe { zeroed() };
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd_raw(hwnd),
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            &mut rect as *mut RECT as *mut c_void,
            size_of::<RECT>() as u32,
        )
    };
    if hr != 0 || rect.right <= rect.left || rect.bottom <= rect.top {
        return None;
    }
    Some(Rect::from_win32(rect))
}

fn outer_rect(hwnd: isize) -> Option<Rect> {
    let mut rect: RECT = unsafe { zeroed() };
    if unsafe { GetWindowRect(hwnd_raw(hwnd), &mut rect) } == 0 {
        return None;
    }
    Some(Rect::from_win32(rect))
}

fn ex_style(hwnd: isize) -> isize {
    unsafe { GetWindowLongPtrW(hwnd_raw(hwnd), GWL_EXSTYLE) }
}

fn read_placement(hwnd: isize) -> Option<WINDOWPLACEMENT> {
    let mut placement: WINDOWPLACEMENT = unsafe { zeroed() };
    placement.length = size_of::<WINDOWPLACEMENT>() as u32;
    if unsafe { GetWindowPlacement(hwnd_raw(hwnd), &mut placement) } == 0 {
        return None;
    }
    Some(placement)
}

/// 最小化时 GetWindowRect 返回 (-32000, -32000)；此时用 rcNormalPosition。
/// 注意 WINDOWPLACEMENT 基于工作区坐标，需要加回 rcWork 与 rcMonitor 的偏移。
fn normal_outer_rect(hwnd: isize, placement: Option<&WINDOWPLACEMENT>) -> Option<Rect> {
    normal_outer_rect_with_monitor(hwnd, placement, None)
}

fn normal_outer_rect_with_monitor(
    hwnd: isize,
    placement: Option<&WINDOWPLACEMENT>,
    monitor: Option<&MonitorInfo>,
) -> Option<Rect> {
    let own_placement;
    let placement = match placement {
        Some(p) => p,
        None => {
            own_placement = read_placement(hwnd)?;
            &own_placement
        }
    };
    let n = placement.rcNormalPosition;
    if n.right <= n.left || n.bottom <= n.top {
        return None;
    }
    let mut rect = Rect::from_win32(n);
    if let Some(info) = monitor {
        // 仅枚举时传入已查询的显示器，此时已排除工具窗口。
        rect.x += info.work.x - info.rect.x;
        rect.y += info.work.y - info.rect.y;
    } else if ex_style(hwnd) & WS_EX_TOOLWINDOW as isize == 0 {
        let monitor = unsafe { MonitorFromWindow(hwnd_raw(hwnd), MONITOR_DEFAULTTONEAREST) };
        if !monitor.is_null() {
            let mut info: MONITORINFO = unsafe { zeroed() };
            info.cbSize = size_of::<MONITORINFO>() as u32;
            if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
                rect.x += info.rcWork.left - info.rcMonitor.left;
                rect.y += info.rcWork.top - info.rcMonitor.top;
            }
        }
    }
    Some(rect)
}

fn meaningful_outer_rect(
    hwnd: isize,
    state: WindowState,
    monitor: Option<&MonitorInfo>,
) -> Option<Rect> {
    if state != WindowState::Normal {
        if let Some(rect) = normal_outer_rect_with_monitor(hwnd, None, monitor) {
            return Some(rect);
        }
    }
    outer_rect(hwnd)
}

fn measure_borders(hwnd: isize, outer: Rect) -> Option<[i32; 4]> {
    let vis = dwm_visible_rect(hwnd)?;
    let borders = [
        vis.x - outer.x,
        vis.y - outer.y,
        outer.right() - vis.right(),
        outer.bottom() - vis.bottom(),
    ];
    if borders.iter().all(|&b| (0..=64).contains(&b))
        && outer.width - borders[0] - borders[2] > 0
        && outer.height - borders[1] - borders[3] > 0
    {
        Some(borders)
    } else {
        None
    }
}

fn borders_for(hwnd: isize, state: WindowState) -> [i32; 4] {
    let outer = if state == WindowState::Normal {
        outer_rect(hwnd)
    } else {
        None
    };
    borders_for_outer(hwnd, outer)
}

fn borders_for_outer(hwnd: isize, normal_outer: Option<Rect>) -> [i32; 4] {
    if let Some(borders) = normal_outer.and_then(|outer| measure_borders(hwnd, outer)) {
        if let Ok(mut cache) = border_cache().lock() {
            cache.insert(hwnd, borders);
        }
        return borders;
    }
    border_cache()
        .lock()
        .ok()
        .and_then(|cache| cache.get(&hwnd).copied())
        .unwrap_or([0, 0, 0, 0])
}

fn inset_by_borders(rect: Rect, borders: [i32; 4]) -> Rect {
    Rect {
        x: rect.x + borders[0],
        y: rect.y + borders[1],
        width: (rect.width - borders[0] - borders[2]).max(1),
        height: (rect.height - borders[1] - borders[3]).max(1),
    }
}

fn identity_of(hwnd: isize) -> Option<WindowIdentity> {
    if hwnd == 0 || unsafe { IsWindow(hwnd_raw(hwnd)) } == 0 {
        return None;
    }
    let (pid, tid) = process_identity(hwnd);
    if pid == 0 {
        return None;
    }
    Some(WindowIdentity {
        pid,
        tid,
        class_name: window_class(hwnd),
        process_path: get_process_path(hwnd),
    })
}

// ---------------------------------------------------------------------------
// 显示器
// ---------------------------------------------------------------------------

// 只在本轮枚举中按句柄复用显示器信息，完整列表仍以 EnumDisplayMonitors 为准。
#[derive(Default)]
struct MonitorScan {
    cached: HashMap<HMONITOR, MonitorInfo>,
    result: Vec<MonitorInfo>,
}

unsafe extern "system" fn enum_monitor_proc(
    monitor: HMONITOR,
    _hdc: windows_sys::Win32::Graphics::Gdi::HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let scan = &mut *(lparam as *mut MonitorScan);
    let info = scan.cached.remove(&monitor).or_else(|| monitor_info_from_handle(monitor));
    if let Some(info) = info {
        scan.result.push(info);
    }
    1
}

fn monitor_info_from_handle(monitor: HMONITOR) -> Option<MonitorInfo> {
    if monitor.is_null() {
        return None;
    }
    let mut info: MONITORINFOEXW = unsafe { zeroed() };
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let ok = unsafe {
        GetMonitorInfoW(
            monitor,
            &mut info.monitorInfo as *mut MONITORINFO,
        )
    };
    if ok == 0 {
        return None;
    }
    let device = utf16_slice_to_string(&info.szDevice);
    let primary = info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0;
    let short = device.rsplit('\\').next().unwrap_or(&device);
    let number = short.strip_prefix("DISPLAY").unwrap_or(short);
    let label = format!("屏 {number}{}", if primary { " · 主屏" } else { "" });
    Some(MonitorInfo {
        device,
        work: Rect::from_win32(info.monitorInfo.rcWork),
        primary,
        label,
        rect: Rect::from_win32(info.monitorInfo.rcMonitor),
    })
}

impl MonitorScan {
    fn for_window(&mut self, hwnd: HWND) -> Option<&MonitorInfo> {
        use std::collections::hash_map::Entry;

        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let info = match self.cached.entry(monitor) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(monitor_info_from_handle(monitor)?),
        };
        Some(info)
    }

    fn into_list(mut self) -> Vec<MonitorInfo> {
        unsafe {
            EnumDisplayMonitors(
                null_mut(),
                null(),
                Some(enum_monitor_proc),
                &mut self as *mut MonitorScan as LPARAM,
            );
        }
        self.result.sort_by(|a, b| (!a.primary, &a.device).cmp(&(!b.primary, &b.device)));
        self.result
    }
}

pub fn monitors() -> Vec<MonitorInfo> {
    MonitorScan::default().into_list()
}

fn monitor_for_window(hwnd: isize) -> Option<MonitorInfo> {
    let monitor = unsafe { MonitorFromWindow(hwnd_raw(hwnd), MONITOR_DEFAULTTONEAREST) };
    monitor_info_from_handle(monitor)
}

fn primary_monitor(list: &[MonitorInfo]) -> Option<MonitorInfo> {
    list.iter()
        .find(|m| m.primary)
        .cloned()
        .or_else(|| list.first().cloned())
}

/// 解析目标显示器。target 支持 "current"、"primary"、设备名（\\.\DISPLAY1）或标签（"屏 1"）。
/// 指定设备断开时回退到主屏。
pub fn resolve_monitor(hwnd: isize, target: &str) -> Option<MonitorInfo> {
    resolve_monitor_with_fallback(hwnd, target).map(|(monitor, _)| monitor)
}

/// 与 resolve_monitor 相同，同时返回是否因目标显示器缺失而发生回退。
pub fn resolve_monitor_with_fallback(
    hwnd: isize,
    target: &str,
) -> Option<(MonitorInfo, bool)> {
    let list = monitors();
    let primary = primary_monitor(&list)?;
    let target = target.trim();
    if target.is_empty() || target.eq_ignore_ascii_case("current") {
        if hwnd != 0 {
            let handle = unsafe { MonitorFromWindow(hwnd_raw(hwnd), MONITOR_DEFAULTTONEAREST) };
            if let Some(current) = monitor_info_from_handle(handle) {
                if let Some(found) = list.iter().find(|m| m.device == current.device) {
                    return Some((found.clone(), false));
                }
                return Some((current, false));
            }
        }
        return Some((primary, false));
    }
    if target.eq_ignore_ascii_case("primary") {
        return Some((primary, false));
    }
    if let Some(found) = list
        .iter()
        .find(|m| m.device.eq_ignore_ascii_case(target) || m.label == target)
    {
        return Some((found.clone(), false));
    }
    Some((primary, true))
}

// ---------------------------------------------------------------------------
// 枚举与前台窗口
// ---------------------------------------------------------------------------

pub fn is_own_window(hwnd: isize) -> bool {
    let (pid, _) = process_identity(hwnd);
    pid != 0 && pid == unsafe { GetCurrentProcessId() }
}

struct EnumContext {
    hide_system: bool,
    exclude_own: bool,
    own_pid: u32,
    monitors: MonitorScan,
    result: Vec<WindowInfo>,
}

unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam as *mut EnumContext);
    let hwnd_isize = hwnd as isize;
    if IsWindowVisible(hwnd) == 0 || !GetParent(hwnd).is_null() {
        return 1;
    }
    if ex_style(hwnd_isize) & WS_EX_TOOLWINDOW as isize != 0 {
        return 1;
    }
    let (pid, _) = process_identity(hwnd_isize);
    if ctx.exclude_own && pid == ctx.own_pid {
        return 1;
    }
    let title = window_title(hwnd_isize);
    if title.trim().is_empty() || is_cloaked(hwnd_isize) {
        return 1;
    }
    if ctx.hide_system {
        let class = window_class(hwnd_isize);
        if SYSTEM_CLASSES.contains(&class.as_str()) || SYSTEM_TITLES.contains(&title.as_str()) {
            return 1;
        }
    }
    let state = window_state(hwnd_isize);
    let monitor = ctx.monitors.for_window(hwnd);
    let Some(rect) = meaningful_outer_rect(hwnd_isize, state, monitor) else {
        return 1;
    };
    let borders = borders_for_outer(hwnd_isize, (state == WindowState::Normal).then_some(rect));
    let visible_rect = inset_by_borders(rect, borders);
    if !visible_rect.is_valid() {
        return 1;
    }
    let process_path = process_path_for_pid(pid);
    let process = process_name_from_path(&process_path);
    let monitor_label = monitor
        .map(|m| m.label.clone())
        .unwrap_or_else(|| "显示器未知".to_string());
    ctx.result.push(WindowInfo {
        hwnd: hwnd_isize,
        title,
        process,
        process_path,
        rect,
        visible_rect,
        state,
        monitor_label,
    });
    1
}

/// 按 Z 序列举可见顶层窗口，测试可选择包含本进程的窗口。
pub fn enum_windows_filtered(hide_system: bool, exclude_own: bool) -> Vec<WindowInfo> {
    scan_windows(hide_system, exclude_own).result
}

/// 枚举本进程以外的可见窗口，并复用本轮已查到的显示器信息。
pub fn enum_windows_with_monitors(hide_system: bool) -> (Vec<WindowInfo>, Vec<MonitorInfo>) {
    let ctx = scan_windows(hide_system, true);
    (ctx.result, ctx.monitors.into_list())
}

fn scan_windows(hide_system: bool, exclude_own: bool) -> EnumContext {
    let mut ctx = EnumContext {
        hide_system,
        exclude_own,
        own_pid: unsafe { GetCurrentProcessId() },
        monitors: MonitorScan::default(),
        result: Vec::new(),
    };
    unsafe {
        EnumWindows(Some(enum_windows_proc), &mut ctx as *mut EnumContext as LPARAM);
    }
    if let Ok(mut cache) = border_cache().lock() {
        if cache.len() > 400 {
            let alive: HashSet<isize> = ctx.result.iter().map(|w| w.hwnd).collect();
            cache.retain(|hwnd, _| alive.contains(hwnd));
        }
    }
    ctx
}

/// 返回当前外部前台窗口句柄；若本工具窗口正处于前台，返回最近一次有效的外部前台窗口。
pub fn foreground_window() -> isize {
    let hwnd = unsafe { GetForegroundWindow() } as isize;
    if hwnd != 0 && !is_own_window(hwnd) {
        remember_external_fg(hwnd);
        return hwnd;
    }
    hotkey_target_window()
}

fn remember_external_fg(hwnd: isize) {
    if let Some(identity) = identity_of(hwnd) {
        if let Ok(mut slot) = last_external_fg().lock() {
            *slot = (hwnd, identity);
        }
    }
}

/// 全局热键的目标窗口：优先外部前台窗口；前台是本工具时退回最近一次外部前台窗口。
pub fn hotkey_target_window() -> isize {
    let raw = unsafe { GetForegroundWindow() } as isize;
    if raw != 0 && !is_own_window(raw) {
        remember_external_fg(raw);
        return raw;
    }
    if let Ok(slot) = last_external_fg().lock() {
        if slot.0 != 0 && identity_of(slot.0).as_ref() == Some(&slot.1) {
            return slot.0;
        }
    }
    0
}

// ---------------------------------------------------------------------------
// 快照、居中 / 改尺寸 / 核验与撤销恢复
// ---------------------------------------------------------------------------

pub fn snapshot(hwnd: isize) -> Result<Snapshot, String> {
    let identity = identity_of(hwnd).ok_or_else(|| "窗口已关闭或句柄无效".to_string())?;
    let state = window_state(hwnd);
    let placement = read_placement(hwnd);
    let rect = if state != WindowState::Normal {
        normal_outer_rect(hwnd, placement.as_ref()).or_else(|| outer_rect(hwnd))
    } else {
        outer_rect(hwnd)
    }
    .ok_or_else(|| "无法读取窗口位置".to_string())?;
    if !rect.is_valid() {
        return Err("窗口外框尺寸无效".to_string());
    }
    let borders = borders_for(hwnd, state);
    let visible_rect = inset_by_borders(rect, borders);
    let process_path = identity.process_path.clone();
    let process = Path::new(&process_path)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let monitor = monitor_for_window(hwnd);
    Ok(Snapshot {
        hwnd,
        identity,
        title: window_title(hwnd),
        process,
        process_path,
        rect,
        visible_rect,
        borders,
        state,
        monitor_device: monitor
            .as_ref()
            .map(|m| m.device.clone())
            .unwrap_or_else(|| "primary".to_string()),
        monitor_label: monitor
            .map(|m| m.label)
            .unwrap_or_else(|| "显示器未知".to_string()),
    })
}

pub fn same_window(snapshot: &Snapshot) -> bool {
    identity_of(snapshot.hwnd).as_ref() == Some(&snapshot.identity)
}

fn fit_size(size: Size, bounds: Size, ratio: Option<f64>) -> Size {
    let w = size.width.max(1);
    let h = size.height.max(1);
    let aw = bounds.width.max(1) as f64;
    let ah = bounds.height.max(1) as f64;
    if let Some(r) = ratio.filter(|r| r.is_finite() && *r > 0.0) {
        let target_w = (w as f64).min(h as f64 * r);
        let target_h = target_w / r;
        let factor = (aw / target_w).min(ah / target_h).min(1.0);
        Size {
            width: (target_w * factor).round().max(1.0) as u32,
            height: (target_h * factor).round().max(1.0) as u32,
        }
    } else {
        Size {
            width: (w.min(bounds.width.max(1))).max(1),
            height: (h.min(bounds.height.max(1))).max(1),
        }
    }
}

fn centered_rect(area: Rect, size: Size) -> Rect {
    let x = area.x + (area.width - size.width as i32) / 2;
    let y = area.y + (area.height - size.height as i32) / 2;
    Rect::new(x, y, size.width as i32, size.height as i32)
}

fn rect_close(a: Rect, b: Rect, tolerance: i32) -> bool {
    (a.x - b.x).abs() <= tolerance
        && (a.y - b.y).abs() <= tolerance
        && (a.right() - b.right()).abs() <= tolerance
        && (a.bottom() - b.bottom()).abs() <= tolerance
}

fn geometry_feedback(expected: Rect, actual: Option<&Snapshot>, target_state: WindowState) -> Result<(), String> {
    let Some(actual) = actual else {
        return Err("窗口已关闭或无法读取实际结果".to_string());
    };
    if rect_close(expected, actual.visible_rect, 1) && actual.state == target_state {
        return Ok(());
    }
    if (actual.visible_rect.width - expected.width).abs() > 1
        || (actual.visible_rect.height - expected.height).abs() > 1
    {
        return Err(format!(
            "应用限制或调整了尺寸：目标 {} × {}，实际 {} × {}",
            expected.width, expected.height, actual.visible_rect.width, actual.visible_rect.height
        ));
    }
    Err("窗口位置或状态未达到目标，可能被应用自行恢复".to_string())
}

fn wait_state_settled(hwnd: isize, expect_normal: bool, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let state = window_state(hwnd);
        if (expect_normal && state == WindowState::Normal)
            || (!expect_normal && state != WindowState::Normal)
        {
            return;
        }
        if Instant::now() >= deadline {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn restore_to_normal(hwnd: isize) {
    if window_state(hwnd) != WindowState::Normal {
        unsafe {
            ShowWindowAsync(hwnd_raw(hwnd), SW_RESTORE);
        }
        wait_state_settled(hwnd, true, Duration::from_millis(300));
        thread::sleep(Duration::from_millis(60));
    }
}

fn write_visible_rect(
    hwnd: isize,
    expected: Rect,
    borders: [i32; 4],
    move_only: bool,
) -> Result<(), String> {
    restore_to_normal(hwnd);
    let x = expected.x - borders[0];
    let y = expected.y - borders[1];
    let width = expected.width + borders[0] + borders[2];
    let height = expected.height + borders[1] + borders[3];
    let flags = SWP_NOZORDER | SWP_NOACTIVATE | if move_only { SWP_NOSIZE } else { 0 };
    unsafe {
        SetLastError(0);
        let ok = SetWindowPos(
            hwnd_raw(hwnd),
            null_mut(),
            x,
            y,
            if move_only { 0 } else { width },
            if move_only { 0 } else { height },
            flags,
        );
        if ok == 0 {
            return Err(api_error_text(GetLastError()));
        }
    }
    Ok(())
}

fn window_info_from_snapshot(snap: Snapshot) -> WindowInfo {
    WindowInfo {
        hwnd: snap.hwnd,
        title: snap.title,
        process: snap.process,
        process_path: snap.process_path,
        rect: snap.rect,
        visible_rect: snap.visible_rect,
        state: snap.state,
        monitor_label: snap.monitor_label,
    }
}

fn live_snapshot(hwnd: isize) -> Result<Snapshot, String> {
    snapshot(hwnd)
}

fn checked_size(size: Size) -> Result<Size, String> {
    if !(1..=99_999).contains(&size.width) || !(1..=99_999).contains(&size.height) {
        return Err("宽高需要是 1~99999 的正整数".to_string());
    }
    Ok(size)
}

fn center_resize_rect(work: Rect, size: Size, shrink: bool, aspect: Option<f64>) -> Rect {
    let size = if shrink { fit_size(size, work.size(), aspect) } else { size };
    centered_rect(work, size)
}

/// 滑块拖动中的中间位置只写入一次，松手后通过 apply 完成边框校准和结果核验。
pub fn preview_center_resize(
    before: &Snapshot,
    size: Size,
    target_monitor: &str,
    shrink: bool,
    aspect: Option<f64>,
) -> Result<(), String> {
    let hwnd = before.hwnd;
    let size = checked_size(size)?;
    let monitor = resolve_monitor(hwnd, target_monitor)
        .ok_or_else(|| "无法获取显示器工作区，未执行操作".to_string())?;
    let expected = center_resize_rect(monitor.work, size, shrink, aspect);
    if !same_window(before) {
        return Err("目标窗口已关闭或身份已变化".into());
    }
    if window_state(hwnd) != WindowState::Normal {
        restore_to_normal(hwnd);
        if !same_window(before) || window_state(hwnd) != WindowState::Normal {
            return Err("目标窗口已变化或尚未还原".into());
        }
    }
    write_visible_rect(hwnd, expected, borders_for(hwnd, WindowState::Normal), false)
}

/// 执行居中、改尺寸、居中并改尺寸，完成后读回实际结果核验；不一致时返回 Err 并说明实际尺寸。
/// 完整状态恢复（含原始最大化/最小化状态）请调用 restore(&snapshot)。
pub fn apply(
    hwnd: isize,
    operation: Operation,
    size: Option<Size>,
    target_monitor: &str,
    shrink: bool,
    aspect: Option<f64>,
) -> Result<WindowInfo, String> {
    if operation == Operation::Restore {
        return Err("Operation::Restore 需要通过 restore(&Snapshot) 提供原快照；apply 不隐式还原未指定的历史状态".to_string());
    }

    let mut before = snapshot(hwnd)?;
    if !same_window(&before) {
        return Err("目标窗口已关闭或身份变化，未执行操作".to_string());
    }
    let (monitor, missing) = resolve_monitor_with_fallback(hwnd, target_monitor)
        .ok_or_else(|| "无法获取显示器工作区，未执行操作".to_string())?;

    let requested = match operation {
        Operation::Center => before.visible_size(),
        Operation::Resize | Operation::CenterResize => {
            checked_size(size.ok_or_else(|| "宽高需要是有效的正整数".to_string())?)?
        }
        Operation::Restore => unreachable!(),
    };

    let cross_monitor = monitor.device != before.monitor_device;

    if before.state != WindowState::Normal {
        if let Ok(mut cache) = border_cache().lock() {
            cache.remove(&hwnd);
        }
        restore_to_normal(hwnd);
        if window_state(hwnd) == WindowState::Normal {
            before.borders = borders_for(hwnd, WindowState::Normal);
            if let Some(live_outer) = outer_rect(hwnd) {
                before.rect = live_outer;
                before.visible_rect = inset_by_borders(live_outer, before.borders);
            }
        }
    }

    let mut expected = match operation {
        Operation::Center => centered_rect(monitor.work, requested),
        Operation::Resize => Rect::new(
            before.visible_rect.x,
            before.visible_rect.y,
            requested.width as i32,
            requested.height as i32,
        ),
        Operation::CenterResize => center_resize_rect(monitor.work, requested, shrink, aspect),
        Operation::Restore => unreachable!(),
    };

    write_visible_rect(
        hwnd,
        expected,
        before.borders,
        operation == Operation::Center && !cross_monitor,
    )?;

    thread::sleep(Duration::from_millis(60));
    let mut calibrated = false;
    let settle_deadline = Instant::now() + Duration::from_millis(400);
    loop {
        if !same_window(&before) {
            return Err("核验期间窗口已关闭或身份改变".to_string());
        }
        let actual = live_snapshot(hwnd)?;

        if !calibrated && Instant::now() < settle_deadline {
            let (check_monitor, check_missing) = resolve_monitor_with_fallback(hwnd, &monitor.device)
                .unwrap_or((monitor.clone(), missing));
            if (check_missing || cross_monitor) && operation != Operation::Resize {
                expected = centered_rect(check_monitor.work, expected.size());
            }
            let current_borders = borders_for(hwnd, WindowState::Normal);
            if check_missing || cross_monitor || current_borders != before.borders {
                calibrated = true;
                write_visible_rect(hwnd, expected, current_borders, false)?;
                thread::sleep(Duration::from_millis(60));
                continue;
            }
        }

        if geometry_feedback(expected, Some(&actual), WindowState::Normal).is_ok() {
            return Ok(window_info_from_snapshot(actual));
        }
        if Instant::now() >= settle_deadline {
            return geometry_feedback(expected, Some(&actual), WindowState::Normal)
                .and(Ok(window_info_from_snapshot(actual)));
        }
        thread::sleep(Duration::from_millis(40));
    }
}

/// 按完整快照撤销 / 重做：恢复位置、可见尺寸与原始窗口状态（正常 / 最小化 / 最大化）。
pub fn restore(snapshot: &Snapshot) -> Result<WindowInfo, String> {
    if !same_window(snapshot) {
        return Err("目标窗口已关闭或身份发生变化，未执行恢复".to_string());
    }
    let (monitor, fallback) = resolve_monitor_with_fallback(snapshot.hwnd, &snapshot.monitor_device)
        .ok_or_else(|| "无法获取显示器工作区，未执行操作".to_string())?;
    let target_visible = if fallback {
        let work_size = Size {
            width: monitor.work.width.max(1) as u32,
            height: monitor.work.height.max(1) as u32,
        };
        let size = fit_size(snapshot.visible_size(), work_size, None);
        centered_rect(monitor.work, size)
    } else {
        snapshot.visible_rect
    };
    let mut owned = snapshot.clone();
    restore_impl(&mut owned, &target_visible, &monitor.device, snapshot.state)
}

fn restore_impl(
    snap: &mut Snapshot,
    expected: &Rect,
    monitor_device: &str,
    target_state: WindowState,
) -> Result<WindowInfo, String> {
    let initial_borders = snap.borders;
    write_visible_rect(snap.hwnd, *expected, initial_borders, false)?;
    thread::sleep(Duration::from_millis(100));

    if !same_window(snap) {
        return Err("核验期间窗口已关闭或身份改变".to_string());
    }

    let (monitor, missing) = resolve_monitor_with_fallback(snap.hwnd, monitor_device)
        .map(|(m, fb)| (Some(m), fb))
        .unwrap_or((None, true));
    let mut expected_final = *expected;
    if let Some(m) = monitor {
        if (missing || snap.monitor_device != m.device) && target_state != WindowState::Minimized {
            expected_final = centered_rect(m.work, expected.size());
        }
    }

    let current_borders = borders_for(snap.hwnd, WindowState::Normal);
    if missing || current_borders != initial_borders {
        write_visible_rect(snap.hwnd, expected_final, current_borders, false)?;
        thread::sleep(Duration::from_millis(60));
    }

    unsafe {
        match target_state {
            WindowState::Normal => {
                if window_state(snap.hwnd) != WindowState::Normal {
                    ShowWindowAsync(hwnd_raw(snap.hwnd), SW_SHOWNOACTIVATE);
                }
            }
            WindowState::Maximized => {
                ShowWindowAsync(hwnd_raw(snap.hwnd), SW_MAXIMIZE);
            }
            WindowState::Minimized => {
                ShowWindowAsync(hwnd_raw(snap.hwnd), SW_MINIMIZE);
            }
        }
    }

    let deadline = Instant::now() + Duration::from_millis(450);
    loop {
        if !same_window(snap) {
            return Err("核验期间窗口已关闭或身份改变".to_string());
        }
        if let Ok(actual) = live_snapshot(snap.hwnd) {
            if geometry_feedback(expected_final, Some(&actual), target_state).is_ok() {
                return Ok(window_info_from_snapshot(actual));
            }
        }
        if Instant::now() >= deadline {
            let actual = live_snapshot(snap.hwnd).ok();
            geometry_feedback(expected_final, actual.as_ref(), target_state)?;
            return Err("窗口已关闭或无法读取实际结果".to_string());
        }
        thread::sleep(Duration::from_millis(40));
    }
}

// ---------------------------------------------------------------------------
// 全局热键：独立线程 + 消息循环
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyBinding {
    pub id: i32,
    pub mods: u32,
    pub vk: u32,
}

impl HotkeyBinding {
    pub fn new(id: i32, mods: u32, vk: u32) -> Self {
        Self { id, mods, vk }
    }

    pub fn parse(id: i32, text: &str) -> Option<Self> {
        let (mods, vk) = parse_hotkey(text)?;
        Some(Self { id, mods, vk })
    }
}

impl From<(i32, u32, u32)> for HotkeyBinding {
    fn from((id, mods, vk): (i32, u32, u32)) -> Self {
        Self { id, mods, vk }
    }
}

impl From<&HotkeyBinding> for HotkeyBinding {
    fn from(b: &HotkeyBinding) -> Self {
        *b
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyEvent {
    Triggered(i32),
    Conflict(i32),
}

const CANON_KEYS: &[(&str, u32)] = &[
    ("space", 0x20),
    ("enter", 0x0D),
    ("return", 0x0D),
    ("tab", 0x09),
    ("esc", 0x1B),
    ("escape", 0x1B),
    ("backspace", 0x08),
    ("delete", 0x2E),
    ("del", 0x2E),
    ("insert", 0x2D),
    ("ins", 0x2D),
    ("home", 0x24),
    ("end", 0x23),
    ("pageup", 0x21),
    ("pgup", 0x21),
    ("pagedown", 0x22),
    ("pgdn", 0x22),
    ("left", 0x25),
    ("←", 0x25),
    ("up", 0x26),
    ("↑", 0x26),
    ("right", 0x27),
    ("→", 0x27),
    ("down", 0x28),
    ("↓", 0x28),
    ("prtsc", 0x2C),
    ("printscreen", 0x2C),
    ("print", 0x2C),
    ("pause", 0x13),
    ("capslock", 0x14),
    ("caps_lock", 0x14),
    ("-", 0xBD),
    ("=", 0xBB),
    ("[", 0xDB),
    ("]", 0xDD),
    ("\\", 0xDC),
    (";", 0xBA),
    ("'", 0xDE),
    (",", 0xBC),
    (".", 0xBE),
    ("/", 0xBF),
    ("`", 0xC0),
];

fn key_label_to_vk(token: &str) -> Option<u32> {
    if token.chars().count() == 1 {
        let ch = token.chars().next()?;
        if ch.is_ascii_alphanumeric() {
            return Some(ch.to_ascii_uppercase() as u32);
        }
    }
    if let Some(rest) = token.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(0x70 + n - 1);
            }
        }
    }
    CANON_KEYS
        .iter()
        .find(|(label, _)| *label == token)
        .map(|(_, vk)| *vk)
}

/// 解析形如 "ctrl+alt+c" 的热键，返回 (修饰键掩码, 虚拟键码)。至少需要一个修饰键。
pub fn parse_hotkey(text: &str) -> Option<(u32, u32)> {
    if text.trim().is_empty() {
        return None;
    }
    let normalized = text
        .trim()
        .replace('＋', "+")
        .replace('：', ":")
        .to_lowercase();
    let normalized = normalized.trim();
    if let Some(rest) = normalized.strip_prefix("ctrl:") {
        return parse_hotkey(&rest.replace(':', "+"));
    }
    let mut mods = 0u32;
    let mut vk: Option<u32> = None;
    for raw in normalized.split('+') {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        match token {
            "ctrl" | "control" | "ctl" => {
                mods |= MOD_CONTROL;
                continue;
            }
            "alt" | "option" => {
                mods |= MOD_ALT;
                continue;
            }
            "shift" => {
                mods |= MOD_SHIFT;
                continue;
            }
            "win" | "super" | "meta" | "windows" => {
                mods |= MOD_WIN;
                continue;
            }
            _ => {}
        }
        let key = key_label_to_vk(token)?;
        if vk.is_some() {
            return None;
        }
        vk = Some(key);
    }
    match (mods, vk) {
        (m, Some(k)) if m != 0 => Some((m, k)),
        _ => None,
    }
}

pub fn format_hotkey(mods: u32, vk: u32) -> String {
    let mut parts: Vec<String> = Vec::new();
    if mods & MOD_CONTROL != 0 {
        parts.push("ctrl".to_string());
    }
    if mods & MOD_ALT != 0 {
        parts.push("alt".to_string());
    }
    if mods & MOD_SHIFT != 0 {
        parts.push("shift".to_string());
    }
    if mods & MOD_WIN != 0 {
        parts.push("win".to_string());
    }
    let key_label = match vk {
        0x20 => "space".to_string(),
        0x0D => "enter".to_string(),
        0x09 => "tab".to_string(),
        0x1B => "esc".to_string(),
        0x08 => "backspace".to_string(),
        0x2E => "delete".to_string(),
        0x2D => "insert".to_string(),
        0x24 => "home".to_string(),
        0x23 => "end".to_string(),
        0x21 => "pageup".to_string(),
        0x22 => "pagedown".to_string(),
        0x25 => "left".to_string(),
        0x26 => "up".to_string(),
        0x27 => "right".to_string(),
        0x28 => "down".to_string(),
        0x2C => "prtsc".to_string(),
        0x13 => "pause".to_string(),
        0xBD => "-".to_string(),
        0xBB => "=".to_string(),
        0xDB => "[".to_string(),
        0xDD => "]".to_string(),
        0xDC => "\\".to_string(),
        0xBA => ";".to_string(),
        0xDE => "'".to_string(),
        0xBC => ",".to_string(),
        0xBE => ".".to_string(),
        0xBF => "/".to_string(),
        0xC0 => "`".to_string(),
        0x70..=0x87 => format!("f{}", vk - 0x70 + 1),
        0x30..=0x39 | 0x41..=0x5A => char::from_u32(vk).map(|c| c.to_string()).unwrap_or_default(),
        _ => format!("?{vk:02X}"),
    };
    parts.push(key_label.to_lowercase());
    parts.join("+")
}

struct HotkeyRegistrations(Vec<i32>);

impl Drop for HotkeyRegistrations {
    fn drop(&mut self) {
        for &id in &self.0 {
            unsafe {
                UnregisterHotKey(null_mut(), id);
            }
        }
        self.0.clear();
    }
}

pub struct HotkeyService {
    thread_id: u32,
    stopping: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

struct NotifyHotkeyDisconnect<'a>(&'a dyn Fn());

impl Drop for NotifyHotkeyDisconnect<'_> {
    fn drop(&mut self) {
        (self.0)();
    }
}

impl HotkeyService {
    /// 启动全局热键线程，通过 sender 发送注册冲突和触发事件。
    /// 每次事件入队和线程释放发送端后调用 notify。回调在热键线程执行，应立即返回。
    pub fn start_with_notify<I>(
        bindings: I,
        sender: mpsc::Sender<HotkeyEvent>,
        notify: impl Fn() + Send + 'static,
    ) -> Result<Self, String>
    where
        I: IntoIterator,
        I::Item: Into<HotkeyBinding>,
    {
        let bindings: Vec<HotkeyBinding> = bindings.into_iter().map(Into::into).collect();
        let stopping = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread_stopping = stopping.clone();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<u32>(0);

        let handle = thread::Builder::new()
            .name("wincenter-hotkeys".to_string())
            .spawn(move || {
                // 局部变量逆序析构，保证提前退出时也先断开队列，再唤醒接收方。
                let _on_disconnect = NotifyHotkeyDisconnect(&notify);
                let tx = sender;
                let send = |event| tx.send(event).map(|_| notify());

                let thread_id = unsafe { GetCurrentThreadId() };
                // 先触碰消息队列，确保 PostThreadMessage 与 RegisterHotKey 有归属队列。
                let mut msg: MSG = unsafe { zeroed() };
                unsafe {
                    PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
                }
                if ready_tx.send(thread_id).is_err() {
                    return;
                }

                let mut registered = HotkeyRegistrations(Vec::new());
                for binding in &bindings {
                    if thread_stopping.load(std::sync::atomic::Ordering::SeqCst) {
                        return;
                    }
                    let ok = unsafe {
                        RegisterHotKey(
                            null_mut(),
                            binding.id,
                            binding.mods | MOD_NOREPEAT,
                            binding.vk,
                        )
                    };
                    if ok != 0 {
                        registered.0.push(binding.id);
                    } else if send(HotkeyEvent::Conflict(binding.id)).is_err() {
                        return;
                    }
                }

                while !thread_stopping.load(std::sync::atomic::Ordering::SeqCst) {
                    let ret = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
                    if ret <= 0 {
                        break;
                    }
                    if msg.message == WM_HOTKEY {
                        if send(HotkeyEvent::Triggered(msg.wParam as i32)).is_err() {
                            break;
                        }
                    } else if msg.message == WM_HOTKEYS_STOP {
                        break;
                    }
                }
                drop(registered);
            })
            .map_err(|e| format!("无法启动热键线程：{e}"))?;

        let thread_id = match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(id) => id,
            Err(_) => {
                // 超时后关闭握手通道，让迟到的线程在进入消息循环前退出。
                drop(ready_rx);
                let _ = handle.join();
                return Err("热键线程初始化超时".to_string());
            }
        };

        Ok(Self {
            thread_id,
            stopping,
            handle: Some(handle),
        })
    }

    pub fn thread_id(&self) -> u32 {
        self.thread_id
    }

    /// 停止热键线程并注销全部已注册热键；可重复调用，Drop 时也会自动调用。
    pub fn stop(&mut self) {
        self.stopping
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if self.thread_id != 0 {
            unsafe {
                PostThreadMessageW(self.thread_id, WM_HOTKEYS_STOP, 0, 0);
                PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
            }
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        self.thread_id = 0;
    }
}

impl Drop for HotkeyService {
    fn drop(&mut self) {
        self.stop();
    }
}

// ---------------------------------------------------------------------------
// 开机自启：HKCU\Software\Microsoft\Windows\CurrentVersion\Run
// ---------------------------------------------------------------------------

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "WinCenter";

pub fn autostart_command() -> String {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    format!("\"{exe}\" --minimized")
}

pub fn read_autostart_command() -> String {
    unsafe {
        let path = wide_null(RUN_KEY);
        let mut key: HKEY = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_QUERY_VALUE, &mut key) != 0 {
            return String::new();
        }
        let _guard = RegKeyGuard(key);
        let name = wide_null(RUN_VALUE);
        let mut kind = 0u32;
        let mut bytes = 0u32;
        if RegQueryValueExW(
            key,
            name.as_ptr(),
            null(),
            &mut kind,
            null_mut(),
            &mut bytes,
        ) != 0
            || (kind != REG_SZ && kind != REG_EXPAND_SZ)
            || bytes < 2
        {
            return String::new();
        }
        let mut buf = vec![0u8; bytes as usize];
        if RegQueryValueExW(
            key,
            name.as_ptr(),
            null(),
            &mut kind,
            buf.as_mut_ptr(),
            &mut bytes,
        ) != 0
        {
            return String::new();
        }
        let units: Vec<u16> = buf[..bytes as usize]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        utf16_slice_to_string(&units)
    }
}

pub fn registered_exe_path(command: &str) -> String {
    let text = command.trim();
    if let Some(rest) = text.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return rest[..end].to_string();
        }
    }
    text.split_whitespace().next().unwrap_or("").to_string()
}

pub fn set_autostart(enable: bool) -> bool {
    unsafe {
        let path = wide_null(RUN_KEY);
        let mut key: HKEY = null_mut();
        if enable {
            let ret = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                0,
                null_mut(),
                0,
                KEY_SET_VALUE,
                null(),
                &mut key,
                null_mut(),
            );
            if ret != 0 {
                return false;
            }
            let _guard = RegKeyGuard(key);
            let name = wide_null(RUN_VALUE);
            let data = wide_null(&autostart_command());
            let bytes = (data.len() * size_of::<u16>()) as u32;
            RegSetValueExW(
                key,
                name.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr() as *const u8,
                bytes,
            ) == 0
        } else {
            if RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_SET_VALUE, &mut key) != 0 {
                return true;
            }
            let _guard = RegKeyGuard(key);
            let name = wide_null(RUN_VALUE);
            let ret = RegDeleteValueW(key, name.as_ptr());
            ret == 0 || ret == ERROR_FILE_NOT_FOUND || ret == ERROR_PATH_NOT_FOUND
        }
    }
}

// ---------------------------------------------------------------------------
// 单元测试（含只读显示器枚举，不移动窗口）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 热键解析与格式化() {
        assert_eq!(parse_hotkey("ctrl+alt+c"), Some((MOD_CONTROL | MOD_ALT, b'C' as u32)));
        assert_eq!(
            parse_hotkey(" Win + Shift + F12 "),
            Some((MOD_WIN | MOD_SHIFT, 0x7B))
        );
        assert_eq!(parse_hotkey("ctrl+alt+↑"), Some((MOD_CONTROL | MOD_ALT, 0x26)));
        assert_eq!(parse_hotkey("ctrl+alt+return"), Some((MOD_CONTROL | MOD_ALT, 0x0D)));
        assert_eq!(parse_hotkey("c"), None, "缺少修饰键");
        assert_eq!(parse_hotkey("ctrl+alt"), None, "缺少普通按键");
        assert_eq!(parse_hotkey("ctrl+a+b"), None, "多个普通按键有歧义");
        assert_eq!(parse_hotkey(""), None);
        assert_eq!(
            format_hotkey(MOD_CONTROL | MOD_ALT, b'C' as u32),
            "ctrl+alt+c"
        );
    }

    #[test]
    fn 热键字符串可往返() {
        for text in ["ctrl+alt+c", "win+shift+f12", "ctrl+shift+space", "alt+f4"] {
            let (mods, vk) = parse_hotkey(text).unwrap();
            assert_eq!(parse_hotkey(&format_hotkey(mods, vk)), Some((mods, vk)));
        }
    }

    #[test]
    fn 路径归一化与小写化() {
        assert_eq!(
            normalize_path("C:/Tools/../Tools/Editor.EXE"),
            "c:\\tools\\editor.exe"
        );
        assert_eq!(
            registered_exe_path("\"D:\\My Apps\\WinCenter-CPUI.exe\" --minimized"),
            "D:\\My Apps\\WinCenter-CPUI.exe"
        );
    }

    #[test]
    fn 收缩与工作区计算() {
        assert_eq!(
            fit_size(Size::new(2000, 1000), Size::new(1000, 900), Some(2.0)),
            Size::new(1000, 500)
        );
        assert_eq!(
            fit_size(Size::new(800, 600), Size::new(1920, 1040), None),
            Size::new(800, 600)
        );
        assert_eq!(
            centered_rect(Rect::new(0, 0, 1920, 1040), Size::new(800, 600)),
            Rect::new(560, 220, 800, 600)
        );
        assert_eq!(
            inset_by_borders(Rect::new(-8, -8, 1928, 1056), [8, 8, 8, 8]),
            Rect::new(0, 0, 1912, 1040)
        );
    }

    #[test]
    fn 核验反馈区分尺寸受限与位置不符() {
        let expected = Rect::new(100, 100, 800, 600);
        let mut snap = Snapshot::default();
        snap.visible_rect = Rect::new(100, 100, 800, 600);
        snap.state = WindowState::Normal;
        assert!(geometry_feedback(expected, Some(&snap), WindowState::Normal).is_ok());

        snap.visible_rect.width = 700;
        let err = geometry_feedback(expected, Some(&snap), WindowState::Normal).unwrap_err();
        assert!(err.contains("限制") && err.contains("实际"));

        snap.visible_rect.width = 800;
        snap.visible_rect.x = 150;
        assert!(geometry_feedback(expected, Some(&snap), WindowState::Normal).is_err());
    }

    #[test]
    fn 只读显示器枚举有效() {
        let list = monitors();
        assert!(!list.is_empty());
        assert!(list.iter().any(|m| m.primary));
        for m in &list {
            assert!(m.device.contains("DISPLAY") || !m.device.is_empty());
            assert!(m.work.width > 0 && m.work.height > 0);
        }
        let resolved = resolve_monitor(0, "primary");
        assert!(resolved.is_some() && resolved.unwrap().primary);
        let (fallback, missing) = resolve_monitor_with_fallback(0, "\\\\.\\DISPLAY9999").unwrap();
        assert!(fallback.primary && missing);
    }
}
