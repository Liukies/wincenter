//! Win32 几何集成自检：只操作本测试创建的原生顶层窗口。
//! 默认由父进程创建独立 Windows Desktop 并在其中运行子进程；不切换用户输入桌面。
//! 创建或验证独立桌面失败时直接报告错误。

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::thread;
use std::time::{Duration, Instant};

use wincenter::win32::{
    self, Operation, Rect, Size, WindowInfo, WindowState,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, BOOL, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    IsWindow, PeekMessageW, PostThreadMessageW, RegisterClassExW, SetWindowPos, ShowWindow,
    TranslateMessage, UnregisterClassW, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, MSG, PM_REMOVE, SWP_NOACTIVATE,
    SWP_NOZORDER, SWP_NOSIZE, SW_SHOWNOACTIVATE, WM_HOTKEY, WNDCLASSEXW, WS_OVERLAPPEDWINDOW,
};

const CHILD_DESKTOP_ENV: &str = "WINCENTER_GEOMETRY_CHILD_DESKTOP";
const TEST_NAME: &str = "geometry_operations_isolated_desktop";
const DESKTOP_PREFIX: &str = "WinCenterVerify-";
const UOI_NAME: i32 = 2;
const GENERIC_ALL: u32 = 0x1000_0000;
const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 0x0000_0102;

type Handle = *mut c_void;

#[repr(C)]
struct StartupInfoW {
    cb: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    x: u32,
    y: u32,
    x_size: u32,
    y_size: u32,
    x_count_chars: u32,
    y_count_chars: u32,
    fill_attribute: u32,
    flags: u32,
    show_window: u16,
    reserved2_size: u16,
    reserved2: *mut u8,
    std_input: Handle,
    std_output: Handle,
    std_error: Handle,
}

#[repr(C)]
struct ProcessInformation {
    process: Handle,
    thread: Handle,
    process_id: u32,
    thread_id: u32,
}

#[link(name = "user32")]
extern "system" {
    fn CreateDesktopW(
        desktop_name: *const u16,
        device: *const u16,
        devmode: *const c_void,
        flags: u32,
        desired_access: u32,
        security_attributes: *const c_void,
    ) -> Handle;
    fn CloseDesktop(desktop: Handle) -> BOOL;
    fn GetThreadDesktop(thread_id: u32) -> Handle;
    fn GetUserObjectInformationW(
        handle: Handle,
        index: i32,
        info: *mut c_void,
        length: u32,
        needed: *mut u32,
    ) -> BOOL;
    fn GetProcessWindowStation() -> Handle;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(module_name: *const u16) -> Handle;
    fn GetCurrentThreadId() -> u32;
    fn CreateProcessW(
        application_name: *const u16,
        command_line: *mut u16,
        process_attributes: *const c_void,
        thread_attributes: *const c_void,
        inherit_handles: BOOL,
        creation_flags: u32,
        environment: *const c_void,
        current_directory: *const u16,
        startup_info: *mut StartupInfoW,
        process_information: *mut ProcessInformation,
    ) -> BOOL;
    fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
    fn GetExitCodeProcess(process: Handle, exit_code: *mut u32) -> BOOL;
    fn TerminateProcess(process: Handle, exit_code: u32) -> BOOL;
}

fn wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn object_name(handle: Handle) -> Result<String, String> {
    if handle.is_null() {
        return Err("对象句柄为空".to_string());
    }
    unsafe {
        let mut needed = 0u32;
        GetUserObjectInformationW(
            handle,
            UOI_NAME,
            null_mut(),
            0,
            &mut needed,
        );
        let bytes = (needed as usize).max(512);
        let mut buf = vec![0u16; bytes / 2 + 2];
        if GetUserObjectInformationW(
            handle,
            UOI_NAME,
            buf.as_mut_ptr() as *mut c_void,
            (buf.len() * size_of::<u16>()) as u32,
            &mut needed,
        ) == 0
        {
            return Err(format!("读取桌面对象名失败，错误码 {}", GetLastError()));
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Ok(String::from_utf16_lossy(&buf[..end]))
    }
}

struct DesktopGuard(Handle);

impl Drop for DesktopGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseDesktop(self.0);
            }
        }
    }
}

struct OwnedHandle(Handle);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, message, wparam, lparam)
}

struct TestWindow {
    hwnd: isize,
    class_name: Vec<u16>,
    instance: Handle,
}

impl TestWindow {
    fn create() -> Result<Self, String> {
        unsafe {
            let instance = GetModuleHandleW(null());
            let suffix = format!(
                "{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or_default()
            );
            let class_name = wide_null(&format!("WinCenterGeometryTest-{suffix}"));
            let title = wide_null("WinCenter 几何自检窗口（测试自有）");
            let wnd_class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(window_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: instance,
                hIcon: null_mut(),
                hCursor: null_mut(),
                hbrBackground: (COLOR_WINDOW + 1) as usize as HBRUSH,
                lpszMenuName: null(),
                lpszClassName: class_name.as_ptr(),
                hIconSm: null_mut(),
            };
            if RegisterClassExW(&wnd_class) == 0 {
                return Err(format!("注册测试窗口类失败，错误码 {}", GetLastError()));
            }

            let style = WS_OVERLAPPEDWINDOW;
            let mut outer = RECT {
                left: 0,
                top: 0,
                right: 860,
                bottom: 660,
            };
            if AdjustWindowRectEx(&mut outer, style, 0, 0) == 0 {
                UnregisterClassW(class_name.as_ptr(), instance);
                return Err(format!("计算初始外框失败，错误码 {}", GetLastError()));
            }

            let handle = CreateWindowExW(
                0,
                class_name.as_ptr(),
                title.as_ptr(),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                outer.right - outer.left,
                outer.bottom - outer.top,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if handle.is_null() {
                let err = GetLastError();
                UnregisterClassW(class_name.as_ptr(), instance);
                return Err(format!("创建测试窗口失败，错误码 {err}"));
            }
            ShowWindow(handle, SW_SHOWNOACTIVATE);
            pump_messages(200);
            Ok(Self {
                hwnd: handle as isize,
                class_name,
                instance,
            })
        }
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(self.hwnd as HWND) != 0 {
                DestroyWindow(self.hwnd as HWND);
            }
            pump_messages(50);
            UnregisterClassW(self.class_name.as_ptr(), self.instance);
        }
    }
}

fn pump_messages(duration_ms: u64) {
    let deadline = Instant::now() + Duration::from_millis(duration_ms);
    loop {
        unsafe {
            let mut msg: MSG = zeroed();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
}

fn rect_close(actual: Rect, expected: Rect, tolerance: i32) -> bool {
    (actual.x - expected.x).abs() <= tolerance
        && (actual.y - expected.y).abs() <= tolerance
        && (actual.width - expected.width).abs() <= tolerance
        && (actual.height - expected.height).abs() <= tolerance
}

fn assert_rect_close(label: &str, actual: Rect, expected: Rect, tolerance: i32) {
    assert!(
        rect_close(actual, expected, tolerance),
        "{label}：期望 {expected:?}（容差 ±{tolerance}px），实际 {actual:?}"
    );
}

fn expected_centered(work: Rect, width: u32, height: u32) -> Rect {
    Rect::new(
        work.x + (work.width - width as i32) / 2,
        work.y + (work.height - height as i32) / 2,
        width as i32,
        height as i32,
    )
}

fn place_owned_window(hwnd: isize, visible: Rect) {
    assert_ne!(hwnd, 0, "测试窗口句柄不能为空");
    let before = win32::snapshot(hwnd).expect("移动测试窗口前读取快照失败");
    assert_eq!(
        before.identity.pid,
        std::process::id(),
        "安全检查失败：目标句柄不属于当前测试进程"
    );
    let borders = before.borders;
    let outer_x = visible.x - borders[0];
    let outer_y = visible.y - borders[1];
    let outer_w = visible.width + borders[0] + borders[2];
    let outer_h = visible.height + borders[1] + borders[3];
    unsafe {
        assert_ne!(
            SetWindowPos(
                hwnd as HWND,
                null_mut(),
                outer_x,
                outer_y,
                outer_w,
                outer_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            ),
            0,
            "SetWindowPos 放置测试窗口失败"
        );
    }
    pump_messages(200);
}

fn place_owned_position(hwnd: isize, x: i32, y: i32) {
    let before = win32::snapshot(hwnd).expect("移动测试窗口前读取快照失败");
    assert_eq!(before.identity.pid, std::process::id());
    let outer_x = x - before.borders[0];
    let outer_y = y - before.borders[1];
    unsafe {
        assert_ne!(
            SetWindowPos(
                hwnd as HWND,
                null_mut(),
                outer_x,
                outer_y,
                0,
                0,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE,
            ),
            0,
            "SetWindowPos 移动测试窗口失败"
        );
    }
    pump_messages(180);
}

fn find_enumerated(hwnd: isize) -> WindowInfo {
    win32::enum_windows_filtered(false, false)
        .into_iter()
        .find(|w| w.hwnd == hwnd)
        .expect("自有测试窗口未出现在公开枚举结果中")
}

fn check_hotkey_notifications() {
    use std::sync::mpsc::{channel, TryRecvError};
    use win32::{HotkeyBinding, HotkeyEvent, HotkeyService, MOD_CONTROL, MOD_SHIFT};

    // 在独立桌面内制造同一组合键冲突。触发消息只投递给测试自己的热键线程。
    let key = HotkeyBinding::new(1, MOD_CONTROL | MOD_SHIFT, 0x86); // Ctrl+Shift+F23
    let (sender, events) = channel();
    let (notify, wakes) = channel();
    let mut service = HotkeyService::start_with_notify(
        [key, HotkeyBinding { id: 2, ..key }], sender, move || { let _ = notify.send(()); },
    ).expect("启动热键服务");
    let timeout = Duration::from_secs(3);
    wakes.recv_timeout(timeout).expect("冲突后应主动唤醒");
    assert_eq!(events.try_recv(), Ok(HotkeyEvent::Conflict(2)));
    assert_ne!(unsafe { PostThreadMessageW(service.thread_id(), WM_HOTKEY, 1, 0) }, 0);
    wakes.recv_timeout(timeout).expect("热键入队后应主动唤醒");
    assert_eq!(events.try_recv(), Ok(HotkeyEvent::Triggered(1)));
    service.stop();
    wakes.recv_timeout(timeout).expect("关闭服务后应唤醒接收端");
    assert_eq!(events.try_recv(), Err(TryRecvError::Disconnected));
}

fn run_geometry_scenario(desktop_label: &str) {
    win32::enable_dpi_awareness();

    let window = TestWindow::create().expect("创建测试窗口失败");
    let hwnd = window.hwnd;
    assert!(win32::is_own_window(hwnd), "测试窗口必须属于当前测试进程");
    let own_pid = std::process::id();

    let work = win32::resolve_monitor(hwnd, "current")
        .expect("无法解析测试窗口所在显示器")
        .work;
    assert!(work.width >= 500 && work.height >= 400, "测试工作区过小：{work:?}");

    let initial_target = Rect::new(
        work.x + 37,
        work.y + 41,
        (work.width - 120).clamp(400, 860) as i32,
        (work.height - 120).clamp(320, 660) as i32,
    );
    assert_ne!(initial_target.size(), Size::new(640, 480));
    assert_ne!(initial_target.size(), Size::new(720, 540));
    place_owned_window(hwnd, initial_target);

    let initial = win32::snapshot(hwnd).expect("读取初始快照失败");
    assert_eq!(initial.state, WindowState::Normal, "初始窗口状态应为 Normal");
    assert!(
        (initial.visible_rect.x - initial_target.x).abs() <= 2
            && (initial.visible_rect.y - initial_target.y).abs() <= 2,
        "初始可见位置未就位：期望约 {initial_target:?}，实际 {:?}",
        initial.visible_rect
    );
    let center_x = work.x + work.width / 2;
    let center_y = work.y + work.height / 2;
    let initial_cx = initial.visible_rect.x + initial.visible_rect.width / 2;
    let initial_cy = initial.visible_rect.y + initial.visible_rect.height / 2;
    assert!(
        (initial_cx - center_x).abs() >= 15 || (initial_cy - center_y).abs() >= 15,
        "初始窗口不能已居中，否则无法验证 Center 实际移动了位置"
    );
    println!("[{desktop_label}] 初始快照 visible_rect={:?} rect={:?}", initial.visible_rect, initial.rect);

    // 拖动预览须拒绝身份不符的窗口；多次预览后仍可从原快照取消。
    let mut stale = initial.clone();
    stale.identity.pid = 0;
    assert!(win32::preview_center_resize(&stale, Size::new(480, 360), "current", true, None).is_err());
    assert_eq!(win32::snapshot(hwnd).unwrap().visible_rect, initial.visible_rect);
    for width in [420, 480] {
        win32::preview_center_resize(&initial, Size::new(width, 360), "current", true, None)
            .expect("窗口预览失败");
        pump_messages(40);
        let actual = win32::snapshot(hwnd).expect("读取预览快照失败");
        assert_rect_close("实时预览", actual.visible_rect, expected_centered(work, width, 360), 1);
    }
    let cancelled = win32::restore(&initial).expect("取消预览失败");
    assert_rect_close("取消预览", cancelled.visible_rect, initial.visible_rect, 1);

    // 1. CenterResize(640x480)：尺寸、居中位置、返回结果与枚举读数一致。
    let resized_centered = win32::apply(
        hwnd,
        Operation::CenterResize,
        Some(Size::new(640, 480)),
        "current",
        true,
        None,
    )
    .expect("CenterResize(640x480) 失败");
    pump_messages(150);
    let after_cr = win32::snapshot(hwnd).expect("CenterResize 后读取快照失败");
    let want_cr = expected_centered(work, 640, 480);
    assert_eq!(resized_centered.hwnd, hwnd);
    assert_eq!(after_cr.state, WindowState::Normal);
    assert_eq!(after_cr.visible_rect.size(), Size::new(640, 480), "CenterResize 可见尺寸不符");
    assert_rect_close("CenterResize 后可见外框", after_cr.visible_rect, want_cr, 1);
    assert_rect_close("apply 返回的可见外框", resized_centered.visible_rect, after_cr.visible_rect, 1);
    assert_rect_close("枚举读到的可见外框", find_enumerated(hwnd).visible_rect, after_cr.visible_rect, 1);
    println!("[{desktop_label}] CenterResize(640x480) 通过：visible_rect={:?}", after_cr.visible_rect);

    // 2. Center：先把测试窗口移到非中心位置，仅居中必须保持当前尺寸。
    place_owned_position(hwnd, work.x + 53, work.y + 67);
    let before_center = win32::snapshot(hwnd).expect("Center 前读取快照失败");
    let want_center = expected_centered(
        work,
        before_center.visible_rect.width as u32,
        before_center.visible_rect.height as u32,
    );
    assert!(!rect_close(before_center.visible_rect, want_center, 2), "Center 前窗口应偏离中心");
    // size 传 None、shrink 传 true，验证仅居中不要求尺寸参数且不受自动收缩影响。
    let centered = win32::apply(hwnd, Operation::Center, None, "current", true, None)
        .expect("Center 失败");
    pump_messages(150);
    let after_center = win32::snapshot(hwnd).expect("Center 后读取快照失败");
    assert_eq!(after_center.state, WindowState::Normal);
    assert_eq!(
        after_center.visible_rect.size(),
        before_center.visible_rect.size(),
        "Center 改变了窗口尺寸"
    );
    assert_rect_close("Center 后可见位置", after_center.visible_rect, want_center, 1);
    assert_rect_close("Center 返回值位置", centered.visible_rect, after_center.visible_rect, 1);
    println!("[{desktop_label}] Center 保持尺寸通过：visible_rect={:?}", after_center.visible_rect);

    // 3. Resize(720x540)：改尺寸后可见左上角与外框左上角保持不变。
    place_owned_position(hwnd, work.x + 61, work.y + 47);
    let before_resize = win32::snapshot(hwnd).expect("Resize 前读取快照失败");
    let resized = win32::apply(
        hwnd,
        Operation::Resize,
        Some(Size::new(720, 540)),
        "current",
        true,
        None,
    )
    .expect("Resize(720x540) 失败");
    pump_messages(150);
    let after_resize = win32::snapshot(hwnd).expect("Resize 后读取快照失败");
    assert_eq!(after_resize.state, WindowState::Normal);
    assert_eq!(after_resize.visible_rect.size(), Size::new(720, 540), "Resize 可见尺寸不符");
    assert_eq!(
        (after_resize.visible_rect.x, after_resize.visible_rect.y),
        (before_resize.visible_rect.x, before_resize.visible_rect.y),
        "Resize 改变了可见左上角位置：前 {:?}，后 {:?}",
        before_resize.visible_rect,
        after_resize.visible_rect
    );
    assert!((after_resize.rect.x - before_resize.rect.x).abs() <= 1
        && (after_resize.rect.y - before_resize.rect.y).abs() <= 1);
    assert_rect_close("Resize 返回值尺寸", resized.visible_rect, after_resize.visible_rect, 1);
    println!("[{desktop_label}] Resize(720x540) 位置不变通过：visible_rect={:?}", after_resize.visible_rect);

    // 4. snapshot + restore：恢复到操作前保存的初始快照，位置与尺寸都要还原。
    assert!(win32::same_window(&initial), "测试窗口身份在操作过程中发生变化");
    let restored = win32::restore(&initial).expect("restore 恢复初始快照失败");
    pump_messages(120);
    let after_restore = win32::snapshot(hwnd).expect("restore 后读取快照失败");
    assert_eq!(restored.state, initial.state);
    assert_eq!(after_restore.state, initial.state);
    assert_rect_close("restore 返回的原可见尺寸和位置", restored.visible_rect, initial.visible_rect, 1);
    assert_rect_close("restore 后可见尺寸和位置", after_restore.visible_rect, initial.visible_rect, 1);
    assert_rect_close("restore 后真实外框", after_restore.rect, initial.rect, 1);
    println!("[{desktop_label}] snapshot + restore 恢复原尺寸和位置通过：visible_rect={:?}", after_restore.visible_rect);

    // 确认窗口句柄仍归本进程所有，随后由 Drop 销毁。
    assert_eq!(win32::snapshot(hwnd).unwrap().identity.pid, own_pid);
    drop(window);
    assert_eq!(unsafe { IsWindow(hwnd as HWND) }, 0, "测试窗口未被正确销毁");
}

fn verify_current_desktop(expected_name: &str) -> Result<String, String> {
    if !expected_name.starts_with(DESKTOP_PREFIX) {
        return Err(format!("非法测试桌面名：{expected_name}"));
    }
    unsafe {
        let desktop = GetThreadDesktop(GetCurrentThreadId());
        let actual = object_name(desktop)?;
        if actual != expected_name {
            return Err(format!("子进程未进入指定测试桌面：期望 {expected_name}，实际 {actual}"));
        }
        let winsta = object_name(GetProcessWindowStation()).unwrap_or_default();
        Ok(format!("{winsta}\\{actual}"))
    }
}

fn run_in_isolated_desktop() -> Result<(), String> {
    unsafe {
        let desktop_name = format!(
            "{DESKTOP_PREFIX}{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        );
        let name_wide = wide_null(&desktop_name);
        let desktop = CreateDesktopW(
            name_wide.as_ptr(),
            null(),
            null(),
            0,
            GENERIC_ALL | MAXIMUM_ALLOWED,
            null(),
        );
        if desktop.is_null() {
            return Err(format!("CreateDesktopW 失败，错误码 {}", GetLastError()));
        }
        let _desktop_guard = DesktopGuard(desktop);

        let winsta_name = object_name(GetProcessWindowStation())
            .map_err(|e| format!("读取窗口站名称失败：{e}"))?;
        let desktop_spec = format!("{winsta_name}\\{desktop_name}");
        let mut desktop_spec_wide = wide_null(&desktop_spec);

        let exe: PathBuf = std::env::current_exe().map_err(|e| format!("获取测试程序路径失败：{e}"))?;
        let command = format!(
            "\"{}\" --exact {} --nocapture --test-threads=1",
            exe.display(),
            TEST_NAME
        );
        let mut command_wide = wide_null(&command);
        let mut startup: StartupInfoW = zeroed();
        startup.cb = size_of::<StartupInfoW>() as u32;
        startup.desktop = desktop_spec_wide.as_mut_ptr();
        let mut process_info: ProcessInformation = zeroed();

        // 通过继承环境变量告知子进程目标桌面名，避免向 libtest 传入未识别的命令行参数。
        std::env::set_var(CHILD_DESKTOP_ENV, &desktop_name);
        let created = CreateProcessW(
            null(),
            command_wide.as_mut_ptr(),
            null(),
            null(),
            1,
            0,
            null(),
            null(),
            &mut startup,
            &mut process_info,
        );
        std::env::remove_var(CHILD_DESKTOP_ENV);
        if created == 0 {
            return Err(format!(
                "在独立桌面 {desktop_spec} 启动子进程失败，错误码 {}",
                GetLastError()
            ));
        }
        let _process_guard = OwnedHandle(process_info.process);
        let _thread_guard = OwnedHandle(process_info.thread);

        let wait = WaitForSingleObject(process_info.process, 90_000);
        if wait == WAIT_TIMEOUT {
            TerminateProcess(process_info.process, 1);
            WaitForSingleObject(process_info.process, 5_000);
            return Err(format!("独立桌面 {desktop_name} 自检超时（90 秒），已终止子进程"));
        }
        if wait != WAIT_OBJECT_0 {
            return Err(format!("等待独立桌面子进程失败，返回码 {wait:#x}"));
        }
        let mut exit_code = 1u32;
        if GetExitCodeProcess(process_info.process, &mut exit_code) == 0 {
            return Err(format!("读取子进程退出码失败，错误码 {}", GetLastError()));
        }
        if exit_code != 0 {
            return Err(format!(
                "独立桌面 {desktop_name} 中的几何自检失败，子进程退出码 {exit_code}"
            ));
        }
        println!("独立桌面 {desktop_spec} 自检通过并已清理");
        Ok(())
    }
}

#[test]
fn geometry_operations_isolated_desktop() {
    if let Ok(expected_name) = std::env::var(CHILD_DESKTOP_ENV) {
        let full_name = verify_current_desktop(&expected_name)
            .expect("必须确认已进入独立测试桌面后才允许创建测试窗口");
        println!("已进入独立测试桌面：{full_name}");
        check_hotkey_notifications();
        run_geometry_scenario(&full_name);
        return;
    }

    run_in_isolated_desktop().expect("独立桌面几何测试失败");
}
