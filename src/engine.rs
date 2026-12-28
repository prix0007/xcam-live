//! `xcam serve`: the engine behind xcam.app.
//!
//! Streams the camera into the "xcam" virtual camera like `xcam run`,
//! and is controlled by the app over JSON lines:
//!
//! stdin, one command per line:
//!   {"cmd":"set","name":"film_simulation","value":11}   camera setting
//!   {"cmd":"zoom","value":1.5}                           digital zoom, 1–4
//!   {"cmd":"exposure","value":-0.7}                      software EV, −3…+3
//!   {"cmd":"background","mode":"none"}                   what is behind the person:
//!   {"cmd":"background","mode":"blur","strength":"light|strong"}
//!   {"cmd":"background","mode":"gradient","top":[r,g,b],"bottom":[r,g,b]}
//!   {"cmd":"background","mode":"image","jpeg":"<base64>"}
//!   {"cmd":"quit"}                                       (EOF works too)
//!
//! stdout, one event per line:
//!   {"event":"status","state":"searching|connecting|streaming|error|no_virtual_camera","message":…}
//!   {"event":"camera","name":"X-T4","props":{"film_simulation":{"value":1,"options":[…]},…}}
//!   {"event":"stats","fps":29.8,"width":640,"height":480,"dropped":0}
//!   {"event":"error","message":…}                        a command failed
//!
//! Camera settings are applied with live view briefly paused (the X-T4
//! refuses property changes while it streams), costing about 200 ms of
//! frozen picture. Several changes that arrive together share one pause, and
//! repeated changes to one setting (a slider being dragged) collapse into the
//! latest value.

use std::collections::BTreeMap;
use std::io::BufRead;
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
use serde::Deserialize;
use serde_json::{Value, json};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::background::{self, Background};
use crate::ic;
use crate::live::LiveView;
use crate::ptp::{self, PropForm, op, rc};
use crate::vcam::{self, VirtualCam};

const STALE_VIRTUAL_CAMERA: &str = "the xcam camera was replaced";

/// Camera settings the app can change, by the name used on the wire.
/// Codes were identified on an X-T4 (firmware 2.12) with `xcam lab`.
const PROPS: &[(&str, u16)] = &[
    ("focus_mode", 0x500A),
    ("film_simulation", 0xD001),
    ("white_balance", 0x5005),
    ("color_temperature", 0xD017),
    ("wb_shift_red", 0xD00B),
    ("wb_shift_blue", 0xD00C),
];

#[derive(Deserialize, Debug)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum Command {
    Set { name: String, value: i64 },
    Zoom { value: f32 },
    Exposure { value: f32 },
    Background(background::Spec),
    Quit,
}

fn emit(v: Value) {
    println!("{v}");
}

fn error(message: impl Into<String>) {
    emit(json!({"event": "error", "message": message.into()}));
}

/// Reports state changes once, not on every retry.
#[derive(Default)]
struct Status(Option<(String, String)>);

impl Status {
    fn set(&mut self, state: &str, message: impl Into<String>) {
        let next = (state.to_string(), message.into());
        if self.0.as_ref() != Some(&next) {
            emit(json!({"event": "status", "state": next.0, "message": next.1}));
            self.0 = Some(next);
        }
    }

    fn is(&self, state: &str) -> bool {
        self.0.as_ref().is_some_and(|(s, _)| s == state)
    }
}

/// Commands from the app, and the software look (zoom, exposure, background).
struct Control {
    rx: Receiver<Command>,
    quit: bool,
    zoom: f32,
    lut: Option<Box<[u8; 256]>>,
    background: Background,
    /// Camera settings waiting for the next live-view pause, latest value per name.
    pending: BTreeMap<String, i64>,
}

impl Control {
    fn poll(&mut self) {
        loop {
            match self.rx.try_recv() {
                Ok(Command::Quit) | Err(TryRecvError::Disconnected) => {
                    self.quit = true;
                    return;
                }
                Err(TryRecvError::Empty) => return,
                Ok(Command::Zoom { value }) => self.zoom = value.clamp(1.0, 4.0),
                Ok(Command::Exposure { value }) => {
                    let ev = value.clamp(-3.0, 3.0);
                    self.lut = (ev.abs() > 0.01).then(|| Box::new(vcam::exposure_lut(ev)));
                }
                Ok(Command::Background(spec)) => {
                    if let Err(e) = self.background.set(spec) {
                        error(format!("couldn't change the background: {e}"));
                    }
                }
                Ok(Command::Set { name, value }) => {
                    if PROPS.iter().any(|(n, _)| *n == name) {
                        self.pending.insert(name, value);
                    } else {
                        error(format!("unknown setting {name}"));
                    }
                }
            }
        }
    }

    /// Wait up to `d` while still answering commands.
    fn idle(&mut self, d: Duration) {
        let until = Instant::now() + d;
        while !self.quit && Instant::now() < until {
            self.poll();
            ic::pause(Duration::from_millis(50));
        }
    }
}

pub fn main(_args: &[String]) -> ExitCode {
    let (tx, rx) = mpsc::channel();
    spawn_stdin_reader(tx.clone());
    let _ = ctrlc::set_handler(move || {
        let _ = tx.send(Command::Quit);
    });
    let mut ctl =
        Control { rx, quit: false, zoom: 1.0, lut: None, background: Background::default(), pending: BTreeMap::new() };
    let mut status = Status::default();

    // As an XPC service of a menu-bar app the engine looks idle to macOS, which
    // naps it (coalesced timers, low priority): measured 1.6 new frames/s
    // instead of 25-30. Declare latency-critical, user-initiated work instead.
    let _activity = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
        NSActivityOptions::UserInitiatedAllowingIdleSystemSleep | NSActivityOptions::LatencyCritical,
        &NSString::from_str("Streaming the camera's live view to the xcam camera"),
    );
    vcam::streaming_priority();

    // CoreMediaIO's device list in a process that started while the camera
    // extension was being installed or replaced can stay stale for good, so
    // rather than wait here, exit and let the app start a fresh engine.
    ctl.poll();
    if ctl.quit {
        return ExitCode::SUCCESS;
    }
    let mut out = match VirtualCam::connect(Duration::from_secs(5)) {
        Ok(v) => v,
        Err(e) => {
            status.set("no_virtual_camera", e);
            return ExitCode::FAILURE;
        }
    };

    let browser = ic::Browser::start();
    while !ctl.quit {
        ctl.poll();
        let Some(mut cam) = browser.find_fujifilm(Duration::from_millis(500)) else {
            status.set(
                "searching",
                "Waiting for the camera. Turn it on, connect USB, and set CONNECTION MODE to USB TETHER SHOOTING AUTO.",
            );
            continue;
        };
        // After an error keep showing it while retrying, instead of flickering.
        if !status.is("error") {
            status.set("connecting", format!("Connecting to {}", cam.name()));
        }
        let result =
            cam.open_session(Duration::from_secs(5)).and_then(|()| stream(&mut cam, &mut out, &mut ctl, &mut status));
        cam.close_session();
        if result.as_ref().err().is_some_and(|e| e == STALE_VIRTUAL_CAMERA) {
            return ExitCode::FAILURE;
        }
        if let Err(e) = result {
            status.set("error", e);
            ctl.idle(Duration::from_secs(2));
        }
        ctl.idle(Duration::from_millis(300));
    }
    ExitCode::SUCCESS
}

/// Commands arrive on a thread; EOF (the app quit) means quit.
fn spawn_stdin_reader(tx: Sender<Command>) {
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Command>(&line) {
                Ok(c) => {
                    if tx.send(c).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    // A background picture can make a line hundreds of kB long.
                    let start: String = line.chars().take(120).collect();
                    error(format!("bad command {start:?}: {e}"));
                }
            }
        }
        let _ = tx.send(Command::Quit);
    });
}

fn desc(cam: &mut ic::Camera, code: u16) -> Option<ptp::PropDesc> {
    let id = cam.next_transaction_id();
    let reply =
        cam.send(&ptp::command(op::GET_DEVICE_PROP_DESC, id, &[code as u32]), None, Duration::from_secs(5)).ok()?;
    if ptp::parse_response(&reply.response)?.code != rc::OK {
        return None;
    }
    ptp::parse_prop_desc(ptp::strip_data_header(&reply.data))
}

/// Read every known setting; also returns each one's PTP data type for writing.
fn read_props(cam: &mut ic::Camera) -> (Value, BTreeMap<&'static str, u16>) {
    let mut props = serde_json::Map::new();
    let mut types = BTreeMap::new();
    for &(name, code) in PROPS {
        let Some(d) = desc(cam, code) else { continue };
        types.insert(name, d.data_type);
        let mut p = json!({"value": d.current, "writable": d.writable});
        match d.form {
            PropForm::Enum(v) => p["options"] = json!(v),
            PropForm::Range { min, max, step } => p["range"] = json!({"min": min, "max": max, "step": step}),
            PropForm::None => {}
        }
        props.insert(name.to_string(), p);
    }
    (Value::Object(props), types)
}

fn stream(cam: &mut ic::Camera, out: &mut VirtualCam, ctl: &mut Control, status: &mut Status) -> Result<(), String> {
    let name = cam.name();
    let (props, mut types) = read_props(cam);
    emit(json!({"event": "camera", "name": name, "props": props}));

    let mut live = LiveView::start(cam, true)?;
    status.set("streaming", format!("{name} is live. Pick \"xcam\" in your video app."));

    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGRA);
    let mut pixels = Vec::new();
    let (mut frames, mut since, mut checked) = (0u32, Instant::now(), Instant::now());

    loop {
        ctl.poll();
        if ctl.quit {
            return Ok(());
        }
        if !ctl.pending.is_empty() {
            let mut pending = std::mem::take(&mut ctl.pending);
            // Apply in PROPS order: white balance must reach the camera before
            // the colour temperature that only exists in its K mode.
            let changes: Vec<(String, i64)> = PROPS.iter().filter_map(|(n, _)| pending.remove_entry(*n)).collect();
            let results = live.paused(|cam| {
                changes
                    .iter()
                    .map(|(name, value)| (name.clone(), *value, set_prop(cam, &types, name, *value)))
                    .collect::<Vec<_>>()
            })?;
            for (name, value, r) in results {
                if let Err(e) = r {
                    error(format!("couldn't set {name} to {value}: {e}"));
                }
            }
            // One change can affect another (white balance → colour temperature).
            let (props, t) = read_props(live.camera());
            types = t;
            emit(json!({"event": "camera", "name": name, "props": props}));
        }

        let frame = live.next(Duration::from_secs(3))?;
        let mut dec = JpegDecoder::new_with_options(ZCursor::new(&frame.jpeg), opts);
        dec.decode_headers().map_err(|e| format!("bad JPEG from the camera: {e:?}"))?;
        let info = dec.info().ok_or("JPEG without header")?;
        let (w, h) = (info.width as usize, info.height as usize);
        pixels.resize(dec.output_buffer_size().ok_or("JPEG size unknown")?, 0);
        dec.decode_into(&mut pixels).map_err(|e| format!("bad JPEG from the camera: {e:?}"))?;
        let (zoom, lut) = (ctl.zoom, ctl.lut.as_deref());
        out.push(|dst, stride| vcam::render(&pixels, w, h, dst, stride, zoom, lut), Some(&mut ctl.background))?;
        if let Some(e) = ctl.background.take_error() {
            error(e);
        }

        frames += 1;
        if checked.elapsed() >= Duration::from_secs(2) {
            checked = Instant::now();
            if !out.is_current() {
                // The camera extension was replaced; a fresh engine attaches to the new one.
                return Err(STALE_VIRTUAL_CAMERA.into());
            }
        }
        // Twice a second, so the app's fps readout is live.
        if since.elapsed() >= Duration::from_millis(500) {
            let fps = frames as f64 / since.elapsed().as_secs_f64();
            emit(
                json!({"event": "stats", "fps": (fps * 10.0).round() / 10.0, "width": w, "height": h, "dropped": out.dropped}),
            );
            (frames, since) = (0, Instant::now());
        }
    }
}

fn set_prop(cam: &mut ic::Camera, types: &BTreeMap<&str, u16>, name: &str, value: i64) -> Result<(), String> {
    let &(_, code) = PROPS.iter().find(|(n, _)| *n == name).ok_or("unknown setting")?;
    let data_type = *types.get(name).ok_or("the camera doesn't offer this setting")?;
    let id = cam.next_transaction_id();
    let reply = cam.send(
        &ptp::command(op::SET_DEVICE_PROP_VALUE, id, &[code as u32]),
        Some(&ptp::encode_value(data_type, value)),
        Duration::from_secs(5),
    )?;
    match ptp::parse_response(&reply.response).map(|r| r.code) {
        Some(rc::OK) => Ok(()),
        Some(c) => Err(format!("camera answered 0x{c:04X} {}", rc::name(c))),
        None => Err("no answer from the camera".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_parse() {
        let c: Command = serde_json::from_str(r#"{"cmd":"set","name":"film_simulation","value":11}"#).unwrap();
        assert!(matches!(c, Command::Set { ref name, value: 11 } if name == "film_simulation"));
        assert!(
            matches!(serde_json::from_str(r#"{"cmd":"zoom","value":1.5}"#).unwrap(), Command::Zoom { value } if value == 1.5)
        );
        assert!(matches!(serde_json::from_str(r#"{"cmd":"quit"}"#).unwrap(), Command::Quit));
        assert!(serde_json::from_str::<Command>(r#"{"cmd":"launch_missiles"}"#).is_err());
    }

    #[test]
    fn background_commands_parse() {
        use background::{Spec, Strength};
        let parse = |s: &str| match serde_json::from_str::<Command>(s) {
            Ok(Command::Background(spec)) => Some(spec),
            _ => None,
        };
        assert!(matches!(parse(r#"{"cmd":"background","mode":"none"}"#), Some(Spec::None)));
        assert!(matches!(
            parse(r#"{"cmd":"background","mode":"blur","strength":"strong"}"#),
            Some(Spec::Blur { strength: Strength::Strong })
        ));
        assert!(matches!(
            parse(r#"{"cmd":"background","mode":"gradient","top":[1,2,3],"bottom":[4,5,255]}"#),
            Some(Spec::Gradient { top: [1, 2, 3], bottom: [4, 5, 255] })
        ));
        assert!(matches!(parse(r#"{"cmd":"background","mode":"image","jpeg":"AAAA"}"#), Some(Spec::Image { .. })));
        assert!(parse(r#"{"cmd":"background","mode":"lava"}"#).is_none());
        assert!(parse(r#"{"cmd":"background","mode":"gradient","top":[1,2,300],"bottom":[0,0,0]}"#).is_none());
    }

    #[test]
    fn repeated_settings_collapse_to_latest() {
        let (tx, rx) = mpsc::channel();
        let mut ctl = Control {
            rx,
            quit: false,
            zoom: 1.0,
            lut: None,
            background: Background::default(),
            pending: BTreeMap::new(),
        };
        for v in [2600, 3000, 4200] {
            tx.send(Command::Set { name: "color_temperature".into(), value: v }).unwrap();
        }
        tx.send(Command::Zoom { value: 9.0 }).unwrap();
        ctl.poll();
        assert_eq!(ctl.pending.get("color_temperature"), Some(&4200));
        assert_eq!(ctl.pending.len(), 1);
        assert_eq!(ctl.zoom, 4.0, "clamped");
        assert!(!ctl.quit);
        drop(tx);
        ctl.poll();
        assert!(ctl.quit, "app gone means quit");
    }
}
