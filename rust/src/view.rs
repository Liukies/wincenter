//! 主界面按窗口快照绘制，提交筛选目标时复核标题，所有窗口操作都交给控制器。
use crate::dialogs::{Dialogs, Panel};
use crate::model::{Action, Model};
use cpui::{
    Color, ColorStop, CursorIcon, FillRule, Font, GradientShape, IconName, Key, Painter, Path,
    Rect, Response, Shortcut, Sizing, Ui,
};
use wincenter::config::{parse_aspect, scale_size};
use wincenter::win32::{Operation, WindowInfo, WindowState};

#[derive(Default)]
pub struct View {
    window_filter: WindowFilter,
    pub visible_rows: Vec<isize>,
    scale_drag: Option<f64>,
    ignore_until_release: bool,
    custom_ratio: Option<String>,
}

impl View {
    pub fn show(
        &mut self,
        ui: &mut Ui<'_>,
        model: &mut Model,
        dialogs: &mut Dialogs,
        actions: &mut Vec<Action>,
    ) {
        let theme = ui.theme();
        let background = if theme.is_dark() {
            theme.background
        } else {
            theme.surface.mix(theme.accent, 0.055)
        };
        let left_width = (ui.window_size().0 * 0.35).clamp(300.0, 440.0);
        let modal = dialogs.panel.is_some();
        let dragging = self.scale_drag.is_some() || model.dragging();
        let shortcuts = !modal && !dragging && !self.ignore_until_release;
        if shortcuts && ui.key_pressed(Key::Escape) && self.custom_ratio.is_none() {
            model.search.clear();
        }

        ui.column()
            .fill()
            .px(18)
            .gap(0)
            .bg(background)
            .children(|ui| {
                toolbar(ui, model, dialogs, actions);
                ui.row().fill().gap(14).children(|ui| {
                    ui.column()
                        .w(left_width)
                        .h_fill()
                        .p(13)
                        .gap(10)
                        .bg_surface()
                        .bordered()
                        .rounded(13)
                        .children(|ui| {
                            window_list(
                                ui,
                                model,
                                &mut self.window_filter,
                                &mut self.visible_rows,
                                actions,
                                shortcuts,
                            );
                        });
                    ui.column()
                        .fill()
                        .px(17)
                        .py(14)
                        .gap(9)
                        .bg_surface()
                        .bordered()
                        .rounded(13)
                        .children(|ui| {
                            target(ui, model, actions);
                            preview(ui, model);
                            let submitted = dimensions(ui, model, dialogs, actions);
                            self.scale(ui, model, actions, modal);
                            let editing_ratio = self.custom_ratio.is_some();
                            self.options(ui, model, actions, modal);
                            ui.separator();
                            let enter = shortcuts
                                && !editing_ratio
                                && (submitted || ui.key_pressed(Key::Enter));
                            operations(ui, model, actions, enter);
                        });
                });
                status_bar(ui, model, dialogs);
            });
    }

    fn scale(
        &mut self,
        ui: &mut Ui<'_>,
        model: &mut Model,
        actions: &mut Vec<Action>,
        modal: bool,
    ) {
        let t = ui.theme();
        let active = self.scale_drag.is_some();
        // 还原期间控件会临时禁用，需以实际按键状态判断拖动是否结束。
        let enabled = !modal
            && !self.ignore_until_release
            && model.selected_window().is_some()
            && (active || !model.busy());
        ui.row().w_fill().items_center().gap(10).children(|ui| {
            ui.text("工作区占比").text_size(13).font_medium();
            if active {
                ui.text("Esc 取消").text_size(12).muted();
            }
            ui.spacer();
            if let Some((w, h)) = model.size() {
                let ratio = if model.config.aspect == "自由" {
                    None
                } else {
                    parse_aspect(&model.config.aspect_ratio)
                };
                let matched = scale_size(model.work_area(), model.scale, ratio) == (w, h);
                let label = if active || matched {
                    format!("{:.0}%", model.scale)
                } else {
                    "自定义".to_owned()
                };
                ui.text(format_args!("{label} · {w} × {h} px"))
                    .text_size(13)
                    .font_semibold()
                    .text_color(t.accent);
            } else {
                ui.text("宽高请输入 1 至 99999 的整数")
                    .text_size(12)
                    .text_color(t.danger);
            }
        });
        let mut value = model.scale;
        let slider = ui.row().w_fill().items_center().gap(10).children(|ui| {
            ui.text("10%").muted().text_size(11);
            let response = ui
                .slider(&mut value, 10.0..=100.0)
                .step(1.0)
                .min_h(22)
                .aria_label("工作区占比")
                .disabled(!enabled)
                .response();
            ui.text("100%").muted().text_size(11);
            response
        });

        if self.ignore_until_release {
            self.ignore_until_release = ui.input().down;
            if !self.ignore_until_release {
                ui.request_repaint();
            }
            return;
        }
        if active
            && (!enabled
                || ui.key_pressed(Key::Escape)
                || ui.input().cancel
                || (!slider.pressed() && !slider.released()))
        {
            self.scale_drag = None;
            self.ignore_until_release = ui.input().down;
            actions.push(Action::CancelScale);
            return;
        }
        if !enabled {
            return;
        }
        // CPUI 只在按住时采样。快速单击或末次移动与松手合帧时，补取最后的位置。
        if slider.released() {
            let rect = slider.rect();
            if let Some((x, _)) = ui.pointer().filter(|_| rect.w > 16.0) {
                let fraction = ((x - rect.x - 8.0) / (rect.w - 16.0)).clamp(0.0, 1.0);
                value = (10.0 + 90.0 * f64::from(fraction)).round();
            }
        }
        if slider.pressed() || slider.released() || slider.changed() {
            // 松手或方向键单步修改直接提交最终位置，避免同一位置先预览再写入。
            if slider.released() || !slider.pressed() {
                self.scale_drag = None;
                actions.push(Action::FinishScale(value));
            } else if self.scale_drag != Some(value) {
                self.scale_drag = Some(value);
                actions.push(Action::SetScale(value));
            }
        }
    }

    fn options(
        &mut self,
        ui: &mut Ui<'_>,
        model: &mut Model,
        actions: &mut Vec<Action>,
        modal: bool,
    ) {
        ui.row().w_fill().items_center().gap(10).children(|ui| {
            ui.text("宽高比").text_size(13);
            if let Some(text) = self.custom_ratio.as_mut() {
                let input = ui
                    .text_input(text)
                    .w_fill()
                    .placeholder("例如 7:5")
                    .autofocus()
                    .response();
                if !modal && ui.key_pressed(Key::Escape) {
                    self.custom_ratio = None;
                } else if input.submitted() || input.lost_focus() {
                    if parse_aspect(text).is_some() {
                        actions.push(Action::SetAspect(text.trim().replace('：', ":")));
                    }
                    self.custom_ratio = None;
                }
            } else {
                let mut choices = vec![
                    ("自由", "自由"),
                    ("保持当前", "保持当前"),
                    ("16:9", "16:9  宽屏"),
                    ("16:10", "16:10  办公"),
                    ("4:3", "4:3  传统"),
                    ("1:1", "1:1  正方形"),
                    ("210:297", "A4  竖版文档"),
                    ("297:210", "A4  横版文档"),
                ];
                let mut aspect = model
                    .config
                    .aspect
                    .split_whitespace()
                    .next()
                    .unwrap_or("自由");
                let ratio = model.config.aspect_ratio.as_str();
                if aspect != "自由" && aspect != "保持当前" && !ratio.is_empty() {
                    aspect = ratio;
                    // 兼容持久化时化简过的比例，例如 8:5 对应 16:10。
                    if let Some(value) = parse_aspect(ratio) {
                        if let Some(&(key, _)) = choices.iter().find(|(key, _)| {
                            parse_aspect(key).is_some_and(|r| (r - value).abs() < 0.0001)
                        }) {
                            aspect = key;
                        }
                    }
                }
                if !choices.iter().any(|&(key, _)| key == aspect) {
                    choices.push((aspect, aspect));
                }
                choices.push(("自定义比例", "自定义…"));
                if ui
                    .select(&mut aspect, &choices)
                    .w_fill()
                    .aria_label("宽高比")
                    .changed()
                {
                    if aspect == "自定义比例" {
                        self.custom_ratio = Some(String::new());
                        ui.request_repaint();
                    } else {
                        actions.push(Action::SetAspect(aspect.to_owned()));
                    }
                }
            }
            ui.text("居中到").text_size(13);
            let mut monitors = vec![("current", "窗口所在屏幕"), ("primary", "主屏幕")];
            monitors.extend(
                model
                    .monitors
                    .iter()
                    .map(|m| (m.device.as_str(), m.label.as_str())),
            );
            let mut target = model.config.target_monitor.as_str();
            if !monitors.iter().any(|&(id, _)| id == target) {
                target = "primary";
            }
            if ui
                .select(&mut target, &monitors)
                .w_fill()
                .aria_label("目标显示器")
                .changed()
            {
                actions.push(Action::SetMonitor(target.to_owned()));
            }
        });
        ui.row().w_fill().items_center().children(|ui| {
            if ui
                .checkbox(&mut model.config.shrink_to_workarea, "超出工作区时自动收缩")
                .changed()
            {
                actions.push(Action::ConfigChanged);
            }
            ui.spacer();
            ui.text(format_args!("比例滑块 · {}", model.config.scale_mode))
                .muted()
                .text_size(12);
        });
    }
}

fn toolbar(ui: &mut Ui<'_>, model: &Model, dialogs: &mut Dialogs, actions: &mut Vec<Action>) {
    ui.row()
        .w_fill()
        .h(58)
        .items_center()
        .gap(8)
        .children(|ui| {
            ui.canvas(32, 32).pointer_events_none().paint(|p| {
                let t = *p.theme();
                p.rounded(Rect::new(0.0, 0.0, 32.0, 32.0), 9.0, t.accent);
                p.rounded(Rect::new(6.0, 6.0, 20.0, 20.0), 4.0, Color::hex(0xffffff));
                p.rounded(Rect::new(8.0, 8.0, 16.0, 16.0), 2.0, t.accent);
                p.rounded(Rect::new(12.0, 12.0, 8.0, 8.0), 1.5, Color::hex(0xffffff));
            });
            ui.text("WinCenter").font_bold().text_size(21);
            ui.spacer();
            let locked = model.busy() || model.dragging();
            if tool(
                ui,
                IconName::Undo,
                "撤销",
                locked || model.history.undo_count() == 0,
            ) {
                actions.push(Action::Undo);
            }
            if tool(
                ui,
                IconName::Redo,
                "重做",
                locked || model.history.redo_count() == 0,
            ) {
                actions.push(Action::Redo);
            }
            if tool(ui, IconName::History, "操作历史", false) {
                dialogs.panel = Some(Panel::History);
            }
            let border = ui.theme().border;
            ui.column().h(20).w(1).bg(border);
            if tool(ui, IconName::Settings, "设置", false) {
                dialogs.panel = Some(Panel::Settings);
            }
        });
}

fn tool(ui: &mut Ui<'_>, icon: IconName, label: &str, disabled: bool) -> bool {
    ui.button(label)
        .icon(icon)
        .icon_only()
        .ghost()
        .tooltip(label)
        .disabled(disabled)
        .clicked()
}

#[derive(Default)]
struct WindowFilter {
    revision: Option<u64>,
    lowercase: Vec<(String, String)>,
    query: String,
    indices: Vec<usize>,
    selected_row: Option<usize>,
}

impl WindowFilter {
    // 空搜索直接使用原列表。匹配结果只存下标，绘制时从当前快照读取窗口状态和尺寸。
    fn matching_indices(&mut self, model: &Model) -> Option<&[usize]> {
        let query = model.search.trim();
        if query.is_empty() {
            return None;
        }
        if self.revision != Some(model.windows_revision) {
            self.lowercase.clear();
            self.lowercase.extend(
                model
                    .windows
                    .iter()
                    .map(|w| (w.title.to_lowercase(), w.process.to_lowercase())),
            );
            self.revision = Some(model.windows_revision);
        } else if self.query == query {
            return Some(&self.indices);
        }

        query.clone_into(&mut self.query);
        let query = query.to_lowercase();
        self.indices.clear();
        for (i, (title, process)) in self.lowercase.iter().enumerate() {
            if title.contains(&query) || process.contains(&query) {
                self.indices.push(i);
            }
        }
        Some(&self.indices)
    }
}

fn window_list(
    ui: &mut Ui<'_>,
    model: &mut Model,
    filter: &mut WindowFilter,
    visible_rows: &mut Vec<isize>,
    actions: &mut Vec<Action>,
    shortcuts: bool,
) {
    let locked = model.busy() || model.dragging();
    ui.row().w_fill().items_center().gap(9).children(|ui| {
        ui.text("窗口列表").text_size(16).font_semibold();
        ui.text(model.windows.len()).muted().text_size(13);
        ui.spacer();
        if tool(ui, IconName::Refresh, "刷新窗口 · F5", locked)
            || (shortcuts && !locked && ui.key_pressed(Key::F5))
        {
            actions.push(Action::Refresh);
        }
    });
    let search = ui
        .text_input(&mut model.search)
        .w_fill()
        .icon(IconName::Search)
        .clearable()
        .placeholder("搜索标题或进程名")
        .tooltip("搜索窗口 · Ctrl+F")
        .response();
    if shortcuts && ui.shortcut_pressed(Shortcut::command('f')) {
        ui.focus(&search);
        ui.select_text(&search, 0..model.search.len());
    }
    let previous_row = filter.selected_row;
    let filtered = filter.matching_indices(model);
    let count = filtered.map_or(model.windows.len(), |rows| rows.len());
    let window_at = |i: usize| &model.windows[filtered.map_or(i, |rows| rows[i])];
    let pressed = |key| ui.key_pressed(key) || ui.key_pressed_on(&search, key);
    let down = pressed(Key::Down);
    let up = pressed(Key::Up);
    // 解锁、重开或恢复选择时，搜索缓存可能仍然命中。先核对原行的句柄，行号变化才遍历。
    let check_selection = !locked
        && model.selected != 0
        && (filtered.is_some() || count == 0 || search.submitted() || down || up);
    let current = if check_selection {
        previous_row
            .filter(|&i| i < count && window_at(i).hwnd == model.selected)
            .or_else(|| (0..count).find(|&i| window_at(i).hwnd == model.selected))
    } else {
        None
    };
    if check_selection && current.is_none() {
        actions.push(Action::Select(0));
    }
    visible_rows.clear();
    if count == 0 {
        ui.column().fill().center().gap(7).children(|ui| {
            ui.icon(if filtered.is_none() {
                IconName::Monitor
            } else {
                IconName::Search
            })
            .size(26);
            ui.text(if !model.scanned {
                "正在读取窗口…"
            } else if filtered.is_none() {
                "暂无可管理的窗口"
            } else {
                "没有匹配的窗口"
            })
            .muted();
        });
    } else {
        let list = ui
            .list(count)
            .row_height(62)
            .fill()
            .row_key(|i| window_at(i).hwnd)
            .show(|ui, i| {
                let window = window_at(i);
                visible_rows.push(window.hwnd);
                window_row(ui, model, window, actions);
            });
        let next = if down {
            Some(current.map_or(0, |i| (i + 1).min(count - 1)))
        } else if up {
            Some(current.map_or(count - 1, |i| i.saturating_sub(1)))
        } else if search.submitted() && current.is_none() {
            Some(0)
        } else {
            None
        };
        if let Some(i) = next.filter(|_| shortcuts && !locked) {
            actions.push(Action::Select(window_at(i).hwnd));
            ui.scroll_to_row(&list, i);
        } else if search.changed() {
            ui.scroll_to_row(&list, 0);
        } else if shortcuts
            && !locked
            && search.submitted()
            && current.is_some()
            && model.size().is_some()
        {
            apply_selected(model, actions, Operation::CenterResize);
        }
    }
    filter.selected_row = current;
    ui.separator();
    ui.row().w_fill().items_center().children(|ui| {
        if ui
            .checkbox(&mut model.config.hide_system_windows, "隐藏系统窗口")
            .changed()
        {
            actions.push(Action::ConfigChanged);
        }
        ui.spacer();
        ui.text("双击仅居中").muted().text_size(12);
    });
}

fn window_row(ui: &mut Ui<'_>, model: &Model, window: &WindowInfo, actions: &mut Vec<Action>) {
    let t = ui.theme();
    let selected = window.hwnd == model.selected;
    let fill = t
        .surface
        .mix(t.accent, if t.is_dark() { 0.21 } else { 0.10 });
    let state = match window.state {
        WindowState::Minimized => "最小化",
        WindowState::Maximized => "最大化",
        WindowState::Normal if window.hwnd == model.foreground => "前台",
        WindowState::Normal => "",
    };
    let (_, row) = ui
        .row()
        .w_fill()
        .h(58)
        .items_center()
        .px(10)
        .gap(10)
        .rounded(9)
        .bg(if selected { fill } else { t.surface })
        .hover(|s| s.bg(if selected { fill } else { t.muted }))
        .active(|s| s.bg(fill))
        .children_with_response(|ui| {
            window_icon(ui, model, Some(window), 30);
            ui.column().w_fill().gap(4).children(|ui| {
                ui.row().w_fill().items_center().gap(5).children(|ui| {
                    ui.text(&window.title)
                        .w_fill()
                        .truncate()
                        .text_size(14)
                        .when(selected, |text| text.font_semibold().text_color(t.accent));
                    if !state.is_empty() {
                        ui.text(state).text_size(11).muted();
                    }
                });
                let rect = window.visible_rect;
                ui.text(format_args!(
                    "{} · {} × {} · {}",
                    window.process, rect.width, rect.height, window.monitor_label
                ))
                .w_fill()
                .truncate()
                .text_size(12)
                .muted();
            });
        });
    if row.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    ui.tooltip(&row, &window.title);
    if row.clicked() && !model.busy() && !model.dragging() {
        if !selected {
            actions.push(Action::Select(window.hwnd));
        }
        if row.double_clicked() {
            actions.push(Action::Apply(Operation::Center));
        }
    }
}

fn window_icon(ui: &mut Ui<'_>, model: &Model, window: Option<&WindowInfo>, size: i32) {
    if let Some(icon) = window.and_then(|w| model.icon(w.hwnd)) {
        ui.image(icon).size(size, size);
    } else {
        let letter = window
            .and_then(|w| w.process.chars().next())
            .unwrap_or('窗');
        let accent = ui.theme().accent;
        ui.column()
            .size(size, size)
            .center()
            .bg(accent.alpha(0.10))
            .rounded(8)
            .children(|ui| {
                ui.text(letter.to_ascii_uppercase())
                    .text_size(16)
                    .font_semibold()
                    .text_color(accent);
            });
    }
}

fn target(ui: &mut Ui<'_>, model: &Model, actions: &mut Vec<Action>) {
    let selected = model.selected_window();
    ui.row().w_fill().items_center().gap(12).children(|ui| {
        window_icon(ui, model, selected, 36);
        ui.column().w_fill().gap(3).children(|ui| {
            if let Some(window) = selected {
                ui.text(&window.title)
                    .w_fill()
                    .truncate()
                    .font_semibold()
                    .text_size(16)
                    .tooltip(&window.title);
                let rect = window.visible_rect;
                ui.text(format_args!(
                    "{} · {} · 当前 {} × {}",
                    window.process, window.monitor_label, rect.width, rect.height
                ))
                .w_fill()
                .truncate()
                .text_size(12)
                .muted();
            } else {
                ui.text("尚未选择窗口").text_size(16).font_semibold();
                ui.text("从左侧选择要调整的窗口").text_size(12).muted();
            }
        });
        if ui
            .button("读取当前")
            .outline()
            .disabled(selected.is_none() || model.busy())
            .clicked()
        {
            actions.push(Action::ReadCurrent);
        }
    });
}

fn preview(ui: &mut Ui<'_>, model: &Model) {
    if model.monitors.is_empty() {
        ui.column().fill().center().children(|ui| {
            ui.text(if model.scanned {
                "无法读取工作区"
            } else {
                "正在读取工作区…"
            })
            .muted();
        });
        return;
    }
    let area = model.work_area();
    let size = model.preview();
    let t = ui.theme();
    let stage = t
        .surface
        .mix(t.accent, if t.is_dark() { 0.09 } else { 0.065 });
    let overflow = size.is_some_and(|(w, h)| w > area.0 || h > area.1);
    ui.column()
        .fill()
        .items_center()
        .bg(stage)
        .rounded(10)
        .p(9)
        .gap(6)
        .overflow_hidden()
        .children(|ui| {
            ui.canvas(Sizing::FILL, Sizing::FILL)
                .pointer_events_none()
                .paint(|p| {
                    let (width, height) = p.size();
                    if width < 8.0 || height < 8.0 || area.0 == 0 || area.1 == 0 {
                        return;
                    }
                    // 关掉收缩后，超出屏幕的窗口也要完整画出来。二者始终共用比例和中心点。
                    let (w, h) = size.unwrap_or_default();
                    let scale = ((width - 4.0) / area.0.max(w) as f32)
                        .min((height - 4.0) / area.1.max(h) as f32);
                    let centered = |(w, h): (u32, u32)| {
                        let w = (w as f32 * scale).max(1.0);
                        let h = (h as f32 * scale).max(1.0);
                        Rect::new((width - w) * 0.5, (height - h) * 0.5, w, h)
                    };
                    let screen = centered(area);
                    let dots = stage.mix(t.accent, 0.22);
                    for x in (8..width as usize).step_by(16) {
                        if (x as f32 - width * 0.5).abs() < screen.w * 0.5 + 6.0 {
                            continue;
                        }
                        for y in (8..height as usize).step_by(16) {
                            p.rect(Rect::new(x as f32, y as f32, 1.3, 1.3), dots);
                        }
                    }
                    desktop(p, screen);
                    if let Some(size) = size {
                        let rect = centered(size);
                        if overflow {
                            p.rounded(rect, 4.0, t.danger.alpha(0.10));
                            let (x, y, right, bottom) =
                                (rect.x, rect.y, rect.x + rect.w, rect.y + rect.h);
                            for edge in [x, right] {
                                p.line((edge, y), (edge, bottom), 2.0, t.danger);
                            }
                            for edge in [y, bottom] {
                                p.line((x, edge), (right, edge), 2.0, t.danger);
                            }
                        } else {
                            p.rounded(rect, 4.0, t.surface);
                            if rect.w > 25.0 && rect.h > 16.0 {
                                let bar = t.surface.mix(t.accent, 0.14);
                                p.rounded(Rect { h: 9.0, ..rect }, 4.0, bar);
                                p.rect(
                                    Rect {
                                        y: rect.y + 5.0,
                                        h: 4.0,
                                        ..rect
                                    },
                                    bar,
                                );
                                for offset in [4.0, 9.0, 14.0] {
                                    p.rounded(
                                        Rect::new(rect.x + offset, rect.y + 3.0, 3.0, 3.0),
                                        1.5,
                                        t.muted_foreground,
                                    );
                                }
                            }
                            let font = Font::ui(12.0).bold();
                            let label = format!("{w} × {h}");
                            let measured = p.measure(font, &label);
                            if rect.w > measured + 12.0 && rect.h > 36.0 {
                                p.text(
                                    font,
                                    ((width - measured) * 0.5, height * 0.5 - 3.0),
                                    label,
                                    t.foreground,
                                );
                            }
                        }
                    }
                });
            ui.row()
                .w_fill()
                .justify_center()
                .items_center()
                .gap(12)
                .children(|ui| {
                    ui.text(format_args!("工作区 {} × {}", area.0, area.1))
                        .text_size(12)
                        .muted();
                    if let Some((w, h)) = size {
                        let label = if overflow {
                            "超出工作区"
                        } else if size != model.size() {
                            "收缩后"
                        } else {
                            "目标"
                        };
                        ui.text(format_args!("{label} {w} × {h}"))
                            .text_size(12)
                            .text_color(if overflow { t.danger } else { t.foreground });
                    }
                });
        });
}

fn desktop(p: &mut Painter<'_>, rect: Rect) {
    let (sky, horizon, hills) = if p.theme().is_dark() {
        (0x253067, 0xc183be, [0x7255b9, 0x493aa4, 0x252d80])
    } else {
        (0x5089f7, 0xbde8ff, [0x729fff, 0x4579ef, 0x2446b6])
    };
    let r = 7.0_f32.min(rect.w * 0.25).min(rect.h * 0.15);
    p.fill_gradient(
        rect,
        r,
        GradientShape::Linear(180.0),
        &[
            ColorStop::new(Color::hex(sky), 0.0),
            ColorStop::new(Color::hex(horizon), 1.0),
        ],
    );
    let (x, y, w, h) = (rect.x, rect.y, rect.w, rect.h);
    let (right, bottom) = (x + w, y + h);
    for (color, a, b, c, d) in [
        (hills[0], 0.44, 0.92, 0.10, 0.39),
        (hills[1], 0.70, 0.13, 0.91, 0.56),
        (hills[2], 0.73, 0.45, 1.10, 0.78),
    ] {
        let mut path = Path::new();
        path.move_to(x, y + h * a)
            .cubic_to(
                x + w * 0.31,
                y + h * b,
                x + w * 0.68,
                y + h * c,
                right,
                y + h * d,
            )
            .line_to(right, bottom - r)
            .quad_to(right, bottom, right - r, bottom)
            .line_to(x + r, bottom)
            .quad_to(x, bottom, x, bottom - r)
            .close();
        p.fill_path(&path, FillRule::NonZero, Color::hex(color));
    }
}

fn dimensions(
    ui: &mut Ui<'_>,
    model: &mut Model,
    dialogs: &mut Dialogs,
    actions: &mut Vec<Action>,
) -> bool {
    ui.row().w_fill().items_center().children(|ui| {
        ui.text("目标尺寸").text_size(16).font_semibold();
        ui.spacer();
        if ui
            .button("预设管理")
            .link()
            .tooltip("管理预设和应用记忆尺寸")
            .clicked()
        {
            dialogs.panel = Some(Panel::Presets);
        }
    });
    let submitted = ui.row().w_fill().items_center().gap(8).children(|ui| {
        let width = dimension_input(ui, "宽", &mut model.width);
        if width.changed() {
            actions.push(Action::WidthEdited);
        }
        if tool(
            ui,
            IconName::ArrowLeftRight,
            "互换宽高",
            model.size().is_none(),
        ) {
            actions.push(Action::Swap);
        }
        let height = dimension_input(ui, "高", &mut model.height);
        if height.changed() {
            actions.push(Action::HeightEdited);
        }
        width.submitted() || height.submitted()
    });
    let size = model.size();
    ui.row().w_fill().gap(8).children(|ui| {
        for (w, h) in [(1024, 768), (1280, 720), (1920, 1080)] {
            if ui
                .button(format_args!("{w} × {h}"))
                .w_fill()
                .small()
                .when(size == Some((w, h)), |b| b.primary())
                .clicked()
            {
                actions.push(Action::Preset(w, h));
            }
        }
    });
    submitted
}

fn dimension_input(ui: &mut Ui<'_>, name: &str, value: &mut String) -> Response {
    let t = ui.theme();
    let valid = value
        .trim()
        .parse::<u32>()
        .is_ok_and(|n| (1..=99_999).contains(&n));
    ui.row()
        .w_fill()
        .h(44)
        .items_center()
        .px(13)
        .gap(14)
        .rounded(8)
        .border(1, if valid { t.border_strong } else { t.danger })
        .focus_within(|s| s.border(1, t.accent).ring(2, t.ring))
        .children(|ui| {
            ui.text(name).text_size(13).muted();
            let response = ui.with_theme(t.with_font_size(19), |ui| {
                ui.text_input(value)
                    .w_fill()
                    .unframed()
                    .aria_label(name)
                    .response()
            });
            ui.text("px").text_size(12).muted();
            response
        })
}

fn apply_selected(model: &Model, actions: &mut Vec<Action>, operation: Operation) {
    // 选择动作在帧末才生效，避免一次 Enter 既切换目标又应用，或重复提交。
    if actions
        .iter()
        .any(|action| matches!(action, Action::Select(_) | Action::Apply(_)))
    {
        return;
    }
    if model.selected_window().is_none() {
        return;
    }
    actions.push(Action::Apply(operation));
}

fn operations(ui: &mut Ui<'_>, model: &Model, actions: &mut Vec<Action>, enter: bool) {
    let blocked = model.busy() || model.dragging() || model.selected_window().is_none();
    let invalid = blocked || model.size().is_none();
    ui.row().w_fill().gap(9).children(|ui| {
        if ui
            .button("仅居中")
            .outline()
            .large()
            .w_fill()
            .disabled(blocked)
            .clicked()
        {
            apply_selected(model, actions, Operation::Center);
        }
        if ui
            .button("仅改尺寸")
            .outline()
            .large()
            .w_fill()
            .disabled(invalid)
            .clicked()
        {
            apply_selected(model, actions, Operation::Resize);
        }
        let apply = ui
            .button(if model.busy() {
                "正在应用…"
            } else {
                "居中并应用尺寸"
            })
            .primary()
            .large()
            .w(Sizing::Grow(1.7))
            .disabled(invalid)
            .clicked();
        if apply || (enter && !invalid) {
            apply_selected(model, actions, Operation::CenterResize);
        }
    });
}

fn status_bar(ui: &mut Ui<'_>, model: &Model, dialogs: &mut Dialogs) {
    let t = ui.theme();
    ui.row()
        .w_fill()
        .h(36)
        .items_center()
        .gap(12)
        .children(|ui| {
            let status = if let Some(message) = &model.hotkey_error {
                message.as_str()
            } else if model.status.is_empty() {
                "↑ ↓ 选择窗口    Enter 居中并应用    Ctrl+F 搜索    F5 刷新"
            } else {
                model.status.as_str()
            };
            ui.text(status)
                .w_fill()
                .truncate()
                .text_size(12)
                .tooltip(status)
                .text_color(if model.error || model.hotkey_error.is_some() {
                    t.danger
                } else {
                    t.muted_foreground
                });
            let state = if !model.config.hotkeys_enabled {
                "已关闭"
            } else if dialogs.capturing() {
                "录入中"
            } else {
                let configured = crate::desktop::HOTKEYS
                    .iter()
                    .filter(|(_, key, _)| {
                        model
                            .config
                            .hotkeys
                            .get(*key)
                            .is_some_and(|key| !key.trim().is_empty())
                    })
                    .count();
                match (model.active_hotkeys, configured) {
                    (_, 0) => "未设置",
                    (None, _) => "正在启用",
                    (Some(0), _) => "不可用",
                    (Some(active), total) if active < total => "部分可用",
                    _ => "已启用",
                }
            };
            if ui
                .button(format_args!("全局热键 · {state}"))
                .small()
                .ghost()
                .icon(IconName::Keyboard)
                .clicked()
            {
                dialogs.panel = Some(Panel::Settings);
            }
        });
}
