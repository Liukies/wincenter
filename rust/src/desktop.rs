//! 单实例、托盘、全局热键及开机启动。
use std::sync::mpsc::{self, Receiver, TryRecvError};

use cpui::{Bitmap, Waker};
use cpui_desktop::{Acquired, SingleInstance, Tray, TrayEvent, TrayItem, TrayMenu};
use wincenter::{config::Config, win32};

const APP_ID: &str = "WinCenter.CPUI";
const MINIMIZED: &str = "--minimized";
pub const HOTKEYS: [(i32, &str, &str); 4] = [
    (1, "center", "居中窗口"),
    (2, "center_size", "居中并应用尺寸"),
    (3, "undo", "撤销上一步"),
    (4, "redo", "重做"),
];

pub type Instance = SingleInstance;

pub fn acquire(minimized: bool) -> Result<Option<Instance>, String> {
    // 重复启动时将参数转交给已有实例，由它决定是否显示主窗口。
    match SingleInstance::acquire_with(APP_ID, minimized.then_some(MINIMIZED)) {
        Ok(Acquired::Held(instance)) => Ok(Some(instance)),
        Ok(Acquired::Forwarded) => Ok(None),
        Err(error) => Err(format!("无法连接 WinCenter 实例：{error}")),
    }
}

pub fn autostart_enabled() -> bool {
    let registered = win32::registered_exe_path(&win32::read_autostart_command());
    std::env::current_exe().is_ok_and(|exe| registered.eq_ignore_ascii_case(&exe.to_string_lossy()))
}

pub enum Event {
    Show,
    Quit,
    ToggleAutostart,
    Hotkey(i32),
    HotkeyError(String),
    Error(String),
}

fn tray_menu(autostart: bool) -> TrayMenu {
    TrayMenu::new()
        .item(TrayItem::new("show", "显示主界面"))
        .item(TrayItem::new("autostart", "开机自动启动").checked(autostart))
        .separator()
        .item(TrayItem::new("quit", "退出"))
}

struct Hotkeys {
    // 按字段顺序析构，先停止服务、注销热键，再丢弃该组绑定的队列。
    _service: win32::HotkeyService,
    inbox: Receiver<win32::HotkeyEvent>,
    active: usize,
}

impl Hotkeys {
    fn start(bindings: Vec<win32::HotkeyBinding>, waker: Waker) -> Result<Self, String> {
        let active = bindings.len();
        let (sender, inbox) = mpsc::channel();
        let service =
            win32::HotkeyService::start_with_notify(bindings, sender, move || waker.wake())?;
        Ok(Self {
            _service: service,
            inbox,
            active,
        })
    }
}

pub struct Desktop {
    hotkeys: Option<Hotkeys>,
    tray: Option<Tray>,
    pending: Vec<Event>,
    waker: Waker,
    // 最后释放单实例通道，避免下一实例在旧热键注销前开始注册。
    instance: Instance,
}

impl Desktop {
    pub fn new(instance: Instance, icon: &Bitmap, waker: Waker, autostart: bool) -> Self {
        instance.wake_with(waker.clone());
        let mut pending = Vec::new();
        let tray = match Tray::new(APP_ID, icon) {
            Ok(tray) => {
                tray.wake_with(waker.clone());
                tray.set_tooltip("WinCenter · CPUI");
                tray.set_menu(&tray_menu(autostart));
                Some(tray)
            }
            Err(error) => {
                pending.push(Event::Show);
                pending.push(Event::Error(format!("系统托盘不可用：{error}")));
                None
            }
        };
        Self {
            hotkeys: None,
            tray,
            pending,
            waker,
            instance,
        }
    }

    pub fn events(&mut self) -> Vec<Event> {
        let mut events = std::mem::take(&mut self.pending);
        if self
            .instance
            .activations()
            .any(|launch| launch.args().iter().all(|arg| arg != MINIMIZED))
        {
            events.push(Event::Show);
        }
        if let Some(tray) = &self.tray {
            for event in tray.events() {
                match event {
                    TrayEvent::Clicked => events.push(Event::Show),
                    TrayEvent::Menu(id) if id == "show" => events.push(Event::Show),
                    TrayEvent::Menu(id) if id == "autostart" => events.push(Event::ToggleAutostart),
                    TrayEvent::Menu(id) if id == "quit" => events.push(Event::Quit),
                    _ => {}
                }
            }
        }
        if let Some(hotkeys) = &mut self.hotkeys {
            loop {
                match hotkeys.inbox.try_recv() {
                    Ok(win32::HotkeyEvent::Triggered(id)) => events.push(Event::Hotkey(id)),
                    Ok(win32::HotkeyEvent::Conflict(id)) => {
                        hotkeys.active = hotkeys.active.saturating_sub(1);
                        if let Some((_, _, label)) = HOTKEYS.iter().find(|item| item.0 == id) {
                            events.push(Event::HotkeyError(format!(
                                "「{label}」热键已被占用，请在设置中修改"
                            )));
                        }
                        if hotkeys.active == 0 {
                            // 全部冲突时释放服务，保留具体的占用提示。
                            self.hotkeys = None;
                            break;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.hotkeys = None;
                        events.push(Event::HotkeyError("全局热键服务已停止".into()));
                        break;
                    }
                }
            }
        }
        events
    }

    pub fn configure_hotkeys(&mut self, config: &Config, suspended: bool) {
        self.hotkeys = None;
        if suspended || !config.hotkeys_enabled {
            return;
        }
        let mut bindings = Vec::new();
        for (id, key, label) in HOTKEYS {
            let Some(text) = config.hotkeys.get(key) else {
                continue;
            };
            if text.trim().is_empty() {
                continue;
            }
            match win32::HotkeyBinding::parse(id, text) {
                Some(binding) => bindings.push(binding),
                None => self.pending.push(Event::HotkeyError(format!(
                    "「{label}」热键格式无效：{text}"
                ))),
            }
        }
        if !bindings.is_empty() {
            match Hotkeys::start(bindings, self.waker.clone()) {
                Ok(hotkeys) => self.hotkeys = Some(hotkeys),
                Err(error) => self.pending.push(Event::HotkeyError(error)),
            }
        }
        if !self.pending.is_empty() {
            self.waker.wake();
        }
    }

    pub fn set_autostart(&mut self, enabled: bool) -> Result<(), String> {
        if !enabled && !autostart_enabled() {
            return Ok(());
        }
        let success = win32::set_autostart(enabled);
        let actual = autostart_enabled();
        if let Some(tray) = &self.tray {
            tray.set_menu(&tray_menu(actual));
        }
        if !success || actual != enabled {
            return Err("设置开机自动启动失败".into());
        }
        Ok(())
    }

    pub fn tray_ready(&self) -> bool {
        self.tray.is_some()
    }

    pub fn active_hotkeys(&self) -> usize {
        self.hotkeys.as_ref().map_or(0, |keys| keys.active)
    }
}
