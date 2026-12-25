#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod desktop;
mod dialogs;
mod model;
mod view;
mod worker;

use cpui::{App, AppControl, Appearance, Bitmap, Options, Ui, Window};
use desktop::{Desktop, Event, Instance};
use dialogs::Dialogs;
use model::{Action, Model};
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use view::View;
use wincenter::{
    config::Config,
    win32::{self, Operation},
};
use worker::Worker;

const SCAN_INTERVAL: Duration = Duration::from_secs(3);

struct WinCenter {
    instance: Option<Instance>,
    desktop: Option<Desktop>,
    worker: Worker,
    model: Model,
    view: View,
    dialogs: Dialogs,
    icon: Bitmap,
    next_scan: Instant,
    exiting: bool,
    exit_deadline: Option<Instant>,
    selftest: Option<Instant>,
    checked: Rc<Cell<bool>>,
    drawn: bool,
}

fn appearance(config: &Config) -> Appearance {
    match config.appearance.as_str() {
        "dark" => Appearance::Dark,
        "light" => Appearance::Light,
        _ => Appearance::System,
    }
}

impl WinCenter {
    fn options(&self) -> Options {
        Options::new("WinCenter · CPUI")
            .app_id("WinCenter.CPUI")
            .icon(self.icon.clone())
            .size(1020, 720)
            .min_size(880, 650)
            .centered()
            .appearance(appearance(&self.model.config))
    }

    fn open(&mut self, app: &mut AppControl<'_>) {
        app.open_window(Window::MAIN, self.options());
        self.model.visible = true;
        self.next_scan = Instant::now() + SCAN_INTERVAL;
        self.model.refresh(&self.worker);
    }

    fn dispatch(&mut self, action: Action) {
        if self.exiting {
            return;
        }
        let result = match action {
            Action::SetAutostart(enabled) => {
                let Some(desktop) = &mut self.desktop else {
                    return;
                };
                let result = desktop.set_autostart(enabled);
                self.model.autostart = desktop::autostart_enabled();
                result
            }
            Action::Quit => {
                self.exiting = true;
                self.model.end_drag(true, &self.worker)
            }
            _ => self.model.handle(action, &self.worker),
        };
        if let Err(message) = result {
            self.model.say(message, true);
        }
    }

    fn desktop_event(&mut self, event: Event, app: &mut AppControl<'_>) {
        if self.exiting {
            return;
        }
        match event {
            Event::Show => self.open(app),
            Event::Quit => self.dispatch(Action::Quit),
            Event::ToggleAutostart => self.dispatch(Action::SetAutostart(!self.model.autostart)),
            Event::Hotkey(id @ (1 | 2)) => {
                let operation = if id == 1 {
                    Operation::Center
                } else {
                    Operation::CenterResize
                };
                if let Err(error) =
                    self.model
                        .apply(Some(win32::hotkey_target_window()), operation, &self.worker)
                {
                    self.model.say(error, true);
                }
            }
            Event::Hotkey(3) => self.dispatch(Action::Undo),
            Event::Hotkey(4) => self.dispatch(Action::Redo),
            Event::Hotkey(_) => {}
            Event::HotkeyError(message) => self.model.hotkey_error = Some(message),
            Event::Error(message) => self.model.say(message, true),
        }
    }

    fn receive_results(&mut self) {
        for event in self.worker.events() {
            if let Err(error) = self.model.receive(event, &self.worker) {
                self.model.say(error, true);
            }
        }
    }

    fn finish(&mut self, app: &mut AppControl<'_>) {
        if self.model.busy() {
            // 给最终核验或取消拖动留出时间。目标窗口卡死时也要能从托盘退出。
            let deadline = self.exit_deadline.get_or_insert_with(|| {
                let deadline = Instant::now() + Duration::from_secs(3);
                wake_at(app.waker(), deadline);
                deadline
            });
            if Instant::now() < *deadline {
                return;
            }
        }
        if self.selftest.is_none() {
            if let Err(message) = self.model.save() {
                self.exiting = false;
                self.exit_deadline = None;
                self.model.say(message, true);
                self.open(app);
                return;
            }
        }
        app.quit();
    }
}

fn wake_at(waker: cpui::Waker, deadline: Instant) {
    std::thread::spawn(move || {
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        waker.wake();
    });
}

impl App for WinCenter {
    fn update(&mut self, app: &mut AppControl<'_>) {
        if let Some(instance) = self.instance.take() {
            let waker = app.waker();
            self.worker.wake_with(waker.clone());
            let mut desktop =
                Desktop::new(instance, &self.icon, waker.clone(), self.model.autostart);
            desktop.configure_hotkeys(&self.model.config, false);
            self.desktop = Some(desktop);
            if let Some(deadline) = self.selftest {
                wake_at(waker, deadline);
            } else if self.drawn {
                // 刷新首帧中尚未就绪的热键状态和图标。
                waker.wake();
            }
        }
        if app.is_window_minimized(Window::MAIN) {
            self.model.visible = false;
        }
        self.receive_results();
        let Some(desktop) = &mut self.desktop else {
            return;
        };
        let events = desktop.events();
        self.model.active_hotkeys = Some(desktop.active_hotkeys());
        for event in events {
            self.desktop_event(event, app);
        }
        if self
            .selftest
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            let desktop = self.desktop.as_ref().unwrap();
            let tray = desktop.tray_ready();
            let hotkeys = desktop.active_hotkeys() > 0;
            let ok = self.drawn && self.model.scanned && !self.model.monitors.is_empty() && tray;
            self.checked.set(ok);
            println!(
                "SELFTEST_{} windows={} monitors={} tray={tray} hotkeys={hotkeys}",
                if ok { "OK" } else { "FAILED" },
                self.model.windows.len(),
                self.model.monitors.len()
            );
            self.exiting = true;
        }
        if self.exiting {
            self.finish(app);
        }
    }

    fn close_requested(&mut self, _: Window) -> bool {
        let Some(desktop) = self.desktop.as_mut() else {
            return true;
        };
        let _ = self.model.end_drag(true, &self.worker);
        self.exiting |= !self.model.config.minimize_to_tray || !desktop.tray_ready();
        if !self.exiting && self.selftest.is_none() {
            if let Err(message) = self.model.save() {
                self.model.say(message, true);
                return false;
            }
        }
        if self.dialogs.capturing() {
            desktop.configure_hotkeys(&self.model.config, false);
        }
        self.dialogs = Dialogs::default();
        self.view = View::default();
        self.model.hide();
        self.worker.stop_scanning();
        true
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        if !self.drawn {
            self.receive_results();
            self.drawn = true;
        }
        let was_exiting = self.exiting;
        // 最小化时 CPUI 不构建界面。使用绝对到期时间，恢复后补一次刷新。
        let now = Instant::now();
        if !self.model.visible || now >= self.next_scan {
            if !self.model.busy() && !self.model.dragging() {
                self.worker
                    .scan(self.model.config.hide_system_windows, !self.model.visible);
            }
            self.next_scan = now + SCAN_INTERVAL;
            self.model.visible = true;
        }
        ui.request_repaint_after(self.next_scan.saturating_duration_since(now));
        ui.set_appearance(appearance(&self.model.config));
        let was_capturing = self.dialogs.capturing();
        let enabled = self.model.config.hotkeys_enabled;
        let filter = self.model.config.hide_system_windows;
        let mut actions = Vec::new();
        self.view
            .show(ui, &mut self.model, &mut self.dialogs, &mut actions);
        self.dialogs.show(ui, &mut self.model, &mut actions);
        if !actions.is_empty() {
            ui.request_repaint();
        }
        for action in actions {
            self.dispatch(action);
        }
        self.model
            .request_icons(&self.view.visible_rows, &self.worker);
        if let Some(desktop) = &mut self.desktop {
            if enabled != self.model.config.hotkeys_enabled
                || was_capturing != self.dialogs.capturing()
            {
                self.model.hotkey_error = None;
                desktop.configure_hotkeys(&self.model.config, self.dialogs.capturing());
                self.model.active_hotkeys = Some(desktop.active_hotkeys());
            }
            if filter != self.model.config.hide_system_windows {
                self.model.refresh(&self.worker);
            }
        }
        if !was_exiting && self.exiting {
            ui.waker().wake();
        }
    }
}

fn run() -> Result<(), String> {
    let selftest = std::env::args().any(|arg| arg == "--selftest");
    let minimized = !selftest && std::env::args().any(|arg| arg == "--minimized");
    let Some(instance) = desktop::acquire(minimized || selftest)? else {
        return if selftest {
            Err("已有 WinCenter 实例，无法独立执行自检".into())
        } else {
            Ok(())
        };
    };
    let model = Model::new(Config::load(), minimized);
    let worker = Worker::new();
    model.refresh(&worker);
    let icon = Bitmap::from_png(include_bytes!("../ui/wincenter.png")).map_err(|e| e.to_string())?;
    let checked = Rc::new(Cell::new(false));
    let program = WinCenter {
        instance: Some(instance),
        desktop: None,
        worker,
        model,
        view: View::default(),
        dialogs: Dialogs::default(),
        icon,
        next_scan: Instant::now() + SCAN_INTERVAL,
        exiting: false,
        exit_deadline: None,
        selftest: selftest.then(|| Instant::now() + Duration::from_millis(2500)),
        checked: checked.clone(),
        drawn: false,
    };
    let options = program.options();
    if minimized {
        cpui::run_in_background(options, program)
    } else {
        cpui::run(options, program)
    }
    .map_err(|e| e.to_string())?;
    if selftest && !checked.get() {
        return Err("CPUI 主窗口或托盘自检失败".into());
    }
    Ok(())
}

fn main() {
    win32::enable_dpi_awareness();
    if let Err(error) = run() {
        eprintln!("启动失败：{error}");
        if !std::env::args().any(|arg| arg == "--selftest") {
            use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR};
            let text: Vec<u16> = error.encode_utf16().chain(Some(0)).collect();
            unsafe {
                MessageBoxW(
                    std::ptr::null_mut(),
                    text.as_ptr(),
                    windows_sys::core::w!("WinCenter · CPUI"),
                    MB_ICONERROR,
                );
            }
        }
        std::process::exit(1);
    }
}
