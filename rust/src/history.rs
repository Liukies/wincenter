use crate::win32::Snapshot;

#[derive(Clone)]
pub struct HistoryEntry {
    pub snapshot: Snapshot,
    pub operation: String,
    pub time: String,
}

#[derive(Default)]
pub struct History {
    undo: Vec<HistoryEntry>,
    redo: Vec<HistoryEntry>,
}

impl History {
    pub fn record(&mut self, before: Snapshot, operation: impl Into<String>) {
        self.undo.push(HistoryEntry {
            snapshot: before,
            operation: operation.into(),
            time: timestamp(),
        });
        if self.undo.len() > 30 {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub fn undo_count(&self) -> usize { self.undo.len() }
    pub fn redo_count(&self) -> usize { self.redo.len() }
    pub fn undo_last(&self) -> Option<&HistoryEntry> { self.undo.last() }
    pub fn redo_last(&self) -> Option<&HistoryEntry> { self.redo.last() }

    pub fn finish_undo(&mut self, current: Snapshot, operation: String) {
        if let Some(mut entry) = self.undo.pop() {
            entry.snapshot = current;
            entry.operation = operation;
            entry.time = timestamp();
            self.redo.push(entry);
        }
    }

    pub fn finish_redo(&mut self, current: Snapshot, operation: String) {
        if let Some(mut entry) = self.redo.pop() {
            entry.snapshot = current;
            entry.operation = operation;
            entry.time = timestamp();
            self.undo.push(entry);
        }
    }

    pub fn entries(&self) -> &[HistoryEntry] { &self.undo }

    pub fn discard_invalid(&mut self, valid: impl Fn(&Snapshot) -> bool) {
        self.undo.retain(|entry| valid(&entry.snapshot));
        self.redo.retain(|entry| valid(&entry.snapshot));
    }
}

pub fn timestamp() -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    #[link(name = "kernel32")]
    extern "system" { fn GetLocalTime(time: *mut SYSTEMTIME); }
    let mut time: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut time); }
    format!("{:02}:{:02}:{:02}", time.wHour, time.wMinute, time.wSecond)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(x: i32) -> Snapshot {
        Snapshot { visible_rect: crate::win32::Rect { x, y: 0, width: 800, height: 600 }, ..Default::default() }
    }

    #[test]
    fn 连续撤销保留逐步重做状态() {
        let mut history = History::default();
        history.record(snapshot(0), "第一步");
        history.record(snapshot(1), "第二步");
        history.record(snapshot(2), "第三步");
        for x in (1..=3).rev() {
            let entry = history.undo_last().unwrap();
            assert_eq!(entry.snapshot.visible_rect.x, x - 1);
            history.finish_undo(snapshot(x), entry.operation.clone());
            assert_eq!(history.redo_last().unwrap().snapshot.visible_rect.x, x);
        }
        assert_eq!(history.undo_count(), 0);
        assert_eq!(history.redo_last().unwrap().snapshot.visible_rect.x, 1);
        history.finish_redo(snapshot(0), "重做".into());
        assert_eq!(history.redo_last().unwrap().snapshot.visible_rect.x, 2);
        history.finish_redo(snapshot(1), "重做".into());
        assert_eq!(history.redo_last().unwrap().snapshot.visible_rect.x, 3);
    }
}
