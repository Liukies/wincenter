//! 从窗口、窗口类或可执行文件提取图标。

use std::mem::{size_of, zeroed};
use std::ptr::{null_mut, write_bytes};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS,
};
use windows_sys::Win32::UI::Shell::SHDefExtractIconW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, DrawIconEx, GetClassLongPtrW, SendMessageTimeoutW, DI_NORMAL, GCLP_HICON,
    GCLP_HICONSM, HICON, ICON_BIG, ICON_SMALL2, SMTO_ABORTIFHUNG, WM_GETICON,
};

pub const SIZE: i32 = 48;
/// 按 RGBA 顺序存储的像素，RGB 通道已预乘透明度。
pub type IconPixels = Vec<u8>;

pub fn load(hwnd: isize, path: &str) -> Option<IconPixels> {
    // 同一进程的不同窗口可以有各自的图标。窗口和类返回的句柄由应用持有。
    let hwnd = hwnd as HWND;
    for (kind, class_index) in [(ICON_BIG, GCLP_HICON), (ICON_SMALL2, GCLP_HICONSM)] {
        let mut handle = 0;
        unsafe {
            let received = SendMessageTimeoutW(
                hwnd, WM_GETICON, kind as usize, 0, SMTO_ABORTIFHUNG, 35, &mut handle,
            );
            if received == 0 || handle == 0 {
                handle = GetClassLongPtrW(hwnd, class_index);
            }
        }
        if handle != 0 {
            if let Some(pixels) = draw(handle as HICON) {
                return Some(pixels);
            }
        }
    }

    if path.is_empty() || path.ends_with("\\applicationframehost.exe") {
        return None;
    }
    let filename: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let mut icon = null_mut();
    unsafe {
        let result = SHDefExtractIconW(filename.as_ptr(), 0, 0, &mut icon, null_mut(), SIZE as u32);
        if result != 0 || icon.is_null() {
            return None;
        }
        let pixels = draw(icon);
        DestroyIcon(icon);
        pixels
    }
}

fn draw(icon: HICON) -> Option<IconPixels> {
    // 将图标分别画在黑底、白底上，兼容带透明通道和使用旧式掩码的图标。
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        if dc.is_null() {
            return None;
        }
        let mut info: BITMAPINFO = zeroed();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = SIZE;
        info.bmiHeader.biHeight = -2 * SIZE;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bitmap.is_null() || bits.is_null() {
            if !bitmap.is_null() { DeleteObject(bitmap); }
            DeleteDC(dc);
            return None;
        }
        let old = SelectObject(dc, bitmap);
        let mut pixels = None;
        if !old.is_null() && old as isize != -1 {
            let len = (SIZE * SIZE * 4) as usize;
            let data = bits.cast::<u8>();
            write_bytes(data, 0, len);
            write_bytes(data.add(len), 255, len);
            if DrawIconEx(dc, 0, 0, icon, SIZE, SIZE, 0, null_mut(), DI_NORMAL) != 0
                && DrawIconEx(dc, 0, SIZE, icon, SIZE, SIZE, 0, null_mut(), DI_NORMAL) != 0
                && GdiFlush() != 0
            {
                let samples = std::slice::from_raw_parts(data, 2 * len);
                let (black, white) = samples.split_at(len);
                pixels = composite(black, white);
            }
            SelectObject(dc, old);
        }
        DeleteObject(bitmap);
        DeleteDC(dc);
        pixels
    }
}

fn composite(black: &[u8], white: &[u8]) -> Option<IconPixels> {
    let mut pixels = vec![0; black.len()];
    let mut visible = false;
    let samples = black.chunks_exact(4).zip(white.chunks_exact(4));
    for ((dark, light), out) in samples.zip(pixels.chunks_exact_mut(4)) {
        // 黑底的 BGR 已经预乘过透明度，白底增加的亮度就是透光率。
        let transmission = light[0].saturating_sub(dark[0])
            .max(light[1].saturating_sub(dark[1]))
            .max(light[2].saturating_sub(dark[2]));
        let alpha = 255 - transmission;
        out.copy_from_slice(&[dark[2], dark[1], dark[0], alpha]);
        visible |= alpha != 0;
    }
    visible.then_some(pixels)
}
