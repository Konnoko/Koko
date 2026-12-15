# Koko Launcher (Rust Edition)

A lightweight rewrite of the Python/PyQt6 Koko Launcher in Rust (`eframe`/`egui` + Win32/WinRT APIs).

## Features & Improvements
- **Live Wallpaper (Video)**: Hardware-accelerated WinRT `MediaPlayer` + Direct3D 11 video loop engine with scaling fits (`Cover`, `Contain`, `Stretch`, `Center`), configurable FPS limit (`10–60 fps`), volume/mute sliders, and auto-pause when covered or during fullscreen games.
- **Adaptive Dark Mode & Accent Sync**: Opaque high-contrast Settings with `Auto (Windows)`, `Light`, and `Dark` modes. Automatically samples vibrant dominant accent colors from the active desktop wallpaper or live video.
- **Optimized Memory & CPU**: Direct boot with zero splash or good-morning screen delays, LRU texture caches, off-thread XInput polling, and aggressive working-set trimming (~18–28 MB idle RAM).
- **Gamepad Navigation**: Full XInput directional controls, active controller indicator, battery level display, and reconstructed acoustic chimes.

## Build (Windows)
```powershell
cargo build --release
```
Output binary: `target/release/koko-launcher.exe` (~4–6 MB).
