//! 枚举、图标和窗口操作分别运行，结果到达后主动唤醒界面。
use cpui::{Bitmap, Waker};
use std::cell::OnceCell;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread;
use std::time::{Duration, Instant};
use wincenter::icons;
use wincenter::win32::{self, MonitorInfo, Operation, Size, Snapshot, WindowInfo};

#[derive(Clone, PartialEq)]
pub struct Listing {
    pub windows: Arc<[WindowInfo]>,
    pub monitors: Vec<MonitorInfo>,
    pub foreground: isize,
}

pub enum Event {
    Windows(Listing),
    Icon(isize, String, Option<Bitmap>),
    PreviewFailed(String),
    Applied(Result<WindowInfo, String>),
}

pub enum Request {
    Adjust {
        before: Snapshot,
        operation: Operation,
        size: Option<Size>,
        monitor: String,
        shrink: bool,
        ratio: Option<f64>,
    },
    Preview {
        before: Arc<Snapshot>,
        size: Size,
        monitor: String,
        shrink: bool,
        ratio: Option<f64>,
    },
    Restore(Snapshot),
}

impl Request {
    fn execute(self) -> Option<Event> {
        match self {
            Request::Adjust {
                before,
                operation,
                size,
                monitor,
                shrink,
                ratio,
            } => Some(Event::Applied(if win32::same_window(&before) {
                win32::apply(before.hwnd, operation, size, &monitor, shrink, ratio)
            } else {
                Err("目标窗口已关闭或身份已变化".into())
            })),
            Request::Preview {
                before,
                size,
                monitor,
                shrink,
                ratio,
            } => win32::preview_center_resize(&before, size, &monitor, shrink, ratio)
                .err()
                .map(Event::PreviewFailed),
            Request::Restore(snapshot) => Some(Event::Applied(win32::restore(&snapshot))),
        }
    }
}

#[derive(Clone)]
struct Output {
    tx: Sender<Event>,
    waker: Arc<OnceLock<Waker>>,
}

impl Output {
    fn channel(waker: Arc<OnceLock<Waker>>) -> (Self, Receiver<Event>) {
        let (tx, events) = mpsc::channel();
        (Self { tx, waker }, events)
    }

    fn send(&self, event: Event) {
        if self.tx.send(event).is_ok() {
            self.wake();
        }
    }

    fn wake(&self) {
        if let Some(waker) = self.waker.get() {
            waker.wake();
        }
    }
}

pub struct Worker {
    output: Output,
    completed: Receiver<Event>,
    operations: OnceCell<Operations>,
    windows: OnceCell<WindowTasks>,
}

impl Worker {
    pub fn new() -> Self {
        let (output, completed) = Output::channel(Arc::default());
        Self {
            output,
            completed,
            operations: OnceCell::new(),
            windows: OnceCell::new(),
        }
    }

    // 首次扫描与窗口创建并行。绑定前到达的结果由首帧或首次 update 消费。
    pub fn wake_with(&self, waker: Waker) {
        let _ = self.output.waker.set(waker);
    }

    pub fn events(&self) -> impl Iterator<Item = Event> + '_ {
        self.completed.try_iter().chain(
            self.windows
                .get()
                .into_iter()
                .flat_map(|tasks| tasks.events.try_iter()),
        )
    }

    pub fn scan(&self, hide_system: bool, force: bool) {
        let tasks = self
            .windows
            .get_or_init(|| WindowTasks::new(self.output.waker.clone()));
        let _ = tasks.scan.send(Scan { hide_system, force });
    }

    pub fn stop_scanning(&mut self) {
        // 关闭两个通道并丢弃迟到的结果。仍在执行的窗口操作使用独立队列。
        self.windows.take();
    }

    pub fn fetch_icon(&self, window: &WindowInfo) -> bool {
        self.windows
            .get()
            .is_some_and(|tasks| tasks.fetch_icon(window))
    }

    pub fn submit(&self, request: Request) -> Result<(), String> {
        self.operations
            .get_or_init(|| Operations::new(self.output.clone()))
            .submit(request)
    }
}

// 串行写入，只缓存下一个位置。松手和取消会覆盖尚未执行的预览。
struct Operations {
    pending: Arc<Mutex<Option<Request>>>,
    notify: Sender<()>,
}

impl Operations {
    fn new(output: Output) -> Self {
        let pending = Arc::new(Mutex::new(None::<Request>));
        let queue = Arc::clone(&pending);
        let (notify, jobs) = mpsc::channel();
        thread::spawn(move || {
            for () in jobs {
                // 执行 Win32 调用之前释放锁，慢窗口也不会阻塞界面输入。
                let request = queue.lock().unwrap().take();
                if let Some(event) = request.and_then(Request::execute) {
                    output.send(event);
                }
            }
        });
        Self { pending, notify }
    }

    fn submit(&self, request: Request) -> Result<(), String> {
        let mut pending = self.pending.lock().unwrap();
        match pending.as_ref() {
            Some(Request::Preview { .. }) => {}
            Some(_) => return Err("正在调整窗口，请稍后重试".into()),
            None => self.notify.send(()).map_err(|_| "窗口操作线程已停止")?,
        }
        *pending = Some(request);
        Ok(())
    }
}

struct Scan {
    hide_system: bool,
    force: bool,
}

struct WindowTasks {
    events: Receiver<Event>,
    scan: Sender<Scan>,
    icons: OnceCell<SyncSender<(isize, String)>>,
    output: Arc<Output>,
}

impl WindowTasks {
    fn new(waker: Arc<OnceLock<Waker>>) -> Self {
        let (output, events) = Output::channel(waker);
        let (scan, scans) = mpsc::channel();
        let output = Arc::new(output);
        let listing = Arc::downgrade(&output);
        thread::spawn(move || scan_windows(scans, listing));
        Self {
            events,
            scan,
            icons: OnceCell::new(),
            output,
        }
    }

    fn fetch_icon(&self, window: &WindowInfo) -> bool {
        let icons = self.icons.get_or_init(|| {
            // 快速滚动时不排队读取整张列表。队列满时下批图标回传后再请求可见行。
            let (icons, jobs) = mpsc::sync_channel::<(isize, String)>(16);
            let images = Arc::downgrade(&self.output);
            thread::spawn(move || {
                while let Ok(mut job) = jobs.recv() {
                    let start = Instant::now();
                    // 只合并已经排队的图标，慢窗口不会阻塞首批图标显示。
                    loop {
                        let Some(output) = images.upgrade() else {
                            return;
                        };
                        let (hwnd, path) = job;
                        let bitmap = load_icon(hwnd, &path);
                        if output.tx.send(Event::Icon(hwnd, path, bitmap)).is_err() {
                            return;
                        }
                        if start.elapsed() >= Duration::from_millis(8) {
                            break;
                        }
                        let Ok(next) = jobs.try_recv() else { break };
                        job = next;
                    }
                    if let Some(output) = images.upgrade() {
                        output.wake();
                    }
                }
            });
            icons
        });
        icons
            .try_send((window.hwnd, window.process_path.clone()))
            .is_ok()
    }
}

fn scan_windows(scans: Receiver<Scan>, output: Weak<Output>) {
    let mut previous = None;
    while let Ok(mut scan) = scans.recv() {
        for next in scans.try_iter() {
            scan.hide_system = next.hide_system;
            scan.force |= next.force;
        }
        if output.strong_count() == 0 {
            break;
        }
        let (windows, monitors) = win32::enum_windows_with_monitors(scan.hide_system);
        let listing = Listing {
            windows: windows.into(),
            monitors,
            foreground: win32::foreground_window(),
        };
        if scan.force || previous.as_ref() != Some(&listing) {
            let Some(output) = output.upgrade() else {
                break;
            };
            previous = Some(listing.clone());
            output.send(Event::Windows(listing));
        }
    }
}

fn load_icon(hwnd: isize, path: &str) -> Option<Bitmap> {
    let mut rgba = icons::load(hwnd, path)?;
    // CPUI 接收直通 RGBA，Win32 图标的颜色通道已乘过透明度。
    for pixel in rgba.chunks_exact_mut(4) {
        let alpha = u16::from(pixel[3]);
        if alpha > 0 && alpha < 255 {
            for channel in &mut pixel[..3] {
                *channel = ((u16::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    Bitmap::from_rgba(icons::SIZE as u32, icons::SIZE as u32, rgba)
}
