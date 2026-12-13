//! `xcam lab CODE V1 V2 …`: experiment with a device property while live view
//! runs. For each value it sets the property, lets the camera settle, and
//! reports the mean brightness of the live view, then restores the original.
//! Used to identify which Fujifilm property does what, objectively.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::live::LiveView;
use crate::{ic, ptp};

pub fn main(args: &[String]) -> ExitCode {
    let parse = |s: &str| {
        let s = s.trim_start_matches("0x");
        i64::from_str_radix(s, 16).ok().or_else(|| s.parse().ok())
    };
    let af = args.first().map(String::as_str) == Some("af");
    let dump = args.first().map(String::as_str) == Some("dump");
    let raw = args.first().map(String::as_str) == Some("raw");
    let opmode = args.first().map(String::as_str) == Some("op");
    let args = if raw || opmode { &args[1..] } else { args };
    let Some(code) = (if af || dump { Some(0xD208) } else { args.first().and_then(|a| parse(a)).map(|c| c as u16) })
    else {
        eprintln!("usage: xcam lab <prop hex> <value> [value…]   (values decimal; negative allowed)");
        return ExitCode::FAILURE;
    };
    let values: Vec<i64> = args[1..].iter().filter_map(|v| v.parse().ok()).collect();

    let browser = ic::Browser::start();
    let Some(mut cam) = browser.find_fujifilm(Duration::from_secs(10)) else {
        eprintln!("✗ no camera");
        return ExitCode::FAILURE;
    };
    if let Err(e) = cam.open_session(Duration::from_secs(5)) {
        eprintln!("✗ {e}");
        return ExitCode::FAILURE;
    }
    let r = if dump {
        dump_props(&mut cam)
    } else if af {
        autofocus(&mut cam)
    } else if opmode {
        raw_op(&mut cam, code, &values)
    } else if raw {
        raw_set(&mut cam, code, &values)
    } else {
        run(&mut cam, code, &values)
    };
    cam.close_session();
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("✗ {e}");
            ExitCode::FAILURE
        }
    }
}

fn desc(cam: &mut ic::Camera, code: u16) -> Result<ptp::PropDesc, String> {
    let id = cam.next_transaction_id();
    let reply = cam.send(&ptp::command(0x1014, id, &[code as u32]), None, Duration::from_secs(5))?;
    ptp::parse_prop_desc(ptp::strip_data_header(&reply.data)).ok_or_else(|| format!("no description for 0x{code:04X}"))
}

/// `xcam lab dump`: every vendor property with its type, value and allowed values.
fn dump_props(cam: &mut ic::Camera) -> Result<(), String> {
    let id = cam.next_transaction_id();
    let reply = cam.send(&ptp::command(0x1001, id, &[]), None, Duration::from_secs(5))?;
    let info = ptp::parse_device_info(ptp::strip_data_header(&reply.data)).ok_or("could not parse DeviceInfo")?;
    for code in info.properties.iter().copied().filter(|c| *c >= 0xD000) {
        match desc(cam, code) {
            Ok(d) => println!(
                "0x{code:04X} type {:>2} {} current {:>10} {}{:?}",
                d.data_type,
                if d.writable { "rw" } else { "ro" },
                d.current,
                d.text.as_deref().map(|t| format!("{t:?} ")).unwrap_or_default(),
                d.form
            ),
            Err(e) => println!("0x{code:04X} {e}"),
        }
    }
    Ok(())
}

fn run(cam: &mut ic::Camera, code: u16, values: &[i64]) -> Result<(), String> {
    let d = desc(cam, code)?;
    println!("0x{code:04X}: type {} current {} {:?}", d.data_type, d.current, d.form);
    let original = d.current;
    let data_type = d.data_type;

    let mut live = LiveView::start(cam, true)?;
    let set = |cam: &mut ic::Camera, v: i64| -> Result<u16, String> {
        let id = cam.next_transaction_id();
        let reply = cam.send(
            &ptp::command(0x1016, id, &[code as u32]),
            Some(&ptp::encode_value(data_type, v)),
            Duration::from_secs(5),
        )?;
        Ok(ptp::parse_response(&reply.response).map_or(0, |r| r.code))
    };

    println!("  baseline        brightness {}", brightness(&mut live)?);
    for &v in values {
        let t = Instant::now();
        let rc = live.paused(|cam| set(cam, v))??;
        live.next(Duration::from_secs(3))?;
        let gap = t.elapsed();
        settle(&mut live)?;
        let now = desc(live.camera(), code).map(|d| d.current).unwrap_or(i64::MIN);
        println!(
            "  set {v:>6} → 0x{rc:04X} {:<14} now {now:>6}  brightness {}  (picture gap {} ms)",
            ptp::rc::name(rc),
            brightness(&mut live)?,
            gap.as_millis()
        );
    }
    let rc = live.paused(|cam| set(cam, original))??;
    settle(&mut live)?;
    println!("  restored {original} → 0x{rc:04X}  brightness {}", brightness(&mut live)?);
    Ok(())
}

/// Keep live view flowing for a moment so the camera applies the change.
fn settle(live: &mut LiveView) -> Result<(), String> {
    let until = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < until {
        live.next(Duration::from_secs(3))?;
    }
    Ok(())
}

/// Mean brightness and colour over 5 frames, printed as "Y r/g/b".
fn brightness(live: &mut LiveView) -> Result<String, String> {
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut sum = [0.0f64; 3];
    let mut n = 0.0;
    let (mut size, mut bytes) = ((0, 0), 0);
    for _ in 0..5 {
        let f = live.next(Duration::from_secs(3))?;
        let mut dec = JpegDecoder::new_with_options(ZCursor::new(&f.jpeg), opts);
        let px = dec.decode().map_err(|e| format!("decode: {e:?}"))?;
        size = dec.dimensions().unwrap_or_default();
        bytes = f.jpeg.len();
        for c in px.chunks_exact(3) {
            sum[0] += c[0] as f64;
            sum[1] += c[1] as f64;
            sum[2] += c[2] as f64;
        }
        n += (px.len() / 3) as f64;
    }
    let [r, g, b] = sum.map(|v| v / n);
    Ok(format!(
        "{:.1} (r {r:.1} g {g:.1} b {b:.1}) {}x{} {} KB",
        0.299 * r + 0.587 * g + 0.114 * b,
        size.0,
        size.1,
        bytes / 1024
    ))
}

fn set_u16(cam: &mut ic::Camera, code: u16, v: u16) -> Result<u16, String> {
    let id = cam.next_transaction_id();
    let reply = cam.send(&ptp::command(0x1016, id, &[code as u32]), Some(&v.to_le_bytes()), Duration::from_secs(5))?;
    Ok(ptp::parse_response(&reply.response).map_or(0, |r| r.code))
}

/// libgphoto2's Fuji focus sequence: D208=0x0200, InitiateCapture, poll D209.
/// Reads nothing before live view starts: reading D208's and D209's
/// descriptions in one session left the X-T4 answering Device Busy until it
/// was power-cycled (reproduced twice).
fn autofocus(cam: &mut ic::Camera) -> Result<(), String> {
    const IDLE: u16 = 0x0304; // D208 value observed at rest
    let mut live = LiveView::start(cam, true)?;
    println!("live view on");
    let t = Instant::now();
    let report = live.paused(|cam| -> Result<String, String> {
        let a = set_u16(cam, 0xD208, 0x0200)?;
        let id = cam.next_transaction_id();
        let reply = cam.send(&ptp::command(0x100E, id, &[0, 0]), None, Duration::from_secs(5))?;
        let ic = ptp::parse_response(&reply.response).map_or(0, |r| r.code);
        let mut statuses = Vec::new();
        let until = Instant::now() + Duration::from_secs(4);
        loop {
            let id = cam.next_transaction_id();
            let reply = cam.send(&ptp::command(0x1015, id, &[0xD209]), None, Duration::from_secs(5))?;
            let d = ptp::strip_data_header(&reply.data);
            let s = if d.len() >= 2 { u16::from_le_bytes([d[0], d[1]]) as i64 } else { -1 };
            if statuses.last() != Some(&s) {
                statuses.push(s);
            }
            if s != 1 || Instant::now() > until {
                break;
            }
            ic::pause(Duration::from_millis(30));
        }
        let b = set_u16(cam, 0xD208, IDLE)?;
        Ok(format!(
            "set 0x0200 → 0x{a:04X}; InitiateCapture → 0x{ic:04X} {}; AF status {statuses:?}; restore → 0x{b:04X}",
            ptp::rc::name(ic)
        ))
    })??;
    println!("{report}  ({} ms incl. live-view restart)", t.elapsed().as_millis());
    live.next(Duration::from_secs(3))?;
    println!("live view resumed");
    Ok(())
}

/// `xcam lab raw CODE V…`: GetDevicePropValue / SetDevicePropValue as u16,
/// no description and no live view. For probing a camera that refuses control.
fn raw_set(cam: &mut ic::Camera, code: u16, values: &[i64]) -> Result<(), String> {
    let get = |cam: &mut ic::Camera| -> Result<String, String> {
        let id = cam.next_transaction_id();
        let r = cam.send(&ptp::command(0x1015, id, &[code as u32]), None, Duration::from_secs(5))?;
        let rc = ptp::parse_response(&r.response).map_or(0, |r| r.code);
        Ok(format!("{:02X?} (0x{rc:04X})", ptp::strip_data_header(&r.data)))
    };
    println!("0x{code:04X} = {}", get(cam)?);
    for &v in values {
        let rc = set_u16(cam, code, v as u16)?;
        println!("  set {v} → 0x{rc:04X} {}; now {}", ptp::rc::name(rc), get(cam)?);
    }
    Ok(())
}

/// `xcam lab op CODE P…`: send one PTP operation with u32 parameters, no data.
fn raw_op(cam: &mut ic::Camera, code: u16, params: &[i64]) -> Result<(), String> {
    let id = cam.next_transaction_id();
    let p: Vec<u32> = params.iter().map(|&v| v as u32).collect();
    let r = cam.send(&ptp::command(code, id, &p), None, Duration::from_secs(10))?;
    let rc = ptp::parse_response(&r.response).map_or(0, |r| r.code);
    let resp = ptp::parse_response(&r.response).map(|r| r.params).unwrap_or_default();
    let data = ptp::strip_data_header(&r.data);
    println!(
        "op 0x{code:04X} {p:?} → 0x{rc:04X} {} params {resp:X?}, {} data bytes {:02X?}",
        ptp::rc::name(rc),
        data.len(),
        &data[..data.len().min(48)]
    );
    Ok(())
}
