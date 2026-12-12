//! GTK3 frontend for OU File Manager (shares `fsops.rs`).
//!
//! Build: cargo build --release --bin ou-file-manager-gtk

#![allow(dead_code)]

#[path = "../fsops.rs"]
mod fsops;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gtk::prelude::*;
use gtk::{
    gdk, glib, Application, ApplicationWindow, Box as GtkBox, Button, Dialog, Entry, Grid,
    HeaderBar, Image, Label, ListBox, ListBoxRow, Menu, MenuButton, MenuItem, Orientation, Popover,
    ProgressBar, ScrolledWindow, SearchEntry, SelectionMode, Separator,
};

use fsops::{human_size, Entry as FsEntry, FileInfo};

struct DeviceInfo {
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
            let value_start = i;
            while i < bytes.len() && !(bytes[i] == b'"' && bytes[i - 1] != b'\\') {
                i += 1;
            }
            map.insert(key.to_string(), line[value_start..i].replace("\\\"", "\""));
            i += 1;
        }
    }
    map
}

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

fn list_devices() -> Vec<DeviceInfo> {
    let Ok(out) = std::process::Command::new("lsblk")
        .args(["-P", "-o", "PATH,LABEL,FSTYPE,MOUNTPOINT,SIZE,TYPE"])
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
        let mountpoint = if mp.is_empty() {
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
        devices.push(DeviceInfo {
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

fn type_label(entry: &FsEntry) -> String {
    if entry.is_dir {
        return "Folder".to_string();
    }
    let ext = entry
        .path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "svg" | "gif" | "webp" => "Image",
        "mp3" | "flac" | "ogg" | "wav" | "m4a" => "Audio",
        "mp4" | "mkv" | "webm" | "avi" => "Video",
        "zip" | "tar" | "gz" | "xz" | "7z" | "deb" => "Archive",
        "pdf" => "PDF",
        "iso" => "Disk image",
        "txt" | "md" | "log" | "rs" | "py" | "sh" | "json" | "toml" => "Document",
        "" => "File",
        other => return format!("{} file", other.to_uppercase()),
    }
    .to_string()
}

fn uri_paths(data: &gtk::SelectionData) -> Vec<PathBuf> {
    data.uris()
        .iter()
        .filter_map(|uri| glib::filename_from_uri(uri).ok().map(|(path, _)| path))
        .collect()
}

fn bookmarks_path() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
        .join(".config/ou-file-manager/bookmarks.txt")
}

fn load_bookmarks() -> Vec<PathBuf> {
    std::fs::read_to_string(bookmarks_path())
        .map(|text| text.lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from).collect())
        .unwrap_or_default()
}

fn save_bookmarks(bookmarks: &[PathBuf]) {
    let path = bookmarks_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let text: String = bookmarks.iter().map(|p| format!("{}\n", p.display())).collect();
    let _ = std::fs::write(path, text);
}

fn format_time(time: SystemTime) -> String {
    let Ok(dur) = time.duration_since(UNIX_EPOCH) else {
        return "-".to_string();
    };
    let secs = dur.as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, m) = (rem / 3600, (rem % 3600) / 60);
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
    let mut out = String::new();
    for (i, bit) in [
        0o400, 0o200, 0o100, 0o040, 0o020, 0o010, 0o004, 0o002, 0o001,
    ]
    .iter()
    .enumerate()
    {
        if i == 3 || i == 6 {
            out.push('-');
        }
        out.push(match bit {
            0o400 | 0o040 | 0o004 if mode & bit != 0 => 'r',
            0o200 | 0o020 | 0o002 if mode & bit != 0 => 'w',
            0o100 | 0o010 | 0o001 if mode & bit != 0 => 'x',
            _ => '-',
        });
    }
    out
}

/// Short classification used by the "File type" sort: the extension, or a
/// generic bucket for folders and extensionless files.
fn type_key(entry: &FsEntry) -> String {
    if entry.is_dir {
        return "0-folder".into();
    }
    entry
        .path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .unwrap_or_else(|| "1-file".into())
}

fn trash_root() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join(".local/share/Trash")
}

fn in_trash(path: &std::path::Path) -> bool {
    path.starts_with(trash_root().join("files"))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push((high * 16 + low) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Put a trashed file back where it came from, using its `.trashinfo`.
fn restore_from_trash(path: &std::path::Path) -> Result<PathBuf, String> {
    let name = path.file_name().ok_or("not a trash entry")?;
    let mut info_name = name.to_os_string();
    info_name.push(".trashinfo");
    let info = trash_root().join("info").join(info_name);
    let text = std::fs::read_to_string(&info)
        .map_err(|e| format!("cannot read {}: {e}", info.display()))?;
    let original = text
        .lines()
        .find_map(|line| line.strip_prefix("Path="))
        .map(percent_decode)
        .ok_or("trash info has no original path")?;
    let mut target = PathBuf::from(original);
    if target.exists() {
        let parent = target.parent().map(PathBuf::from).unwrap_or_default();
        let stem = target
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let ext = target.extension().map(|s| s.to_string_lossy().into_owned());
        for n in 1..1000 {
            let candidate = match &ext {
                Some(ext) => parent.join(format!("{stem}.{n}.{ext}")),
                None => parent.join(format!("{stem}.{n}")),
            };
            if !candidate.exists() {
                target = candidate;
                break;
            }
        }
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    std::fs::rename(path, &target).or_else(|_| {
        // different filesystem: copy, then drop the trashed copy
        fsops::copy_recursive(path, &target)?;
        fsops::remove_any(path)
    }).map_err(|e| format!("cannot restore: {e}"))?;
    let _ = std::fs::remove_file(&info);
    Ok(target)
}

fn purge_trash() -> Result<(), String> {
    let root = trash_root();
    for sub in ["files", "info"] {
        let dir = root.join(sub);
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            fsops::remove_any(&entry.path())
                .map_err(|e| format!("cannot remove {}: {e}", entry.path().display()))?;
        }
    }
    Ok(())
}

fn entry_icon(entry: &FsEntry) -> &'static str {
    if entry.is_dir {
        return "folder";
    }
    match entry
        .path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
        .as_str()
    {
        "png" | "jpg" | "jpeg" | "svg" | "gif" | "webp" => "image-x-generic",
        "mp3" | "flac" | "ogg" | "wav" | "m4a" => "audio-x-generic",
        "mp4" | "mkv" | "webm" | "avi" => "video-x-generic",
        "zip" | "tar" | "gz" | "xz" | "7z" | "deb" => "package-x-generic",
        "pdf" => "x-office-document",
        "txt" | "md" | "log" | "rs" | "py" | "sh" | "json" | "toml" => "text-x-generic",
        _ => "text-x-generic",
    }
}

struct Job {
    progress: fsops::CopyProgress,
    rx: std::sync::mpsc::Receiver<Result<(), String>>,
    dialog: Dialog,
    bar: ProgressBar,
    label: Label,
    eta: Label,
    cut: bool,
    last_sample: std::time::Instant,
    last_bytes: u64,
    rate: f64,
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

#[derive(Clone)]
struct TabState {
    cwd: PathBuf,
    history: Vec<PathBuf>,
    index: usize,
    search: String,
}

#[derive(Clone, Copy, PartialEq)]
enum ViewMode {
    Details,
    Icons,
    Compact,
}

#[derive(Clone, Copy, PartialEq)]
enum SortKey {
    Name,
    Modified,
    Type,
    Size,
}

struct State {
    tabs: Vec<TabState>,
    active: usize,
    show_hidden: bool,
    recursive: bool,
    view: ViewMode,
    sort: SortKey,
    sort_desc: bool,
    clipboard: Option<(Vec<PathBuf>, bool)>,
}

struct App {
    window: ApplicationWindow,
    columns: GtkBox,
    popup_menu: RefCell<Option<gtk::Popover>>,
    sidebar: ListBox,
    bookmarks: RefCell<Vec<PathBuf>>,
    dir_stamp: RefCell<Option<SystemTime>>,
    watch_rx: RefCell<Option<std::sync::mpsc::Receiver<(PathBuf, Option<SystemTime>)>>>,
    watch_busy: RefCell<bool>,
    notebook: gtk::Notebook,
    tab_labels: RefCell<Vec<Label>>,
    state: RefCell<State>,
    list: ListBox,
    path_entry: Entry,
    search: SearchEntry,
    status: Label,
    rows: RefCell<Vec<FsEntry>>,
    job: RefCell<Option<Job>>,
}

impl App {
    fn new(application: &Application) -> Rc<Self> {
        let window = ApplicationWindow::builder()
            .application(application)
            .title("OU File Manager")
            .default_width(1050)
            .default_height(680)
            .build();
        let header = HeaderBar::new();
        header.set_title(Some("OU File Manager"));
        header.set_subtitle(Some("GTK3"));
        header.set_show_close_button(true);
        window.set_titlebar(Some(&header));

        let app = Rc::new(Self {
            window: window.clone(),
            columns: GtkBox::new(Orientation::Horizontal, 8),
            popup_menu: RefCell::new(None),
            sidebar: ListBox::new(),
            bookmarks: RefCell::new(load_bookmarks()),
            dir_stamp: RefCell::new(None),
            watch_rx: RefCell::new(None),
            watch_busy: RefCell::new(false),
            notebook: gtk::Notebook::new(),
            tab_labels: RefCell::new(Vec::new()),
            state: RefCell::new(State {
                tabs: Vec::new(),
                active: 0,
                show_hidden: false,
                recursive: false,
                view: ViewMode::Details,
                sort: SortKey::Name,
                sort_desc: false,
                clipboard: None,
            }),
            list: ListBox::new(),
            path_entry: Entry::new(),
            search: SearchEntry::new(),
            status: Label::new(None),
            rows: RefCell::new(Vec::new()),
            job: RefCell::new(None),
        });

        for (icon, tip) in [
            ("go-previous-symbolic", "Back"),
            ("go-next-symbolic", "Forward"),
            ("go-up-symbolic", "Up"),
            ("go-home-symbolic", "Home"),
            ("view-refresh-symbolic", "Refresh"),
        ] {
            let button = Button::from_icon_name(Some(icon), gtk::IconSize::Button);
            button.set_tooltip_text(Some(tip));
            let app2 = app.clone();
            match tip {
                "Back" => {
                    let app = app2.clone();
                    button.connect_clicked(move |_| app.back());
                }
                "Forward" => {
                    let app = app2.clone();
                    button.connect_clicked(move |_| app.forward());
                }
                "Up" => {
                    let app = app2.clone();
                    button.connect_clicked(move |_| app.up());
                }
                "Home" => {
                    let app = app2.clone();
                    button.connect_clicked(move |_| {
                        let home = app.home();
                        app.navigate(home);
                    });
                }
                _ => {
                    let app = app2.clone();
                    button.connect_clicked(move |_| app.load());
                }
            }
            header.pack_start(&button);
        }

        // header menu (empty-area actions)
        let menu_button = MenuButton::new();
        menu_button.set_image(Some(&Image::from_icon_name(
            Some("open-menu-symbolic"),
            gtk::IconSize::Button,
        )));
        let menu = Menu::new();
        let new_folder_item = MenuItem::with_label("New Folder…");
        {
            let app2 = app.clone();
            new_folder_item.connect_activate(move |_| app2.new_folder());
        }
        menu.append(&new_folder_item);
        let paste_item = MenuItem::with_label("Paste");
        {
            let app2 = app.clone();
            paste_item.connect_activate(move |_| app2.paste());
        }
        menu.append(&paste_item);
        let bookmark_item = MenuItem::with_label("Bookmark This Folder");
        {
            let app2 = app.clone();
            bookmark_item.connect_activate(move |_| app2.add_bookmark());
        }
        menu.append(&bookmark_item);
        let props_item = MenuItem::with_label("Properties");
        {
            let app2 = app.clone();
            props_item.connect_activate(move |_| {
                let cwd = app2.active_tab().cwd;
                app2.properties(&cwd);
            });
        }
        menu.append(&props_item);
        menu.show_all();
        menu_button.set_popup(Some(&menu));
        header.pack_end(&menu_button);

        let new_tab = Button::from_icon_name(Some("tab-new-symbolic"), gtk::IconSize::Button);
        new_tab.set_tooltip_text(Some("New tab"));
        {
            let app2 = app.clone();
            new_tab.connect_clicked(move |_| app2.add_tab());
        }
        header.pack_start(&new_tab);

        let view = gtk::ComboBoxText::new();
        view.append(Some("details"), "Details");
        view.append(Some("icons"), "Icons");
        view.append(Some("compact"), "Compact");
        view.set_active_id(Some("details"));
        {
            let app2 = app.clone();
            view.connect_changed(move |cb| {
                let mode = match cb.active_id().as_deref() {
                    Some("icons") => ViewMode::Icons,
                    Some("compact") => ViewMode::Compact,
                    _ => ViewMode::Details,
                };
                app2.state.borrow_mut().view = mode;
                app2.load();
            });
        }
        header.pack_end(&view);

        // sort menu: name, date modified, file type or size
        let sort_button = MenuButton::new();
        sort_button.set_image(Some(&Image::from_icon_name(
            Some("view-sort-ascending-symbolic"),
            gtk::IconSize::Button,
        )));
        sort_button.set_tooltip_text(Some("Sort"));
        let sort_menu = Menu::new();
        let name_item = gtk::RadioMenuItem::with_label("Name");
        let date_item = gtk::RadioMenuItem::with_label_from_widget(&name_item, Some("Date modified"));
        let type_item = gtk::RadioMenuItem::with_label_from_widget(&name_item, Some("File type"));
        let size_item = gtk::RadioMenuItem::with_label_from_widget(&name_item, Some("Size"));
        let desc_item = gtk::CheckMenuItem::with_label("Descending");
        name_item.set_active(true);
        for (item, key) in [
            (&name_item, SortKey::Name),
            (&date_item, SortKey::Modified),
            (&type_item, SortKey::Type),
            (&size_item, SortKey::Size),
        ] {
            let app2 = app.clone();
            item.connect_toggled(move |item| {
                if item.is_active() {
                    app2.state.borrow_mut().sort = key;
                    app2.load();
                }
            });
            sort_menu.append(item);
        }
        {
            let app2 = app.clone();
            desc_item.connect_toggled(move |item| {
                app2.state.borrow_mut().sort_desc = item.is_active();
                app2.load();
            });
            sort_menu.append(&desc_item);
        }
        sort_menu.show_all();
        sort_button.set_popup(Some(&sort_menu));
        header.pack_end(&sort_button);

        let recursive = gtk::CheckButton::with_label("Subfolders");
        {
            let app2 = app.clone();
            recursive.connect_toggled(move |cb| {
                app2.state.borrow_mut().recursive = cb.is_active();
                app2.load();
            });
        }
        header.pack_end(&recursive);
        let hidden = Button::from_icon_name(Some("view-hidden-symbolic"), gtk::IconSize::Button);
        hidden.set_tooltip_text(Some("Show hidden files"));
        {
            let app2 = app.clone();
            hidden.connect_clicked(move |_| {
                let show = !app2.state.borrow().show_hidden;
                app2.state.borrow_mut().show_hidden = show;
                app2.load();
            });
        }
        header.pack_end(&hidden);
        app.search.set_placeholder_text(Some("Search"));
        app.search.set_width_chars(16);
        header.pack_end(&app.search);
        {
            let app2 = app.clone();
            app.search.connect_search_changed(move |entry| {
                app2.update_tab(|tab| tab.search = entry.text().to_string());
                app2.load();
            });
        }

        let root = GtkBox::new(Orientation::Vertical, 0);
        app.notebook.set_scrollable(true);
        app.notebook.set_show_border(false);
        {
            let app2 = app.clone();
            app.notebook.connect_switch_page(move |_, _, page| {
                if page as usize >= app2.state.borrow().tabs.len() {
                    return;
                }
                app2.state.borrow_mut().active = page as usize;
                let tab = app2.active_tab();
                app2.search.set_text(&tab.search);
                app2.path_entry.set_text(&tab.cwd.display().to_string());
                app2.load();
            });
        }
        root.pack_start(&app.notebook, false, false, 0);
        let path_bar = GtkBox::new(Orientation::Horizontal, 4);
        path_bar.set_border_width(4);
        path_bar.pack_start(&app.path_entry, true, true, 0);
        {
            let app2 = app.clone();
            app.path_entry.connect_activate(move |entry| {
                app2.navigate(PathBuf::from(entry.text()));
            });
        }
        root.pack_start(&path_bar, false, false, 0);

        let body = GtkBox::new(Orientation::Horizontal, 0);
        app.sidebar.set_size_request(245, -1);
        let side_scroll = ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        side_scroll.set_size_request(245, -1);
        side_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        side_scroll.add(&app.sidebar);
        body.pack_start(&side_scroll, false, false, 0);
        body.pack_start(&Separator::new(Orientation::Vertical), false, false, 0);

        app.list.set_selection_mode(SelectionMode::Multiple);
        // single click selects, double click opens
        app.list.set_activate_on_single_click(false);
        {
            let app2 = app.clone();
            app.list.connect_button_press_event(move |list, event| {
                if event.button() != 3 {
                    return glib::Propagation::Proceed;
                }
                if let Some(row) = list.row_at_y(event.position().1 as i32) {
                    let entry = app2.rows.borrow().get(row.index() as usize).cloned();
                    if let Some(entry) = entry {
                        let pos = event.position();
                        app2.show_entry_menu(&entry, list, (pos.0 as i32, pos.1 as i32));
                    }
                    return glib::Propagation::Stop;
                }
                let cwd = app2.active_tab().cwd;
                let mut items: Vec<(String, Box<dyn Fn()>)> = Vec::new();
                let mut add = |label: &str, f: Box<dyn Fn()>| items.push((label.to_string(), f));
                {
                    let app = app2.clone();
                    add("New Folder…", Box::new(move || app.new_folder()));
                }
                {
                    let app = app2.clone();
                    add("Paste", Box::new(move || app.paste()));
                }
                {
                    let list = list.clone();
                    add("Select All", Box::new(move || list.select_all()));
                }
                {
                    let app = app2.clone();
                    add("Refresh", Box::new(move || app.load()));
                }
                if in_trash(&cwd) {
                    let app = app2.clone();
                    add("Empty Trash…", Box::new(move || app.empty_trash()));
                }
                {
                    let dir = cwd.clone();
                    add(
                        "Open Terminal Here",
                        Box::new(move || {
                            let _ = std::process::Command::new("x-terminal-emulator")
                                .current_dir(&dir)
                                .spawn();
                        }),
                    );
                }
                {
                    let app = app2.clone();
                    let cwd = cwd.clone();
                    add("Properties", Box::new(move || app.properties(&cwd)));
                }
                let popover = Popover::new(Some(list));
                popover.set_position(gtk::PositionType::Bottom);
                let pos = event.position();
                popover.set_pointing_to(&gdk::Rectangle::new(
                    pos.0 as i32,
                    pos.1 as i32,
                    1,
                    1,
                ));
                let content = GtkBox::new(Orientation::Vertical, 2);
                content.set_border_width(6);
                for (label, action) in items {
                    let button = Button::with_label(&label);
                    button.set_relief(gtk::ReliefStyle::None);
                    if let Some(child) = button.child() {
                        if let Some(text) = child.downcast_ref::<Label>() {
                            text.set_xalign(0.0);
                        }
                    }
                    let pop = popover.clone();
                    button.connect_clicked(move |_| {
                        pop.popdown();
                        action();
                    });
                    content.add(&button);
                }
                popover.add(&content);
                popover.show_all();
                *app2.popup_menu.borrow_mut() = Some(popover.clone());
                popover.popup();
                glib::Propagation::Stop
            });
        }
        {
            let app2 = app.clone();
            app.list.connect_row_activated(move |_, row| {
                let path = app2
                    .rows
                    .borrow()
                    .get(row.index() as usize)
                    .map(|e| e.path.clone());
                if let Some(path) = path {
                    // rebuilding the list inside this signal would destroy the
                    // row that emitted it - navigate on the next idle instead
                    let app3 = app2.clone();
                    glib::timeout_add_local(Duration::from_millis(0), move || {
                        app3.open(&path);
                        glib::ControlFlow::Break
                    });
                }
            });
        }
        app.list.drag_dest_set(
            gtk::DestDefaults::ALL,
            &[gtk::TargetEntry::new(
                "text/uri-list",
                gtk::TargetFlags::empty(),
                0,
            )],
            gdk::DragAction::COPY,
        );
        {
            let app2 = app.clone();
            app.list.connect_drag_data_received(move |_, _, _, _, data, _info, _time| {
                let paths = uri_paths(data);
                if !paths.is_empty() {
                    let target = app2.active_tab().cwd;
                    app2.start_job(paths, false, target);
                }
            });
        }
        let list_scroll = ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        list_scroll.add(&app.list);
        app.columns.set_border_width(4);
        let header_label = |text: &str, width: i32, align: gtk::Align| {
            let label = Label::new(Some(text));
            label.set_width_chars(width);
            label.set_halign(align);
            label.set_xalign(if align == gtk::Align::End { 1.0 } else { 0.0 });
            label.style_context().add_class("dim-label");
            label
        };
        app.columns
            .pack_start(&header_label("Name", 40, gtk::Align::Start), true, true, 0);
        app.columns
            .pack_start(&header_label("Location", 18, gtk::Align::Start), false, false, 0);
        app.columns
            .pack_start(&header_label("Size", 10, gtk::Align::End), false, false, 0);
        app.columns
            .pack_start(&header_label("Type", 12, gtk::Align::Start), false, false, 0);
        app.columns
            .pack_start(&header_label("Accessed", 17, gtk::Align::Start), false, false, 0);
        let right_pane = GtkBox::new(Orientation::Vertical, 0);
        right_pane.pack_start(&app.columns, false, false, 0);
        right_pane.pack_start(&list_scroll, true, true, 0);
        body.pack_start(&right_pane, true, true, 0);
        root.pack_start(&body, true, true, 0);

        root.pack_start(&Separator::new(Orientation::Horizontal), false, false, 0);
        let status_bar = GtkBox::new(Orientation::Horizontal, 6);
        status_bar.set_border_width(4);
        status_bar.pack_start(&app.status, true, true, 0);
        root.pack_start(&status_bar, false, false, 0);
        window.add(&root);

        window.connect_key_press_event({
            let app2 = app.clone();
            move |_, event| app2.key(event)
        });
        {
            let app = app.clone();
            glib::timeout_add_local(Duration::from_millis(1200), move || {
                {
                    let mut rx = app.watch_rx.borrow_mut();
                    if let Some(receiver) = rx.as_ref() {
                        if let Ok((cwd, stamp)) = receiver.try_recv() {
                            *rx = None;
                            *app.watch_busy.borrow_mut() = false;
                            if cwd == app.active_tab().cwd && stamp != *app.dir_stamp.borrow() {
                                app.load();
                            }
                        }
                    }
                }
                if !*app.watch_busy.borrow() && app.watch_rx.borrow().is_none() {
                    *app.watch_busy.borrow_mut() = true;
                    let cwd = app.active_tab().cwd;
                    let (tx, rx) = std::sync::mpsc::channel();
                    *app.watch_rx.borrow_mut() = Some(rx);
                    std::thread::spawn(move || {
                        let stamp = std::fs::metadata(&cwd).ok().and_then(|m| m.modified().ok());
                        let _ = tx.send((cwd, stamp));
                    });
                }
                glib::ControlFlow::Continue
            });
        }
        window.show_all();
        app.add_tab();
        app.rebuild_sidebar();
        app
    }

    fn rebuild_sidebar(self: &Rc<Self>) {
        for child in self.sidebar.children() {
            self.sidebar.remove(&child);
        }

        let header = |title: &str| {
            let row = ListBoxRow::new();
            row.set_activatable(false);
            row.set_selectable(false);
            let label = Label::new(Some(title));
            label.set_xalign(0.0);
            label.set_margin_start(4);
            label.set_margin_top(8);
            label.style_context().add_class("dim-label");
            row.add(&label);
            self.sidebar.add(&row);
        };

        let add = |label: &str, icon: &str, path: Option<PathBuf>, removable: bool, app: Rc<Self>| {
            let row = ListBoxRow::new();
            row.set_activatable(false);
            row.set_size_request(-1, 28);
            let line = GtkBox::new(Orientation::Horizontal, 2);
            let button = Button::new();
            button.set_relief(gtk::ReliefStyle::None);
            let inner = GtkBox::new(Orientation::Horizontal, 8);
            inner.pack_start(
                &Image::from_icon_name(Some(icon), gtk::IconSize::Menu),
                false,
                false,
                0,
            );
            let text = Label::new(Some(label));
            text.set_xalign(0.0);
            text.set_halign(gtk::Align::Start);
            text.set_ellipsize(gtk::pango::EllipsizeMode::End);
            inner.pack_start(&text, true, true, 0);
            button.add(&inner);
            line.pack_start(&button, true, true, 0);
            if removable {
                let close = Button::from_icon_name(Some("window-close-symbolic"), gtk::IconSize::Menu);
                close.set_relief(gtk::ReliefStyle::None);
                let app2 = app.clone();
                let path2 = path.clone().unwrap_or_default();
                close.connect_clicked(move |_| app2.remove_bookmark(&path2));
                line.pack_start(&close, false, false, 0);
            }
            row.add(&line);
            app.sidebar.add(&row);
            if let Some(path) = path {
                let app2 = app.clone();
                button.connect_clicked(move |_| app2.navigate(path.clone()));
            }
            button
        };

        header("Places");
        for (label, path) in fsops::places() {
            add(&label, "folder", Some(path), false, self.clone());
        }
        {
            let files = trash_root().join("files");
            let _ = std::fs::create_dir_all(&files);
            add("Trash", "user-trash", Some(files), false, self.clone());
        }

        header("Bookmarks");
        for path in self.bookmarks.borrow().iter() {
            let label = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| path.display().to_string());
            add(&label, "user-bookmarks", Some(path.clone()), true, self.clone());
        }

        header("Devices");
        for device in list_devices() {
            let row = add(
                &device.label,
                "drive-harddisk",
                device.mountpoint.clone(),
                false,
                self.clone(),
            );
            row.set_tooltip_text(Some(&format!(
                "{} · {} · {}{}",
                device.path,
                device.fstype,
                device.size,
                if device.mountpoint.is_none() { " · not mounted" } else { "" }
            )));
            if device.mountpoint.is_none() {
                // mount it, then refresh and open the new mount point
                let app2 = self.clone();
                let path = device.path.clone();
                let mount_path = path.clone();
                row.connect_clicked(move |_| {
                    let _ = std::process::Command::new("udisksctl")
                        .args(["mount", "-b", &mount_path])
                        .spawn();
                    let app3 = app2.clone();
                    let dev = mount_path.clone();
                    glib::timeout_add_local(Duration::from_millis(1500), move || {
                        app3.rebuild_sidebar();
                        if let Some(mp) = mountpoint_of(&dev) {
                            app3.navigate(mp);
                        }
                        glib::ControlFlow::Break
                    });
                });
                let _ = path;
            }
        }
        // one click on a place/device navigates, no double click needed
        self.sidebar.set_activate_on_single_click(true);
        self.sidebar.show_all();
    }

    fn add_bookmark(self: &Rc<Self>) {
        let cwd = self.active_tab().cwd;
        if !self.bookmarks.borrow().contains(&cwd) {
            self.bookmarks.borrow_mut().push(cwd);
            save_bookmarks(&self.bookmarks.borrow());
            self.rebuild_sidebar();
        }
    }

    fn remove_bookmark(self: &Rc<Self>, path: &PathBuf) {
        self.bookmarks.borrow_mut().retain(|p| p != path);
        save_bookmarks(&self.bookmarks.borrow());
        self.rebuild_sidebar();
    }

    fn home(&self) -> PathBuf {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"))
    }

    fn active_tab(&self) -> TabState {
        let home = self.home();
        let state = self.state.borrow();
        state.tabs.get(state.active).cloned().unwrap_or(TabState {
            cwd: home.clone(),
            history: vec![home],
            index: 0,
            search: String::new(),
        })
    }

    fn update_tab(&self, f: impl FnOnce(&mut TabState)) {
        let mut state = self.state.borrow_mut();
        let active = state.active;
        if let Some(tab) = state.tabs.get_mut(active) {
            f(tab);
        }
    }

    fn update_tab_label(&self) {
        let name = {
            let state = self.state.borrow();
            let tab = &state.tabs[state.active];
            tab.cwd
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "/".to_string())
        };
        let labels = self.tab_labels.borrow();
        if let Some(label) = labels.get(self.state.borrow().active) {
            label.set_text(&name);
        }
    }

    fn navigate(self: &Rc<Self>, path: PathBuf) {
        let path = if path.is_dir() {
            path
        } else {
            path.parent().map(|p| p.to_path_buf()).unwrap_or(path)
        };
        if !path.is_dir() {
            return;
        }
        let mut changed = false;
        self.update_tab(|tab| {
            if path != tab.cwd {
                tab.history.truncate(tab.index + 1);
                tab.history.push(path.clone());
                tab.index = tab.history.len() - 1;
                tab.cwd = path;
                tab.search.clear();
                changed = true;
            }
        });
        if changed {
            self.search.set_text("");
            self.update_tab_label();
            self.load();
        }
    }

    fn add_tab(self: &Rc<Self>) {
        let home = self.home();
        let label = Label::new(Some("Home"));
        let close = Button::from_icon_name(Some("window-close-symbolic"), gtk::IconSize::Menu);
        close.set_relief(gtk::ReliefStyle::None);
        let label_box = GtkBox::new(Orientation::Horizontal, 4);
        label_box.pack_start(&label, true, true, 0);
        label_box.pack_start(&close, false, false, 0);
        let page = GtkBox::new(Orientation::Vertical, 0);
        let index = self.notebook.append_page(&page, Some(&label_box));
        self.tab_labels.borrow_mut().push(label);
        {
            let app = self.clone();
            let page = page.clone();
            close.connect_clicked(move |_| {
                if let Some(number) = app.notebook.page_num(&page) {
                    app.close_tab(number);
                }
            });
        }
        {
            let mut state = self.state.borrow_mut();
            state.tabs.push(TabState {
                cwd: home.clone(),
                history: vec![home],
                index: 0,
                search: String::new(),
            });
            state.active = state.tabs.len() - 1;
        }
        self.notebook.set_current_page(Some(index));
        self.notebook.show_all();
        self.search.set_text("");
        self.update_tab_label();
        self.load();
    }

    fn close_tab(self: &Rc<Self>, index: u32) {
        if self.state.borrow().tabs.len() <= 1 {
            return;
        }
        self.notebook.remove_page(Some(index));
        self.tab_labels.borrow_mut().remove(index as usize);
        {
            let mut state = self.state.borrow_mut();
            state.tabs.remove(index as usize);
            if state.active >= state.tabs.len() {
                state.active = state.tabs.len() - 1;
            }
        }
        let tab = self.active_tab();
        self.search.set_text(&tab.search);
        self.path_entry.set_text(&tab.cwd.display().to_string());
        self.load();
    }

    fn move_history(self: &Rc<Self>, delta: isize) {
        let mut moved = false;
        self.update_tab(|tab| {
            let next = tab.index as isize + delta;
            if next < 0 || next >= tab.history.len() as isize {
                return;
            }
            tab.index = next as usize;
            tab.cwd = tab.history[tab.index].clone();
            moved = true;
        });
        if moved {
            self.update_tab_label();
            self.load();
        }
    }

    fn back(self: &Rc<Self>) {
        self.move_history(-1);
    }

    fn forward(self: &Rc<Self>) {
        self.move_history(1);
    }

    fn up(self: &Rc<Self>) {
        let cwd = self.active_tab().cwd;
        if let Some(parent) = cwd.parent() {
            self.navigate(parent.to_path_buf());
        }
    }

    fn open(self: &Rc<Self>, path: &PathBuf) {
        if path.is_dir() {
            self.navigate(path.clone());
        } else if let Err(e) = fsops::open_with_system(path) {
            self.show_error(&format!("cannot open: {e}"));
        }
    }

    fn load(self: &Rc<Self>) {
        if self.state.borrow().tabs.is_empty() {
            return;
        }
        let (cwd, hidden, query) = {
            let state = self.state.borrow();
            let tab = &state.tabs[state.active];
            (
                tab.cwd.clone(),
                state.show_hidden,
                tab.search.to_lowercase(),
            )
        };
        let recursive = self.state.borrow().recursive;
        let entries: Vec<FsEntry> = if !query.is_empty() && recursive {
            fsops::search_recursive(&cwd, &query, hidden, 2000)
        } else {
            let all = match fsops::read_dir(&cwd, hidden) {
                Ok(entries) => entries,
                Err(e) => {
                    self.status.set_text(&format!("{cwd:?}: {e}"));
                    return;
                }
            };
            all.into_iter()
                .filter(|e| query.is_empty() || e.name.to_lowercase().contains(&query))
                .collect()
        };
        {
            let state = self.state.borrow();
            let (key, desc) = (state.sort, state.sort_desc);
            let mut entries = entries;
            entries.sort_by(|a, b| {
                use std::cmp::Ordering as Cmp;
                // folders always come first, then the chosen key
                let folder = b.is_dir.cmp(&a.is_dir);
                if folder != Cmp::Equal {
                    return folder;
                }
                let order = match key {
                    SortKey::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                    SortKey::Modified => a.modified.cmp(&b.modified),
                    SortKey::Type => type_key(a).cmp(&type_key(b)),
                    SortKey::Size => a.size.cmp(&b.size),
                };
                let order = order.then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                if desc {
                    order.reverse()
                } else {
                    order
                }
            });
            for row in self.list.children() {
                self.list.remove(&row);
            }
            for entry in &entries {
                self.list.add(&self.build_row(entry));
            }
            self.columns
                .set_visible(self.state.borrow().view == ViewMode::Details);
            *self.dir_stamp.borrow_mut() =
                std::fs::metadata(&cwd).ok().and_then(|m| m.modified().ok());
            self.path_entry.set_text(&cwd.display().to_string());
            self.status.set_text(&format!("{} items", entries.len()));
            *self.rows.borrow_mut() = entries;
            self.list.show_all();
        }
    }

    fn build_row(self: &Rc<Self>, entry: &FsEntry) -> ListBoxRow {
        let row = ListBoxRow::new();
        let view = self.state.borrow().view;
        let line = GtkBox::new(Orientation::Horizontal, 8);
        line.set_border_width(match view {
            ViewMode::Compact => 1,
            _ => 4,
        });
        let image = Image::from_icon_name(Some(entry_icon(entry)), gtk::IconSize::LargeToolbar);
        image.set_pixel_size(match view {
            ViewMode::Details => 24,
            ViewMode::Icons => 48,
            ViewMode::Compact => 16,
        });
        line.pack_start(&image, false, false, 0);
        let name = Label::new(Some(&entry.name));
        name.set_xalign(0.0);
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        name.set_hexpand(true);
        line.pack_start(&name, true, true, 0);
        if view == ViewMode::Details {
            let searching = !self.search.text().is_empty();
            let location = Label::new(Some(&if searching {
                entry
                    .path
                    .parent()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default()
            } else {
                String::new()
            }));
            location.set_width_chars(18);
            location.set_xalign(0.0);
            location.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            location.style_context().add_class("dim-label");
            line.pack_start(&location, false, false, 0);

            let size = Label::new(Some(&if entry.is_dir {
                String::new()
            } else {
                human_size(entry.size)
            }));
            size.set_width_chars(10);
            size.set_xalign(1.0);
            line.pack_start(&size, false, false, 0);

            let kind = Label::new(Some(&type_label(entry)));
            kind.set_width_chars(12);
            kind.set_xalign(0.0);
            line.pack_start(&kind, false, false, 0);

            let accessed = Label::new(Some(&entry.accessed.map(format_time).unwrap_or_default()));
            accessed.set_width_chars(17);
            accessed.set_xalign(0.0);
            accessed.style_context().add_class("dim-label");
            line.pack_start(&accessed, false, false, 0);
        }
        row.add(&line);

        let app = self.clone();
        let path = entry.path.clone();
        row.drag_source_set(
            gdk::ModifierType::BUTTON1_MASK,
            &[gtk::TargetEntry::new(
                "text/uri-list",
                gtk::TargetFlags::empty(),
                0,
            )],
            gdk::DragAction::COPY,
        );
        {
            let app = app.clone();
            let path = path.clone();
            row.connect_drag_data_get(move |_, _, data, _info, _| {
                let selected: Vec<PathBuf> =
                    app.selected_all().into_iter().map(|e| e.path).collect();
                let paths = if selected.contains(&path) {
                    selected
                } else {
                    vec![path.clone()]
                };
                let uris: Vec<String> = paths
                    .iter()
                    .filter_map(|p| glib::filename_to_uri(p, None).ok().map(|u| u.to_string()))
                    .collect();
                let refs: Vec<&str> = uris.iter().map(|u| u.as_str()).collect();
                data.set_uris(&refs);
            });
        }
        if entry.is_dir {
            row.drag_dest_set(
                gtk::DestDefaults::ALL,
                &[gtk::TargetEntry::new(
                    "text/uri-list",
                    gtk::TargetFlags::empty(),
                    0,
                )],
                gdk::DragAction::COPY,
            );
            let app = app.clone();
            let target = entry.path.clone();
            row.connect_drag_data_received(move |_, _, _, _, data, _info, _time| {
                let paths = uri_paths(data);
                if !paths.is_empty() {
                    app.start_job(paths, false, target.clone());
                }
            });
        }
        row
    }

    fn popup_items(
        &self,
        items: Vec<(String, Box<dyn Fn()>)>,
        parent: &impl IsA<gtk::Widget>,
        at: (i32, i32),
    ) {
        let popover = Popover::new(Some(parent));
        popover.set_position(gtk::PositionType::Bottom);
        popover.set_pointing_to(&gdk::Rectangle::new(at.0, at.1, 1, 1));
        let content = GtkBox::new(Orientation::Vertical, 2);
        content.set_border_width(6);
        for (label, action) in items {
            let button = Button::with_label(&label);
            button.set_relief(gtk::ReliefStyle::None);
            // fill the whole popover width so the clickable area reaches the
            // right border, but keep the text left-aligned
            if let Some(child) = button.child() {
                if let Some(text) = child.downcast_ref::<Label>() {
                    text.set_xalign(0.0);
                }
            }
            let pop = popover.clone();
            button.connect_clicked(move |_| {
                pop.popdown();
                action();
            });
            content.add(&button);
        }
        popover.add(&content);
        popover.show_all();
        *self.popup_menu.borrow_mut() = Some(popover.clone());
        popover.popup();
    }

    fn show_entry_menu(self: &Rc<Self>, entry: &FsEntry, parent: &impl IsA<gtk::Widget>, at: (i32, i32)) {
        let path = entry.path.clone();
        let selected: Vec<PathBuf> = self.selected_all().into_iter().map(|e| e.path).collect();
        let targets = if selected.contains(&path) {
            selected
        } else {
            vec![path.clone()]
        };
        let mut items: Vec<(String, Box<dyn Fn()>)> = Vec::new();
        let mut add = |label: &str, f: Box<dyn Fn()>| items.push((label.to_string(), f));
        {
            let app = self.clone();
            let path = path.clone();
            add("Open", Box::new(move || app.open(&path)));
        }
        if !in_trash(&path) {
            let app = self.clone();
            let path = path.clone();
            add("Rename…", Box::new(move || app.rename(&path)));
        }
        {
            let app = self.clone();
            let targets = targets.clone();
            add(
                "Copy",
                Box::new(move || app.set_clipboard(targets.clone(), false)),
            );
        }
        if !in_trash(&path) {
            let app = self.clone();
            let targets = targets.clone();
            add("Cut", Box::new(move || app.set_clipboard(targets.clone(), true)));
            let app = self.clone();
            add("Paste", Box::new(move || app.paste()));
        }
        {
            let app = self.clone();
            let path = path.clone();
            add(
                "Duplicate",
                Box::new(move || {
                    if let Some(parent) = path.parent() {
                        app.start_job(vec![path.clone()], false, parent.to_path_buf());
                    }
                }),
            );
        }
        {
            let path = path.clone();
            add(
                "Open in Terminal",
                Box::new(move || {
                    let dir = if path.is_dir() {
                        path.clone()
                    } else {
                        path.parent().map(|p| p.to_path_buf()).unwrap_or_default()
                    };
                    let _ = std::process::Command::new("x-terminal-emulator")
                        .current_dir(dir)
                        .spawn();
                }),
            );
        }
        if in_trash(&path) {
            let app = self.clone();
            let targets = targets.clone();
            add(
                "Restore",
                Box::new(move || {
                    for path in &targets {
                        if let Err(e) = restore_from_trash(path) {
                            app.show_error(&e);
                            break;
                        }
                    }
                    app.load();
                }),
            );
        } else {
            let app = self.clone();
            let targets = targets.clone();
            add(
                "Move to Trash",
                Box::new(move || {
                    for path in &targets {
                        if let Err(e) = fsops::move_to_trash(path) {
                            app.show_error(&e);
                            break;
                        }
                    }
                    app.load();
                }),
            );
        }
        {
            let app = self.clone();
            let path = path.clone();
            add(
                "Delete Permanently…",
                Box::new(move || {
                    let dialog = gtk::MessageDialog::new(
                        Some(&app.window),
                        gtk::DialogFlags::MODAL,
                        gtk::MessageType::Warning,
                        gtk::ButtonsType::OkCancel,
                        "Delete permanently? This cannot be undone.",
                    );
                    if dialog.run() == gtk::ResponseType::Ok {
                        if let Err(e) = fsops::remove_any(&path) {
                            app.show_error(&e.to_string());
                        }
                        app.load();
                    }
                    dialog.close();
                }),
            );
        }
        {
            let app = self.clone();
            let path = path.clone();
            add("Properties", Box::new(move || app.properties(&path)));
        }
        self.popup_items(items, parent, at);
    }

    fn set_clipboard(&self, paths: Vec<PathBuf>, cut: bool) {
        self.state.borrow_mut().clipboard = Some((paths, cut));
        self.status.set_text(if cut { "Cut" } else { "Copied" });
    }

    fn show_error(&self, text: &str) {
        let dialog = gtk::MessageDialog::new(
            Some(&self.window),
            gtk::DialogFlags::MODAL,
            gtk::MessageType::Error,
            gtk::ButtonsType::Close,
            text,
        );
        dialog.connect_response(|dialog, _| dialog.close());
        dialog.show();
    }

    fn key(self: &Rc<Self>, event: &gdk::EventKey) -> glib::Propagation {
        if let Some(focus) = self.window.focused_widget() {
            if focus.is::<Entry>() || focus.is::<SearchEntry>() {
                return glib::Propagation::Proceed;
            }
        }
        let ctrl = event.state().contains(gdk::ModifierType::CONTROL_MASK);
        let shift = event.state().contains(gdk::ModifierType::SHIFT_MASK);
        let keyval = event.keyval();
        use gdk::keys::constants as k;
        if ctrl && shift && keyval == k::t {
            self.add_tab();
            return glib::Propagation::Stop;
        }
        if ctrl && shift && keyval == k::w {
            if let Some(page) = self.notebook.current_page() {
                self.close_tab(page);
            }
            return glib::Propagation::Stop;
        }
        if ctrl && keyval == k::Tab {
            let count = self.state.borrow().tabs.len() as u32;
            if count > 1 {
                let current = self.notebook.current_page().unwrap_or(0);
                self.notebook.set_current_page(Some((current + 1) % count));
            }
            return glib::Propagation::Stop;
        }
        if ctrl {
            match keyval {
                k::c => {
                    let paths: Vec<PathBuf> =
                        self.selected_all().into_iter().map(|e| e.path).collect();
                    if !paths.is_empty() {
                        self.set_clipboard(paths, false);
                    }
                    return glib::Propagation::Stop;
                }
                k::x => {
                    let paths: Vec<PathBuf> =
                        self.selected_all().into_iter().map(|e| e.path).collect();
                    if !paths.is_empty() {
                        self.set_clipboard(paths, true);
                    }
                    return glib::Propagation::Stop;
                }
                k::v => {
                    self.paste();
                    return glib::Propagation::Stop;
                }
                k::h => {
                    let show = !self.state.borrow().show_hidden;
                    self.state.borrow_mut().show_hidden = show;
                    self.load();
                    return glib::Propagation::Stop;
                }
                k::l => {
                    self.path_entry.grab_focus();
                    return glib::Propagation::Stop;
                }
                k::f => {
                    self.search.grab_focus();
                    return glib::Propagation::Stop;
                }
                _ => {}
            }
        }
        match keyval {
            k::Delete => {
                let trashed = in_trash(&self.active_tab().cwd);
                let mut failed = None;
                for entry in self.selected_all() {
                    // inside the trash, Delete means "delete for good"
                    let result = if trashed {
                        fsops::remove_any(&entry.path).map_err(|e| e.to_string())
                    } else {
                        fsops::move_to_trash(&entry.path)
                    };
                    if let Err(e) = result {
                        failed = Some(e);
                        break;
                    }
                }
                if let Some(e) = failed {
                    self.show_error(&e);
                }
                self.load();
                glib::Propagation::Stop
            }
            k::F2 => {
                if let Some(entry) = self.selected() {
                    self.rename(&entry.path);
                }
                glib::Propagation::Stop
            }
            k::F5 => {
                self.load();
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    }

    fn selected_all(&self) -> Vec<FsEntry> {
        let rows = self.rows.borrow();
        self.list
            .selected_rows()
            .iter()
            .filter_map(|row| rows.get(row.index() as usize).cloned())
            .collect()
    }

    fn selected(&self) -> Option<FsEntry> {
        self.selected_all().into_iter().next()
    }

    fn paste(self: &Rc<Self>) {
        let Some((paths, cut)) = self.state.borrow().clipboard.clone() else {
            return;
        };
        let target = self.active_tab().cwd;
        self.start_job(paths, cut, target);
    }

    fn start_job(self: &Rc<Self>, paths: Vec<PathBuf>, cut: bool, target: PathBuf) {
        if self.job.borrow().is_some() {
            self.status.set_text("a file operation is already running");
            return;
        }
        if paths.is_empty() {
            return;
        }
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

        let dialog = Dialog::new();
        dialog.set_title("Copying");
        dialog.set_transient_for(Some(&self.window));
        dialog.set_modal(true);
        dialog.set_default_size(520, 140);
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        let bar = ProgressBar::new();
        let label = Label::new(Some("Starting…"));
        let eta = Label::new(Some("estimating…"));
        label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        let content = dialog.content_area();
        content.set_spacing(8);
        content.pack_start(&label, false, false, 0);
        content.pack_start(&bar, false, false, 0);
        content.pack_start(&eta, false, false, 0);
        dialog.show_all();
        {
            let progress = progress.clone();
            dialog.connect_response(move |dialog, _| {
                progress.cancel.store(true, Ordering::Relaxed);
                dialog.close();
            });
        }
        *self.job.borrow_mut() = Some(Job {
            progress,
            rx,
            dialog,
            bar,
            label,
            eta,
            cut,
            last_sample: std::time::Instant::now(),
            last_bytes: 0,
            rate: 0.0,
        });
        let app = self.clone();
        glib::timeout_add_local(Duration::from_millis(150), move || app.poll_job());
    }

    fn poll_job(self: &Rc<Self>) -> glib::ControlFlow {
        let mut done = None;
        {
            if let Some(job) = self.job.borrow_mut().as_mut() {
                let now = std::time::Instant::now();
                let elapsed = now.duration_since(job.last_sample).as_secs_f64();
                let bytes = job.progress.bytes.load(Ordering::Relaxed);
                if elapsed >= 0.5 {
                    let instant = bytes.saturating_sub(job.last_bytes) as f64 / elapsed;
                    job.rate = if job.rate <= 0.0 {
                        instant
                    } else {
                        job.rate * 0.7 + instant * 0.3
                    };
                    job.last_sample = now;
                    job.last_bytes = bytes;
                }
                let total = job.progress.total_bytes.load(Ordering::Relaxed);
                job.bar.set_fraction(job.progress.fraction() as f64);
                job.label.set_text(&format!(
                    "{}  {} / {}",
                    job.progress.current_name(),
                    human_size(bytes),
                    human_size(total)
                ));
                if job.rate > 1024.0 {
                    job.eta.set_text(&format!(
                        "{}/s  ·  ~{} left",
                        human_size(job.rate as u64),
                        format_duration((total.saturating_sub(bytes) as f64 / job.rate) as u64)
                    ));
                } else {
                    job.eta.set_text("estimating…");
                }
                if let Ok(result) = job.rx.try_recv() {
                    done = Some(result);
                }
            }
        }
        if let Some(result) = done {
            let job = self.job.borrow_mut().take().unwrap();
            job.dialog.close();
            match result {
                Ok(()) => {
                    if job.cut {
                        self.state.borrow_mut().clipboard = None;
                    }
                    self.load();
                }
                Err(e) => self.show_error(&format!("copy failed: {e}")),
            }
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    }

    fn rename(&self, path: &PathBuf) {
        let dialog = Dialog::new();
        dialog.set_title("Rename");
        dialog.set_transient_for(Some(&self.window));
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        dialog.add_button("Rename", gtk::ResponseType::Ok);
        let entry = Entry::new();
        entry.set_text(
            &path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
        );
        dialog.content_area().pack_start(&entry, false, false, 0);
        dialog.show_all();
        let path = path.clone();
        let window = self.window.clone();
        dialog.connect_response(move |dialog, response| {
            if response == gtk::ResponseType::Ok {
                let name = entry.text().to_string();
                if !name.is_empty() {
                    let dest = path.with_file_name(name);
                    if let Err(e) = std::fs::rename(&path, &dest) {
                        let msg = gtk::MessageDialog::new(
                            Some(&window),
                            gtk::DialogFlags::MODAL,
                            gtk::MessageType::Error,
                            gtk::ButtonsType::Close,
                            &format!("rename failed: {e}"),
                        );
                        msg.connect_response(|msg, _| msg.close());
                        msg.show();
                    }
                }
            }
            dialog.close();
        });
    }

    fn new_folder(self: &Rc<Self>) {
        let dialog = Dialog::new();
        dialog.set_title("New Folder");
        dialog.set_transient_for(Some(&self.window));
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        dialog.add_button("Create", gtk::ResponseType::Ok);
        let entry = Entry::new();
        entry.set_text("New Folder");
        dialog.content_area().pack_start(&entry, false, false, 0);
        dialog.show_all();
        let app = self.clone();
        dialog.connect_response(move |dialog, response| {
            if response == gtk::ResponseType::Ok {
                let name = entry.text().to_string();
                let cwd = app.active_tab().cwd;
                match std::fs::create_dir(cwd.join(&name)) {
                    Ok(()) => app.load(),
                    Err(e) => app.show_error(&format!("cannot create folder: {e}")),
                }
            }
            dialog.close();
        });
    }

    fn empty_trash(self: &Rc<Self>) {
        let dialog = gtk::MessageDialog::new(
            Some(&self.window),
            gtk::DialogFlags::MODAL,
            gtk::MessageType::Warning,
            gtk::ButtonsType::OkCancel,
            "Delete everything in the trash permanently?",
        );
        let app = self.clone();
        dialog.connect_response(move |dialog, response| {
            if response == gtk::ResponseType::Ok {
                if let Err(e) = purge_trash() {
                    app.show_error(&e);
                }
                app.load();
            }
            dialog.close();
        });
        dialog.show_all();
    }

    fn properties(self: &Rc<Self>, path: &PathBuf) {
        // metadata can take a while on a slow mount: compute it off the UI thread
        let (tx, rx) = std::sync::mpsc::channel::<FileInfo>();
        let target = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send(fsops::info(&target));
        });
        let app = self.clone();
        let path = path.clone();
        glib::timeout_add_local(Duration::from_millis(150), move || {
            match rx.try_recv() {
                Ok(info) => {
                    // build the whole dialog once, with the data already there
                    app.properties_dialog(&path, &info);
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    glib::ControlFlow::Break
                }
            }
        });
    }

    fn properties_dialog(&self, path: &PathBuf, info: &FileInfo) {
        let dialog = Dialog::new();
        dialog.set_title("Properties");
        dialog.set_transient_for(Some(&self.window));
        dialog.set_default_size(560, 480);
        dialog.add_button("Close", gtk::ResponseType::Close);
        dialog.connect_response(|dialog, _| dialog.close());
        let content = dialog.content_area();
        let title = Label::new(None);
        title.set_markup(&format!(
            "<b>{}</b>",
            glib::markup_escape_text(&path.display().to_string())
        ));
        title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        content.pack_start(&title, false, false, 0);

        content.set_border_width(10);
        content.set_spacing(6);
        content.pack_start(&Separator::new(Orientation::Horizontal), false, false, 0);

        let mut general: Vec<(&str, String)> = vec![
            ("Path", info.path.display().to_string()),
            ("Type", info.kind.clone()),
        ];
        if !info.mime.is_empty() {
            general.push(("MIME type", info.mime.clone()));
        }
        general.push((
            "Size",
            format!("{} ({} bytes)", human_size(info.size), info.size),
        ));
        if let Some(items) = info.items {
            general.push(("Contains", format!("{items} items")));
        }
        if let Some(total) = info.total_size {
            general.push((
                "Capacity",
                format!(
                    "{}{} · {} entries",
                    human_size(total),
                    if info.truncated { " (at least)" } else { "" },
                    info.total_items.unwrap_or(0)
                ),
            ));
        }
        if let Some(t) = info.modified {
            general.push(("Modified", format_time(t)));
        }
        if let Some(t) = info.accessed {
            general.push(("Accessed", format_time(t)));
        }
        if let Some(t) = info.created {
            general.push(("Created", format_time(t)));
        }

        let permissions = vec![
            (
                "Permissions",
                format!("{} ({:04o})", mode_string(info.mode), info.mode & 0o7777),
            ),
            ("Owner", format!("{} ({})", info.owner, info.uid)),
            ("Group", format!("{} ({})", info.group, info.gid)),
        ];

        let mut filesystem = vec![
            ("Inode", info.inode.to_string()),
            ("Links", info.nlink.to_string()),
            ("Device", info.dev.to_string()),
        ];
        if let Some(target) = &info.target {
            filesystem.push(("Target", target.display().to_string()));
        }

        for (heading, rows) in [
            ("General", general),
            ("Permissions", permissions),
            ("Filesystem", filesystem),
        ] {
            let head = Label::new(None);
            head.set_markup(&format!("<b>{heading}</b>"));
            head.set_halign(gtk::Align::Start);
            head.set_margin_top(8);
            content.pack_start(&head, false, false, 0);
            let grid = Grid::new();
            grid.set_column_spacing(18);
            grid.set_row_spacing(6);
            for (label, value) in rows {
                let l = Label::new(Some(label));
                l.set_halign(gtk::Align::Start);
                l.set_valign(gtk::Align::Start);
                l.style_context().add_class("dim-label");
                grid.add(&l);
                let v = Label::new(Some(&value));
                v.set_selectable(true);
                v.set_halign(gtk::Align::Start);
                v.set_line_wrap(true);
                grid.add(&v);
            }
            content.pack_start(&grid, false, false, 0);
        }
        dialog.show_all();
    }
}

fn main() {
    let application = Application::builder()
        .application_id("org.oulinux.FileManagerGtk")
        .build();
    application.connect_activate(|application| {
        let app = App::new(application);
        // testing hook: open the Properties dialog straight away
        if let Some(path) = std::env::var_os("OU_FM_PROPERTIES") {
            let app2 = app.clone();
            let path = PathBuf::from(path);
            glib::timeout_add_local(Duration::from_millis(300), move || {
                app2.properties(&path);
                glib::ControlFlow::Break
            });
        }
    });
    application.run();
}

#[cfg(test)]
mod tests {
    use super::percent_decode;

    #[test]
    fn decodes_trash_info_paths() {
        assert_eq!(percent_decode("/home/me/a%20file.txt"), "/home/me/a file.txt");
        assert_eq!(percent_decode("/home/me/100%25.txt"), "/home/me/100%.txt");
        assert_eq!(percent_decode("/plain/path"), "/plain/path");
        assert_eq!(percent_decode("/broken%2"), "/broken%2");
    }
}
