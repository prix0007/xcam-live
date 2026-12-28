# xcam Live

**⚡ Blazingly fast · Written in Rust 🦀 · Aura 1000+**

Website: [xcam.prix0007.dev](https://xcam.prix0007.dev)

Use a Fujifilm X camera as a webcam on macOS. xcam reads the camera's live view
over USB and shows it as a camera called **xcam** that Zoom, Meet, FaceTime,
OBS and other video apps can pick.

It replaces FUJIFILM X Webcam, which does not work with the X-T4 on current
macOS. Tested with an X-T4; other X-series bodies that offer USB tethering may
work.

On the Mac App Store as **xcam Live**.

## Features

- Blazingly fast: the engine is written in Rust and handles each frame in milliseconds, keeping up with the camera at 30 fps on a fraction of one core. Aura 1000+
- 720p (1280×720) video from the camera's 1024×768 live view, cropped to 16:9
- Works in Chrome, Brave, Safari, Zoom, Meet, FaceTime and OBS
- Menu-bar app with a live preview and frame-rate stats
- Camera controls from the panel: white balance, colour temperature, autofocus, zoom
- Backgrounds: blur, built-in backdrops or your own picture behind you, in every video app
- Runs sandboxed (Mac App Store ready): no drivers, no kernel extensions
- Optional launch at login and launch when the camera is plugged in

## Install

### From the Mac App Store

Search for **xcam Live**, or install it from its App Store page.

### From a GitHub release (.dmg)

1. Download `xcam-<version>.dmg` from the
   [Releases page](https://github.com/prix0007/xcam-live/releases/latest).
   The app is signed with a Developer ID and notarized by Apple, so it opens
   without a security warning.
2. Optional: check the download against the `.sha256` file from the same release:
   ```sh
   cd ~/Downloads && shasum -a 256 -c xcam-<version>.dmg.sha256
   ```
3. Open the .dmg and drag **xcam** onto the **Applications** folder. It has to
   be in `/Applications`: macOS only loads camera extensions from there.
4. Open xcam from Applications. It runs in the **menu bar** (camera icon at the
   top right); it has no Dock icon or window.
5. Approve the permissions below when macOS asks. The camera extension
   approval is needed only once.
6. On the camera, set the USB mode to **USB tether** / **PC connection**,
   connect it by USB and switch it on. The panel says the camera "is live" when it streams.
7. In your video app (Zoom, Meet, FaceTime, a browser…) pick the camera called
   **xcam**. Quit and reopen the app, or the browser, if it was already open.

To update, install the new .dmg over the old app. If the **xcam** camera is
missing after an update, switch it off and on in System Settings → General →
Login Items & Extensions → Camera Extensions, or restart the Mac.

To uninstall, switch xcam off under Camera Extensions, quit it, move it from
Applications to the Trash, and restart.

## Permissions

xcam is sandboxed and only asks for what it needs. Nothing leaves your Mac:
there is no network access, analytics or account.

| Permission | When macOS asks | Why |
| --- | --- | --- |
| **Camera extension** | First launch: "System Extension Blocked" / "xcam would like to add a camera". Allow it in System Settings → General → Login Items & Extensions → **Camera Extensions** (macOS 15 and later) or Privacy & Security (macOS 13–14). | Adds the **xcam** camera that other apps can select. |
| **Camera** | First time the panel shows its preview. | The preview reads the **xcam** camera, like any video app. If you decline, streaming still works; only the preview stays blank. Change it in Privacy & Security → Camera. |
| **USB device access** | Never asked (built in) | The engine talks to the Fujifilm camera over USB through macOS's ImageCaptureCore. |
| **The picture you choose** (optional) | Never asked: picking it in the open panel is the permission. | Shows it as your background. xcam keeps a cropped copy and can't read your other files. |
| **Login items** (optional) | When you turn on "Open at login" or "Launch when camera connected" in the panel. | Starts xcam for you. Listed under Login Items & Extensions, where you can turn it off. |

Each video app that uses **xcam** also needs its own camera permission (for
example Chrome or Zoom under Privacy & Security → Camera), the same as for a
built-in webcam.

## Requirements

- macOS 13 or later
- A Fujifilm X camera connected by USB, set to USB tether / PC connection mode
- To build: Xcode, [Rust](https://rustup.rs), and [XcodeGen](https://github.com/yonaskolb/XcodeGen) (`brew install xcodegen`)

## Build from source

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
| Engine (Rust) | `src/` | Finds the camera with ImageCaptureCore, talks PTP to it, decodes live-view JPEGs, replaces the background (Apple's Vision framework finds the person, on the Mac) and feeds frames to the virtual camera. Runs as the XPC service `xcam-engine.xpc`. |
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
