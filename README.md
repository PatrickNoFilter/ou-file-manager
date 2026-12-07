# OU File Manager

A Thunar-inspired file manager for **OU Linux**, written in Rust.

Part of the OU Desktop family: the app reads the deployed GTK theme and paints
itself with the OU palette, so it matches OU Utopia / Canopy City / Canopy
City Blue automatically.

## Features

- Tabs, back/forward/up history, breadcrumb and editable location bar
- Three view modes: icons, details, compact; zoom
- Multi-selection (Ctrl/Shift), select all / invert
- Sidebar: places, bookmarks (persisted), all block devices from `lsblk`
  (mounted or not, mount via `udisksctl`), trash
- Search, sorting (name/size/type/modified), hidden files
- Copy / cut / paste, rename, new folder, duplicate
- Move to trash or delete permanently, properties dialog
- Keyboard shortcuts for everything
- No GTK development packages needed - egui/eframe only

## Build

```bash
cargo build --release
./target/release/ou-file-manager
```

## Package

```bash
./packaging/package-deb.sh
# -> dist/ou-file-manager_0.0.1_amd64.deb
sudo apt install ./dist/ou-file-manager_0.0.1_amd64.deb
```

## Shortcuts

`Enter` open · `Backspace`/`Alt+↑` parent · `Alt+←/→` back/forward ·
`F2` rename · `Delete` trash · `Shift+Delete` delete permanently ·
`Ctrl+C/X/V` copy/cut/paste · `Ctrl+A/I` select all/invert ·
`Ctrl+N` new folder · `Ctrl+T/W` new/close tab · `Ctrl+F` search ·
`Ctrl+L` location · `Ctrl+H` hidden · `Ctrl+=/-/0` zoom · `F5` refresh

## License

MIT - see [LICENSE](LICENSE).
