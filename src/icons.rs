//! Icon-theme support for OU File Manager.
//!
//! The icons come from the icon theme that is actually deployed on the
//! desktop (`/Net/IconThemeName` in XFCE, `gsettings` elsewhere), including
//! its `Inherits=` chain, so every OU theme shows its own folder, device and
//! place icons.  SVG icons are rendered with `resvg` into egui textures.

use std::collections::HashMap;
use std::path::PathBuf;

use eframe::egui;

const CATEGORIES: [&str; 8] = [
    "places",
    "devices",
    "mimetypes",
    "apps",
    "actions",
    "status",
    "categories",
    "emblems",
];

fn command_output(cmd: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(cmd).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The icon theme currently deployed in the session.
pub fn detect_icon_theme_name() -> String {
    if let Ok(v) = std::env::var("OU_ICON_THEME") {
        if !v.trim().is_empty() {
            return v.trim().to_string();
        }
    }
    if let Some(s) = command_output(
        "xfconf-query",
        &["-c", "xsettings", "-p", "/Net/IconThemeName"],
    ) {
        return s;
    }
    if let Some(s) = command_output(
        "gsettings",
        &["get", "org.gnome.desktop.interface", "icon-theme"],
    ) {
        return s.trim_matches('\'').to_string();
    }
    "Adwaita".to_string()
}

fn theme_roots(name: &str) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        roots.push(home.join(".icons").join(name));
        roots.push(home.join(".local/share/icons").join(name));
    }
    roots.push(PathBuf::from("/usr/local/share/icons").join(name));
    roots.push(PathBuf::from("/usr/share/icons").join(name));
    roots
}

fn inherits_of(name: &str) -> Option<String> {
    for root in theme_roots(name) {
        let index = root.join("index.theme");
        if let Ok(text) = std::fs::read_to_string(index) {
            let mut in_icon_theme = false;
            for line in text.lines() {
                let line = line.trim();
                if line.starts_with('[') {
                    in_icon_theme = line == "[Icon Theme]";
                    continue;
                }
                if in_icon_theme {
                    if let Some(rest) = line.strip_prefix("Inherits") {
                        return Some(rest.trim_start_matches(['=', ' ']).to_string());
                    }
                }
            }
        }
    }
    None
}

fn theme_chain(name: &str) -> Vec<String> {
    let mut chain = vec![name.to_string()];
    let mut i = 0;
    while i < chain.len() && chain.len() < 12 {
        let current = chain[i].clone();
        if let Some(inherits) = inherits_of(&current) {
            for item in inherits.split(',') {
                let item = item.trim();
                if !item.is_empty() && !chain.iter().any(|c| c == item) {
                    chain.push(item.to_string());
                }
            }
        }
        i += 1;
    }
    if !chain.iter().any(|c| c == "hicolor") {
        chain.push("hicolor".to_string());
    }
    chain
}

/// Icon by file type (used by the list/grid rows).
pub fn entry_icon_name(entry: &crate::fsops::Entry) -> &'static str {
    if entry.is_dir {
        return "folder";
    }
    let ext = entry
        .path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" | "tiff" => {
            "image-x-generic"
        }
        "mp3" | "flac" | "ogg" | "wav" | "m4a" | "opus" | "aac" => "audio-x-generic",
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "m4v" => "video-x-generic",
        "zip" | "tar" | "gz" | "xz" | "7z" | "rar" | "deb" | "rpm" | "zst" => {
            "package-x-generic"
        }
        "pdf" => "x-office-document",
        "txt" | "md" | "log" | "toml" | "json" | "yaml" | "yml" | "rs" | "py" | "sh"
        | "js" | "ts" | "html" | "css" | "xml" | "conf" | "ini" => "text-x-generic",
        "exe" | "bin" | "run" | "appimage" => "application-x-executable",
        _ => "text-x-generic",
    }
}

/// Icon for a sidebar place label.
pub fn place_icon_name(label: &str) -> &'static str {
    match label {
        "Home" => "user-home",
        "Desktop" => "user-desktop",
        "Documents" => "folder-documents",
        "Downloads" => "folder-download",
        "Pictures" => "folder-pictures",
        "Music" => "folder-music",
        "Videos" => "folder-videos",
        "Root" => "drive-harddisk",
        "Temp" => "folder",
        _ => "folder",
    }
}

pub struct IconTheme {
    pub name: String,
    chain: Vec<String>,
    cache: HashMap<(String, u32), Option<egui::TextureHandle>>,
}

impl IconTheme {
    pub fn detect() -> Self {
        Self::new(&detect_icon_theme_name())
    }

    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            chain: theme_chain(name),
            cache: HashMap::new(),
        }
    }

    /// Re-detect when the desktop theme changed.
    pub fn reload(&mut self, name: &str) {
        if name != self.name {
            *self = Self::new(name);
        }
    }

    /// Texture for `icon` at `size` px, rendered from the deployed theme.
    pub fn texture(
        &mut self,
        ctx: &egui::Context,
        icon: &str,
        size: u32,
    ) -> Option<egui::TextureHandle> {
        let size = size.clamp(8, 128);
        let key = (icon.to_string(), size);
        if let Some(cached) = self.cache.get(&key) {
            return cached.clone();
        }
        let handle = self.load(ctx, icon, size);
        self.cache.insert(key, handle.clone());
        handle
    }

    fn load(&self, ctx: &egui::Context, icon: &str, size: u32) -> Option<egui::TextureHandle> {
        let path = self.lookup(icon, size)?;
        let data = std::fs::read(&path).ok()?;
        let image = render_svg(&data, size)?;
        Some(ctx.load_texture(
            format!("{}@{size}", path.display()),
            image,
            egui::TextureOptions::LINEAR,
        ))
    }

    fn lookup(&self, icon: &str, size: u32) -> Option<PathBuf> {
        let size_dirs = [
            format!("{size}x{size}"),
            "scalable".to_string(),
            "symbolic".to_string(),
            "32x32".to_string(),
            "48x48".to_string(),
            "64x64".to_string(),
            "128x128".to_string(),
            "256x256".to_string(),
        ];
        for theme in &self.chain {
            for root in theme_roots(theme) {
                if !root.is_dir() {
                    continue;
                }
                for dir in &size_dirs {
                    for cat in CATEGORIES {
                        for ext in ["svg", "png"] {
                            let p = root.join(dir).join(cat).join(format!("{icon}.{ext}"));
                            if p.is_file() {
                                return Some(p);
                            }
                        }
                    }
                }
                // Some themes keep icons directly in the root.
                for ext in ["svg", "png"] {
                    let p = root.join(format!("{icon}.{ext}"));
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
        }
        None
    }
}

fn render_svg(data: &[u8], size: u32) -> Option<egui::ColorImage> {
    let tree = resvg::usvg::Tree::from_data(data, &resvg::usvg::Options::default()).ok()?;
    let tree_size = tree.size().to_int_size();
    let scale = size as f32 / tree_size.width().max(tree_size.height()).max(1) as f32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size)?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let mut pixels = Vec::with_capacity((size * size) as usize);
    let (chunks, _) = pixmap.data().as_chunks::<4>();
    for chunk in chunks {
        pixels.push(egui::Color32::from_rgba_premultiplied(
            chunk[0], chunk[1], chunk[2], chunk[3],
        ));
    }
    Some(egui::ColorImage {
        size: [size as usize, size as usize],
        source_size: egui::vec2(size as f32, size as f32),
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chain_includes_hicolor() {
        let chain = theme_chain("Definitely-Not-A-Theme");
        assert_eq!(chain.first().unwrap(), "Definitely-Not-A-Theme");
        assert!(chain.iter().any(|c| c == "hicolor"));
    }

    #[test]
    fn finds_icons_in_every_ou_theme() {
        for name in ["OU-Utopia", "Canopy-City", "Canopy-City-Blue"] {
            let theme = IconTheme::new(name);
            if !theme_roots(name).iter().any(|r| r.is_dir()) {
                continue;
            }
            for icon in ["folder", "user-home", "user-trash", "drive-harddisk", "text-x-generic"] {
                assert!(theme.lookup(icon, 16).is_some(), "{name} is missing {icon}");
            }
        }
    }

    #[test]
    fn renders_folder_svg() {
        let path = match IconTheme::new("Canopy-City-Blue").lookup("folder", 16) {
            Some(p) => p,
            None => return,
        };
        let data = std::fs::read(path).unwrap();
        let image = render_svg(&data, 16).expect("rendered");
        assert_eq!(image.size, [16, 16]);
        assert_eq!(image.pixels.len(), 256);
        assert!(image.pixels.iter().any(|p| p.a() > 0));
    }
}
