//! `xcam run`: stream the camera's live view into the "xcam" virtual camera.
//! Survives the camera being unplugged or switched off: it waits and reconnects.

use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::ic;
use crate::live::LiveView;
use crate::vcam::{self, VirtualCam};

pub fn main(args: &[String]) -> ExitCode {
    // --bench: capture and decode only, without the virtual camera (for measuring speed).
    let bench = args.iter().any(|a| a == "--bench");
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        let _ = ctrlc::set_handler(move || stop.store(true, Ordering::SeqCst));
    }

    let mut out = if bench {
        println!("bench mode: not sending to the virtual camera");
        None
    } else {
        match VirtualCam::connect(Duration::from_secs(10)) {
            Ok(v) => {
                println!("✓ connected to the \"xcam\" virtual camera");
                Some(v)
            }
            Err(e) => {
                eprintln!("✗ {e}");
                return ExitCode::FAILURE;
            }
        }
    };

    let browser = ic::Browser::start();
    let mut announced = false;
    while !stop.load(Ordering::SeqCst) {
        let Some(mut cam) = browser.find_fujifilm(Duration::from_secs(2)) else {
            if !announced {
                println!("… waiting for the camera (on, USB connected, CONNECTION MODE → USB TETHER SHOOTING AUTO)");
                announced = true;
            }
            continue;
        };
        announced = false;
        if let Err(e) = cam.open_session(Duration::from_secs(5)) {
            eprintln!("✗ could not open the camera: {e}; retrying");
            ic::pause(Duration::from_secs(1));
            continue;
        }
        println!("✓ {} connected", cam.name());
        match stream(&mut cam, &mut out, &stop) {
            Ok(()) => {}
            Err(e) => eprintln!("✗ {e}; reconnecting…"),
        }
        cam.close_session();
        ic::pause(Duration::from_millis(500));
    }
    println!("stopped");
    ExitCode::SUCCESS
}

fn stream(cam: &mut ic::Camera, out: &mut Option<VirtualCam>, stop: &AtomicBool) -> Result<(), String> {
    let mut live = LiveView::start(cam, true)?;
    println!("▶ streaming. Pick \"xcam\" in your video app. Ctrl-C to stop.");

    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGRA);
    let mut pixels = Vec::new();
    let mut stats = Stats::default();

    while !stop.load(Ordering::SeqCst) {
        let t0 = Instant::now();
        let frame = live.next(Duration::from_secs(3))?;
        let t1 = Instant::now();

        let mut dec = JpegDecoder::new_with_options(ZCursor::new(&frame.jpeg), opts);
        dec.decode_headers().map_err(|e| format!("bad JPEG: {e:?}"))?;
        let info = dec.info().ok_or("JPEG without header")?;
        let (w, h) = (info.width as usize, info.height as usize);
        pixels.resize(dec.output_buffer_size().ok_or("JPEG size unknown")?, 0);
        dec.decode_into(&mut pixels).map_err(|e| format!("bad JPEG: {e:?}"))?;
        let t2 = Instant::now();

        if let Some(out) = out.as_mut() {
            out.push(|dst, stride| vcam::render(&pixels, w, h, dst, stride, 1.0, None), None)?;
        }
        let t3 = Instant::now();

        stats.add(t1 - t0, t2 - t1, t3 - t2, &frame.jpeg, (w, h));
        if stats.since.elapsed() >= Duration::from_secs(5) {
            stats.print(out.as_ref().map_or(0, |o| o.dropped));
            stats = Stats::default();
        }
    }
    Ok(())
}

#[derive(Default)]
struct Stats {
    since: Option<Instant>,
    frames: u32,
    fetch: Duration,
    decode: Duration,
    push: Duration,
    size: (usize, usize),
    /// Hashes of the JPEGs seen, to report how many frames were actually new.
    distinct: std::collections::HashSet<u64>,
}

trait Elapsed {
    fn elapsed(&self) -> Duration;
}
impl Elapsed for Option<Instant> {
    fn elapsed(&self) -> Duration {
        self.map(|t| t.elapsed()).unwrap_or_default()
    }
}

impl Stats {
    fn add(&mut self, fetch: Duration, decode: Duration, push: Duration, jpeg: &[u8], size: (usize, usize)) {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        jpeg.hash(&mut h);
        self.distinct.insert(h.finish());
        self.since.get_or_insert_with(Instant::now);
        self.frames += 1;
        self.fetch += fetch;
        self.decode += decode;
        self.push += push;
        self.size = size;
    }

    fn print(&self, dropped: u64) {
        let n = self.frames.max(1) as f64;
        let ms = |d: Duration| d.as_secs_f64() * 1e3 / n;
        println!(
            "  {:.1} fps ({} of {} frames new)  {}x{}  wait-for-camera {:.1} ms  decode {:.1} ms  push {:.1} ms  dropped {dropped}",
            self.frames as f64 / self.since.elapsed().as_secs_f64(),
            self.distinct.len(),
            self.frames,
            self.size.0,
            self.size.1,
            ms(self.fetch),
            ms(self.decode),
            ms(self.push),
        );
    }
}
