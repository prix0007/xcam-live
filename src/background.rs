//! Replaces what is behind the person: blur, a gradient, or a picture.
//!
//! Apple's Vision framework finds the person, on this Mac. Choosing a
//! background is a privacy choice, so this fails closed: whenever there is no
//! mask (Vision is still loading its model, about 1-2 s, or it failed) the
//! whole frame is covered, never shown as it is.
//!
//! Finding the person well takes most of a frame's 33 ms, so it runs on its
//! own thread while the next frame is fetched. Each frame waits for its own
//! mask, going out one frame later, so the cut-out fits moving hands exactly.

use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use base64::Engine as _;
use objc2::rc::{Retained, autoreleasepool};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetHeight, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVPixelFormatType_32BGRA, kCVPixelFormatType_OneComponent8,
};
use objc2_foundation::NSArray;
use objc2_vision::{
    VNGeneratePersonSegmentationRequest, VNGeneratePersonSegmentationRequestQualityLevel, VNRequest,
    VNSequenceRequestHandler,
};
use serde::Deserialize;
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::vcam::{self, HEIGHT, WIDTH};

/// A background as the app asks for it.
#[derive(Deserialize, Debug)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Spec {
    None,
    Blur { strength: Strength },
    Gradient { top: [u8; 3], bottom: [u8; 3] },
    Image { jpeg: String },
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Strength {
    Light,
    Strong,
}

#[derive(Default)]
enum Mode {
    #[default]
    None,
    Blur(Strength),
    /// A WIDTH x HEIGHT BGRA picture, tightly packed.
    Picture(Vec<u8>),
}

/// A video frame on its way to or from the finder thread.
struct Frame(Retained<CVPixelBuffer>);
// SAFETY: pixel buffers may be used from any thread, and a frame is handed
// over whole: only the thread that holds it touches it.
unsafe impl Send for Frame {}

/// A frame back from the finder thread.
type Answer = (Frame, Result<Mask, String>);

/// The finder thread's end of the line. Its first answer says whether it
/// loaded; after that it returns every frame with its mask, in order.
struct Finder {
    frames: Sender<Frame>,
    loaded: Receiver<Result<(), String>>,
    found: Receiver<Answer>,
    ready: bool,
    /// A frame is with the thread.
    busy: bool,
    /// That frame is from before the background was switched off.
    stale: bool,
}

impl Finder {
    /// `load` runs on the new thread and gives the function that finds the person.
    fn start<F>(load: impl FnOnce() -> Result<F, String> + Send + 'static) -> Finder
    where
        F: FnMut(&CVPixelBuffer) -> Result<Mask, String>,
    {
        let (frames, todo) = mpsc::channel::<Frame>();
        let (loaded_tx, loaded) = mpsc::channel();
        let (done, found) = mpsc::channel();
        std::thread::spawn(move || {
            vcam::streaming_priority();
            let mut find = match load() {
                Ok(f) => f,
                Err(e) => return drop(loaded_tx.send(Err(e))),
            };
            let _ = loaded_tx.send(Ok(()));
            // Ends when the Finder is dropped.
            for frame in todo {
                let mask = find(&frame.0);
                if done.send((frame, mask)).is_err() {
                    return;
                }
            }
        });
        Finder { frames, loaded, found, ready: false, busy: false, stale: false }
    }
}

/// How much of each spot is person, 0-255. Coarser than the frame, and
/// stretched over all of it.
struct Mask {
    w: usize,
    h: usize,
    data: Vec<u8>,
}

#[derive(Default)]
pub struct Background {
    mode: Mode,
    /// Started with the first background, and kept: loading takes a second or two.
    finder: Option<Finder>,
    mask: Option<Mask>,
    error: Option<String>,
}

impl Background {
    /// Change the background. On an error the current one stays, except that
    /// "none" becomes blur: someone who asked to be covered must not be shown.
    pub fn set(&mut self, spec: Spec) -> Result<(), String> {
        let (mode, result) = match spec {
            Spec::None => (Some(Mode::None), Ok(())),
            Spec::Blur { strength } => (Some(Mode::Blur(strength)), Ok(())),
            Spec::Gradient { top, bottom } => (Some(Mode::Picture(gradient(top, bottom))), Ok(())),
            Spec::Image { jpeg } => match picture(&jpeg) {
                Ok(p) => (Some(Mode::Picture(p)), Ok(())),
                Err(e) if self.is_on() => (None, Err(e)),
                Err(e) => (Some(Mode::Blur(Strength::Strong)), Err(e)),
            },
        };
        if let Some(mode) = mode {
            self.mode = mode;
        }
        if self.is_on() {
            // Load the model now, off the streaming thread; also retries after a failure.
            self.finder.get_or_insert_with(|| Finder::start(Segmenter::load));
        } else {
            // Both are out of date by the time a background is chosen again.
            self.mask = None;
            if let Some(f) = &mut self.finder {
                f.stale = f.busy;
            }
        }
        result
    }

    pub fn is_on(&self) -> bool {
        !matches!(self.mode, Mode::None)
    }

    /// A Vision failure to tell the user about, once.
    pub fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }

    /// Hand in the newest frame and get back the one to `apply` and send now:
    /// the previous frame, whose mask is ready, or `frame` itself while there
    /// are no masks. None (send nothing) for the first frame that waits.
    pub fn exchange(&mut self, frame: Retained<CVPixelBuffer>) -> Option<Retained<CVPixelBuffer>> {
        match self.next_masked(&frame) {
            Ok(Next::Loading) => Some(frame),
            Ok(Next::Waiting) => None,
            Ok(Next::Found(previous)) => Some(previous),
            Err(e) => {
                self.fail(e);
                Some(frame)
            }
        }
    }

    fn next_masked(&mut self, frame: &Retained<CVPixelBuffer>) -> Result<Next, String> {
        let Some(finder) = &mut self.finder else { return Ok(Next::Loading) };
        if !finder.ready {
            match finder.loaded.try_recv() {
                Ok(result) => result?,
                Err(TryRecvError::Empty) => return Ok(Next::Loading),
                Err(TryRecvError::Disconnected) => return Err("it stopped while loading".into()),
            }
            finder.ready = true;
        }
        let mut next = Next::Waiting;
        if std::mem::take(&mut finder.busy) {
            let (previous, mask) = finder.found.recv_timeout(Duration::from_secs(2)).map_err(|_| "no answer")?;
            if !std::mem::take(&mut finder.stale) {
                self.mask = Some(steady(self.mask.take(), mask?));
                next = Next::Found(previous.0);
            }
        }
        finder.frames.send(Frame(frame.clone())).map_err(|_| "it stopped")?;
        finder.busy = true;
        Ok(next)
    }

    fn fail(&mut self, e: String) {
        self.finder = None;
        self.mask = None;
        self.error = Some(format!(
            "Couldn't find the person in the picture, so all of it is covered. Choose a background again to retry. ({e})"
        ));
    }

    /// Cover everything but the person in a BGRA frame of WIDTH x HEIGHT.
    pub fn apply(&self, frame: &mut [u8], stride: usize) {
        let mask = self.mask.as_ref();
        match &self.mode {
            Mode::None => {}
            Mode::Blur(strength) => {
                let small = blurred(frame, stride, mask, *strength);
                composite(frame, stride, mask, &Backdrop::Small(&small));
            }
            Mode::Picture(p) => composite(frame, stride, mask, &Backdrop::Full(p)),
        }
    }
}

enum Next {
    Loading,
    Waiting,
    Found(Retained<CVPixelBuffer>),
}

/// Slower than this on average and the video would visibly stutter.
const TOO_SLOW_MS: f32 = 45.0;

/// Vision's person finder. Stateful: it steadies the mask over a video.
struct Segmenter {
    request: Retained<VNGeneratePersonSegmentationRequest>,
    handler: Retained<VNSequenceRequestHandler>,
}

impl Segmenter {
    /// Load the model by trying it on a blank frame, which takes a second or
    /// two, and give the function that finds the person in a frame.
    fn load() -> Result<impl FnMut(&CVPixelBuffer) -> Result<Mask, String>, String> {
        let s = Segmenter::new();
        s.mask(&*blank_frame()?)?;
        // Moving average, starting low so that one slow frame doesn't count.
        let (mut average, mut fast) = (0.0, false);
        Ok(move |frame: &CVPixelBuffer| {
            let start = Instant::now();
            let mask = s.mask(frame)?;
            average += (start.elapsed().as_secs_f32() * 1000.0 - average) / 30.0;
            if !fast && average > TOO_SLOW_MS {
                fast = true;
                // SAFETY: a setter with a valid value.
                unsafe { s.request.setQualityLevel(VNGeneratePersonSegmentationRequestQualityLevel::Fast) };
            }
            // The fast mask is coarse and nearly on/off.
            Ok(if fast { soften(mask) } else { mask })
        })
    }

    fn new() -> Segmenter {
        // SAFETY: plain object creation and setters with valid values.
        unsafe {
            let request = VNGeneratePersonSegmentationRequest::new();
            // Measured on an M1 Pro: fast 9 ms, balanced 21-33 ms, accurate 90 ms.
            // Fast loses hands and leaves holes in clothes.
            request.setQualityLevel(VNGeneratePersonSegmentationRequestQualityLevel::Balanced);
            request.setOutputPixelFormat(kCVPixelFormatType_OneComponent8);
            Segmenter { request, handler: VNSequenceRequestHandler::new() }
        }
    }

    fn mask(&self, frame: &CVPixelBuffer) -> Result<Mask, String> {
        // Vision can crash when two threads first use it at the same time, as
        // when a new finder starts while a failed one is still finishing.
        static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        autoreleasepool(|_| {
            let request: Retained<VNRequest> =
                Retained::into_super(Retained::into_super(Retained::into_super(self.request.clone())));
            let requests = NSArray::from_retained_slice(&[request]);
            // SAFETY: valid objects; the result's pixel buffer is only read while locked,
            // and `rows` stays within its height * bytes-per-row.
            unsafe {
                self.handler
                    .performRequests_onCVPixelBuffer_error(&requests, frame)
                    .map_err(|e| e.localizedDescription().to_string())?;
                let found = self.request.results().and_then(|r| r.firstObject()).ok_or("no mask")?;
                let pb = found.pixelBuffer();
                if CVPixelBufferLockBaseAddress(&pb, CVPixelBufferLockFlags::ReadOnly) != 0 {
                    return Err("the mask can't be read".into());
                }
                let (w, h) = (CVPixelBufferGetWidth(&pb), CVPixelBufferGetHeight(&pb));
                let stride = CVPixelBufferGetBytesPerRow(&pb);
                let base = CVPixelBufferGetBaseAddress(&pb).cast::<u8>();
                let mut data = Vec::with_capacity(w * h);
                if !base.is_null() && stride >= w {
                    let rows = std::slice::from_raw_parts(base, stride * h);
                    rows.chunks_exact(stride).for_each(|r| data.extend_from_slice(&r[..w]));
                }
                CVPixelBufferUnlockBaseAddress(&pb, CVPixelBufferLockFlags::ReadOnly);
                if data.is_empty() { Err("empty mask".into()) } else { Ok(Mask { w, h, data }) }
            }
        })
    }
}

fn blank_frame() -> Result<Retained<CVPixelBuffer>, String> {
    let mut pb: *mut CVPixelBuffer = std::ptr::null_mut();
    // SAFETY: on success the function stores a +1 pixel buffer in `pb`.
    unsafe {
        let st = CVPixelBufferCreate(None, WIDTH, HEIGHT, kCVPixelFormatType_32BGRA, None, (&mut pb).into());
        Retained::from_raw(pb).ok_or(format!("no pixel buffer ({st})"))
    }
}

/// Vision's fast mask is nearly on/off, which shows as stairs once stretched
/// over the frame: average each spot with its neighbours (weights 1-2-1).
fn soften(mask: Mask) -> Mask {
    let Mask { w, h, data } = mask;
    let pass = |src: &[u8], near: &dyn Fn(usize, usize) -> (usize, usize)| -> Vec<u8> {
        (0..w * h)
            .map(|i| {
                let (a, b) = near(i % w, i / w);
                ((src[a] as u16 + 2 * src[i] as u16 + src[b] as u16 + 2) / 4) as u8
            })
            .collect()
    };
    let across = pass(&data, &|x, y| (y * w + x.saturating_sub(1), y * w + (x + 1).min(w - 1)));
    let data = pass(&across, &|x, y| (y.saturating_sub(1) * w + x, (y + 1).min(h - 1) * w + x));
    Mask { w, h, data }
}

/// Even out flicker: small changes are averaged with the last mask, while
/// real movement is taken at once so the mask never trails behind.
fn steady(last: Option<Mask>, mut new: Mask) -> Mask {
    if let Some(last) = last.filter(|l| (l.w, l.h) == (new.w, new.h)) {
        for (n, &l) in new.data.iter_mut().zip(&last.data) {
            if n.abs_diff(l) < 48 {
                *n = (*n as u16 + l as u16).div_ceil(2) as u8;
            }
        }
    }
    new
}

/// Two colours (RGB) from top to bottom, dithered so the steps don't show.
fn gradient(top: [u8; 3], bottom: [u8; 3]) -> Vec<u8> {
    const BAYER: [[f32; 4]; 4] = [[0., 8., 2., 10.], [12., 4., 14., 6.], [3., 11., 1., 9.], [15., 7., 13., 5.]];
    let mut out = Vec::with_capacity(WIDTH * HEIGHT * 4);
    for y in 0..HEIGHT {
        let t = y as f32 / (HEIGHT - 1) as f32;
        let c: [f32; 3] = std::array::from_fn(|i| top[i] as f32 + (bottom[i] as f32 - top[i] as f32) * t);
        for x in 0..WIDTH {
            let d = (BAYER[y % 4][x % 4] + 0.5) / 16.0;
            out.extend_from_slice(&[(c[2] + d) as u8, (c[1] + d) as u8, (c[0] + d) as u8, 255]);
        }
    }
    out
}

/// A base64 JPEG, cropped and scaled to fill the frame.
fn picture(base64: &str) -> Result<Vec<u8>, String> {
    let jpeg = base64::prelude::BASE64_STANDARD.decode(base64).map_err(|e| format!("bad picture data: {e}"))?;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGRA);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(&jpeg), opts);
    let pixels = dec.decode().map_err(|e| format!("bad picture: {e:?}"))?;
    let info = dec.info().ok_or("picture without a size")?;
    let (w, h) = (info.width as usize, info.height as usize);
    if w < 2 || h < 2 || pixels.len() < w * h * 4 {
        return Err("the picture is too small".into());
    }
    let mut out = vec![0; WIDTH * HEIGHT * 4];
    vcam::render(&pixels, w, h, &mut out, WIDTH * 4, 1.0, None);
    Ok(out)
}

/// The blur works on a picture this many times smaller: quicker, and no
/// detail is left to lose.
const SHRINK: usize = 4;
const SW: usize = WIDTH / SHRINK;
const SH: usize = HEIGHT / SHRINK;

enum Backdrop<'a> {
    /// WIDTH x HEIGHT BGRA.
    Full(&'a [u8]),
    /// SW x SH, to be scaled up.
    Small(&'a [[f32; 4]]),
}

/// For each of `to` output positions, the two of `from` input positions it
/// lies between and how far along (0-1).
fn stretch(to: usize, from: usize) -> Vec<(usize, usize, f32)> {
    (0..to)
        .map(|i| {
            let s = ((i as f32 + 0.5) * from as f32 / to as f32 - 0.5).clamp(0.0, (from - 1) as f32);
            (s as usize, (s as usize + 1).min(from - 1), s.fract())
        })
        .collect()
}

/// Share of the picture kept (0-1) for a mask value (0-255). Tuned on
/// sample photos: starting lower lets bits of the room through, and gains no
/// more of the hands.
fn keep(m: f32) -> f32 {
    let t = ((m / 255.0 - 0.4) / 0.35).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The frame, shrunk and blurred. The person counts for almost nothing in the
/// average, so their colours don't glow into the background around them.
fn blurred(frame: &[u8], stride: usize, mask: Option<&Mask>, strength: Strength) -> Vec<[f32; 4]> {
    let mut px = vec![[0f32; 4]; SW * SH];
    for (y, row) in px.chunks_exact_mut(SW).enumerate() {
        for (x, out) in row.iter_mut().enumerate() {
            let mut sum = [0u32; 3];
            for line in frame[y * SHRINK * stride..].chunks(stride).take(SHRINK) {
                for p in line[x * SHRINK * 4..][..SHRINK * 4].chunks_exact(4) {
                    (0..3).for_each(|k| sum[k] += p[k] as u32);
                }
            }
            let person = mask.map_or(0.0, |m| {
                let (mx, my) = ((2 * x + 1) * m.w / (2 * SW), (2 * y + 1) * m.h / (2 * SH));
                m.data[my * m.w + mx] as f32 / 255.0
            });
            let weight = 1.0 - 0.99 * person;
            let n = (SHRINK * SHRINK) as f32;
            *out = [sum[0] as f32 / n * weight, sum[1] as f32 / n * weight, sum[2] as f32 / n * weight, weight];
        }
    }
    let radius = match strength {
        Strength::Light => 3,
        Strength::Strong => 9,
    };
    // Three box blurs in a row are close to a Gaussian.
    let mut tmp = px.clone();
    for _ in 0..3 {
        for y in 0..SH {
            box_blur(&px[y * SW..], &mut tmp[y * SW..], SW, 1, radius);
        }
        for x in 0..SW {
            box_blur(&tmp[x..], &mut px[x..], SH, SW, radius);
        }
    }
    for p in &mut px {
        let w = p[3].max(1e-4);
        *p = [p[0] / w, p[1] / w, p[2] / w, 1.0];
    }
    px
}

/// Average each of `n` values `step` apart with `r` neighbours on both sides;
/// the edge values repeat outward.
fn box_blur(src: &[[f32; 4]], dst: &mut [[f32; 4]], n: usize, step: usize, r: usize) {
    let at = |i: isize| src[i.clamp(0, n as isize - 1) as usize * step];
    let r = r as isize;
    let scale = 1.0 / (2 * r + 1) as f32;
    let mut sum = [0f32; 4];
    for i in -r..=r {
        let v = at(i);
        (0..4).for_each(|k| sum[k] += v[k]);
    }
    for i in 0..n {
        dst[i * step] = sum.map(|s| s * scale);
        let (add, drop) = (at(i as isize + r + 1), at(i as isize - r));
        (0..4).for_each(|k| sum[k] += add[k] - drop[k]);
    }
}

/// Lay the person (`mask`) in `frame` over `backdrop`. Without a mask only
/// the backdrop is left.
fn composite(frame: &mut [u8], stride: usize, mask: Option<&Mask>, backdrop: &Backdrop) {
    let mask = mask.map(|m| (m, stretch(WIDTH, m.w), stretch(HEIGHT, m.h)));
    let (small_x, small_y) = (stretch(WIDTH, SW), stretch(HEIGHT, SH));

    let draw = |y: usize, row: &mut [u8]| {
        let mut kept = [0f32; WIDTH];
        if let Some((m, xs, ys)) = &mask {
            let (a, b, f) = ys[y];
            let (top, bottom) = (&m.data[a * m.w..][..m.w], &m.data[b * m.w..][..m.w]);
            let line: Vec<f32> = top.iter().zip(bottom).map(|(&t, &u)| t as f32 + (u as f32 - t as f32) * f).collect();
            for (k, &(a, b, f)) in kept.iter_mut().zip(xs) {
                *k = keep(line[a] + (line[b] - line[a]) * f);
            }
        }
        let mut blend = |x: usize, behind: [f32; 3]| {
            let (px, k) = (&mut row[x * 4..][..4], kept[x]);
            for c in 0..3 {
                px[c] = (behind[c] + (px[c] as f32 - behind[c]) * k + 0.5) as u8;
            }
            px[3] = 255;
        };
        match backdrop {
            Backdrop::Full(p) => {
                for (x, b) in p[y * WIDTH * 4..][..WIDTH * 4].chunks_exact(4).enumerate() {
                    blend(x, [b[0] as f32, b[1] as f32, b[2] as f32]);
                }
            }
            Backdrop::Small(p) => {
                let (a, b, f) = small_y[y];
                let (top, bottom) = (&p[a * SW..][..SW], &p[b * SW..][..SW]);
                let line: Vec<[f32; 3]> =
                    top.iter().zip(bottom).map(|(t, u)| std::array::from_fn(|c| t[c] + (u[c] - t[c]) * f)).collect();
                for (x, &(a, b, f)) in small_x.iter().enumerate() {
                    let (l, r) = (line[a], line[b]);
                    blend(x, std::array::from_fn(|c| l[c] + (r[c] - l[c]) * f));
                }
            }
        }
    };
    // Split the rows over a few cores, as vcam::render does.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(4);
    let rows_per = HEIGHT.div_ceil(threads);
    std::thread::scope(|scope| {
        for (i, rows) in frame[..stride * HEIGHT].chunks_mut(stride * rows_per).enumerate() {
            let draw = &draw;
            scope.spawn(move || {
                rows.chunks_mut(stride).enumerate().for_each(|(j, row)| draw(i * rows_per + j, &mut row[..WIDTH * 4]))
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const STRIDE: usize = WIDTH * 4 + 64;

    /// Bright pixels, with 7s in the row padding.
    fn room() -> Vec<u8> {
        let mut f = vec![7u8; STRIDE * HEIGHT];
        for row in f.chunks_mut(STRIDE) {
            row[..WIDTH * 4].chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&[200, 210, 220, 255]));
        }
        f
    }

    /// The left half is person.
    fn left_half() -> Mask {
        let (w, h) = (256, 192);
        Mask { w, h, data: (0..w * h).map(|i| if i % w < w / 2 { 255 } else { 0 }).collect() }
    }

    fn at(f: &[u8], x: usize, y: usize) -> [u8; 4] {
        f[y * STRIDE + x * 4..][..4].try_into().unwrap()
    }

    fn black() -> Spec {
        Spec::Gradient { top: [0; 3], bottom: [0; 3] }
    }

    #[test]
    fn person_is_kept_and_the_rest_replaced() {
        let mut bg = Background::default();
        bg.set(Spec::Gradient { top: [30, 20, 10], bottom: [30, 20, 10] }).unwrap();
        bg.mask = Some(left_half());
        let mut f = room();
        bg.apply(&mut f, STRIDE);
        for y in [0, HEIGHT / 2, HEIGHT - 1] {
            assert_eq!(at(&f, 10, y), [200, 210, 220, 255]);
            assert_eq!(at(&f, WIDTH - 10, y), [10, 20, 30, 255], "RGB in, BGRA out");
            assert!(f[y * STRIDE + WIDTH * 4..][..64].iter().all(|&b| b == 7), "padding untouched");
        }
    }

    #[test]
    fn without_a_mask_the_room_never_shows() {
        let mut bg = Background::default();
        bg.set(black()).unwrap();
        let mut f = room();
        bg.apply(&mut f, STRIDE);
        assert!(f.chunks(STRIDE).all(|r| r[..WIDTH * 4].chunks_exact(4).all(|p| p == [0, 0, 0, 255])));

        // Blur: single-pixel detail (a checkerboard) is gone everywhere.
        bg.set(Spec::Blur { strength: Strength::Light }).unwrap();
        for (y, row) in f.chunks_mut(STRIDE).enumerate() {
            for (x, p) in row[..WIDTH * 4].chunks_exact_mut(4).enumerate() {
                p[..3].fill(if (x + y) % 2 == 0 { 255 } else { 0 });
            }
        }
        bg.apply(&mut f, STRIDE);
        assert!(f.chunks(STRIDE).all(|r| r[..WIDTH * 4].chunks_exact(4).all(|p| p[0].abs_diff(127) < 3)));
    }

    #[test]
    fn a_vision_failure_covers_everything_and_is_reported_once() {
        let mut bg = Background::default();
        bg.set(black()).unwrap();
        bg.mask = Some(left_half());
        bg.fail("test".into());
        let mut f = room();
        bg.apply(&mut f, STRIDE);
        assert_eq!(at(&f, 10, 10), [0, 0, 0, 255]);
        assert!(bg.take_error().is_some());
        assert!(bg.take_error().is_none());
    }

    #[test]
    fn a_bad_picture_never_uncovers_the_room() {
        let bad = || Spec::Image { jpeg: "bm90IGEganBlZw==".into() };
        let mut bg = Background::default();
        assert!(bg.set(bad()).is_err());
        assert!(matches!(bg.mode, Mode::Blur(Strength::Strong)));
        bg.set(black()).unwrap();
        assert!(bg.set(bad()).is_err());
        assert!(matches!(bg.mode, Mode::Picture(_)), "the current background stays");
        bg.set(Spec::None).unwrap();
        assert!(!bg.is_on() && bg.mask.is_none());
    }

    #[test]
    fn blur_keeps_the_person_from_glowing() {
        // White person on the left, black room: just outside stays dark.
        let mut f = vec![0u8; STRIDE * HEIGHT];
        for row in f.chunks_mut(STRIDE) {
            row[..WIDTH / 2 * 4].fill(255);
        }
        let mut bg = Background { mode: Mode::Blur(Strength::Strong), mask: Some(left_half()), ..Default::default() };
        bg.apply(&mut f, STRIDE);
        assert_eq!(at(&f, 100, 100)[0], 255);
        assert!(at(&f, WIDTH / 2 + 12, 100)[0] < 40, "got {}", at(&f, WIDTH / 2 + 12, 100)[0]);
        bg.set(Spec::None).unwrap();
    }

    #[test]
    fn soften_ramps_edges_and_leaves_flat_areas() {
        let m = soften(Mask { w: 4, h: 2, data: vec![255, 255, 0, 0, 255, 255, 0, 0] });
        assert_eq!(m.data, [255, 191, 64, 0, 255, 191, 64, 0]);
    }

    #[test]
    fn steady_smooths_flicker_but_not_movement() {
        let one = |v| Mask { w: 1, h: 1, data: vec![v] };
        assert_eq!(steady(Some(one(100)), one(120)).data, [110]);
        assert_eq!(steady(Some(one(255)), one(0)).data, [0]);
        assert_eq!(steady(None, one(9)).data, [9]);
        // Settles on both ends rather than sticking next to them.
        assert_eq!(steady(Some(one(254)), one(255)).data, [255]);
    }

    /// A frame whose first byte is `mark`.
    fn marked(mark: u8) -> Retained<CVPixelBuffer> {
        let pb = blank_frame().unwrap();
        unsafe {
            CVPixelBufferLockBaseAddress(&pb, CVPixelBufferLockFlags(0));
            *CVPixelBufferGetBaseAddress(&pb).cast::<u8>() = mark;
            CVPixelBufferUnlockBaseAddress(&pb, CVPixelBufferLockFlags(0));
        }
        pb
    }

    fn mark(pb: &CVPixelBuffer) -> u8 {
        unsafe {
            CVPixelBufferLockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly);
            let m = *CVPixelBufferGetBaseAddress(pb).cast::<u8>();
            CVPixelBufferUnlockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly);
            m
        }
    }

    /// A background whose finder answers with the frame's mark, or fails on 13.
    fn with_fake_finder() -> Background {
        let find = |pb: &CVPixelBuffer| match mark(pb) {
            13 => Err("unlucky".to_string()),
            m => Ok(Mask { w: 1, h: 1, data: vec![m] }),
        };
        let mut finder = Finder::start(move || Ok(find));
        finder.loaded.recv().unwrap().unwrap();
        finder.ready = true;
        Background { mode: Mode::Blur(Strength::Light), finder: Some(finder), ..Default::default() }
    }

    #[test]
    fn every_frame_goes_out_with_its_own_mask() {
        let mut bg = with_fake_finder();
        assert!(bg.exchange(marked(0)).is_none(), "the first frame waits for its mask");
        for (new, out) in [(100, 0), (200, 100), (50, 200)] {
            let sent = bg.exchange(marked(new)).unwrap();
            assert_eq!(mark(&sent), out);
            assert_eq!(bg.mask.as_ref().unwrap().data, [out]);
        }
    }

    #[test]
    fn frames_from_before_switching_off_are_not_sent() {
        let mut bg = with_fake_finder();
        bg.exchange(marked(100));
        bg.set(Spec::None).unwrap();
        bg.set(black()).unwrap();
        assert!(bg.exchange(marked(200)).is_none(), "100 is old");
        assert_eq!(mark(&bg.exchange(marked(50)).unwrap()), 200);
    }

    /// The app sends these as they are, so they must decode and already fit the frame.
    #[test]
    fn built_in_photos_are_usable() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/macos/App/Backgrounds");
        let mut count = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "jpg") {
                continue;
            }
            let jpeg = std::fs::read(&path).unwrap();
            let mut dec = JpegDecoder::new(ZCursor::new(&jpeg));
            dec.decode_headers().unwrap();
            let info = dec.info().unwrap();
            assert_eq!((info.width as usize, info.height as usize), (WIDTH, HEIGHT), "{path:?}");
            let shown = picture(&base64::prelude::BASE64_STANDARD.encode(&jpeg)).unwrap();
            assert!(shown.chunks_exact(4).any(|p| p[..3] != shown[..3]), "{path:?} is blank");
            count += 1;
        }
        assert!(count > 0);
    }

    #[test]
    fn a_failed_frame_covers_the_picture() {
        let mut bg = with_fake_finder();
        bg.exchange(marked(13));
        assert_eq!(mark(&bg.exchange(marked(50)).unwrap()), 50);
        assert!(bg.mask.is_none() && bg.finder.is_none() && bg.take_error().is_some());
    }

    /// Needs Vision's model and is slow to start:
    /// `cargo test --release -- --ignored --nocapture background_speed`
    #[test]
    #[ignore]
    fn background_speed() {
        let mut bg = Background::default();
        bg.set(black()).unwrap();
        while bg.exchange(blank_frame().unwrap()).is_some() {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(bg.take_error(), None);
        let mut f = room();
        for (name, spec) in [("picture", black()), ("blur", Spec::Blur { strength: Strength::Strong })] {
            bg.set(spec).unwrap();
            let (mut find, mut draw) = (0.0, 0.0);
            for _ in 0..150 {
                let t = Instant::now();
                assert!(bg.exchange(blank_frame().unwrap()).is_some());
                let u = Instant::now();
                bg.apply(&mut f, STRIDE);
                find += (u - t).as_secs_f64() * 1000.0 / 150.0;
                draw += u.elapsed().as_secs_f64() * 1000.0 / 150.0;
            }
            assert_eq!(bg.take_error(), None);
            println!("{name}: {:.1} ms per frame at full speed, of which drawing {draw:.1} ms", find + draw);
        }
    }
}
