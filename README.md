<div align="center">

# Koko

A clean, lightweight desktop launcher for Windows 11 with a bottom app & game dock, floating top hub, live video wallpapers, and gamepad support for your games library.

![Windows 11](https://img.shields.io/badge/Windows-11-4F7942?style=flat-square&logo=windows11&logoColor=white)
![Version](https://img.shields.io/badge/version-1.0.2-2A332A?style=flat-square)
![License](https://img.shields.io/badge/license-Non--Commercial-4F7942?style=flat-square)

</div>

---

## Features

- **Applications & Games Dock** — Quick-access bottom dock for desktop apps (with optional dual rows and drag-to-reorder) alongside your Steam games shelf with automatic cover art and smooth scrolling.
- **Hub Center** — Centered floating top hub (Desktop switch, Now Playing controls, Settings) with smooth animated transitions, crisp SDF icons, and a minimal 4-dot button when viewing the Windows desktop.
- **System Media Controls** — Real-time Windows media playback widget with play/pause, skip, and seek bar scrubbing.
- **Gamepad Navigation (Games Dock)** — Plug-and-play XInput navigation dedicated to your Games shelf (`Left`/`Right` to browse, `A` to launch or hold `A` to reorder) with connection chimes.
- **Live Wallpaper** — Hardware-accelerated Direct3D 11 video wallpaper loop (`Cover`, `Contain`, `Stretch`, `Center`), `30`/`45`/`60` FPS cap (locked to `30` when 4K→1080p conversion is active), volume/mute controls, and automatic pause when covered or in fullscreen games.
- **Adaptive Appearance** — Clean **Solid Matte** surfaces with adjustable opacity, dynamic accent & matched app-tile colors extracted from your icons or wallpaper, and Settings themes (`Auto`, `Light`, `Dark`).
- **Eco Sleep & Low Footprint** — Automatically pauses background work during fullscreen apps/games and trims memory when idle.

---

## Build

### Requirements
- Windows 10 / 11 (64-bit)
- [Rust & Cargo](https://rustup.rs/) with MSVC build tools

### Compile
```powershell
git clone https://github.com/Konnoko/Koko.git
cd Koko
cargo build --release
```

The compiled executable will be at:
```text
target\release\Koko.exe
```

---

## Configuration

User settings, tile order, and cached covers are stored locally in:
```text
Documents\Koko\
```

---

## License

Released under the [MIT Non-Commercial License](LICENSE).
