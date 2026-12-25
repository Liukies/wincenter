use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub width: u32,
    pub height: u32,
    pub scale_percent: u32,
    pub hide_system_windows: bool,
    pub minimize_to_tray: bool,
    pub hotkeys_enabled: bool,
    pub shrink_to_workarea: bool,
    pub appearance: String,
    pub scale_mode: String,
    pub target_monitor: String,
    pub aspect: String,
    pub aspect_ratio: String,
    pub size_presets: Vec<[u32; 2]>,
    pub app_sizes: HashMap<String, [u32; 2]>,
    pub hotkeys: HashMap<String, String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            width: 1200,
            height: 800,
            scale_percent: 80,
            hide_system_windows: true,
            minimize_to_tray: true,
            hotkeys_enabled: true,
            shrink_to_workarea: true,
            appearance: "system".into(),
            scale_mode: "实时调整".into(),
            target_monitor: "current".into(),
            aspect: "自由".into(),
            aspect_ratio: String::new(),
            size_presets: Vec::new(),
            app_sizes: HashMap::new(),
            hotkeys: [
                ("center".into(), "ctrl+alt+c".into()),
                ("center_size".into(), "ctrl+alt+d".into()),
                ("undo".into(), "ctrl+alt+z".into()),
                ("redo".into(), "ctrl+alt+y".into()),
            ].into(),
        }
    }
}

impl Config {
    pub fn load() -> Self {
        let path = Self::path();
        let mut config: Self = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        config.width = config.width.clamp(1, 99_999);
        config.height = config.height.clamp(1, 99_999);
        config.scale_percent = config.scale_percent.clamp(10, 100);
        config.size_presets.retain(|size| size[0] > 0 && size[1] > 0 && size[0] <= 99_999 && size[1] <= 99_999);
        config.size_presets.dedup();
        config.size_presets.truncate(12);
        if !["system", "light", "dark"].contains(&config.appearance.as_str()) {
            config.appearance = "system".into();
        }
        config
    }

    pub fn path() -> PathBuf {
        if let Ok(path) = std::env::var("WINCENTER_CONFIG") {
            return PathBuf::from(path);
        }
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.join("config.json")))
            .unwrap_or_else(|| PathBuf::from("config.json"))
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::path();
        let temp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&temp, text).map_err(|e| format!("配置写入失败：{e}"))?;
        // 在同一目录内替换，保存中断或目标文件被占用时仍能读取旧配置。
        fs::rename(&temp, path).map_err(|e| {
            let _ = fs::remove_file(temp);
            format!("配置保存失败：{e}")
        })
    }
}

pub fn parse_size(width: &str, height: &str) -> Option<(u32, u32)> {
    let width = width.trim().parse().ok()?;
    let height = height.trim().parse().ok()?;
    (1..=99_999).contains(&width).then_some((width, height))
        .filter(|_| (1..=99_999).contains(&height))
}

pub fn parse_aspect(text: &str) -> Option<f64> {
    let normalized = text.trim().replace('：', ":");
    let mut parts = normalized.split(':');
    let width: f64 = parts.next()?.trim().parse().ok()?;
    let height: f64 = parts.next()?.trim().parse().ok()?;
    if parts.next().is_some() || width <= 0.0 || height <= 0.0 {
        return None;
    }
    let ratio = width / height;
    (0.01..=100.0).contains(&ratio).then_some(ratio)
}

pub fn fit_size(size: (u32, u32), bounds: (u32, u32), ratio: Option<f64>) -> (u32, u32) {
    if ratio.is_some_and(|r| r.is_finite() && r > 0.0) {
        let factor = (bounds.0 as f64 / size.0 as f64)
            .min(bounds.1 as f64 / size.1 as f64).min(1.0);
        ((size.0 as f64 * factor).round().max(1.0) as u32,
         (size.1 as f64 * factor).round().max(1.0) as u32)
    } else {
        (size.0.min(bounds.0), size.1.min(bounds.1))
    }
}

pub fn scale_size(area: (u32, u32), percent: f64, ratio: Option<f64>) -> (u32, u32) {
    let p = percent.clamp(10.0, 100.0) / 100.0;
    if let Some(ratio) = ratio.filter(|r| r.is_finite() && *r > 0.0) {
        let width = (area.0 as f64).min(area.1 as f64 * ratio) * p;
        (width.round().max(1.0) as u32, (width / ratio).round().max(1.0) as u32)
    } else {
        ((area.0 as f64 * p).round().max(1.0) as u32,
         (area.1 as f64 * p).round().max(1.0) as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 尺寸输入不允许越界() {
        assert_eq!(parse_size("1200", "800"), Some((1200, 800)));
        assert_eq!(parse_size("0", "800"), None);
        assert_eq!(parse_size("1200", "-1"), None);
        assert_eq!(parse_size("100000", "800"), None);
    }

    #[test]
    fn 等比收缩保持比例() {
        assert_eq!(fit_size((2000, 1000), (1000, 900), Some(2.0)), (1000, 500));
        assert_eq!(fit_size((1200, 2000), (1600, 800), Some(0.6)), (480, 800));
    }

    #[test]
    fn 按工作区百分比缩放支持自由和固定宽高比() {
        assert_eq!(scale_size((1920, 1040), 80.0, None), (1536, 832));
        assert_eq!(scale_size((1920, 1040), 80.0, Some(16.0 / 9.0)), (1479, 832));
    }

    #[test]
    fn 比例输入兼容中文冒号() {
        assert_eq!(parse_aspect("16：9"), Some(16.0 / 9.0));
        assert_eq!(parse_aspect("1:0"), None);
        assert_eq!(parse_aspect("1:2:3"), None);
    }
}
