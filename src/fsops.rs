//! Filesystem operations for OU File Manager, kept free of UI code so they
//! can be unit-tested.

use std::fs;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Debug)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
}

impl Entry {
    pub fn from_path(path: PathBuf) -> Self {
        let meta = fs::symlink_metadata(&path).ok();
        let is_symlink = meta.as_ref().map(|m| m.file_type().is_symlink()).unwrap_or(false);
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let modified = meta.as_ref().and_then(|m| m.modified().ok());
        let accessed = meta.as_ref().and_then(|m| m.accessed().ok());
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        Self {
            path,
            name,
            is_dir,
            is_symlink,
            size,
            modified,
            accessed,
        }
    }
}

/// Shared progress counters for a background copy/move.
#[derive(Clone, Default)]
pub struct CopyProgress {
    pub bytes: Arc<AtomicU64>,
    pub total_bytes: Arc<AtomicU64>,
    pub files: Arc<AtomicU64>,
    pub total_files: Arc<AtomicU64>,
    pub current: Arc<Mutex<String>>,
    pub cancel: Arc<AtomicBool>,
}

impl CopyProgress {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn set_current(&self, name: &str) {
        if let Ok(mut current) = self.current.lock() {
            current.clear();
            current.push_str(name);
        }
    }

    pub fn current_name(&self) -> String {
        self.current.lock().map(|c| c.clone()).unwrap_or_default()
    }

    pub fn fraction(&self) -> f32 {
        let total = self.total_bytes.load(Ordering::Relaxed);
        if total == 0 {
            0.0
        } else {
            (self.bytes.load(Ordering::Relaxed) as f32 / total as f32).clamp(0.0, 1.0)
        }
    }

    fn add_bytes(&self, n: u64) {
        self.bytes.fetch_add(n, Ordering::Relaxed);
    }
}

fn cancelled_error() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}

fn measure_walk(path: &Path, progress: &CopyProgress) {
    if progress.cancelled() {
        return;
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    progress.total_files.fetch_add(1, Ordering::Relaxed);
    if meta.is_dir() {
        if let Ok(entries) = fs::read_dir(path) {
            for item in entries.flatten() {
                measure_walk(&item.path(), progress);
            }
        }
    } else if !meta.file_type().is_symlink() {
        progress.total_bytes.fetch_add(meta.len(), Ordering::Relaxed);
    }
}

/// Fill the total counters before a copy starts.
pub fn measure_paths(paths: &[PathBuf], progress: &CopyProgress) {
    for path in paths {
        measure_walk(path, progress);
    }
}

fn copy_file_progress(src: &Path, dst: &Path, progress: &CopyProgress) -> io::Result<()> {
    let mut input = fs::File::open(src)?;
    let mut output = fs::File::create(dst)?;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        if progress.cancelled() {
            return Err(cancelled_error());
        }
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        output.write_all(&buf[..n])?;
        progress.add_bytes(n as u64);
    }
    output.flush()?;
    let perms = input.metadata()?.permissions();
    fs::set_permissions(dst, perms)?;
    Ok(())
}

fn copy_recursive_progress(src: &Path, dst: &Path, progress: &CopyProgress) -> io::Result<()> {
    if progress.cancelled() {
        return Err(cancelled_error());
    }
    let meta = fs::symlink_metadata(src)?;
    let kind = meta.file_type();
    if kind.is_dir() {
        fs::create_dir_all(dst)?;
        for item in fs::read_dir(src)? {
            let item = item?;
            copy_recursive_progress(&item.path(), &dst.join(item.file_name()), progress)?;
        }
        let _ = fs::set_permissions(dst, meta.permissions());
    } else if kind.is_symlink() {
        let target = fs::read_link(src)?;
        let _ = fs::remove_file(dst);
        std::os::unix::fs::symlink(target, dst)?;
        progress.files.fetch_add(1, Ordering::Relaxed);
    } else if kind.is_file() {
        progress.set_current(&src.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
        copy_file_progress(src, dst, progress)?;
        progress.files.fetch_add(1, Ordering::Relaxed);
    } else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("cannot copy special file {}", src.display()),
        ));
    }
    Ok(())
}

/// `paste` with progress reporting and cancellation.
pub fn paste_with_progress(
    paths: &[PathBuf],
    target_dir: &Path,
    cut: bool,
    progress: &CopyProgress,
) -> io::Result<Vec<PathBuf>> {
    let mut done = Vec::new();
    let target_canon = fs::canonicalize(target_dir).unwrap_or_else(|_| target_dir.to_path_buf());
    for src in paths {
        if progress.cancelled() {
            return Err(cancelled_error());
        }
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "unnamed".to_string());
        let dst = unique_dest(target_dir, &name);
        if let Ok(src_canon) = fs::canonicalize(src) {
            if src_canon.is_dir()
                && target_canon != src_canon
                && target_canon.starts_with(&src_canon)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("cannot copy {} into itself", src.display()),
                ));
            }
        }
        let result = if cut {
            match fs::rename(src, &dst) {
                Ok(()) => Ok(()),
                Err(_) => copy_recursive_progress(src, &dst, progress).and_then(|()| remove_any(src)),
            }
        } else {
            copy_recursive_progress(src, &dst, progress)
        };
        match result {
            Ok(()) => done.push(dst),
            Err(err) => {
                let _ = remove_any(&dst);
                return Err(err);
            }
        }
    }
    Ok(done)
}

/// Everything the Properties dialog shows about one path.
#[derive(Clone, Debug)]
pub struct FileInfo {
    pub path: PathBuf,
    pub name: String,
    pub location: String,
    pub is_dir: bool,
    pub kind: String,
    pub mime: String,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub owner: String,
    pub group: String,
    pub inode: u64,
    pub nlink: u64,
    pub dev: u64,
    pub target: Option<PathBuf>,
    pub items: Option<usize>,
    pub total_items: Option<usize>,
    pub total_size: Option<u64>,
    pub truncated: bool,
}

/// Recursive (folder, bytes, hit-the-limit) stats, bounded so a huge tree
/// cannot freeze the Properties dialog.
fn dir_stats(root: &Path) -> (usize, u64, bool) {
    use std::os::unix::fs::MetadataExt;
    let root_dev = fs::symlink_metadata(root).map(|m| m.dev()).unwrap_or(0);
    let mut count = 0usize;
    let mut size = 0u64;
    let mut seen = 0usize;
    let mut truncated = false;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for item in entries.flatten() {
            let path = item.path();
            // never descend into kernel pseudo filesystems ( /proc/kcore is 128 TB!)
            if matches!(path.to_str(), Some("/proc" | "/sys" | "/dev" | "/run")) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            // stay on the folder's own filesystem: mounted disks and pseudo
            // filesystems are not part of its capacity
            if meta.dev() != root_dev {
                continue;
            }
            seen += 1;
            if seen > 50_000 {
                truncated = true;
                break;
            }
            count += 1;
            if meta.is_dir() {
                stack.push(path);
            } else {
                size += meta.len();
            }
        }
        if truncated {
            break;
        }
    }
    (count, size, truncated)
}

fn user_name(uid: u32) -> String {
    if let Ok(text) = fs::read_to_string("/etc/passwd") {
        for line in text.lines() {
            let fields: Vec<&str> = line.split(':').collect();
            if fields.len() > 2 && fields[2].parse::<u32>() == Ok(uid) {
                return fields[0].to_string();
            }
        }
    }
    uid.to_string()
}

fn group_name(gid: u32) -> String {
    if let Ok(text) = fs::read_to_string("/etc/group") {
        for line in text.lines() {
            let fields: Vec<&str> = line.split(':').collect();
            if fields.len() > 2 && fields[2].parse::<u32>() == Ok(gid) {
                return fields[0].to_string();
            }
        }
    }
    gid.to_string()
}

fn mime_type(path: &Path, is_dir: bool) -> String {
    if is_dir {
        return "inode/directory".to_string();
    }
    if let Ok(out) = std::process::Command::new("file")
        .args(["--brief", "--mime-type", "--"])
        .arg(path)
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !text.is_empty() {
                return text;
            }
        }
    }
    match path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "svg" => "image/svg+xml",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "deb" => "application/vnd.debian.binary-package",
        "txt" | "md" | "log" => "text/plain",
        "json" => "application/json",
        "toml" => "application/toml",
        "rs" => "text/x-rust",
        "py" => "text/x-python",
        "sh" => "application/x-shellscript",
        _ => "application/octet-stream",
    }
    .to_string()
}

/// Gather all the metadata for the Properties dialog.
pub fn info(path: &Path) -> FileInfo {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path).ok();
    let is_symlink = meta.as_ref().map(|m| m.file_type().is_symlink()).unwrap_or(false);
    let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
    let kind = if is_dir {
        "Folder"
    } else if is_symlink {
        "Symbolic link"
    } else {
        "File"
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string());
    let location = path
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let uid = meta.as_ref().map(|m| m.uid()).unwrap_or(0);
    let gid = meta.as_ref().map(|m| m.gid()).unwrap_or(0);
    let (direct, total_items, total_size, truncated) = if is_dir {
        let (count, size, cut) = dir_stats(path);
        (
            fs::read_dir(path).ok().map(|rd| rd.count()),
            Some(count),
            Some(size),
            cut,
        )
    } else {
        (None, None, None, false)
    };
    FileInfo {
        path: path.to_path_buf(),
        name,
        location,
        is_dir,
        kind: kind.to_string(),
        mime: mime_type(path, is_dir),
        size: meta.as_ref().map(|m| m.len()).unwrap_or(0),
        modified: meta.as_ref().and_then(|m| m.modified().ok()),
        accessed: meta.as_ref().and_then(|m| m.accessed().ok()),
        created: meta.as_ref().and_then(|m| m.created().ok()),
        mode: meta.as_ref().map(|m| m.mode()).unwrap_or(0),
        uid,
        gid,
        owner: user_name(uid),
        group: group_name(gid),
        inode: meta.as_ref().map(|m| m.ino()).unwrap_or(0),
        nlink: meta.as_ref().map(|m| m.nlink()).unwrap_or(0),
        dev: meta.as_ref().map(|m| m.dev()).unwrap_or(0),
        target: if is_symlink { fs::read_link(path).ok() } else { None },
        items: direct,
        total_items,
        total_size,
        truncated,
    }
}

/// Read a directory, hiding dotfiles unless `show_hidden`, directories first.
pub fn read_dir(dir: &Path, show_hidden: bool) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        let name = item.file_name().to_string_lossy().to_string();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        entries.push(Entry::from_path(item.path()));
    }
    sort_entries(&mut entries);
    Ok(entries)
}

/// Recursively search `root` for names containing `query` (case-insensitive).
///
/// Hidden files are skipped unless `show_hidden`; the walk is bounded so a
/// search in a huge tree cannot freeze the UI (at most `limit` results and
/// 50 000 visited entries).
pub fn search_recursive(root: &Path, query: &str, show_hidden: bool, limit: usize) -> Vec<Entry> {
    let query = query.to_lowercase();
    let mut out = Vec::new();
    if query.is_empty() || limit == 0 {
        return out;
    }
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for item in entries.flatten() {
            seen += 1;
            if seen > 50_000 {
                sort_entries(&mut out);
                return out;
            }
            let name = item.file_name().to_string_lossy().to_string();
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(item.path()) else {
                continue;
            };
            if name.to_lowercase().contains(&query) {
                out.push(Entry::from_path(item.path()));
                if out.len() >= limit {
                    sort_entries(&mut out);
                    return out;
                }
            }
            if meta.is_dir() && !meta.file_type().is_symlink() {
                stack.push(item.path());
            }
        }
    }
    sort_entries(&mut out);
    out
}

pub fn sort_entries(entries: &mut [Entry]) {
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Copy a file or a whole directory tree.
///
/// Symlinks are copied as links (never followed), directory permissions are
/// restored after their contents, and special files (sockets, FIFOs, device
/// nodes) are refused instead of hanging the copy.
pub fn copy_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    let kind = meta.file_type();
    if kind.is_dir() {
        fs::create_dir_all(dst)?;
        for item in fs::read_dir(src)? {
            let item = item?;
            copy_recursive(&item.path(), &dst.join(item.file_name()))?;
        }
        // after the children, so a read-only source directory can still be filled
        let _ = fs::set_permissions(dst, meta.permissions());
    } else if kind.is_symlink() {
        let target = fs::read_link(src)?;
        let _ = fs::remove_file(dst);
        std::os::unix::fs::symlink(target, dst)?;
    } else if kind.is_file() {
        fs::copy(src, dst)?;
    } else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("cannot copy special file {}", src.display()),
        ));
    }
    Ok(())
}

/// Pick a destination name that does not exist yet: `name (copy).ext`.
pub fn unique_dest(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let path = Path::new(name);
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| name.to_string());
    let ext = path.extension().map(|s| format!(".{}", s.to_string_lossy())).unwrap_or_default();
    for i in 1..10_000 {
        let candidate = dir.join(format!("{stem} ({i}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem} (copy){ext}"))
}

pub fn remove_any(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

pub fn move_to_trash(path: &Path) -> Result<(), String> {
    trash::delete(path).map_err(|e| format!("cannot move {} to trash: {e}", path.display()))
}

/// Sidebar places: (label, path), only existing directories.
pub fn places() -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(home) = home {
        out.push(("Home".to_string(), home.clone()));
        for (label, name) in [
            ("Desktop", "Desktop"),
            ("Documents", "Documents"),
            ("Downloads", "Downloads"),
            ("Pictures", "Pictures"),
            ("Music", "Music"),
            ("Videos", "Videos"),
        ] {
            let p = home.join(name);
            if p.is_dir() {
                out.push((label.to_string(), p));
            }
        }
    }
    for (label, p) in [("Root", PathBuf::from("/")), ("Temp", PathBuf::from("/tmp"))] {
        if p.is_dir() {
            out.push((label.to_string(), p));
        }
    }
    out
}

pub fn open_with_system(path: &Path) -> io::Result<()> {
    std::process::Command::new("xdg-open")
        .arg(path)
        .spawn()
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn tmpdir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("ou-fm-test-{}-{}-{}", std::process::id(), tag, n));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(999), "999 B");
        assert_eq!(human_size(1024), "1.0 KB");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(1024 * 1024), "1.0 MB");
    }

    #[test]
    fn reads_and_sorts_dirs_first() {
        let dir = tmpdir("read");
        fs::write(dir.join("b.txt"), "b").unwrap();
        fs::create_dir(dir.join("zdir")).unwrap();
        fs::write(dir.join("a.txt"), "a").unwrap();
        fs::write(dir.join(".hidden"), "h").unwrap();
        let entries = read_dir(&dir, false).unwrap();
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["zdir", "a.txt", "b.txt"]);
        let with_hidden = read_dir(&dir, true).unwrap();
        assert!(with_hidden.iter().any(|e| e.name == ".hidden"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn copies_trees_and_avoids_overwrite() {
        let src = tmpdir("src");
        let dst = tmpdir("dst");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub/file.txt"), "hello").unwrap();
        let target = unique_dest(&dst, "src");
        copy_recursive(&src, &target).unwrap();
        assert_eq!(fs::read_to_string(target.join("sub/file.txt")).unwrap(), "hello");
        // second copy gets a different name
        let target2 = unique_dest(&dst, "src");
        assert_ne!(target, target2);
        fs::remove_dir_all(&src).unwrap();
        fs::remove_dir_all(&dst).unwrap();
    }

    #[test]
    fn paste_cut_moves_and_copy_duplicates() {
        let src = tmpdir("psrc");
        let dst = tmpdir("pdst");
        let f = src.join("note.txt");
        fs::write(&f, "x").unwrap();
        paste_with_progress(std::slice::from_ref(&f), &dst, false, &CopyProgress::default()).unwrap();
        assert!(f.exists());
        assert!(dst.join("note.txt").exists());
        paste_with_progress(std::slice::from_ref(&f), &dst, true, &CopyProgress::default()).unwrap();
        assert!(!f.exists());
        assert!(dst.join("note (1).txt").exists());
        fs::remove_dir_all(&src).unwrap();
        fs::remove_dir_all(&dst).unwrap();
    }

    #[test]
    fn refuses_copy_into_itself() {
        let src = tmpdir("selfcopy");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a.txt"), "x").unwrap();
        let result = paste_with_progress(std::slice::from_ref(&src), &src.join("sub"), false, &CopyProgress::default());
        assert!(result.is_err());
        assert!(!src.join("sub").join(src.file_name().unwrap()).exists());
        fs::remove_dir_all(&src).unwrap();
    }

    #[test]
    fn refuses_special_files() {
        let src = tmpdir("special");
        let sock = src.join("s.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let dst = tmpdir("specialdst");
        assert!(copy_recursive(&sock, &dst.join("s.sock")).is_err());
        fs::remove_dir_all(&src).unwrap();
        fs::remove_dir_all(&dst).unwrap();
    }

    #[test]
    fn preserves_directory_mode() {
        use std::os::unix::fs::PermissionsExt;
        let src = tmpdir("dirmode");
        fs::set_permissions(&src, fs::Permissions::from_mode(0o750)).unwrap();
        let dst = tmpdir("dirmodedst");
        let target = dst.join("copy");
        copy_recursive(&src, &target).unwrap();
        let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o750);
        fs::set_permissions(&src, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(&src).unwrap();
        fs::remove_dir_all(&dst).unwrap();
    }

    #[test]
    fn file_info_has_metadata() {
        let dir = tmpdir("info");
        let file = dir.join("data.txt");
        fs::write(&file, "hello").unwrap();
        let fi = info(&file);
        assert_eq!(fi.kind, "File");
        assert_eq!(fi.size, 5);
        assert!(fi.mode > 0);
        assert!(!fi.owner.is_empty());
        assert!(fi.mime.starts_with("text/plain"), "{}", fi.mime);
        let di = info(&dir);
        assert!(di.is_dir);
        assert_eq!(di.kind, "Folder");
        assert_eq!(di.items, Some(1));
        assert_eq!(di.total_items, Some(1));
        assert_eq!(di.total_size, Some(5));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn recursive_search_finds_nested() {
        let dir = tmpdir("search");
        fs::create_dir_all(dir.join("sub/deep")).unwrap();
        fs::write(dir.join("notes.txt"), "").unwrap();
        fs::write(dir.join("sub/report.txt"), "").unwrap();
        fs::write(dir.join("sub/deep/notes.md"), "").unwrap();
        fs::write(dir.join(".hidden-notes"), "").unwrap();
        let hits = search_recursive(&dir, "notes", false, 100);
        let names: Vec<_> = hits.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"notes.txt"), "{names:?}");
        assert!(names.contains(&"notes.md"), "{names:?}");
        assert!(!names.iter().any(|n| n.starts_with(".hidden")), "{names:?}");
        let limited = search_recursive(&dir, "notes", true, 1);
        assert_eq!(limited.len(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unique_names() {
        let dir = tmpdir("unique");
        fs::write(dir.join("a.txt"), "").unwrap();
        assert_eq!(unique_dest(&dir, "a.txt"), dir.join("a (1).txt"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
