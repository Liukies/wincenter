use crate::desktop::HOTKEYS;
use crate::model::{Action, Model};
use cpui::{IconName, Key, TableColumn, Ui};
use wincenter::{config::Config, win32};

const DIALOG: &str = "wincenter-panel";
const COMMON: [(u32, u32); 3] = [(1024, 768), (1280, 720), (1920, 1080)];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Panel {
    Settings,
    History,
    Presets,
}

#[derive(Default)]
pub struct Dialogs {
    pub panel: Option<Panel>,
    capture: Option<Capture>,
    history_index: Option<usize>,
}

struct Capture {
    key: &'static str,
    label: &'static str,
    draft: String,
    manual: bool,
}

impl Dialogs {
    pub fn capturing(&self) -> bool {
        self.panel == Some(Panel::Settings) && self.capture.is_some()
    }

    pub fn show(&mut self, ui: &mut Ui<'_>, model: &mut Model, actions: &mut Vec<Action>) {
        let Some(panel) = self.panel else {
            if ui.is_dialog_open(DIALOG) {
                ui.close_dialog(DIALOG);
            }
            self.capture = None;
            self.history_index = None;
            return;
        };
        // 先消费 Esc，使它只取消本次录制，下一次才关闭设置。
        if panel != Panel::Settings || (self.capturing() && ui.take_key(Key::Escape)) {
            self.capture = None;
        }
        let title = match panel {
            Panel::Settings if self.capturing() => "设置热键",
            Panel::Settings => "设置",
            Panel::History => "撤销历史",
            Panel::Presets => "尺寸预设",
        };
        ui.open_dialog(DIALOG);
        ui.dialog(DIALOG).title(title).children(|ui| {
            ui.key((panel, self.capturing()), |ui| match panel {
                Panel::Settings => self.settings(ui, model, actions),
                Panel::History => self.history(ui, model, actions),
                Panel::Presets => presets(ui, model, actions),
            });
        });
        if !ui.is_dialog_open(DIALOG) {
            *self = Self::default();
        }
    }

    fn settings(&mut self, ui: &mut Ui<'_>, model: &mut Model, actions: &mut Vec<Action>) {
        let config = &mut model.config;
        if let Some(capture) = &mut self.capture {
            if capture.edit(ui, config, actions) {
                self.capture = None;
            }
            return;
        }

        let mut changed = false;
        ui.column().w_fill().gap(10).children(|ui| {
            let mut autostart = model.autostart;
            if ui
                .switch(&mut autostart, "开机自动启动并缩到托盘")
                .changed()
            {
                actions.push(Action::SetAutostart(autostart));
            }
            changed |= ui
                .switch(&mut config.minimize_to_tray, "关闭窗口时缩到托盘")
                .changed();
            ui.separator();
            changed |= choices(
                ui,
                "外观",
                &mut config.appearance,
                &[("system", "跟随系统"), ("light", "浅色"), ("dark", "深色")],
            );
            changed |= choices(
                ui,
                "比例滑块",
                &mut config.scale_mode,
                &[("实时调整", "实时调整"), ("松手应用", "松手应用")],
            );
            ui.separator();
            changed |= ui
                .switch(&mut config.hotkeys_enabled, "启用全局热键")
                .changed();
            for (_, key, label) in HOTKEYS {
                let binding = config
                    .hotkeys
                    .get(key)
                    .map(String::as_str)
                    .unwrap_or_default();
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text(label).w_fill();
                    if ui
                        .button(hotkey_label(binding))
                        .outline()
                        .small()
                        .w(222)
                        .icon(IconName::Keyboard)
                        .disabled(!config.hotkeys_enabled)
                        .aria_label(format_args!("设置{label}热键"))
                        .clicked()
                    {
                        self.capture = Some(Capture {
                            key,
                            label,
                            draft: binding.to_owned(),
                            manual: false,
                        });
                    }
                });
            }
        });
        if changed {
            actions.push(Action::ConfigChanged);
        }
        ui.row().w_fill().items_center().children(|ui| {
            if ui.button("退出程序").ghost().clicked() {
                actions.push(Action::Quit);
            }
            ui.spacer();
            if ui.button("完成").primary().w(84).clicked() {
                ui.close_dialog(DIALOG);
            }
        });
    }

    fn history(&mut self, ui: &mut Ui<'_>, model: &Model, actions: &mut Vec<Action>) {
        let entries = model.history.entries();
        // 用栈下标保留选择，新增一条记录时选中项会随原行下移。
        let reverse = |i: usize| (i < entries.len()).then(|| entries.len() - 1 - i);
        let mut selected = self.history_index.and_then(reverse);
        let mut activated = None;
        if entries.is_empty() {
            ui.text("还没有可撤销的操作").muted();
        } else {
            ui.text("选择记录后，将连续撤销至该操作之前的状态。")
                .text_sm()
                .muted();
            let columns = [
                TableColumn::new("时间").w(82),
                TableColumn::new("操作").w(110),
                TableColumn::new("窗口").w_fill(),
                TableColumn::new("原尺寸").w(118),
            ];
            let response = ui
                .table(&columns, entries.len())
                .h(286)
                .row_height(35)
                .selected(&mut selected)
                .show(|row, i| {
                    let entry = &entries[entries.len() - 1 - i];
                    let snap = &entry.snapshot;
                    let rect = &snap.visible_rect;
                    row.text(&entry.time).text_sm().muted();
                    row.text(&entry.operation).truncate();
                    row.text(&snap.title).truncate();
                    row.text(format_args!("{} × {}", rect.width, rect.height))
                        .text_sm();
                    row.tooltip(format_args!("{} · {}", entry.operation, snap.title));
                });
            activated = response.activated();
        }
        self.history_index = activated.or(selected).and_then(reverse);
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            let empty = entries.is_empty() && model.history.redo_count() == 0;
            if ui
                .button("移除失效记录")
                .ghost()
                .icon(IconName::Trash)
                .disabled(empty || model.busy())
                .clicked()
            {
                self.history_index = None;
                actions.push(Action::DiscardInvalid);
                return;
            }
            ui.spacer();
            if ui.button("关闭").outline().clicked() {
                ui.close_dialog(DIALOG);
                return;
            }
            let undo = ui
                .button("撤销到此步")
                .icon(IconName::Undo)
                .primary()
                .disabled(model.busy() || self.history_index.is_none())
                .clicked();
            if !model.busy() && (undo || activated.is_some()) {
                if let Some(index) = self.history_index {
                    actions.push(Action::UndoTo(index));
                    ui.close_dialog(DIALOG);
                }
            }
        });
    }
}

fn choices(ui: &mut Ui<'_>, label: &str, value: &mut String, options: &[(&str, &str)]) -> bool {
    ui.row().w_fill().items_center().gap(12).children(|ui| {
        ui.text(label).w(124);
        let mut selected = value.as_str();
        let changed = ui
            .segmented(&mut selected)
            .small()
            .w_fill()
            .aria_label(label)
            .children(|group| {
                for &(key, text) in options {
                    group.item(key, text);
                }
            });
        if changed {
            *value = selected.to_owned();
        }
        changed
    })
}

fn hotkey_label(binding: &str) -> String {
    if binding.is_empty() {
        return "未设置".into();
    }
    binding
        .split('+')
        .map(|part| {
            let mut text = part.trim().to_owned();
            if let Some(first) = text.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            text
        })
        .collect::<Vec<_>>()
        .join("+")
}

impl Capture {
    fn validate(&self, config: &Config) -> Result<String, String> {
        let text = self.draft.trim();
        if text.is_empty() {
            return Ok(String::new());
        }
        let Some(binding) = win32::parse_hotkey(text) else {
            return Err("请使用至少一个修饰键和一个普通键，例如 Ctrl+Alt+C".into());
        };
        for (_, key, label) in HOTKEYS {
            let other = config.hotkeys.get(key).and_then(|s| win32::parse_hotkey(s));
            if key != self.key && other == Some(binding) {
                return Err(format!("该组合键已用于“{label}”，请换一个组合键。"));
            }
        }
        Ok(text.to_ascii_lowercase())
    }

    fn edit(&mut self, ui: &mut Ui<'_>, config: &mut Config, actions: &mut Vec<Action>) -> bool {
        if !self.manual {
            // 在声明控件前接管键盘，避免方向键、空格和回车同时触发控件。
            ui.clear_focus();
            if let Some(shortcut) = ui.input().shortcuts.last() {
                self.draft = shortcut.to_string();
                if self.draft == "Backspace" {
                    self.draft.clear();
                }
            }
        }
        ui.row().w_fill().items_center().children(|ui| {
            ui.text(self.label).font_semibold().w_fill();
            ui.segmented(&mut self.manual)
                .small()
                .aria_label("录入方式")
                .children(|group| {
                    group.item(false, "按键录制");
                    group.item(true, "手动输入");
                });
        });
        let mut submitted = false;
        if self.manual {
            submitted = ui
                .text_input(&mut self.draft)
                .autofocus()
                .placeholder("例如 Win+Shift+F12")
                .submitted();
        } else {
            ui.text(hotkey_label(&self.draft))
                .font_semibold()
                .text_size(20)
                .w_fill()
                .truncate();
        }
        let binding = self.validate(config);
        if let Err(message) = &binding {
            let danger = ui.theme().danger;
            ui.text(message).text_sm().text_color(danger);
        } else {
            let hint = if self.manual {
                "使用 + 连接按键，例如 Win+Shift+F12。留空可清除热键。"
            } else {
                "请按下组合键，Backspace 清除，Esc 取消。含 Win 键时可手动输入。"
            };
            ui.text(hint).text_sm().muted();
        }
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            if ui
                .button("清除")
                .ghost()
                .disabled(self.draft.is_empty())
                .clicked()
            {
                self.draft.clear();
                return false;
            }
            ui.spacer();
            if ui.button("取消").outline().clicked() {
                return true;
            }
            let save = ui
                .button("保存")
                .primary()
                .disabled(binding.is_err())
                .clicked();
            if let Ok(text) = binding {
                if save || submitted {
                    let old = config
                        .hotkeys
                        .get(self.key)
                        .map(String::as_str)
                        .unwrap_or_default();
                    if old != text {
                        config.hotkeys.insert(self.key.into(), text);
                        actions.push(Action::ConfigChanged);
                    }
                    return true;
                }
            }
            false
        })
    }
}

fn preset_button(
    ui: &mut Ui<'_>,
    size: (u32, u32),
    current: Option<(u32, u32)>,
    actions: &mut Vec<Action>,
) {
    let (w, h) = size;
    if ui
        .button(format_args!("{w} × {h}"))
        .outline()
        .w_fill()
        .small()
        .when(current == Some(size), |button| button.primary())
        .clicked()
    {
        actions.push(Action::Preset(w, h));
        ui.close_dialog(DIALOG);
    }
}

fn presets(ui: &mut Ui<'_>, model: &Model, actions: &mut Vec<Action>) {
    let current = model.size();
    let custom = &model.config.size_presets;
    let saved = current.is_some_and(|(w, h)| COMMON.contains(&(w, h)) || custom.contains(&[w, h]));
    ui.row().w_fill().items_center().gap(8).children(|ui| {
        if let Some((w, h)) = current {
            ui.text(format_args!("当前尺寸    {w} × {h}")).font_medium();
        } else {
            ui.text("请先输入有效的宽度和高度").muted();
        }
        ui.spacer();
        let label = if saved {
            "已有此预设"
        } else if custom.len() >= 12 {
            "预设已满"
        } else {
            "保存为预设"
        };
        if ui
            .button(label)
            .icon(IconName::Plus)
            .primary()
            .small()
            .disabled(saved || current.is_none() || custom.len() >= 12)
            .clicked()
        {
            actions.push(Action::SavePreset);
        }
    });
    ui.column().w_fill().gap(8).children(|ui| {
        ui.text("常用尺寸").text_sm().muted();
        ui.row().w_fill().gap(8).children(|ui| {
            for size in COMMON {
                preset_button(ui, size, current, actions);
            }
        });
    });
    ui.column().w_fill().gap(8).children(|ui| {
        ui.text(format_args!("自定义预设    {} / 12", custom.len()))
            .text_sm()
            .muted();
        if custom.is_empty() {
            ui.text("还没有自定义预设").muted();
            return;
        }
        ui.scroll().w_fill().max_h(172).gap(5).children(|ui| {
            for (index, &[w, h]) in custom.iter().enumerate() {
                ui.key((w, h, index), |ui| {
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        preset_button(ui, (w, h), current, actions);
                        if ui
                            .button("删除")
                            .icon(IconName::Trash)
                            .ghost()
                            .small()
                            .clicked()
                        {
                            actions.push(Action::DeletePreset(index));
                        }
                    });
                });
            }
        });
    });
    ui.separator();
    let window = model
        .selected_window()
        .filter(|win| !win.process_path.is_empty());
    let remembered =
        window.and_then(|win| model.config.app_sizes.get(&win.process_path.to_lowercase()));
    ui.column().w_fill().gap(8).children(|ui| {
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            if let Some(win) = window {
                ui.text(&win.process)
                    .font_medium()
                    .w_fill()
                    .truncate()
                    .tooltip(&win.process_path);
                if let Some([w, h]) = remembered {
                    ui.text(format_args!("已记住 {w} × {h}")).text_sm().muted();
                }
            } else {
                ui.text("请选择可读取程序路径的窗口").text_sm().muted();
            }
        });
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            if ui
                .button("记住此应用")
                .icon(IconName::Bookmark)
                .outline()
                .small()
                .disabled(window.is_none() || current.is_none())
                .clicked()
            {
                actions.push(Action::Remember);
            }
            if ui
                .button("忘记尺寸")
                .ghost()
                .small()
                .disabled(remembered.is_none())
                .clicked()
            {
                actions.push(Action::Forget);
            }
            ui.spacer();
            if ui.button("完成").primary().w(84).clicked() {
                ui.close_dialog(DIALOG);
            }
        });
    });
}
