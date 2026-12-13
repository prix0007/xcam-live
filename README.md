# xcam Live

Use a Fujifilm X camera as a webcam on macOS. xcam reads the camera's live view
over USB and shows it as a camera called **xcam** that Zoom, Meet, FaceTime,
OBS and other video apps can pick.

It replaces FUJIFILM X Webcam, which does not work with the X-T4 on current
macOS. Tested with an X-T4; other X-series bodies that offer USB tethering may
work.

On the Mac App Store as **xcam Live**.

## Features

- 720p (1280×720) video from the camera's 1024×768 live view, cropped to 16:9
- Works in Chrome, Brave, Safari, Zoom, Meet, FaceTime and OBS
- Menu-bar app with a live preview and frame-rate stats
- Camera controls from the panel: white balance, colour temperature, autofocus, zoom
- Runs sandboxed (Mac App Store ready): no drivers, no kernel extensions
- Optional launch at login and launch when the camera is plugged in

## Requirements

- macOS 13 or later
- A Fujifilm X camera connected by USB, set to USB tether / PC connection mode
- To build: Xcode, [Rust](https://rustup.rs), and [XcodeGen](https://github.com/yonaskolb/XcodeGen) (`brew install xcodegen`)

## Build and install

```sh
./build.sh
```

This builds the Rust engine and the app, signs them with automatic signing, copies
`xcam.app` to `/Applications` (camera extensions only load from there) and launches
it. The first launch asks you to allow the camera extension in System Settings →
General → Login Items & Extensions.

Signing uses the team in `macos/project.yml` (`DEVELOPMENT_TEAM`); change it to
your own to build locally.

## How it works

| Part | Where | What it does |
| --- | --- | --- |
| Engine (Rust) | `src/` | Finds the camera with ImageCaptureCore, talks PTP to it, decodes live-view JPEGs and feeds frames to the virtual camera. Runs as the XPC service `xcam-engine.xpc`. |
| App (SwiftUI) | `macos/App` | Menu-bar control panel; starts the engine and installs the camera extension. |
| Camera extension | `macos/CameraExtension` | CoreMediaIO extension that publishes the **xcam** camera. |

The engine binary also works on its own from the command line:

```
xcam run          stream the camera into the "xcam" virtual camera
xcam install      activate the "xcam" camera extension
xcam uninstall    remove the camera extension
xcam probe [--frames N] [--out file.jpg]
                  check the camera and measure live view
```

## Releasing

```sh
scripts/release.sh appstore --upload   # Mac App Store
scripts/release.sh direct              # Developer ID, notarized .dmg
```

See the comments at the top of `scripts/release.sh` for the account setup each needs.

## License

[MIT](LICENSE). Fujifilm and X-T4 are trademarks of FUJIFILM Corporation; this
project is not affiliated with or endorsed by FUJIFILM.
