//! OU File Manager - a lightweight Rust file manager for OU Linux.
//!
//! Thunar-inspired feature set: tabs, three view modes (icons / details /
//! compact), multi-selection, places + bookmarks + mounted devices sidebar,
//! breadcrumb or editable location bar, search, sorting, zoom, copy/cut/paste,
//! rename, new folder, duplicate, trash and permanent delete, properties
//! dialog and a full keyboard shortcut set.  The whole UI is themed with the
//! OU palette (see the `ou-theme` crate).

mod fsops;
mod icons;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use eframe::egui;
use egui::{
    Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2,
};
use fsops::{human_size, Entry, FileInfo};
use icons::{entry_icon_name, place_icon_name, IconTheme};
use ou_theme::Palette;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 700.0])
            .with_min_inner_size([640.0, 400.0])
            .with_title("OU File Manager"),
        ..Default::default()
    };
    eframe::run_native(
        "OU File Manager",
        options,
        Box::new(|cc| Ok(Box::new(FileManager::new(cc)))),
    )
}

fn format_time(time: SystemTime) -> String {
    let Ok(dur) = time.duration_since(UNIX_EPOCH) else {
        return "-".to_string();
    };
    let secs = dur.as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, m) = (rem / 3600, (rem % 3600) / 60);
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}")
}

fn mode_string(mode: u32) -> String {
    let mut s = String::new();
    let bits = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ];
    for (i, (bit, ch)) in bits.iter().enumerate() {
        if i == 3 || i == 6 {
            s.push('-');
        }
        s.push(if mode & bit != 0 { *ch } else { '-' });
    }
    s
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn bookmarks_file() -> PathBuf {
    home_dir().join(".config/ou-file-manager/bookmarks.txt")
}

fn load_bookmarks() -> Vec<PathBuf> {
    std::fs::read_to_string(bookmarks_file())
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default()
}

fn save_bookmarks(bookmarks: &[PathBuf]) {
    let path = bookmarks_file();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let text: String = bookmarks
        .iter()
        .map(|p| format!("{}\n", p.display()))
        .collect();
    let _ = std::fs::write(path, text);
}

/// One entry of the Thunar-style "Devices" section.
enum WatchMsg {
    Stale,
    Fresh {
        cwd: PathBuf,
        entries: Vec<Entry>,
        stamp: Option<SystemTime>,
    },
}

#[derive(Clone)]
struct Device {
    path: String,
    label: String,
    fstype: String,
    mountpoint: Option<PathBuf>,
    size: String,
}

fn parse_lsblk_line(line: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len() && bytes[i] != b'=' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key = &line[key_start..i];
        i += 1;
        if i < bytes.len() && bytes[i] == b'"' {
            i += 1;
            let val_start = i;
            while i < bytes.len() && !(bytes[i] == b'"' && bytes[i - 1] != b'\\') {
                i += 1;
            }
            let value = line[val_start..i].replace("\\\"", "\"");
            map.insert(key.to_string(), value);
            i += 1;
        }
    }
    map
}

/// All block devices and partitions, mounted or not.
fn list_devices() -> Vec<Device> {
    let Ok(out) = Command::new("lsblk")
        .args(["-P", "-o", "PATH,LABEL,FSTYPE,MOUNTPOINT,SIZE,TYPE,RM,RO"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut devices = Vec::new();
    for line in text.lines() {
        let map = parse_lsblk_line(line);
        let get = |k: &str| map.get(k).cloned().unwrap_or_default();
        let path = get("PATH");
        let fstype = get("FSTYPE");
        let kind = get("TYPE");
        if path.is_empty()
            || fstype.is_empty()
            || fstype == "swap"
            || !matches!(kind.as_str(), "part" | "disk" | "rom")
        {
            continue;
        }
        let mp = get("MOUNTPOINT");
        let mountpoint = if mp.is_empty() || mp == "[SWAP]" {
            None
        } else {
            Some(PathBuf::from(mp))
        };
        if mountpoint.as_deref() == Some(std::path::Path::new("/")) {
            continue;
        }
        let label = {
            let l = get("LABEL");
            if l.is_empty() {
                path.rsplit('/').next().unwrap_or(&path).to_string()
            } else {
                l
            }
        };
        devices.push(Device {
            path,
            label,
            fstype,
            mountpoint,
            size: get("SIZE"),
        });
    }
    devices.sort_by(|a, b| {
        a.mountpoint
            .is_none()
            .cmp(&b.mountpoint.is_none())
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
    });
    devices
}

/// Where a device is mounted, according to /proc/mounts.
fn mountpoint_of(device: &str) -> Option<PathBuf> {
    let text = std::fs::read_to_string("/proc/mounts").ok()?;
    for line in text.lines() {
        let mut it = line.split_whitespace();
        if it.next() == Some(device) {
            if let Some(mp) = it.next() {
                return Some(PathBuf::from(mp.replace("\\040", " ")));
            }
        }
    }
    None
}

#[derive(Clone, Copy)]
enum SideIcon {
    Home,
    Folder,
    Drive,
    Trash,
    Clock,
    Star,
}

fn place_icon(label: &str) -> SideIcon {
    match label {
        "Home" => SideIcon::Home,
        "Root" => SideIcon::Drive,
        "Temp" => SideIcon::Clock,
        _ => SideIcon::Folder,
    }
}

fn draw_side_icon(painter: &egui::Painter, r: Rect, icon: SideIcon, color: Color32) {
    let stroke = Stroke::new(1.5_f32, color);
    match icon {
        SideIcon::Home => {
            let roof_y = r.top() + r.height() * 0.42;
            painter.line_segment(
                [Pos2::new(r.left(), roof_y), Pos2::new(r.center().x, r.top())],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(r.center().x, r.top()), Pos2::new(r.right(), roof_y)],
                stroke,
            );
            painter.rect_stroke(
                Rect::from_min_max(
                    Pos2::new(r.left() + r.width() * 0.18, roof_y),
                    Pos2::new(r.right() - r.width() * 0.18, r.bottom()),
                ),
                CornerRadius::same(1),
                stroke,
                StrokeKind::Inside,
            );
        }
        SideIcon::Folder => {
            let body = Rect::from_min_max(
                Pos2::new(r.left(), r.top() + r.height() * 0.25),
                r.right_bottom(),
            );
            let tab = Rect::from_min_size(r.min, Vec2::new(r.width() * 0.5, r.height() * 0.3));
            painter.rect_filled(tab, CornerRadius::same(1), color.gamma_multiply(0.72));
            painter.rect_filled(body, CornerRadius::same(1), color);
        }
        SideIcon::Drive => {
            let body = Rect::from_center_size(r.center(), Vec2::new(r.width(), r.height() * 0.6));
            painter.rect_stroke(body, CornerRadius::same(2), stroke, StrokeKind::Inside);
            painter.circle_filled(
                Pos2::new(body.right() - body.width() * 0.15, body.center().y),
                1.5,
                color,
            );
        }
        SideIcon::Trash => {
            let body = Rect::from_min_max(
                Pos2::new(r.left() + r.width() * 0.22, r.top() + r.height() * 0.32),
                Pos2::new(r.right() - r.width() * 0.22, r.bottom()),
            );
            painter.rect_stroke(body, CornerRadius::same(1), stroke, StrokeKind::Inside);
            painter.line_segment(
                [
                    Pos2::new(r.left() + r.width() * 0.1, r.top() + r.height() * 0.26),
                    Pos2::new(r.right() - r.width() * 0.1, r.top() + r.height() * 0.26),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(r.center().x - r.width() * 0.14, r.top() + r.height() * 0.1),
                    Pos2::new(r.center().x + r.width() * 0.14, r.top() + r.height() * 0.1),
                ],
                stroke,
            );
        }
        SideIcon::Clock => {
            painter.circle_stroke(r.center(), r.width() * 0.42, stroke);
            painter.line_segment(
                [
                    r.center(),
                    Pos2::new(r.center().x, r.center().y - r.height() * 0.24),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    r.center(),
                    Pos2::new(r.center().x + r.width() * 0.18, r.center().y),
                ],
                stroke,
            );
        }
        SideIcon::Star => {
            let mut pts = Vec::new();
            for i in 0..10 {
                let radius = if i % 2 == 0 {
                    r.width() * 0.45
                } else {
                    r.width() * 0.2
                };
                let angle =
                    -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
                pts.push(Pos2::new(
                    r.center().x + radius * angle.cos(),
                    r.center().y + radius * angle.sin(),
                ));
            }
            painter.add(egui::Shape::closed_line(pts, stroke));
        }
    }
}

fn side_icon(
    ui: &mut egui::Ui,
    icon: SideIcon,
    color: Color32,
    texture: Option<egui::TextureHandle>,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(26.0, 26.0), Sense::hover());
    let r = Rect::from_center_size(rect.center(), Vec2::splat(22.0));
    if let Some(tex) = texture {
        ui.painter().image(
            tex.id(),
            r,
            Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        draw_side_icon(ui.painter(), r, icon, color);
    }
}

fn truncate(name: &str, max: usize) -> String {
    let count = name.chars().count();
    if count <= max {
        name.to_string()
    } else {
        let mut s: String = name.chars().take(max.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ViewMode {
    Icons,
    Details,
    Compact,
}

#[derive(Clone, Copy, PartialEq)]
enum SortKey {
    Name,
    Size,
    Modified,
    Type,
}

struct Tab {
    cwd: PathBuf,
    entries: Vec<Entry>,
    selected: BTreeSet<PathBuf>,
    anchor: Option<PathBuf>,
    history: Vec<PathBuf>,
    hist_idx: usize,
    search: String,
    recursive_search: bool,
    search_results: Vec<Entry>,
    search_key: String,
    dir_stamp: Option<SystemTime>,
    path_text: String,
    editing_path: bool,
    focus_search: bool,
    focus_path: bool,
    search_id: Option<egui::Id>,
    path_id: Option<egui::Id>,
}

impl Tab {
    fn new(path: PathBuf) -> Self {
        let mut tab = Self {
            cwd: path.clone(),
            entries: Vec::new(),
            selected: BTreeSet::new(),
            anchor: None,
            history: vec![path],
            hist_idx: 0,
            search: String::new(),
            recursive_search: false,
            search_results: Vec::new(),
            search_key: String::new(),
            dir_stamp: None,
            path_text: String::new(),
            editing_path: false,
            focus_search: false,
            focus_path: false,
            search_id: None,
            path_id: None,
        };
        tab.load(false, SortKey::Name, true);
        tab
    }

    fn load(&mut self, show_hidden: bool, sort: SortKey, asc: bool) {
        self.entries = fsops::read_dir(&self.cwd, show_hidden).unwrap_or_default();
        self.sort_entries(sort, asc);
        self.search_results.clear();
        self.search_key.clear();
        self.dir_stamp = std::fs::metadata(&self.cwd)
            .ok()
            .and_then(|m| m.modified().ok());
        self.path_text = self.cwd.display().to_string();
        self.selected.retain(|p| self.entries.iter().any(|e| &e.path == p));
    }

    fn sort_entries(&mut self, key: SortKey, asc: bool) {
        self.entries.sort_by(|a, b| {
            let ord = match key {
                SortKey::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortKey::Size => a.size.cmp(&b.size),
                SortKey::Modified => a.modified.cmp(&b.modified),
                SortKey::Type => {
                    let ea = a.path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                    let eb = b.path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                    ea.cmp(&eb)
                }
            };
            let ord = if asc { ord } else { ord.reverse() };
            b.is_dir.cmp(&a.is_dir).then(ord)
        });
    }

    fn visible(&self) -> Vec<Entry> {
        if !self.search.is_empty() && self.recursive_search {
            return self.search_results.clone();
        }
        let query = self.search.to_lowercase();
        self.entries
            .iter()
            .filter(|e| query.is_empty() || e.name.to_lowercase().contains(&query))
            .cloned()
            .collect()
    }

    /// Recompute the recursive search results when the query or the
    /// directory changed (bounded walk, see fsops::search_recursive).
    fn ensure_search(&mut self, show_hidden: bool) {
        if self.search.is_empty() || !self.recursive_search {
            self.search_results.clear();
            self.search_key.clear();
            return;
        }
        let key = format!("{}|{}", self.search, show_hidden);
        if key == self.search_key {
            return;
        }
        self.search_results =
            fsops::search_recursive(&self.cwd, &self.search, show_hidden, 2000);
        self.search_key = key;
    }

    fn navigate(&mut self, path: PathBuf, show_hidden: bool, sort: SortKey, asc: bool) {
        if !path.is_dir() {
            return;
        }
        if path == self.cwd {
            return;
        }
        self.history.truncate(self.hist_idx + 1);
        self.history.push(path.clone());
        self.hist_idx = self.history.len() - 1;
        self.cwd = path;
        self.selected.clear();
        self.anchor = None;
        self.search.clear();
        self.load(show_hidden, sort, asc);
    }

    fn back(&mut self, show_hidden: bool, sort: SortKey, asc: bool) {
        if self.hist_idx > 0 {
            self.hist_idx -= 1;
            self.cwd = self.history[self.hist_idx].clone();
            self.selected.clear();
            self.load(show_hidden, sort, asc);
        }
    }

    fn forward(&mut self, show_hidden: bool, sort: SortKey, asc: bool) {
        if self.hist_idx + 1 < self.history.len() {
            self.hist_idx += 1;
            self.cwd = self.history[self.hist_idx].clone();
            self.selected.clear();
            self.load(show_hidden, sort, asc);
        }
    }

    fn up(&mut self, show_hidden: bool, sort: SortKey, asc: bool) {
        if let Some(parent) = self.cwd.parent() {
            let parent = parent.to_path_buf();
            self.navigate(parent, show_hidden, sort, asc);
        }
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        self.selected.iter().cloned().collect()
    }

    fn primary(&self) -> Option<PathBuf> {
        self.anchor
            .clone()
            .or_else(|| self.selected.iter().next().cloned())
    }

    fn click_row(&mut self, index: usize, modifiers: egui::Modifiers) {
        let entries = self.visible();
        let Some(entry) = entries.get(index) else {
            return;
        };
        let path = entry.path.clone();
        let shift = modifiers.shift;
        let multi = modifiers.ctrl || modifiers.command;
        if shift {
            if let Some(anchor) = &self.anchor {
                if let Some(ai) = entries.iter().position(|e| &e.path == anchor) {
                    let (a, b) = if ai <= index { (ai, index) } else { (index, ai) };
                    self.selected = entries[a..=b].iter().map(|e| e.path.clone()).collect();
                    return;
                }
            }
            self.selected = [path.clone()].into();
            self.anchor = Some(path);
        } else if multi {
            if !self.selected.remove(&path) {
                self.selected.insert(path.clone());
            }
            self.anchor = Some(path);
        } else {
            self.selected = [path.clone()].into();
            self.anchor = Some(path);
        }
    }

    fn select_all(&mut self) {
        self.selected = self.visible().iter().map(|e| e.path.clone()).collect();
    }

    fn invert_selection(&mut self) {
        for entry in self.visible() {
            if !self.selected.remove(&entry.path) {
                self.selected.insert(entry.path);
            }
        }
    }
}

struct Clipboard {
    paths: Vec<PathBuf>,
    cut: bool,
}

struct CopyJob {
    label: &'static str,
    progress: fsops::CopyProgress,
    rx: std::sync::mpsc::Receiver<Result<(), String>>,
    clipboard: Option<Clipboard>,
    cut: bool,
    last_sample: Instant,
    last_bytes: u64,
    rate: f64, // bytes per second, smoothed
}

fn format_duration(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

enum Dialog {
    Rename { target: PathBuf, name: String },
    NewFolder { name: String },
    Delete { targets: Vec<PathBuf> },
    Properties { path: PathBuf, info: Option<Box<FileInfo>> },
}

enum PendingDialog {
    Rename(PathBuf, String),
    NewFolder(String),
    Delete(Vec<PathBuf>),
}

enum Action {
    Open(PathBuf),
    Navigate(PathBuf),
    Back,
    Forward,
    Up,
    Mount(String),
    Unmount(String),
    Rename(PathBuf),
    Trash(Vec<PathBuf>),
    DeleteForever(Vec<PathBuf>),
    Copy(Vec<PathBuf>, bool),
    Paste,
    NewFolder,
    Duplicate(Vec<PathBuf>),
    Refresh,
    NewTab,
    CloseTab(usize),
    SelectAll,
    InvertSelection,
    Properties(PathBuf),
    BookmarkCurrent,
    RemoveBookmark(PathBuf),
    SetView(ViewMode),
    ToggleHidden,
    SortBy(SortKey),
}

struct FileManager {
    palette: Palette,
    theme_watch: ou_theme::ThemeWatcher,
    tabs: Vec<Tab>,
    active: usize,
    show_hidden: bool,
    view: ViewMode,
    zoom: f32,
    sort: SortKey,
    sort_asc: bool,
    clipboard: Option<Clipboard>,
    dialog: Option<Dialog>,
    error: Option<String>,
    bookmarks: Vec<PathBuf>,
    icons: IconTheme,
    last_watch: Instant,
    watch_busy: bool,
    watch_tx: std::sync::mpsc::Sender<WatchMsg>,
    watch_rx: std::sync::mpsc::Receiver<WatchMsg>,
    devices_rx: Option<std::sync::mpsc::Receiver<Vec<Device>>>,
    devices_started: Option<Instant>,
    props_rx: Option<std::sync::mpsc::Receiver<FileInfo>>,
    job: Option<CopyJob>,
    pending_clipboard: Option<String>,
    devices: Vec<Device>,
    devices_at: Option<Instant>,
    pending_mount: Option<(String, Instant)>,
}

impl FileManager {
    fn new(cc: &eframe::CreationContext) -> Self {
        let palette = Palette::detect();
        palette.apply(&cc.egui_ctx);
        let (watch_tx, watch_rx) = std::sync::mpsc::channel();
        let mut style = (*cc.egui_ctx.style()).clone();
        style.spacing.item_spacing = Vec2::new(6.0, 5.0);
        style.spacing.button_padding = Vec2::new(6.0, 3.0);
        cc.egui_ctx.set_style(style);
        Self {
            palette,
            theme_watch: ou_theme::ThemeWatcher::new(),
            tabs: vec![Tab::new(home_dir())],
            active: 0,
            show_hidden: false,
            view: ViewMode::Details,
            zoom: 1.0,
            sort: SortKey::Name,
            sort_asc: true,
            clipboard: None,
            dialog: None,
            error: None,
            bookmarks: load_bookmarks(),
            icons: IconTheme::detect(),
            last_watch: Instant::now(),
            watch_busy: false,
            watch_tx,
            watch_rx,
            devices_rx: None,
            devices_started: None,
            props_rx: None,
            job: None,
            pending_clipboard: None,
            devices: Vec::new(),
            devices_at: None,
            pending_mount: None,
        }
    }

    fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    /// Reload when the directory changed on disk (files copied in by
    /// another app, the USB being written, …).
    /// Reload when the directory changed on disk. The stat and the read run
    /// on a worker thread: a stalled USB must never freeze the UI.
    fn watch_dir(&mut self) {
        if self.watch_busy || self.last_watch.elapsed().as_millis() < 900 {
            return;
        }
        self.last_watch = Instant::now();
        self.watch_busy = true;
        let cwd = self.tab().cwd.clone();
        let known = self.tab().dir_stamp;
        let hidden = self.show_hidden;
        let tx = self.watch_tx.clone();
        std::thread::spawn(move || {
            let stamp = std::fs::metadata(&cwd).ok().and_then(|m| m.modified().ok());
            if stamp == known {
                let _ = tx.send(WatchMsg::Stale);
                return;
            }
            let entries = fsops::read_dir(&cwd, hidden).unwrap_or_default();
            let _ = tx.send(WatchMsg::Fresh { cwd, entries, stamp });
        });
    }

    fn poll_watch(&mut self) {
        while let Ok(msg) = self.watch_rx.try_recv() {
            self.watch_busy = false;
            if let WatchMsg::Fresh { cwd, entries, stamp } = msg {
                if cwd != self.tab().cwd {
                    continue;
                }
                let (sort, asc) = (self.sort, self.sort_asc);
                let tab = self.tab_mut();
                tab.entries = entries;
                tab.sort_entries(sort, asc);
                tab.dir_stamp = stamp;
                tab.selected.retain(|p| tab.entries.iter().any(|e| &e.path == p));
                tab.search_results.clear();
                tab.search_key.clear();
            }
        }
        // a worker stuck on a dead mount must not disable refreshing forever
        if self.watch_busy && self.last_watch.elapsed().as_secs() > 15 {
            self.watch_busy = false;
        }
    }

    fn reload(&mut self) {
        let (sort, asc, hidden) = (self.sort, self.sort_asc, self.show_hidden);
        self.tab_mut().load(hidden, sort, asc);
    }

    fn apply(&mut self, action: Action) {
        match action {
            Action::Open(p) => {
                if p.is_dir() {
                    let (hidden, sort, asc) = (self.show_hidden, self.sort, self.sort_asc);
                    self.tab_mut().navigate(p, hidden, sort, asc);
                } else if let Err(e) = fsops::open_with_system(&p) {
                    self.error = Some(format!("cannot open {}: {e}", p.display()));
                }
            }
            Action::Navigate(p) => {
                let (hidden, sort, asc) = (self.show_hidden, self.sort, self.sort_asc);
                self.tab_mut().navigate(p, hidden, sort, asc);
            }
            Action::Back => {
                let (hidden, sort, asc) = (self.show_hidden, self.sort, self.sort_asc);
                self.tab_mut().back(hidden, sort, asc);
            }
            Action::Forward => {
                let (hidden, sort, asc) = (self.show_hidden, self.sort, self.sort_asc);
                self.tab_mut().forward(hidden, sort, asc);
            }
            Action::Up => {
                let (hidden, sort, asc) = (self.show_hidden, self.sort, self.sort_asc);
                self.tab_mut().up(hidden, sort, asc);
            }
            Action::Mount(dev) => {
                match Command::new("udisksctl")
                    .args(["mount", "-b", &dev])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    Ok(_) => self.pending_mount = Some((dev, Instant::now())),
                    Err(e) => self.error = Some(format!("cannot mount {dev}: {e}")),
                }
                self.devices_at = None;
            }
            Action::Unmount(dev) => {
                let _ = Command::new("udisksctl")
                    .args(["unmount", "-b", &dev])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
                self.devices_at = None;
            }
            Action::Rename(p) => {
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                self.dialog = Some(Dialog::Rename { target: p, name });
            }
            Action::Trash(targets) => {
                if !targets.is_empty() {
                    self.dialog = Some(Dialog::Delete { targets });
                }
            }
            Action::DeleteForever(targets) => {
                let mut err = None;
                for t in &targets {
                    if let Err(e) = fsops::remove_any(t) {
                        err = Some(format!("{}: {e}", t.display()));
                    }
                }
                self.error = err;
                self.reload();
            }
            Action::Copy(paths, cut) => {
                if !paths.is_empty() {
                    // also put the paths in the X clipboard: egui only emits a
                    // Paste event when the system clipboard is not empty
                    self.pending_clipboard = Some(
                        paths
                            .iter()
                            .map(|p| p.display().to_string())
                            .collect::<Vec<_>>()
                            .join("\n"),
                    );
                    self.clipboard = Some(Clipboard { paths, cut });
                }
            }
            Action::Paste => {
                if self.job.is_some() {
                    self.error = Some("a file operation is already running".to_string());
                    return;
                }
                if let Some(cb) = self.clipboard.take() {
                    let target = self.tab().cwd.clone();
                    let paths = cb.paths.clone();
                    let cut = cb.cut;
                    let progress = fsops::CopyProgress::default();
                    let worker = progress.clone();
                    let (tx, rx) = std::sync::mpsc::channel();
                    std::thread::spawn(move || {
                        fsops::measure_paths(&paths, &worker);
                        let result = fsops::paste_with_progress(&paths, &target, cut, &worker)
                            .map(|_| ())
                            .map_err(|e| e.to_string());
                        let _ = tx.send(result);
                    });
                    self.job = Some(CopyJob {
                        label: if cut { "Moving" } else { "Copying" },
                        progress,
                        rx,
                        clipboard: Some(cb),
                        cut,
                        last_sample: Instant::now(),
                        last_bytes: 0,
                        rate: 0.0,
                    });
                }
            }
            Action::NewFolder => {
                self.dialog = Some(Dialog::NewFolder {
                    name: "New Folder".to_string(),
                })
            }
            Action::Duplicate(paths) => {
                let cwd = self.tab().cwd.clone();
                for p in &paths {
                    if let Some(name) = p.file_name() {
                        let dst = fsops::unique_dest(&cwd, &name.to_string_lossy());
                        if let Err(e) = fsops::copy_recursive(p, &dst) {
                            self.error = Some(format!("duplicate failed: {e}"));
                            break;
                        }
                    }
                }
                self.reload();
            }
            Action::Refresh => self.reload(),
            Action::NewTab => {
                let cwd = self.tab().cwd.clone();
                self.tabs.push(Tab::new(cwd));
                self.active = self.tabs.len() - 1;
            }
            Action::CloseTab(index) => {
                if self.tabs.len() > 1 && index < self.tabs.len() {
                    self.tabs.remove(index);
                    self.active = self.active.min(self.tabs.len() - 1);
                }
            }
            Action::SelectAll => self.tab_mut().select_all(),
            Action::InvertSelection => self.tab_mut().invert_selection(),
            Action::Properties(p) => {
                // metadata can hang on a stalled mount: compute it off the UI thread
                let (tx, rx) = std::sync::mpsc::channel();
                let path = p.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(fsops::info(&path));
                });
                self.props_rx = Some(rx);
                self.dialog = Some(Dialog::Properties { path: p, info: None });
            }
            Action::BookmarkCurrent => {
                let cwd = self.tab().cwd.clone();
                if !self.bookmarks.contains(&cwd) {
                    self.bookmarks.push(cwd);
                    save_bookmarks(&self.bookmarks);
                }
            }
            Action::RemoveBookmark(p) => {
                self.bookmarks.retain(|b| b != &p);
                save_bookmarks(&self.bookmarks);
            }
            Action::SetView(v) => self.view = v,
            Action::ToggleHidden => {
                self.show_hidden = !self.show_hidden;
                self.reload();
            }
            Action::SortBy(key) => {
                if self.sort == key {
                    self.sort_asc = !self.sort_asc;
                } else {
                    self.sort = key;
                    self.sort_asc = true;
                }
                let (sort, asc) = (self.sort, self.sort_asc);
                self.tab_mut().sort_entries(sort, asc);
            }
        }
    }

    fn apply_dialog(&mut self, pending: PendingDialog) {
        match pending {
            PendingDialog::Rename(target, name) => {
                let name = name.trim();
                if name.is_empty() || name.contains('/') {
                    self.error = Some("invalid file name".to_string());
                    return;
                }
                let dest = target.with_file_name(name);
                if dest.exists() && dest != target {
                    self.error = Some(format!("{} already exists", dest.display()));
                } else if let Err(e) = std::fs::rename(&target, &dest) {
                    self.error = Some(format!("rename failed: {e}"));
                } else {
                    self.tab_mut().selected = [dest].into();
                    self.reload();
                }
            }
            PendingDialog::NewFolder(name) => {
                let name = name.trim();
                if name.is_empty() || name.contains('/') {
                    self.error = Some("invalid folder name".to_string());
                    return;
                }
                let dest = self.tab().cwd.join(name);
                match std::fs::create_dir(&dest) {
                    Ok(()) => {
                        self.tab_mut().selected = [dest].into();
                        self.reload();
                    }
                    Err(e) => self.error = Some(format!("cannot create folder: {e}")),
                }
            }
            PendingDialog::Delete(targets) => {
                let mut err = None;
                for t in &targets {
                    if let Err(e) = fsops::move_to_trash(t) {
                        err = Some(e);
                    }
                }
                self.error = err;
                self.reload();
            }
        }
    }

    fn keyboard(&mut self, ctx: &egui::Context) {
        if self.dialog.is_some() {
            return;
        }
        let focused = ctx.memory(|m| m.focused());
        let tab = self.tab();
        let text_focus = tab.editing_path
            || (focused.is_some() && (focused == tab.search_id || focused == tab.path_id));
        let events = ctx.input(|i| i.events.clone());
        let mut actions: Vec<Action> = Vec::new();
        {
            let tab = &mut self.tabs[self.active];
            let visible = tab.visible();
            let sel_index = tab
                .primary()
                .and_then(|p| visible.iter().position(|e| e.path == p));
            for event in events {
                if !text_focus {
                    match &event {
                        egui::Event::Copy => {
                            actions.push(Action::Copy(tab.selected_paths(), false));
                            continue;
                        }
                        egui::Event::Cut => {
                            actions.push(Action::Copy(tab.selected_paths(), true));
                            continue;
                        }
                        egui::Event::Paste(_) => {
                            actions.push(Action::Paste);
                            continue;
                        }
                        _ => {}
                    }
                }
                let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = event
                else {
                    continue;
                };
                if key == egui::Key::Escape {
                    tab.search.clear();
                    tab.focus_search = false;
                    tab.focus_path = false;
                    tab.editing_path = false;
                    continue;
                }
                if text_focus {
                    continue;
                }
                if modifiers.alt {
                    match key {
                        egui::Key::ArrowLeft => actions.push(Action::Back),
                        egui::Key::ArrowRight => actions.push(Action::Forward),
                        egui::Key::ArrowUp => actions.push(Action::Up),
                        _ => {}
                    }
                    continue;
                }
                match (key, modifiers.ctrl || modifiers.command) {
                    (egui::Key::Enter, _) => {
                        if let Some(p) = tab.primary() {
                            actions.push(Action::Open(p));
                        }
                    }
                    (egui::Key::Backspace, _) => {
                        if let Some(parent) = tab.cwd.parent() {
                            actions.push(Action::Navigate(parent.to_path_buf()));
                        }
                    }
                    (egui::Key::ArrowDown, _) => {
                        let next = sel_index.map(|i| i + 1).unwrap_or(0).min(visible.len().saturating_sub(1));
                        if let Some(e) = visible.get(next) {
                            tab.selected = [e.path.clone()].into();
                            tab.anchor = Some(e.path.clone());
                        }
                    }
                    (egui::Key::ArrowUp, _) => {
                        let prev = sel_index.map(|i| i.saturating_sub(1)).unwrap_or(0);
                        if let Some(e) = visible.get(prev) {
                            tab.selected = [e.path.clone()].into();
                            tab.anchor = Some(e.path.clone());
                        }
                    }
                    (egui::Key::F2, _) => {
                        if let Some(p) = tab.primary() {
                            actions.push(Action::Rename(p));
                        }
                    }
                    (egui::Key::Delete, _) => {
                        let paths = tab.selected_paths();
                        if modifiers.shift {
                            actions.push(Action::DeleteForever(paths));
                        } else {
                            actions.push(Action::Trash(paths));
                        }
                    }
                    (egui::Key::C, true) => actions.push(Action::Copy(tab.selected_paths(), false)),
                    (egui::Key::X, true) => actions.push(Action::Copy(tab.selected_paths(), true)),
                    (egui::Key::V, true) => actions.push(Action::Paste),
                    (egui::Key::N, true) => actions.push(Action::NewFolder),
                    (egui::Key::T, true) => actions.push(Action::NewTab),
                    (egui::Key::W, true) => actions.push(Action::CloseTab(self.active)),
                    (egui::Key::A, true) => actions.push(Action::SelectAll),
                    (egui::Key::I, true) => actions.push(Action::InvertSelection),
                    (egui::Key::F, true) => tab.focus_search = true,
                    (egui::Key::L, true) => {
                        tab.focus_path = true;
                        tab.editing_path = true;
                    }
                    (egui::Key::H, true) => actions.push(Action::ToggleHidden),
                    (egui::Key::F5, _) => actions.push(Action::Refresh),
                    _ => {}
                }
            }
        }
        for action in actions {
            self.apply(action);
        }
    }

    fn menubar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.button("New Tab        Ctrl+T").clicked() {
                    actions.push(Action::NewTab);
                    ui.close();
                }
                if ui.button("New Folder     Ctrl+N").clicked() {
                    actions.push(Action::NewFolder);
                    ui.close();
                }
                if ui.button("Close Tab      Ctrl+W").clicked() {
                    actions.push(Action::CloseTab(self.active));
                    ui.close();
                }
                ui.separator();
                if ui.button("Quit").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("Edit", |ui| {
                let paths = self.tab().selected_paths();
                if ui.button("Copy           Ctrl+C").clicked() {
                    actions.push(Action::Copy(paths, false));
                    ui.close();
                }
                if ui.button("Cut            Ctrl+X").clicked() {
                    actions.push(Action::Copy(self.tab().selected_paths(), true));
                    ui.close();
                }
                if ui.button("Paste          Ctrl+V").clicked() {
                    actions.push(Action::Paste);
                    ui.close();
                }
                if ui.button("Duplicate").clicked() {
                    actions.push(Action::Duplicate(self.tab().selected_paths()));
                    ui.close();
                }
                ui.separator();
                if ui.button("Select All     Ctrl+A").clicked() {
                    actions.push(Action::SelectAll);
                    ui.close();
                }
                if ui.button("Invert Selection Ctrl+I").clicked() {
                    actions.push(Action::InvertSelection);
                    ui.close();
                }
                ui.separator();
                if let Some(p) = self.tab().primary() {
                    if ui.button("Rename         F2").clicked() {
                        actions.push(Action::Rename(p));
                        ui.close();
                    }
                }
                if ui.button("Move to Trash  Delete").clicked() {
                    actions.push(Action::Trash(self.tab().selected_paths()));
                    ui.close();
                }
                if ui.button("Delete Forever Shift+Delete").clicked() {
                    actions.push(Action::DeleteForever(self.tab().selected_paths()));
                    ui.close();
                }
            });
            ui.menu_button("View", |ui| {
                for (mode, label) in [
                    (ViewMode::Icons, "Icons"),
                    (ViewMode::Details, "Details"),
                    (ViewMode::Compact, "Compact"),
                ] {
                    if ui.selectable_label(self.view == mode, label).clicked() {
                        actions.push(Action::SetView(mode));
                        ui.close();
                    }
                }
                ui.separator();
                if ui
                    .selectable_label(self.show_hidden, "Show Hidden  Ctrl+H")
                    .clicked()
                {
                    actions.push(Action::ToggleHidden);
                    ui.close();
                }
                if ui.button("Refresh        F5").clicked() {
                    actions.push(Action::Refresh);
                    ui.close();
                }
            });
            ui.menu_button("Go", |ui| {
                let (has_back, has_fwd) = (self.tab().hist_idx > 0, self.tab().hist_idx + 1 < self.tab().history.len());
                if ui.add_enabled(has_back, egui::Button::new("Back       Alt+←")).clicked() {
                    let (h, s, a) = (self.show_hidden, self.sort, self.sort_asc);
                    self.tab_mut().back(h, s, a);
                    ui.close();
                }
                if ui.add_enabled(has_fwd, egui::Button::new("Forward    Alt+→")).clicked() {
                    let (h, s, a) = (self.show_hidden, self.sort, self.sort_asc);
                    self.tab_mut().forward(h, s, a);
                    ui.close();
                }
                if ui.button("Up         Alt+↑").clicked() {
                    let (h, s, a) = (self.show_hidden, self.sort, self.sort_asc);
                    self.tab_mut().up(h, s, a);
                    ui.close();
                }
                if ui.button("Home").clicked() {
                    actions.push(Action::Navigate(home_dir()));
                    ui.close();
                }
                ui.separator();
                if ui.button("Bookmark This Folder").clicked() {
                    actions.push(Action::BookmarkCurrent);
                    ui.close();
                }
                if ui.button("Open Trash").clicked() {
                    actions.push(Action::Navigate(home_dir().join(".local/share/Trash/files")));
                    ui.close();
                }
            });
            ui.menu_button("Help", |ui| {
                ui.label(RichText::new("OU File Manager").strong());
                ui.label(format!("version {}", env!("CARGO_PKG_VERSION")));
                ui.label("Rust + egui, themed with OU");
                ui.label("Copyright OU Linux");
            });
        });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            let (has_back, has_fwd) = (self.tab().hist_idx > 0, self.tab().hist_idx + 1 < self.tab().history.len());
            if ui.add_enabled(has_back, egui::Button::new("◀")).on_hover_text("Back (Alt+←)").clicked() {
                let (h, s, a) = (self.show_hidden, self.sort, self.sort_asc);
                self.tab_mut().back(h, s, a);
            }
            if ui.add_enabled(has_fwd, egui::Button::new("▶")).on_hover_text("Forward (Alt+→)").clicked() {
                let (h, s, a) = (self.show_hidden, self.sort, self.sort_asc);
                self.tab_mut().forward(h, s, a);
            }
            if ui.button("▲").on_hover_text("Up (Alt+↑)").clicked() {
                let (h, s, a) = (self.show_hidden, self.sort, self.sort_asc);
                self.tab_mut().up(h, s, a);
            }
            if ui.button("⌂").on_hover_text("Home").clicked() {
                actions.push(Action::Navigate(home_dir()));
            }
            if ui.button("⟳").on_hover_text("Refresh (F5)").clicked() {
                actions.push(Action::Refresh);
            }
            ui.separator();

            // breadcrumb / editable location
            let tab = &mut self.tabs[self.active];
            if tab.editing_path {
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut tab.path_text)
                        .desired_width(f32::INFINITY)
                        .hint_text("path"),
                );
                tab.path_id = Some(resp.id);
                if tab.focus_path {
                    resp.request_focus();
                    tab.focus_path = false;
                }
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    let p = PathBuf::from(tab.path_text.clone());
                    tab.editing_path = false;
                    if p.is_dir() {
                        actions.push(Action::Navigate(p));
                    }
                }
                if ui.button("✔").clicked() {
                    let p = PathBuf::from(tab.path_text.clone());
                    tab.editing_path = false;
                    if p.is_dir() {
                        actions.push(Action::Navigate(p));
                    }
                }
            } else {
                let mut crumb: Option<PathBuf> = None;
                let mut acc = PathBuf::new();
                if ui.button("✎").on_hover_text("Edit location (Ctrl+L)").clicked() {
                    tab.editing_path = true;
                    tab.focus_path = true;
                }
                for comp in tab.cwd.components() {
                    acc.push(comp.as_os_str());
                    let label = match comp {
                        std::path::Component::RootDir => "/".to_string(),
                        other => other.as_os_str().to_string_lossy().to_string(),
                    };
                    if ui.small_button(&label).clicked() {
                        crumb = Some(acc.clone());
                    }
                }
                if let Some(p) = crumb {
                    actions.push(Action::Navigate(p));
                }
            }
            ui.separator();

            let tab = &mut self.tabs[self.active];
            let search = ui.add(
                egui::TextEdit::singleline(&mut tab.search)
                    .hint_text("Search")
                    .desired_width(140.0),
            );
            tab.search_id = Some(search.id);
            if tab.focus_search {
                search.request_focus();
                tab.focus_search = false;
            }
            if ui
                .checkbox(&mut tab.recursive_search, "Subfolders")
                .on_hover_text("Search inside subfolders")
                .changed()
            {
                tab.search_results.clear();
                tab.search_key.clear();
            }
            ui.separator();
            if ui.selectable_label(self.view == ViewMode::Icons, "▦").on_hover_text("Icons").clicked() {
                actions.push(Action::SetView(ViewMode::Icons));
            }
            if ui.selectable_label(self.view == ViewMode::Details, "☰").on_hover_text("Details").clicked() {
                actions.push(Action::SetView(ViewMode::Details));
            }
            if ui.selectable_label(self.view == ViewMode::Compact, "≣").on_hover_text("Compact").clicked() {
                actions.push(Action::SetView(ViewMode::Compact));
            }
            if ui
                .selectable_label(self.show_hidden, "Hidden")
                .on_hover_text("Show hidden files (Ctrl+H)")
                .clicked()
            {
                actions.push(Action::ToggleHidden);
            }
        });
    }

    fn tab_bar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            for i in 0..self.tabs.len() {
                let name = self.tabs[i]
                    .cwd
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "/".to_string());
                if ui
                    .selectable_label(self.active == i, format!(" {} {} ", if self.active == i { "▸" } else { " " }, truncate(&name, 22)))
                    .clicked()
                {
                    self.active = i;
                }
                if self.tabs.len() > 1 && ui.small_button("×").clicked() {
                    actions.push(Action::CloseTab(i));
                }
                ui.separator();
            }
            if ui.small_button("+").on_hover_text("New tab (Ctrl+T)").clicked() {
                actions.push(Action::NewTab);
            }
        });
    }

    fn refresh_devices(&mut self) {
        if let Some(rx) = &self.devices_rx {
            match rx.try_recv() {
                Ok(devices) => {
                    self.devices = devices;
                    self.devices_at = Some(Instant::now());
                    self.devices_rx = None;
                    self.devices_started = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.devices_rx = None;
                    self.devices_started = None;
                }
            }
            if self.devices_started.is_some_and(|t| t.elapsed().as_secs() > 15) {
                self.devices_rx = None;
                self.devices_started = None;
            }
            return;
        }
        let stale = self.devices_at.is_none_or(|t| t.elapsed().as_secs() >= 5);
        if stale {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(list_devices());
            });
            self.devices_rx = Some(rx);
            self.devices_started = Some(Instant::now());
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.add_space(4.0);
        let palette = self.palette;
        let current = self.tab().cwd.clone();
        ui.label(RichText::new("Places").strong().color(palette.leaf));
        ui.add_space(2.0);
        for (label, path) in fsops::places() {
            let selected = current == path;
            let tex = self.icons.texture(ui.ctx(), place_icon_name(&label), 22);
            ui.horizontal(|ui| {
                side_icon(
                    ui,
                    place_icon(&label),
                    if selected { Color32::WHITE } else { palette.leaf },
                    tex.clone(),
                );
                let text = RichText::new(&label).color(if selected { Color32::WHITE } else { palette.fg });
                if ui.selectable_label(selected, text).clicked() {
                    actions.push(Action::Navigate(path.clone()));
                }
            });
        }
        let trash = home_dir().join(".local/share/Trash/files");
        if trash.is_dir() {
            let selected = current == trash;
            let tex = self.icons.texture(ui.ctx(), "user-trash", 22);
            ui.horizontal(|ui| {
                side_icon(
                    ui,
                    SideIcon::Trash,
                    if selected { Color32::WHITE } else { palette.leaf },
                    tex.clone(),
                );
                let text = RichText::new("Trash").color(if selected { Color32::WHITE } else { palette.fg });
                if ui.selectable_label(selected, text).clicked() {
                    actions.push(Action::Navigate(trash.clone()));
                }
            });
        }

        ui.add_space(8.0);
        ui.label(RichText::new("Bookmarks").strong().color(palette.leaf));
        ui.add_space(2.0);
        let mut remove: Option<PathBuf> = None;
        for b in &self.bookmarks {
            let label = b
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| b.display().to_string());
            let selected = current == *b;
            let tex = self.icons.texture(ui.ctx(), "user-bookmarks", 22);
            ui.horizontal(|ui| {
                side_icon(
                    ui,
                    SideIcon::Star,
                    if selected { Color32::WHITE } else { palette.leaf },
                    tex.clone(),
                );
                let text = RichText::new(&label).color(if selected { Color32::WHITE } else { palette.fg });
                if ui.selectable_label(selected, text).clicked() {
                    actions.push(Action::Navigate(b.clone()));
                }
                if ui.small_button("×").on_hover_text("Remove bookmark").clicked() {
                    remove = Some(b.clone());
                }
            });
        }
        if let Some(b) = remove {
            actions.push(Action::RemoveBookmark(b));
        }
        if self.bookmarks.is_empty() {
            ui.label(RichText::new("  (none - Go ▸ Bookmark)").small().weak());
        }

        self.refresh_devices();
        let devices = self.devices.clone();
        if !devices.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new("Devices").strong().color(palette.leaf));
            ui.add_space(2.0);
            for dev in &devices {
                let selected = dev.mountpoint.as_ref().is_some_and(|mp| current == *mp);
                let tex = self.icons.texture(ui.ctx(), "drive-harddisk", 22);
                ui.horizontal(|ui| {
                    side_icon(
                        ui,
                        SideIcon::Drive,
                        if selected { Color32::WHITE } else { palette.leaf },
                        tex.clone(),
                    );
                    let text = RichText::new(truncate(&dev.label, 18))
                        .color(if selected { Color32::WHITE } else { palette.fg });
                    let resp = ui
                        .selectable_label(selected, text)
                        .on_hover_text(format!("{} · {} · {}", dev.path, dev.fstype, dev.size));
                    if resp.clicked() {
                        match &dev.mountpoint {
                            Some(mp) => actions.push(Action::Navigate(mp.clone())),
                            None => actions.push(Action::Mount(dev.path.clone())),
                        }
                    }
                    if let Some(mp) = &dev.mountpoint {
                        let removable = mp.starts_with("/media")
                            || mp.starts_with("/mnt")
                            || mp.starts_with("/run/media");
                        if removable
                            && ui.small_button("⏏").on_hover_text("Unmount").clicked()
                        {
                            actions.push(Action::Unmount(dev.path.clone()));
                        }
                    }
                });
            }
        }

        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            if let Some(cb) = &self.clipboard {
                ui.label(format!(
                    "{}: {} item(s)",
                    if cb.cut { "Cut" } else { "Copied" },
                    cb.paths.len()
                ));
                if ui.button("Paste here").clicked() {
                    actions.push(Action::Paste);
                }
            }
        });
    }

    fn draw_icon(&self, painter: &egui::Painter, rect: Rect, is_dir: bool, color: Color32) {
        if is_dir {
            let body = Rect::from_min_max(
                Pos2::new(rect.left(), rect.top() + rect.height() * 0.22),
                rect.right_bottom(),
            );
            let tab = Rect::from_min_size(rect.min, Vec2::new(rect.width() * 0.5, rect.height() * 0.3));
            painter.rect_filled(tab, CornerRadius::same(2), color.gamma_multiply(0.72));
            painter.rect_filled(body, CornerRadius::same(2), color);
        } else {
            painter.rect_filled(rect, CornerRadius::same(2), color);
            let cut = rect.height() * 0.28;
            painter.add(egui::Shape::convex_polygon(
                vec![
                    Pos2::new(rect.right() - cut, rect.top()),
                    Pos2::new(rect.right(), rect.top() + cut),
                    Pos2::new(rect.right() - cut, rect.top() + cut),
                ],
                self.palette.base,
                Stroke::NONE,
            ));
        }
    }

    fn entry_row(
        &mut self,
        ui: &mut egui::Ui,
        index: usize,
        entry: &Entry,
        actions: &mut Vec<Action>,
    ) {
        let row = ui.allocate_response(Vec2::new(ui.available_width(), 30.0 * self.zoom), Sense::click());
        let rect = row.rect;
        let selected = self.tab().selected.contains(&entry.path);
        let palette = self.palette;
        if selected {
            ui.painter().rect_filled(rect, CornerRadius::same(4), palette.moss);
        } else if row.hovered() {
            ui.painter().rect_filled(rect, CornerRadius::same(4), palette.raised);
        }
        let fg = if selected { Color32::WHITE } else { palette.fg };
        let dim = if selected { Color32::from_white_alpha(200) } else { palette.dim };
        let icon_rect = Rect::from_center_size(
            Pos2::new(rect.left() + 18.0, rect.center().y),
            Vec2::splat((24.0 * self.zoom).clamp(18.0, 34.0)),
        );
        let icon_tex = self
            .icons
            .texture(ui.ctx(), entry_icon_name(entry), icon_rect.width() as u32);
        if let Some(tex) = icon_tex {
            ui.painter().image(
                tex.id(),
                icon_rect,
                Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            self.draw_icon(
                ui.painter(),
                icon_rect,
                entry.is_dir,
                if entry.is_dir { palette.leaf } else { palette.dim },
            );
        }
        ui.painter().text(
            Pos2::new(rect.left() + 40.0, rect.center().y),
            Align2::LEFT_CENTER,
            truncate(
                &if entry.is_symlink {
                    format!("{} @", entry.name)
                } else {
                    entry.name.clone()
                },
                70,
            ),
            FontId::proportional(14.0),
            fg,
        );
        if !entry.is_dir {
            ui.painter().text(
                Pos2::new(rect.right() - 165.0, rect.center().y),
                Align2::RIGHT_CENTER,
                human_size(entry.size),
                FontId::proportional(12.5),
                dim,
            );
        }
        ui.painter().text(
            Pos2::new(rect.right() - 10.0, rect.center().y),
            Align2::RIGHT_CENTER,
            entry.modified.map(format_time).unwrap_or_default(),
            FontId::proportional(12.5),
            dim,
        );

        let modifiers = ui.input(|i| i.modifiers);
        if row.clicked() {
            self.tab_mut().click_row(index, modifiers);
        }
        if row.double_clicked() {
            actions.push(Action::Open(entry.path.clone()));
        }
        let path = entry.path.clone();
        let targets: Vec<PathBuf> = if self.tab().selected.contains(&entry.path) {
            self.tab().selected_paths()
        } else {
            vec![entry.path.clone()]
        };
        row.context_menu(|ui| {
            if ui.button("Open").clicked() {
                actions.push(Action::Open(path.clone()));
                ui.close();
            }
            if ui.button("Rename").clicked() {
                actions.push(Action::Rename(path.clone()));
                ui.close();
            }
            if ui.button("Copy").clicked() {
                actions.push(Action::Copy(targets.clone(), false));
                ui.close();
            }
            if ui.button("Cut").clicked() {
                actions.push(Action::Copy(targets.clone(), true));
                ui.close();
            }
            if ui.button("Duplicate").clicked() {
                actions.push(Action::Duplicate(vec![path.clone()]));
                ui.close();
            }
            if ui.button("Properties").clicked() {
                actions.push(Action::Properties(path.clone()));
                ui.close();
            }
            ui.separator();
            if ui.button("Move to Trash").clicked() {
                actions.push(Action::Trash(targets.clone()));
                ui.close();
            }
            if ui.button("Delete Permanently").clicked() {
                actions.push(Action::DeleteForever(targets.clone()));
                ui.close();
            }
        });
    }

    fn icon_item(&mut self, ui: &mut egui::Ui, index: usize, entry: &Entry, actions: &mut Vec<Action>, compact: bool) {
        let cell = if compact {
            Vec2::new(205.0 * self.zoom, 28.0 * self.zoom)
        } else {
            Vec2::new(126.0 * self.zoom, 110.0 * self.zoom)
        };
        let resp = ui.allocate_exact_size(cell, Sense::click());
        let rect = resp.0;
        let selected = self.tab().selected.contains(&entry.path);
        let palette = self.palette;
        if selected {
            ui.painter().rect_filled(rect.shrink(2.0), CornerRadius::same(5), palette.moss);
        } else if resp.1.hovered() {
            ui.painter().rect_filled(rect.shrink(2.0), CornerRadius::same(5), palette.raised);
        }
        let fg = if selected { Color32::WHITE } else { palette.fg };
        let icon_color = if entry.is_dir { palette.leaf } else { palette.dim };
        if compact {
            let icon = Rect::from_center_size(
                Pos2::new(rect.left() + 18.0, rect.center().y),
                Vec2::splat(20.0),
            );
            let tex = self
                .icons
                .texture(ui.ctx(), entry_icon_name(entry), icon.width() as u32);
            if let Some(tex) = tex {
                ui.painter().image(
                    tex.id(),
                    icon,
                    Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else {
                self.draw_icon(ui.painter(), icon, entry.is_dir, icon_color);
            }
            ui.painter().text(
                Pos2::new(rect.left() + 36.0, rect.center().y),
                Align2::LEFT_CENTER,
                truncate(
                    &if entry.is_symlink {
                        format!("{} @", entry.name)
                    } else {
                        entry.name.clone()
                    },
                    26,
                ),
                FontId::proportional(13.0),
                fg,
            );
        } else {
            let icon = Rect::from_center_size(
                Pos2::new(rect.center().x, rect.top() + 36.0 * self.zoom),
                Vec2::splat(56.0 * self.zoom),
            );
            let tex = self
                .icons
                .texture(ui.ctx(), entry_icon_name(entry), icon.width() as u32);
            if let Some(tex) = tex {
                ui.painter().image(
                    tex.id(),
                    icon,
                    Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else {
                self.draw_icon(ui.painter(), icon, entry.is_dir, icon_color);
            }
            ui.painter().text(
                Pos2::new(rect.center().x, rect.top() + 76.0 * self.zoom),
                Align2::CENTER_TOP,
                truncate(
                    &if entry.is_symlink {
                        format!("{} @", entry.name)
                    } else {
                        entry.name.clone()
                    },
                    14,
                ),
                FontId::proportional(12.0),
                fg,
            );
        }
        let modifiers = ui.input(|i| i.modifiers);
        if resp.1.clicked() {
            self.tab_mut().click_row(index, modifiers);
        }
        if resp.1.double_clicked() {
            actions.push(Action::Open(entry.path.clone()));
        }
        let path = entry.path.clone();
        let targets: Vec<PathBuf> = if self.tab().selected.contains(&entry.path) {
            self.tab().selected_paths()
        } else {
            vec![entry.path.clone()]
        };
        resp.1.context_menu(|ui| {
            if ui.button("Open").clicked() {
                actions.push(Action::Open(path.clone()));
                ui.close();
            }
            if ui.button("Rename").clicked() {
                actions.push(Action::Rename(path.clone()));
                ui.close();
            }
            if ui.button("Copy").clicked() {
                actions.push(Action::Copy(targets.clone(), false));
                ui.close();
            }
            if ui.button("Cut").clicked() {
                actions.push(Action::Copy(targets.clone(), true));
                ui.close();
            }
            if ui.button("Move to Trash").clicked() {
                actions.push(Action::Trash(targets.clone()));
                ui.close();
            }
            if ui.button("Properties").clicked() {
                actions.push(Action::Properties(path.clone()));
                ui.close();
            }
        });
    }

    fn main_area(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Sort").small().weak());
            for (key, label) in [
                (SortKey::Name, "Name"),
                (SortKey::Size, "Size"),
                (SortKey::Type, "Type"),
                (SortKey::Modified, "Modified"),
            ] {
                let marker = if self.sort == key {
                    if self.sort_asc { " ▲" } else { " ▼" }
                } else {
                    ""
                };
                if ui.small_button(format!("{label}{marker}")).clicked() {
                    actions.push(Action::SortBy(key));
                }
            }
            ui.separator();
            let count = self.tab().visible().len();
            ui.label(RichText::new(format!("{count} items")).small().weak());
            let selected = self.tab().selected.len();
            if selected > 0 {
                ui.label(RichText::new(format!("· {selected} selected")).small().color(self.palette.leaf));
            }
        });
        ui.separator();

        let hidden = self.show_hidden;
        self.tab_mut().ensure_search(hidden);
        let entries = self.tab().visible();
        let cwd = self.tab().cwd.clone();
        let view = self.view;
        egui::ScrollArea::both()
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                if entries.is_empty() {
                    ui.add_space(24.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new("This folder is empty").weak());
                    });
                    return;
                }
                match view {
                    ViewMode::Details => {
                        for (i, entry) in entries.iter().enumerate() {
                            self.entry_row(ui, i, entry, actions);
                        }
                    }
                    ViewMode::Icons => {
                        ui.horizontal_wrapped(|ui| {
                            for (i, entry) in entries.iter().enumerate() {
                                self.icon_item(ui, i, entry, actions, false);
                            }
                        });
                    }
                    ViewMode::Compact => {
                        ui.horizontal_wrapped(|ui| {
                            for (i, entry) in entries.iter().enumerate() {
                                self.icon_item(ui, i, entry, actions, true);
                            }
                        });
                    }
                }
                // fill the rest of the viewport so a right-click anywhere in
                // the empty space opens the menu (not just a 90 px strip)
                let remaining = ui.available_size();
                let empty = ui.allocate_response(
                    Vec2::new(remaining.x.max(1.0), remaining.y.max(90.0)),
                    Sense::click(),
                );
                empty.context_menu(|ui| {
                    if ui.button("Properties").clicked() {
                        actions.push(Action::Properties(cwd.clone()));
                        ui.close();
                    }
                    if ui.button("New Folder").clicked() {
                        actions.push(Action::NewFolder);
                        ui.close();
                    }
                    if ui.button("Paste").clicked() {
                        actions.push(Action::Paste);
                        ui.close();
                    }
                    if ui.button("Select All").clicked() {
                        actions.push(Action::SelectAll);
                        ui.close();
                    }
                    if ui.button("Refresh").clicked() {
                        actions.push(Action::Refresh);
                        ui.close();
                    }
                });
            });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if let Some(job) = &self.job {
                use std::sync::atomic::Ordering;
                let name = job.progress.current_name();
                ui.label(format!("{} {}", job.label, name));
                ui.add(
                    egui::ProgressBar::new(job.progress.fraction())
                        .show_percentage()
                        .desired_width(240.0),
                );
                let done = job.progress.bytes.load(Ordering::Relaxed);
                let total = job.progress.total_bytes.load(Ordering::Relaxed);
                ui.label(format!("{} / {}", human_size(done), human_size(total)));
                if job.rate > 1024.0 {
                    ui.label(format!("{}/s", human_size(job.rate as u64)));
                    let remaining = total.saturating_sub(done) as f64;
                    if remaining > 0.0 {
                        ui.label(format!("~{} left", format_duration((remaining / job.rate) as u64)));
                    }
                } else {
                    ui.label(RichText::new("estimating…").weak());
                }
                if ui.button("Cancel").clicked() {
                    job.progress.cancel.store(true, Ordering::Relaxed);
                }
                return;
            }
            if let Some(err) = &self.error {
                ui.label(RichText::new(err).color(self.palette.error()));
            } else if let Some(p) = self.tab().primary() {
                ui.label(p.display().to_string());
            } else {
                ui.label(RichText::new("Ready").weak());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("{}  ·  {} items", self.tab().cwd.display(), self.tab().entries.len()))
                        .small()
                        .weak(),
                );
            });
        });
    }

    fn dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let mut keep = true;
        let mut pending: Option<PendingDialog> = None;
        match &mut dialog {
            Dialog::Rename { target, name } => {
                egui::Window::new("Rename")
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        let resp = ui.text_edit_singleline(name);
                        resp.request_focus();
                        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        ui.horizontal(|ui| {
                            if ui.button("Rename").clicked() || enter {
                                pending = Some(PendingDialog::Rename(target.clone(), name.clone()));
                                keep = false;
                            }
                            if ui.button("Cancel").clicked() {
                                keep = false;
                            }
                        });
                    });
            }
            Dialog::NewFolder { name } => {
                egui::Window::new("New Folder")
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        let resp = ui.text_edit_singleline(name);
                        resp.request_focus();
                        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        ui.horizontal(|ui| {
                            if ui.button("Create").clicked() || enter {
                                pending = Some(PendingDialog::NewFolder(name.clone()));
                                keep = false;
                            }
                            if ui.button("Cancel").clicked() {
                                keep = false;
                            }
                        });
                    });
            }
            Dialog::Delete { targets } => {
                egui::Window::new("Move to Trash")
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        ui.label(format!("Move {} item(s) to the trash?", targets.len()));
                        for t in targets.iter().take(8) {
                            ui.label(RichText::new(t.display().to_string()).small().weak());
                        }
                        ui.horizontal(|ui| {
                            if ui.button("Move to Trash").clicked() {
                                pending = Some(PendingDialog::Delete(targets.clone()));
                                keep = false;
                            }
                            if ui.button("Cancel").clicked() {
                                keep = false;
                            }
                        });
                    });
            }
            Dialog::Properties { path, info } => {
                egui::Window::new("Properties")
                    .collapsible(false)
                    .resizable(false)
                    .default_width(520.0)
                    .show(ctx, |ui| {
                        let Some(info) = info else {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(format!("Computing {}", path.display()));
                            });
                            if ui.button("Cancel").clicked() {
                                keep = false;
                            }
                            return;
                        };
                        ui.horizontal(|ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                            self.draw_icon(
                                ui.painter(),
                                rect,
                                info.is_dir,
                                if info.is_dir { self.palette.leaf } else { self.palette.dim },
                            );
                            ui.vertical(|ui| {
                                ui.label(RichText::new(&info.name).strong().size(16.0));
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&info.location).small().weak(),
                                    )
                                    .wrap(),
                                );
                            });
                        });
                        ui.separator();
                        let row = |ui: &mut egui::Ui, label: &str, value: String| {
                            ui.label(RichText::new(label).weak());
                            ui.add(egui::Label::new(value).selectable(true).wrap());
                            ui.end_row();
                        };
                        egui::Grid::new("properties-grid")
                            .num_columns(2)
                            .spacing([18.0, 6.0])
                            .striped(true)
                            .show(ui, |ui| {
                                row(ui, "Path", info.path.display().to_string());
                                row(ui, "Type", info.kind.clone());
                                if !info.mime.is_empty() {
                                    row(ui, "MIME type", info.mime.clone());
                                }
                                row(
                                    ui,
                                    "Size",
                                    format!("{} ({} bytes)", human_size(info.size), info.size),
                                );
                                if let Some(items) = info.items {
                                    row(ui, "Contains", format!("{items} items"));
                                }
                                if let Some(total) = info.total_size {
                                    let suffix = if info.truncated { " (at least)" } else { "" };
                                    row(
                                        ui,
                                        "Capacity",
                                        format!(
                                            "{}{} · {} entries",
                                            human_size(total),
                                            suffix,
                                            info.total_items.unwrap_or(0)
                                        ),
                                    );
                                }
                                if let Some(t) = info.modified {
                                    row(ui, "Modified", format_time(t));
                                }
                                if let Some(t) = info.accessed {
                                    row(ui, "Accessed", format_time(t));
                                }
                                if let Some(t) = info.created {
                                    row(ui, "Created", format_time(t));
                                }
                                row(
                                    ui,
                                    "Permissions",
                                    format!(
                                        "{} ({:04o})",
                                        mode_string(info.mode),
                                        info.mode & 0o7777
                                    ),
                                );
                                row(ui, "Owner", format!("{} ({})", info.owner, info.uid));
                                row(ui, "Group", format!("{} ({})", info.group, info.gid));
                                row(ui, "Inode", info.inode.to_string());
                                row(ui, "Links", info.nlink.to_string());
                                row(ui, "Device", info.dev.to_string());
                                if let Some(target) = &info.target {
                                    row(ui, "Target", target.display().to_string());
                                }
                            });
                        ui.separator();
                        if ui.button("Close").clicked() {
                            keep = false;
                        }
                    });
            }
        }
        if keep {
            self.dialog = Some(dialog);
        }
        if let Some(pending) = pending {
            self.apply_dialog(pending);
        }
    }
}

impl eframe::App for FileManager {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(palette) = self.theme_watch.poll() {
            if palette.bg != self.palette.bg {
                self.palette = palette;
                self.palette.apply(ctx);
                self.icons.reload(&icons::detect_icon_theme_name());
            }
        }
        self.poll_watch();
        self.watch_dir();
        if let Some(job) = &mut self.job {
            let now = Instant::now();
            let dt = now.duration_since(job.last_sample).as_secs_f64();
            if dt >= 0.5 {
                let bytes = job
                    .progress
                    .bytes
                    .load(std::sync::atomic::Ordering::Relaxed);
                let instant = bytes.saturating_sub(job.last_bytes) as f64 / dt;
                job.rate = if job.rate <= 0.0 {
                    instant
                } else {
                    job.rate * 0.7 + instant * 0.3
                };
                job.last_sample = now;
                job.last_bytes = bytes;
            }
        }
        let job_result = self.job.as_ref().and_then(|job| job.rx.try_recv().ok());
        if let Some(result) = job_result {
            let job = self.job.take().unwrap();
            match result {
                Ok(()) => {
                    if job.cut {
                        self.clipboard = None;
                    } else {
                        self.clipboard = job.clipboard;
                    }
                    self.reload();
                }
                Err(err) => {
                    self.clipboard = job.clipboard;
                    self.error = Some(format!("paste failed: {err}"));
                }
            }
        }
        if let Some(rx) = &self.props_rx {
            if let Ok(info) = rx.try_recv() {
                if let Some(Dialog::Properties { info: slot, .. }) = &mut self.dialog {
                    *slot = Some(Box::new(info));
                }
                self.props_rx = None;
            }
        }

        let mut actions: Vec<Action> = Vec::new();
        let mut clear_pending = false;
        if let Some((dev, started)) = &self.pending_mount {
            if let Some(mp) = mountpoint_of(dev) {
                actions.push(Action::Navigate(mp));
                clear_pending = true;
            } else if started.elapsed().as_secs() > 20 {
                clear_pending = true;
            }
        }
        if clear_pending {
            self.pending_mount = None;
        }

        self.keyboard(ctx);

        egui::TopBottomPanel::top("chrome")
            .frame(
                egui::Frame::new()
                    .fill(self.palette.bg)
                    .inner_margin(egui::Margin::symmetric(6, 4)),
            )
            .show(ctx, |ui| {
                self.menubar(ui, &mut actions);
                ui.separator();
                self.toolbar(ui, &mut actions);
                ui.separator();
                self.tab_bar(ui, &mut actions);
            });

        egui::SidePanel::left("places")
            .resizable(true)
            .default_width(190.0)
            .width_range(150.0..=320.0)
            .frame(egui::Frame::new().fill(self.palette.base).inner_margin(egui::Margin::same(8)))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    self.sidebar(ui, &mut actions);
                });
            });

        egui::TopBottomPanel::bottom("status")
            .frame(egui::Frame::new().fill(self.palette.raised).inner_margin(egui::Margin::symmetric(8, 4)))
            .show(ctx, |ui| {
                self.status_bar(ui);
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(self.palette.bg).inner_margin(egui::Margin::same(6)))
            .show(ctx, |ui| {
                self.main_area(ui, &mut actions);
            });

        self.dialog_ui(ctx);

        for action in actions {
            self.apply(action);
        }
        if let Some(text) = self.pending_clipboard.take() {
            ctx.copy_text(text);
        }
        if self.job.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
    }
}
