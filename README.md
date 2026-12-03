# PawDesk

A standalone desktop pet host for Live2D / Bongo Cat models: transparent always-on-top windows, paws
that follow your keyboard, mouse and gamepad, face tracking, and its own virtual camera. Written in
Rust. It reads the `.pack` model format and preset JSON used by CatTuber, but it doesn't need CatTuber
installed and never reads CatTuber's folder at run time.

## Running

```
target\release\pawdesk.exe                 # start with the last scene
target\release\pawdesk.exe --show          # also open the settings window
target\release\pawdesk.exe --preset <preset.json>                 # start with a given preset
target\release\pawdesk.exe --import <folder|file.zip>             # import customised Bongo Cat setups
target\release\pawdesk.exe --dump <file.pack>                     # list a pack and its model parameters (stderr)
target\release\pawdesk.exe --snapshot <preset.json> <out.png> [n] # render a preset to PNG (env CTRS_SIM="dik,..;mouse,..;u,v" simulates inputs)
target\release\pawdesk.exe --pack <folder> <out.pack>             # pack a folder verbatim
target\release\pawdesk.exe --decode <file.pack> <entry>           # decode a sound inside a pack (no playback)
target\release\pawdesk.exe --vcam-probe <out.png> [frames]        # run pawdesk_cam.dll in-process and save one camera frame
```

- **Data folder**: everything PawDesk owns lives in `%APPDATA%\PawDesk` (override with the
  `PAWDESK_DATA` environment variable). It contains `pawdesk.json` (settings), `Resources\<Table|Character|HandheldItem|KPS|BCM016>\`
  (model packs plus their mapping JSONs), `Presets\` and `lastexit.json`. Settings → "Data folder" opens it.
- **First start**: if CatTuber is installed, PawDesk copies its packs, presets, subscribed Workshop
  packs, the last scene and the cattuber-rs settings into the data folder **once**. It records this in
  `migration.json`, overwrites nothing, and never reads CatTuber's folder again. Uninstalling
  CatTuber afterwards doesn't affect PawDesk.
- **CatTuber packs**: CatTuber's `.pack` files are encrypted. PawDesk reads them only with a local
  `pack_keys.bin` (in `%APPDATA%\PawDesk`, next to the exe, or at `PAWDESK_PACK_KEYS`), which is **not**
  part of this repository and isn't distributed. Without it, everything else works: PawDesk's own packs
  (imports, Pack tool) use the unencrypted `PDPK_v1` format.
- **Adding models**: drop a Bongo Cat Mver / bongocat-osu folder or zip on the settings window, use
  the Pack tool for a Live2D model folder, or copy `.pack` files into `Resources\<type>\`.
- **Live2D Cubism Core**: PawDesk doesn't bundle it (it can't be redistributed). It loads every x64
  `Live2DCubismCore.dll` it finds (next to the exe, in `%APPDATA%\PawDesk`, the path set in Settings,
  VTube Studio's copy) and uses the one that reads the newest moc3 files. Models made with Cubism 5.3
  (moc3 v6) need a Core from Cubism SDK for Native 5-r.3 or later
  (`Core/dll/windows/x86_64/release/Live2DCubismCore.dll`). VTube Studio's Core (5.0) reads up to moc3 v5.
- Closing the settings window hides it to the tray. Right-click a pet window or the tray icon for the
  menu (settings, lock / border / always on top, presets, exit). Double-click a pet window to open settings.

## Virtual camera ("PawDesk Camera")

PawDesk has its own camera, built on the Windows 11 virtual-camera API, and visible to every camera
app (OBS, Zoom, Teams, Discord, browsers):

1. Settings → **Install camera (admin)**. This registers `pawdesk_cam.dll` (next to the exe) with
   `regsvr32` and needs one UAC approval. **Uninstall** removes it again.
2. Tick **Virtual camera**. While PawDesk runs, it registers "PawDesk Camera" for the session and feeds
   it the first pet window. Optionally fill transparent areas with a colour (for example green for
   chroma key).

The camera outputs 1280×720 at 30 fps (NV12 or RGB32) and letterboxes the window. With PawDesk not
running, it shows a dark placeholder. Internally the camera service loads the DLL and creates the
shared buffer `Global\PawDeskCamera`; PawDesk writes frames into it (layout in `cam/src/lib.rs`).

## Building

The workspace has two crates: the app (`pawdesk.exe`) and the camera source (`cam/` →
`pawdesk_cam.dll`). With the GNU toolchain on this machine:

```
$env:PATH = "$env:USERPROFILE\.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained;$env:PATH"
cargo build --release --workspace
```

`Cargo.lock` pins `libloading 0.8.6`, `parking_lot 0.12.3`, `arboard 3.4.1` and `webbrowser 1.0.1`.
Newer versions use `raw-dylib` (windows-link), which needs a full MinGW assembler. `build.rs` adds an
empty `libshlwapi.a` stub for the linker. The camera DLL only imports system DLLs.

## Features

| Feature | Status |
|---|---|
| `.pack` resources (CTBP_v3 / v2) | Read in memory (never decrypted to disk). The Pack tool and importer write v3 |
| Table / Character / Handheld item / KPS / Bongo Cat Mver 0.1.6 | Load and render (masks, blend modes, multiply/screen colours) |
| Physics, motions, expressions, pose, eye blink, idle breath | Own implementation of the Cubism Framework behaviour |
| Cubism 5.3 models (moc3 v6, Core 6) | Load with a Core 6 DLL. Render order uses `csmGetRenderOrders`. The new blend modes map to normal / additive (Add, AddGlow) / multiply; the other colour and alpha blend modes draw as normal. Offscreen part groups are drawn flattened, with the group opacity applied to their contents, not composited as a separate layer |
| Face & eyes follow the mouse | Per character (on by default); smoothed like the Cubism SDK; face tracking takes priority |
| Table mappings (point/area, mouse areas, sticks, buttons, wheel, AutoFade, effects, Trace, ThemeColor) | Supported; paw tweens and KPS use constants recovered from CatTuber.exe |
| Presets | CatTuber preset format; unknown fields kept |
| Multiple windows, aspect ratio, opacity, lock (click-through), border, always on top, per-pixel click-through | Supported |
| Keyboard/mouse (global hooks), gamepad (XInput), mouse area / relative mode / invert / speed | Supported |
| Face tracking | OpenSeeFace UDP (default 11573); set `facetracker.exe` in Settings to start it from PawDesk |
| Network input | PawDesk's own UDP protocol between two PawDesk instances |
| Virtual camera | Own camera (see above) |
| Bongo Cat Mver | Live2D and image modes (standard / keyboard / gamepad). Gamepad-mode arm curves and `leftHanded` are not implemented |
| Sound | rodio (FLAC/WAV/OGG/MP3): Bongo Cat key sounds, Live2D motion sounds; volume per preset |
| Bongo Cat import | Drop a Bongo Cat Mver, bongocat-osu or BongoCat model folder / zip on the settings window. Every setup found is packed and added in its own window. GBK/Shift-JIS zip names are decoded; identical re-imports reuse the pack |
| BongoCat models ([vladelaina/BongoCat](https://github.com/vladelaina/BongoCat) format) | Own implementation of the format (no code taken from that AGPL project). Covers `standard` / `keyboard` / `gamepad` model folders, `.bongo-cat-mode` and `.bongo-cat-package.json`. Layers are `resources/background.png`, the Live2D cat, then the latest `left-keys` / `right-keys` image per paw. Key names follow BongoCat (`KeyA`, `Num1`, `ShiftLeft`→`Shift`, `F5`→`Fn`, gamepad `South`/`East`/`DPadUp`/`LeftTrigger2`…). Drives `CatParamLeft/RightHandDown`, `ParamMouseLeft/RightDown`, `CatParamStick*` and the head look. Imported to `Resources\BongoCat\`. The Mver sound/effect bindings stored inside BongoCat packages (`.bongo-cat-mver.json`) are not used: import the original Mver folder instead |

Approximations, open to tuning: the AutoFade curve, how `Offset` maps to pixels (model-canvas
pixels), the meaning of `CAT_HandID`, and the priority between areas and keys.
