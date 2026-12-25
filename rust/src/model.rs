//! CPUI 的界面状态与操作调度。所有窗口几何计算和实际写入都复用 Win32 核心。
use crate::worker::{Event, Listing, Request, Worker};
use cpui::Bitmap;
use std::collections::HashMap;
use std::sync::Arc;
use wincenter::config::{fit_size, parse_aspect, parse_size, scale_size, Config};
use wincenter::history::History;
use wincenter::win32::{self, MonitorInfo, Operation, Size, Snapshot, WindowInfo};

pub enum Action {
    Refresh,
    Select(isize),
    ReadCurrent,
    WidthEdited,
    HeightEdited,
    Swap,
    Preset(u32, u32),
    SavePreset,
    DeletePreset(usize),
    Remember,
    Forget,
    SetAspect(String),
    SetMonitor(String),
    SetScale(f64),
    FinishScale(f64),
    CancelScale,
    Apply(Operation),
    Undo,
    Redo,
    UndoTo(usize),
    DiscardInvalid,
    ConfigChanged,
    SetAutostart(bool),
    Quit,
}

struct Drag {
    before: Arc<Snapshot>,
    inputs: (String, String),
    percent: u32,
    live: bool,
}

enum Pending {
    Record(Snapshot, &'static str),
    History {
        current: Snapshot,
        operation: String,
        redo: bool,
        until: usize,
    },
    Cancel,
}

pub struct Model {
    pub config: Config,
    pub windows: Arc<[WindowInfo]>,
    pub windows_revision: u64,
    window_index: HashMap<isize, usize>,
    saved_selection: Option<(isize, String)>,
    // None 表示已请求或此窗口没有可用图标，避免每帧重复查询。
    icons: HashMap<isize, Option<Bitmap>>,
    pub selected: isize,
    pub foreground: isize,
    pub monitors: Vec<MonitorInfo>,
    pub history: History,
    pub search: String,
    pub width: String,
    pub height: String,
    pub scale: f64,
    pub status: String,
    pub error: bool,
    pub autostart: bool,
    pub active_hotkeys: Option<usize>,
    pub hotkey_error: Option<String>,
    pub visible: bool,
    pub scanned: bool,
    drag: Option<Drag>,
    pending: Option<Pending>,
}

impl Model {
    pub fn new(mut config: Config, minimized: bool) -> Self {
        // 将配置中的比例标签或小数字符串还原成宽高比。
        if config.aspect != "自由" && parse_aspect(&config.aspect_ratio).is_none() {
            if let Some(text) = config
                .aspect
                .split_whitespace()
                .next()
                .filter(|s| parse_aspect(s).is_some())
            {
                config.aspect_ratio = text.to_owned();
            } else if let Ok(value) = config.aspect_ratio.parse::<f64>() {
                if (0.01..=100.0).contains(&value) {
                    config.aspect_ratio = format!("{}:10000", (value * 10000.0).round());
                }
            }
            if parse_aspect(&config.aspect_ratio).is_none() {
                config.aspect = "自由".into();
                config.aspect_ratio.clear();
            }
        }
        Self {
            width: config.width.to_string(),
            height: config.height.to_string(),
            scale: config.scale_percent as f64,
            config,
            windows: Arc::default(),
            windows_revision: 0,
            window_index: HashMap::new(),
            saved_selection: None,
            icons: HashMap::new(),
            selected: 0,
            foreground: 0,
            monitors: Vec::new(),
            history: History::default(),
            search: String::new(),
            status: "选择窗口后可调整尺寸和位置".into(),
            error: false,
            autostart: crate::desktop::autostart_enabled(),
            active_hotkeys: None,
            hotkey_error: None,
            visible: !minimized,
            scanned: false,
            drag: None,
            pending: None,
        }
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn selected_window(&self) -> Option<&WindowInfo> {
        self.window(self.selected)
    }

    fn window(&self, hwnd: isize) -> Option<&WindowInfo> {
        self.windows.get(*self.window_index.get(&hwnd)?)
    }

    pub fn size(&self) -> Option<(u32, u32)> {
        parse_size(&self.width, &self.height)
    }

    fn ratio(&self) -> Option<f64> {
        if self.config.aspect == "自由" {
            None
        } else {
            parse_aspect(&self.config.aspect_ratio)
        }
    }

    pub fn work_area(&self) -> (u32, u32) {
        let target = self.config.target_monitor.as_str();
        let monitor = match target {
            "" | "current" => self.selected_window().and_then(|window| {
                self.monitors
                    .iter()
                    .find(|m| m.label == window.monitor_label)
            }),
            "primary" => None,
            _ => self
                .monitors
                .iter()
                .find(|m| m.device.eq_ignore_ascii_case(target) || m.label == target),
        };
        monitor
            .or_else(|| self.monitors.first())
            .map(|m| (m.work.width.max(1) as u32, m.work.height.max(1) as u32))
            .unwrap_or((1, 1))
    }

    pub fn preview(&self) -> Option<(u32, u32)> {
        let size = self.size()?;
        if self.monitors.is_empty() {
            return None;
        }
        Some(if self.config.shrink_to_workarea {
            fit_size(size, self.work_area(), self.ratio())
        } else {
            size
        })
    }

    pub fn say(&mut self, message: impl Into<String>, error: bool) {
        self.hotkey_error = None;
        self.status = message.into();
        self.error = error;
    }

    pub fn save(&mut self) -> Result<(), String> {
        if let Some((width, height)) = self.size() {
            self.config.width = width;
            self.config.height = height;
        }
        self.config.save()
    }

    fn sync_scale(&mut self) {
        if let Some((w, h)) = self.size() {
            let (full_w, full_h) = scale_size(self.work_area(), 100.0, self.ratio());
            let percent = (w as f64 / full_w as f64).max(h as f64 / full_h as f64);
            self.scale = (percent * 100.0).round().clamp(10.0, 100.0);
        }
    }

    fn set_size(&mut self, (w, h): (u32, u32), unlock: bool) {
        if unlock {
            self.config.aspect = "自由".into();
            self.config.aspect_ratio.clear();
        }
        self.width = w.to_string();
        self.height = h.to_string();
        self.sync_scale();
    }

    fn edit_dimension(&mut self, edit_width: bool) {
        if let Some(ratio) = self.ratio() {
            let text = if edit_width {
                &self.width
            } else {
                &self.height
            };
            if let Some(n) = text
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|v| (1..=99999).contains(v))
            {
                if edit_width {
                    self.height = (n as f64 / ratio).round().max(1.0).to_string();
                } else {
                    self.width = (n as f64 * ratio).round().max(1.0).to_string();
                }
            }
        }
        self.sync_scale();
    }

    fn set_aspect(&mut self, aspect: String) -> Result<(), String> {
        let ratio = match aspect.as_str() {
            "自由" => String::new(),
            "保持当前" => {
                let (w, h) = self.size().ok_or("请先输入有效的宽高")?;
                format!("{w}:{h}")
            }
            _ => aspect.clone(),
        };
        if !ratio.is_empty() && parse_aspect(&ratio).is_none() {
            return Err("请输入有效的宽高比".into());
        }
        self.config.aspect = aspect;
        self.config.aspect_ratio = ratio;
        self.edit_dimension(true);
        Ok(())
    }

    fn select(&mut self, hwnd: isize) {
        if self.busy() || self.dragging() {
            return;
        }
        self.selected = hwnd;
        let remembered = self.selected_window().and_then(|window| {
            self.config
                .app_sizes
                .get(&window.process_path.to_lowercase())
                .copied()
        });
        if let Some([w, h]) = remembered.filter(|size| size.iter().all(|n| (1..=99999).contains(n)))
        {
            self.set_size((w, h), true);
            self.say("已载入此应用记住的尺寸", false);
        } else {
            self.sync_scale();
            self.say(
                if hwnd == 0 {
                    "请选择窗口"
                } else {
                    "按 Enter 居中并应用尺寸"
                },
                false,
            );
        }
    }

    pub fn icon(&self, hwnd: isize) -> Option<&Bitmap> {
        self.icons.get(&hwnd)?.as_ref()
    }

    pub fn request_icons(&mut self, visible: &[isize], worker: &Worker) {
        // 保留少量最近浏览的图标，超出限额时收缩到当前可见行与选中目标。
        if self.icons.len() > 32.max(visible.len() + 1) {
            self.icons
                .retain(|hwnd, _| *hwnd == self.selected || visible.contains(hwnd));
        }
        for hwnd in std::iter::once(self.selected).chain(visible.iter().copied()) {
            if hwnd != 0
                && !self.icons.contains_key(&hwnd)
                && self.window(hwnd).is_some_and(|w| worker.fetch_icon(w))
            {
                self.icons.insert(hwnd, None);
            }
        }
    }

    fn update_windows(&mut self, listing: Listing) {
        if !self.visible || self.busy() || self.dragging() {
            return;
        }
        // 尺寸、前台和图标变化不影响搜索词条，沿用原有的匹配结果。
        let same_order = self.windows.len() == listing.windows.len()
            && self
                .windows
                .iter()
                .zip(listing.windows.iter())
                .all(|(a, b)| a.hwnd == b.hwnd);
        if !same_order
            || self
                .windows
                .iter()
                .zip(listing.windows.iter())
                .any(|(a, b)| a.title != b.title || a.process != b.process)
        {
            self.windows_revision = self.windows_revision.wrapping_add(1);
        }
        for window in listing.windows.iter() {
            if self
                .window(window.hwnd)
                .is_none_or(|old| old.process_path != window.process_path)
            {
                self.icons.remove(&window.hwnd);
                if window.hwnd == self.selected {
                    self.selected = 0;
                }
            }
        }
        if !same_order {
            self.window_index.clear();
            self.window_index
                .extend(listing.windows.iter().enumerate().map(|(i, w)| (w.hwnd, i)));
            self.icons
                .retain(|hwnd, _| self.window_index.contains_key(hwnd));
        }
        self.windows = listing.windows;
        self.monitors = listing.monitors;
        self.foreground = listing.foreground;
        self.scanned = true;
        if let Some((hwnd, path)) = self.saved_selection.take() {
            if self.window(hwnd).is_some_and(|w| w.process_path == path) {
                self.selected = hwnd;
            } else {
                self.say("原窗口已关闭或被筛选隐藏", false);
            }
        }
        if self.selected != 0 && self.selected_window().is_none() {
            self.selected = 0;
            self.say("原窗口已关闭或被筛选隐藏", false);
        }
        self.sync_scale();
    }

    pub fn refresh(&self, worker: &Worker) {
        if self.visible {
            worker.scan(self.config.hide_system_windows, true);
        }
    }

    pub fn hide(&mut self) {
        if let Some(window) = self.selected_window() {
            self.saved_selection = Some((window.hwnd, window.process_path.clone()));
        }
        self.selected = 0;
        self.visible = false;
        self.scanned = false;
        self.windows = Arc::default();
        self.window_index = HashMap::new();
        self.icons = HashMap::new();
        self.windows_revision = self.windows_revision.wrapping_add(1);
    }

    pub fn handle(&mut self, action: Action, worker: &Worker) -> Result<(), String> {
        match action {
            Action::Refresh => self.refresh(worker),
            Action::Select(hwnd) => self.select(hwnd),
            Action::ReadCurrent => {
                let rect = win32::snapshot(self.selected)?.visible_rect;
                self.set_size((rect.width as u32, rect.height as u32), true);
            }
            Action::WidthEdited => self.edit_dimension(true),
            Action::HeightEdited => self.edit_dimension(false),
            Action::Swap => {
                let (w, h) = self.size().ok_or("请输入有效的宽高")?;
                if let Some((x, y)) = self.config.aspect_ratio.split_once(':') {
                    self.config.aspect_ratio = format!("{y}:{x}");
                    if self.config.aspect != "保持当前" && self.config.aspect != "自由" {
                        self.config.aspect.clone_from(&self.config.aspect_ratio);
                    }
                }
                self.set_size((h, w), false);
            }
            Action::Preset(w, h) => self.set_size((w, h), true),
            Action::SavePreset => {
                let (w, h) = self.size().ok_or("请输入有效的宽高")?;
                if self.config.size_presets.contains(&[w, h]) {
                    return Err("此尺寸已在预设中".into());
                }
                if self.config.size_presets.len() >= 12 {
                    return Err("最多保存 12 个自定义预设".into());
                }
                self.config.size_presets.push([w, h]);
                self.save()?;
                self.say("已保存尺寸预设", false);
            }
            Action::DeletePreset(index) => {
                if index < self.config.size_presets.len() {
                    self.config.size_presets.remove(index);
                    self.save()?;
                }
            }
            Action::Remember | Action::Forget => {
                let path = self
                    .selected_window()
                    .map(|w| w.process_path.to_lowercase())
                    .filter(|p| !p.is_empty())
                    .ok_or("无法获取应用程序路径")?;
                if matches!(action, Action::Remember) {
                    let (w, h) = self.size().ok_or("请输入有效的宽高")?;
                    self.config.app_sizes.insert(path, [w, h]);
                    self.say("已记住此应用的尺寸", false);
                } else {
                    self.config.app_sizes.remove(&path);
                    self.say("已清除此应用的尺寸记忆", false);
                }
                self.save()?;
            }
            Action::SetAspect(aspect) => self.set_aspect(aspect)?,
            Action::SetMonitor(device) => {
                self.config.target_monitor = device;
                self.sync_scale();
            }
            Action::SetScale(percent) => self.scale_to(percent, true, worker)?,
            Action::FinishScale(percent) => {
                self.scale_to(percent, false, worker)?;
                self.end_drag(false, worker)?;
            }
            Action::CancelScale => self.end_drag(true, worker)?,
            Action::Apply(op) => self.apply(None, op, worker)?,
            Action::Undo => {
                self.restore(false, self.history.undo_count().saturating_sub(1), worker)?
            }
            Action::Redo => self.restore(true, 0, worker)?,
            Action::UndoTo(index) => self.restore(false, index, worker)?,
            Action::DiscardInvalid if !self.busy() => {
                self.history.discard_invalid(win32::same_window);
                self.say("已移除失效记录", false);
            }
            Action::ConfigChanged => self.save()?,
            Action::DiscardInvalid | Action::SetAutostart(_) | Action::Quit => {}
        }
        Ok(())
    }

    fn start(&mut self, request: Request, pending: Pending, worker: &Worker) -> Result<(), String> {
        worker.submit(request)?;
        self.pending = Some(pending);
        self.say("正在调整并核验窗口…", false);
        Ok(())
    }

    fn adjustment(&self, before: &Snapshot, operation: Operation) -> Result<Request, String> {
        let size = if operation == Operation::Center {
            None
        } else {
            let (width, height) = self.size().ok_or("宽高需要是 1 至 99999 的整数")?;
            Some(Size::new(width, height))
        };
        Ok(Request::Adjust {
            before: before.clone(),
            operation,
            size,
            monitor: self.config.target_monitor.clone(),
            shrink: self.config.shrink_to_workarea,
            ratio: self.ratio(),
        })
    }

    fn selected_snapshot(&mut self, worker: &Worker) -> Result<Snapshot, String> {
        let before = win32::snapshot(self.selected)?;
        let query = self.search.trim().to_lowercase();
        // 提交和开始拖动时共用快照，避免两次扫描之间窗口改名后仍调整旧目标。
        let matches = query.is_empty()
            || (!before.title.trim().is_empty()
                && (before.title.to_lowercase().contains(&query)
                    || before.process.to_lowercase().contains(&query)));
        if !matches
            || self
                .selected_window()
                .is_none_or(|w| w.process_path != before.process_path)
        {
            self.select(0);
            self.refresh(worker);
            return Err("目标窗口已变化，请重新选择".into());
        }
        Ok(before)
    }

    pub fn apply(
        &mut self,
        hotkey_target: Option<isize>,
        operation: Operation,
        worker: &Worker,
    ) -> Result<(), String> {
        if self.busy() || self.dragging() {
            return Ok(());
        }
        let hwnd = hotkey_target.unwrap_or(self.selected);
        if hwnd == 0 || win32::is_own_window(hwnd) {
            return Err("请选择要调整的窗口".into());
        }
        let before = if hotkey_target.is_some() {
            let before = win32::snapshot(hwnd)?;
            if self
                .window(hwnd)
                .is_some_and(|w| w.process_path != before.process_path)
            {
                self.refresh(worker);
                return Err("目标应用已变化，请重新选择窗口".into());
            }
            before
        } else {
            self.selected_snapshot(worker)?
        };
        let label = match operation {
            Operation::Center => "居中",
            Operation::Resize => "调整尺寸",
            Operation::CenterResize => "居中并应用尺寸",
            Operation::Restore => return Err("请使用撤销功能还原窗口".into()),
        };
        let request = self.adjustment(&before, operation)?;
        self.start(request, Pending::Record(before, label), worker)
    }

    fn restore(&mut self, redo: bool, until: usize, worker: &Worker) -> Result<(), String> {
        if self.busy() || self.dragging() {
            return Ok(());
        }
        let entry = if redo {
            self.history.redo_last()
        } else {
            self.history.undo_last()
        };
        let Some(entry) = entry else { return Ok(()) };
        if !redo && until >= self.history.undo_count() {
            return Ok(());
        }
        let current = win32::snapshot(entry.snapshot.hwnd)?;
        if current.identity != entry.snapshot.identity {
            return Err("历史窗口已变化，请移除失效记录".into());
        }
        let pending = Pending::History {
            current,
            operation: entry.operation.clone(),
            redo,
            until,
        };
        self.start(Request::Restore(entry.snapshot.clone()), pending, worker)
    }

    fn scale_to(&mut self, percent: f64, preview: bool, worker: &Worker) -> Result<(), String> {
        if self.busy() || self.selected == 0 {
            return Ok(());
        }
        if self.drag.is_none() {
            let before = self.selected_snapshot(worker)?;
            self.drag = Some(Drag {
                before: Arc::new(before),
                inputs: (self.width.clone(), self.height.clone()),
                percent: self.config.scale_percent,
                live: self.config.scale_mode == "实时调整",
            });
        }
        self.scale = percent.round().clamp(10.0, 100.0);
        self.config.scale_percent = self.scale as u32;
        let ratio = self.ratio();
        let (w, h) = scale_size(self.work_area(), self.scale, ratio);
        self.width = w.to_string();
        self.height = h.to_string();
        if let Some(drag) = self.drag.as_ref().filter(|d| preview && d.live) {
            worker.submit(Request::Preview {
                before: Arc::clone(&drag.before),
                size: Size::new(w, h),
                monitor: self.config.target_monitor.clone(),
                shrink: self.config.shrink_to_workarea,
                ratio,
            })?;
        }
        Ok(())
    }

    pub fn end_drag(&mut self, cancel: bool, worker: &Worker) -> Result<(), String> {
        let Some(drag) = self.drag.take() else {
            return Ok(());
        };
        let before = Arc::unwrap_or_clone(drag.before);
        if cancel {
            (self.width, self.height) = drag.inputs;
            self.config.scale_percent = drag.percent;
            self.sync_scale();
            if drag.live {
                self.start(Request::Restore(before), Pending::Cancel, worker)?;
            } else {
                self.refresh(worker);
                self.say("已取消拖动", false);
            }
            return Ok(());
        }
        let request = self.adjustment(&before, Operation::CenterResize)?;
        self.start(request, Pending::Record(before, "调整比例"), worker)
    }

    pub fn receive(&mut self, event: Event, worker: &Worker) -> Result<(), String> {
        match event {
            Event::Windows(listing) => self.update_windows(listing),
            Event::Icon(hwnd, path, bitmap) => {
                if self.icons.contains_key(&hwnd)
                    && self.window(hwnd).is_some_and(|w| w.process_path == path)
                {
                    self.icons.insert(hwnd, bitmap);
                }
            }
            Event::PreviewFailed(error) => {
                if self.dragging() {
                    return Err(error);
                }
            }
            Event::Applied(result) => {
                let Some(pending) = self.pending.take() else {
                    return Ok(());
                };
                self.refresh(worker);
                let actual = result?;
                let label = match pending {
                    Pending::Record(before, label) => {
                        if before.visible_rect != actual.visible_rect
                            || before.state != actual.state
                        {
                            self.history.record(before, label);
                        }
                        label
                    }
                    Pending::History {
                        current,
                        operation,
                        redo,
                        until,
                    } => {
                        if redo {
                            self.history.finish_redo(current, operation);
                            "重做"
                        } else {
                            // 每成功一步才移动一条记录。连续撤销中途失败时仍可逐步重做。
                            self.history.finish_undo(current, operation);
                            if self.history.undo_count() > until {
                                return self.restore(false, until, worker);
                            }
                            "撤销"
                        }
                    }
                    Pending::Cancel => "取消拖动",
                };
                let rect = actual.visible_rect;
                self.say(
                    format!(
                        "已{label} · {} × {} · {}",
                        rect.width, rect.height, actual.title
                    ),
                    false,
                );
            }
        }
        Ok(())
    }
}
