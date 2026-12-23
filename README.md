# ShotRust

Fast Windows fullscreen capture & quick annotation editor built in Rust.

## Current Flow (Option 2)
1. Grabs the primary monitor fullscreen on launch via `xcap` (Windows capture API).
2. Opens straight into an `eframe` / `egui` window.
3. Basic actions ready: **Recapture**, **Copy**, and **Save PNG**.

## Next Steps
- Crop & resize tool inside the canvas
- Quick annotations (arrows, rectangles, text, blur/pixelate)
- Global hotkey to capture straight into the editor
- Multi-monitor picker

## Run
```powershell
cargo run
```

## License
MIT
