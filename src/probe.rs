//! `xcam probe`: can this Mac pull live-view frames from a Fujifilm X camera
//! over USB through ImageCaptureCore? Prints a diagnosis and saves one frame.

use crate::{ic, live, ptp};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use ptp::{fuji, op};

const T: Duration = Duration::from_secs(5);

pub fn main(args: &[String]) -> ExitCode {
    let frames: usize = flag(args, "--frames").and_then(|v| v.parse().ok()).unwrap_or(30);
    let out = flag(args, "--out").unwrap_or_else(|| "xcam-frame.jpg".into());

    match probe(frames, &out) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("\n✗ {e}");
            ExitCode::FAILURE
        }
    }
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

fn step(n: u8, what: &str) {
    println!("\n[{n}] {what}");
}

/// Run one PTP transaction and return (response, data phase without header).
fn tx(cam: &mut ic::Camera, code: u16, params: &[u32], out: Option<&[u8]>) -> Result<(ptp::Response, Vec<u8>), String> {
    let id = cam.next_transaction_id();
    let reply = cam.send(&ptp::command(code, id, params), out, T)?;
    let resp = ptp::parse_response(&reply.response)
        .ok_or_else(|| format!("unreadable PTP response for op 0x{code:04X}: {:02X?}", reply.response))?;
    Ok((resp, ptp::strip_data_header(&reply.data).to_vec()))
}

fn probe(frames: usize, out: &str) -> Result<(), String> {
    step(1, "Looking for a camera via ImageCaptureCore…");
    let browser = ic::Browser::start();
    ic::pause(Duration::from_secs(2));
    for d in browser.list() {
        println!("    sees: {d}");
    }
    let mut cam = browser.find_fujifilm(Duration::from_secs(10)).ok_or(
        "no Fujifilm camera found. Is it on, plugged in with a data cable, and set to \
         CONNECTION MODE → USB TETHER SHOOTING AUTO?",
    )?;
    println!("    found: {}", cam.name());

    step(2, "Opening a PTP session (shared with macOS's ptpcamerad)…");
    cam.open_session(T).map_err(|e| format!("could not open a session: {e}"))?;
    println!("    session open");

    let result = run_session(&mut cam, frames, out);
    cam.close_session();
    result
}

fn run_session(cam: &mut ic::Camera, frames: usize, out: &str) -> Result<(), String> {
    step(3, "GetDeviceInfo");
    let (resp, data) = tx(cam, op::GET_DEVICE_INFO, &[], None)?;
    if !resp.is_ok() {
        return Err(format!("GetDeviceInfo failed: response 0x{:04X}", resp.code));
    }
    let info = ptp::parse_device_info(&data).ok_or("could not parse DeviceInfo")?;
    println!("    {} {}  firmware {}", info.manufacturer, info.model, info.device_version);
    println!("    vendor ext 0x{:X} \"{}\"", info.vendor_extension_id, info.vendor_extension_desc);
    println!("    {} operations, {} properties", info.operations.len(), info.properties.len());
    println!("    vendor ops:   {}", hex_list(info.operations.iter().filter(|c| **c >= 0x9000)));
    println!("    vendor props: {}", hex_list(info.properties.iter().filter(|c| **c >= 0xD000)));
    let can_open_capture = info.supports_op(op::INITIATE_OPEN_CAPTURE);
    println!("    InitiateOpenCapture supported: {can_open_capture}");

    if std::env::var_os("XCAM_PROPS").is_some() {
        step(9, "Vendor property descriptions (GetDevicePropDesc)");
        for &code in
            info.properties.iter().filter(|c| **c < 0xD000 || std::env::var("XCAM_PROPS").as_deref() == Ok("all"))
        {
            match tx(cam, 0x1014, &[code as u32], None) {
                Ok((r, data)) if r.is_ok() => match ptp::parse_prop_desc(&data) {
                    Some(d) => println!(
                        "    {code:04X} t{} {} cur={}{} {:?}",
                        d.data_type,
                        if d.writable { "rw" } else { "ro" },
                        d.current,
                        d.text.map(|t| format!(" \"{t}\"")).unwrap_or_default(),
                        d.form
                    ),
                    None => println!("    {code:04X} unparsed {} bytes", data.len()),
                },
                Ok((r, _)) => println!("    {code:04X} → 0x{:04X}", r.code),
                Err(e) => println!("    {code:04X} error {e}"),
            }
        }
        return Ok(());
    }

    if info.supports_prop(fuji::PRIORITY_MODE) {
        let (r, cur) = tx(cam, op::GET_DEVICE_PROP_VALUE, &[fuji::PRIORITY_MODE as u32], None)?;
        println!("    priority mode now: {:02X?} (0x{:04X}); 2 = computer", cur, r.code);
    }

    step(4, "Starting live view (priority → PC, InitiateOpenCapture)");
    let set_priority = info.supports_prop(fuji::PRIORITY_MODE);
    let mut live = live::LiveView::start(cam, set_priority)?;
    println!("    live view on");

    step(5, &format!("Fetching {frames} live-view frames (GetObject + DeleteObject 0x{:08X})", fuji::LIVEVIEW_HANDLE));
    let started = Instant::now();
    let (mut ok, mut bytes, mut waits, mut last_err) = (0usize, 0usize, 0u32, None);
    let mut distinct = std::collections::HashSet::new();
    let seed = std::hash::RandomState::new();
    for i in 0..frames {
        match live.next(Duration::from_secs(3)) {
            Ok(frame) => {
                ok += 1;
                waits += frame.waits;
                bytes += frame.jpeg.len();
                distinct.insert(std::hash::BuildHasher::hash_one(&seed, &frame.jpeg));
                if i == 0 {
                    std::fs::write(out, &frame.jpeg).map_err(|e| format!("writing {out}: {e}"))?;
                    println!("    frame 0: {} bytes JPEG → saved {out}", frame.jpeg.len());
                }
            }
            Err(e) => last_err = Some(format!("frame {i}: {e}")),
        }
    }
    let secs = started.elapsed().as_secs_f64();
    drop(live);

    println!();
    if ok == 0 {
        return Err(format!(
            "no live-view frames. Last problem: {}",
            last_err.unwrap_or_else(|| "none recorded".into())
        ));
    }
    println!(
        "✓ {ok}/{frames} frames in {secs:.1}s → {:.1} fps, {} distinct, avg {} KB/frame, {:.1} not-ready polls/frame",
        ok as f64 / secs,
        distinct.len(),
        bytes / ok / 1024,
        waits as f64 / ok as f64
    );
    if let Some(e) = last_err {
        println!("  (some frames failed; last: {e})");
    }
    Ok(())
}

fn hex_list<'a>(codes: impl Iterator<Item = &'a u16>) -> String {
    let v: Vec<String> = codes.map(|c| format!("{c:04X}")).collect();
    if v.is_empty() { "none".into() } else { v.join(" ") }
}
