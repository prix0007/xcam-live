//! Push video frames into the xcam camera extension's sink stream using the
//! CoreMediaIO C API (the same path OBS's virtual camera uses).

#![allow(non_upper_case_globals, non_snake_case)]

use std::ffi::c_void;
use std::ptr;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2_core_video::CVPixelBuffer;
use objc2_foundation::{NSDictionary, NSNumber, NSObject, NSString};

use crate::background::Background;

// Keep in sync with macos/CameraExtension/Provider.swift.
pub const DEVICE_UID: &str = "8C3D5B2E-6A41-4F7B-9E0C-58A2D1F3B7C4";
pub const SINK_STREAM_NAME: &str = "xcam sink";
/// What the engine sends the camera extension: 16:9, the centre of the
/// camera's 1024x768 live view. The extension scales it to 1280x720.
pub const WIDTH: usize = 1024;
pub const HEIGHT: usize = 576;

type OSStatus = i32;
type CMIOObjectID = u32;
type CFTypeRef = *const c_void;

const fn fourcc(s: &[u8; 4]) -> u32 {
    (s[0] as u32) << 24 | (s[1] as u32) << 16 | (s[2] as u32) << 8 | s[3] as u32
}
const kCMIOObjectSystemObject: CMIOObjectID = 1;
const kCMIOHardwarePropertyDevices: u32 = fourcc(b"dev#");
const kCMIOHardwarePropertyRunLoop: u32 = fourcc(b"rnlp");
const kCMIODevicePropertyDeviceUID: u32 = fourcc(b"uid ");
const kCMIODevicePropertyStreams: u32 = fourcc(b"stm#");
const kCMIOObjectPropertyName: u32 = fourcc(b"lnam");
const kCMIOObjectPropertyScopeGlobal: u32 = fourcc(b"glob");
const kCMIOObjectPropertyElementMain: u32 = 0;
const kCVPixelFormatType_32BGRA: u32 = fourcc(b"BGRA");

#[repr(C)]
struct PropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}
const CMTIME_INVALID: CMTime = CMTime { value: 0, timescale: 0, flags: 0, epoch: 0 };

#[repr(C)]
struct CMSampleTimingInfo {
    duration: CMTime,
    presentation: CMTime,
    decode: CMTime,
}

type QueueAlteredProc = extern "C" fn(u32, *mut c_void, *mut c_void);
extern "C" fn queue_altered(_stream: u32, _token: *mut c_void, _refcon: *mut c_void) {}

#[link(name = "CoreMediaIO", kind = "framework")]
unsafe extern "C" {
    fn CMIOObjectGetPropertyDataSize(
        o: CMIOObjectID,
        a: *const PropertyAddress,
        qs: u32,
        q: *const c_void,
        size: *mut u32,
    ) -> OSStatus;
    fn CMIOObjectGetPropertyData(
        o: CMIOObjectID,
        a: *const PropertyAddress,
        qs: u32,
        q: *const c_void,
        size: u32,
        used: *mut u32,
        data: *mut c_void,
    ) -> OSStatus;
    fn CMIOObjectSetPropertyData(
        o: CMIOObjectID,
        a: *const PropertyAddress,
        qs: u32,
        q: *const c_void,
        size: u32,
        data: *const c_void,
    ) -> OSStatus;
    fn CMIOStreamCopyBufferQueue(
        s: u32,
        proc_: QueueAlteredProc,
        refcon: *mut c_void,
        queue: *mut *mut c_void,
    ) -> OSStatus;
    fn CMIODeviceStartStream(d: u32, s: u32) -> OSStatus;
    fn CMIODeviceStopStream(d: u32, s: u32) -> OSStatus;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMSimpleQueueEnqueue(q: *mut c_void, element: *const c_void) -> OSStatus;
    fn CMSimpleQueueGetCount(q: *mut c_void) -> i32;
    fn CMSimpleQueueGetCapacity(q: *mut c_void) -> i32;
    fn CMVideoFormatDescriptionCreateForImageBuffer(a: CFTypeRef, pb: *mut c_void, out: *mut *mut c_void) -> OSStatus;
    fn CMSampleBufferCreateForImageBuffer(
        a: CFTypeRef,
        pb: *mut c_void,
        ready: u8,
        cb: *const c_void,
        refcon: *const c_void,
        fmt: *mut c_void,
        timing: *const CMSampleTimingInfo,
        out: *mut *mut c_void,
    ) -> OSStatus;
    fn CMClockGetHostTimeClock() -> *mut c_void;
    fn CMClockGetTime(clock: *mut c_void) -> CMTime;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: &'static NSString;
    static kCVPixelBufferWidthKey: &'static NSString;
    static kCVPixelBufferHeightKey: &'static NSString;
    static kCVPixelBufferIOSurfacePropertiesKey: &'static NSString;
    fn CVPixelBufferPoolCreate(a: CFTypeRef, pool_attrs: CFTypeRef, pb_attrs: CFTypeRef, out: *mut *mut c_void) -> i32;
    fn CVPixelBufferPoolCreatePixelBuffer(a: CFTypeRef, pool: *mut c_void, out: *mut *mut c_void) -> i32;
    fn CVPixelBufferLockBaseAddress(pb: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(pb: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(pb: *mut c_void) -> *mut u8;
    fn CVPixelBufferGetBytesPerRow(pb: *mut c_void) -> usize;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
}

const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
unsafe extern "C" {
    fn pthread_set_qos_class_self_np(qos: u32, relative_priority: i32) -> i32;
}

/// Run this thread at the priority live video needs.
pub fn streaming_priority() {
    // SAFETY: sets this thread's QoS class; no pointers involved.
    unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
}

fn addr(selector: u32) -> PropertyAddress {
    PropertyAddress { selector, scope: kCMIOObjectPropertyScopeGlobal, element: kCMIOObjectPropertyElementMain }
}

fn get_ids(object: CMIOObjectID, selector: u32) -> Vec<u32> {
    let a = addr(selector);
    let mut size = 0u32;
    if unsafe { CMIOObjectGetPropertyDataSize(object, &a, 0, ptr::null(), &mut size) } != 0 || size == 0 {
        return Vec::new();
    }
    let mut ids = vec![0u32; size as usize / 4];
    let mut used = 0u32;
    let st = unsafe { CMIOObjectGetPropertyData(object, &a, 0, ptr::null(), size, &mut used, ids.as_mut_ptr().cast()) };
    if st != 0 {
        return Vec::new();
    }
    ids.truncate(used as usize / 4);
    ids
}

fn get_string(object: CMIOObjectID, selector: u32) -> Option<String> {
    let a = addr(selector);
    let mut s: *const NSString = ptr::null();
    let mut used = 0u32;
    let size = std::mem::size_of::<*const NSString>() as u32;
    let st = unsafe {
        CMIOObjectGetPropertyData(object, &a, 0, ptr::null(), size, &mut used, (&mut s as *mut *const NSString).cast())
    };
    if st != 0 || s.is_null() {
        return None;
    }
    // The property returns a +1 CFString.
    let owned: Retained<NSString> = unsafe { Retained::from_raw(s as *mut NSString)? };
    Some(owned.to_string())
}

/// An open connection to the extension's sink stream.
pub struct VirtualCam {
    device: u32,
    stream: u32,
    queue: *mut c_void,
    pool: *mut c_void,
    format: *mut c_void,
    clock: *mut c_void,
    pub dropped: u64,
}

impl VirtualCam {
    /// Find the xcam device and start its sink stream. CoreMediaIO discovers
    /// extension devices asynchronously, so poll for up to `timeout`.
    pub fn connect(timeout: Duration) -> Result<Self, String> {
        // Let CoreMediaIO deliver device changes on its own thread rather than
        // the main run loop, so the device list stays current (for example
        // while the extension is being replaced by an update).
        static RUN_LOOP: std::sync::Once = std::sync::Once::new();
        RUN_LOOP.call_once(|| {
            let none: *const c_void = ptr::null();
            let a = addr(kCMIOHardwarePropertyRunLoop);
            let size = std::mem::size_of::<*const c_void>() as u32;
            unsafe {
                CMIOObjectSetPropertyData(kCMIOObjectSystemObject, &a, 0, ptr::null(), size, (&raw const none).cast())
            };
        });
        let deadline = Instant::now() + timeout;
        let (device, stream) = loop {
            if let Some(found) = find_sink() {
                break found;
            }
            if Instant::now() >= deadline {
                return Err("the \"xcam\" camera was not found. Is the extension installed? \
                            Run: /Applications/xcam.app/Contents/MacOS/xcam install"
                    .into());
            }
            std::thread::sleep(Duration::from_millis(200));
        };

        let mut queue = ptr::null_mut();
        let st = unsafe { CMIOStreamCopyBufferQueue(stream, queue_altered, ptr::null_mut(), &mut queue) };
        if st != 0 || queue.is_null() {
            return Err(format!("CMIOStreamCopyBufferQueue failed ({st})"));
        }
        let st = unsafe { CMIODeviceStartStream(device, stream) };
        if st != 0 {
            return Err(format!("CMIODeviceStartStream failed ({st}). Camera permission may be needed"));
        }

        let pb_attrs: Retained<NSDictionary<NSString, NSObject>> = unsafe {
            let empty: Retained<NSDictionary<NSString, NSObject>> = NSDictionary::new();
            NSDictionary::from_retained_objects(
                &[
                    kCVPixelBufferPixelFormatTypeKey,
                    kCVPixelBufferWidthKey,
                    kCVPixelBufferHeightKey,
                    kCVPixelBufferIOSurfacePropertiesKey,
                ],
                &[
                    Retained::into_super(Retained::into_super(NSNumber::new_u32(kCVPixelFormatType_32BGRA))),
                    Retained::into_super(Retained::into_super(NSNumber::new_usize(WIDTH))),
                    Retained::into_super(Retained::into_super(NSNumber::new_usize(HEIGHT))),
                    Retained::into_super(empty),
                ],
            )
        };
        let mut pool = ptr::null_mut();
        let st =
            unsafe { CVPixelBufferPoolCreate(ptr::null(), ptr::null(), Retained::as_ptr(&pb_attrs).cast(), &mut pool) };
        if st != 0 {
            return Err(format!("CVPixelBufferPoolCreate failed ({st})"));
        }
        Ok(VirtualCam {
            device,
            stream,
            queue,
            pool,
            format: ptr::null_mut(),
            clock: unsafe { CMClockGetHostTimeClock() },
            dropped: 0,
        })
    }

    /// False once the camera extension this connection was made to is gone,
    /// as when the app installs a new version of it: frames pushed then go
    /// nowhere, so the caller should connect again.
    pub fn is_current(&self) -> bool {
        find_sink() == Some((self.device, self.stream))
    }

    /// Fill a pooled BGRA pixel buffer with `fill(rows, bytes_per_row)` and queue it.
    /// `background`, if any, then replaces what is behind the person, which
    /// sends each frame one frame later.
    /// When the extension is behind, the frame is dropped (newest wins next time).
    pub fn push(
        &mut self,
        fill: impl FnOnce(&mut [u8], usize),
        background: Option<&mut Background>,
    ) -> Result<(), String> {
        unsafe {
            if CMSimpleQueueGetCount(self.queue) >= CMSimpleQueueGetCapacity(self.queue) {
                self.dropped += 1;
                return Ok(());
            }
            let mut pb = ptr::null_mut();
            let st = CVPixelBufferPoolCreatePixelBuffer(ptr::null(), self.pool, &mut pb);
            if st != 0 {
                return Err(format!("no pixel buffer from pool ({st})"));
            }
            CVPixelBufferLockBaseAddress(pb, 0);
            let stride = CVPixelBufferGetBytesPerRow(pb);
            let base = CVPixelBufferGetBaseAddress(pb);
            fill(std::slice::from_raw_parts_mut(base, stride * HEIGHT), stride);
            CVPixelBufferUnlockBaseAddress(pb, 0);

            if let Some(background) = background.filter(|b| b.is_on()) {
                // The buffer comes with a reference that `exchange` takes over.
                let frame = Retained::from_raw(pb.cast::<CVPixelBuffer>()).ok_or("no pixel buffer")?;
                let Some(ready) = background.exchange(frame) else { return Ok(()) };
                pb = Retained::into_raw(ready).cast();
                CVPixelBufferLockBaseAddress(pb, 0);
                let base = CVPixelBufferGetBaseAddress(pb);
                background.apply(std::slice::from_raw_parts_mut(base, stride * HEIGHT), stride);
                CVPixelBufferUnlockBaseAddress(pb, 0);
            }

            if self.format.is_null() {
                let st = CMVideoFormatDescriptionCreateForImageBuffer(ptr::null(), pb, &mut self.format);
                if st != 0 {
                    CFRelease(pb);
                    return Err(format!("format description failed ({st})"));
                }
            }
            let timing = CMSampleTimingInfo {
                duration: CMTIME_INVALID,
                presentation: CMClockGetTime(self.clock),
                decode: CMTIME_INVALID,
            };
            let mut sample = ptr::null_mut();
            let st = CMSampleBufferCreateForImageBuffer(
                ptr::null(),
                pb,
                1,
                ptr::null(),
                ptr::null(),
                self.format,
                &timing,
                &mut sample,
            );
            CFRelease(pb);
            if st != 0 {
                return Err(format!("sample buffer failed ({st})"));
            }
            // On success the queue owns the sample buffer; the extension releases it.
            if CMSimpleQueueEnqueue(self.queue, sample) != 0 {
                CFRelease(sample);
                self.dropped += 1;
            }
        }
        Ok(())
    }
}

impl Drop for VirtualCam {
    fn drop(&mut self) {
        unsafe {
            CMIODeviceStopStream(self.device, self.stream);
            if !self.format.is_null() {
                CFRelease(self.format);
            }
            CFRelease(self.pool);
            CFRelease(self.queue);
        }
    }
}

fn find_sink() -> Option<(u32, u32)> {
    for device in get_ids(kCMIOObjectSystemObject, kCMIOHardwarePropertyDevices) {
        if get_string(device, kCMIODevicePropertyDeviceUID).as_deref() != Some(DEVICE_UID) {
            continue;
        }
        for stream in get_ids(device, kCMIODevicePropertyStreams) {
            if get_string(stream, kCMIOObjectPropertyName).as_deref() == Some(SINK_STREAM_NAME) {
                return Some((device, stream));
            }
        }
    }
    None
}

/// Gamma-aware gain for software exposure compensation, in EV stops.
/// Applied to the decoded 8-bit picture: it brightens or darkens what the
/// camera captured (it can't recover clipped highlights like real exposure).
pub fn exposure_lut(ev: f32) -> [u8; 256] {
    let gain = 2f32.powf(ev);
    std::array::from_fn(|i| {
        let linear = (i as f32 / 255.0).powf(2.2) * gain;
        (linear.min(1.0).powf(1.0 / 2.2) * 255.0).round() as u8
    })
}

/// Render a decoded BGRA frame (`w` x `h`, tightly packed) into the WIDTH x
/// HEIGHT destination (row stride `stride`). The centred region with the
/// destination's 16:9 shape fills the frame: from the camera's 4:3 live view
/// that drops its black bars in both stills (3:2 picture) and movie (16:9)
/// mode. `zoom` >= 1 narrows the region further (digital zoom); `lut` is an
/// optional tone curve. When the region is exactly WIDTH x HEIGHT on whole
/// pixels and there is no curve, rows are copied as they are; otherwise the
/// region is resampled (bilinear).
pub fn render(src: &[u8], w: usize, h: usize, dst: &mut [u8], stride: usize, zoom: f32, lut: Option<&[u8; 256]>) {
    if w < 2 || h < 2 || src.len() < w * h * 4 {
        return;
    }
    let zoom = zoom.clamp(1.0, 8.0);
    let aspect = WIDTH as f32 / HEIGHT as f32;
    let (fw, fh) =
        if w as f32 / h as f32 > aspect { (h as f32 * aspect, h as f32) } else { (w as f32, w as f32 / aspect) };
    let (cw, ch) = (fw / zoom, fh / zoom);
    let (x0, y0) = ((w as f32 - cw) / 2.0, (h as f32 - ch) / 2.0);

    let whole = |v: f32| (v - v.round()).abs() < 1e-3;
    if lut.is_none()
        && whole(cw)
        && whole(ch)
        && cw.round() as usize == WIDTH
        && ch.round() as usize == HEIGHT
        && whole(x0)
        && whole(y0)
    {
        let (sx, sy) = (x0.round() as usize, y0.round() as usize);
        for (y, row) in dst.chunks_mut(stride).take(HEIGHT).enumerate() {
            let s = ((sy + y) * w + sx) * 4;
            row[..WIDTH * 4].copy_from_slice(&src[s..s + WIDTH * 4]);
        }
        return;
    }

    let step = cw / WIDTH as f32;
    // Sample only inside the region, so nothing outside it (such as the
    // camera's black bars) bleeds into the edge rows and columns.
    let (ymin, ymax) = (y0.max(0.0), (y0 + ch - 1.0).min((h - 1) as f32));
    let (xmin, xmax) = (x0.max(0.0), (x0 + cw - 1.0).min((w - 1) as f32));
    // Source columns and weights are the same for every row: work them out once.
    let cols: Vec<(usize, usize, u32)> = (0..WIDTH)
        .map(|x| {
            let sx = (x0 + (x as f32 + 0.5) * step - 0.5).clamp(xmin, xmax);
            let c0 = sx as usize;
            (c0 * 4, (c0 + 1).min(w - 1) * 4, (sx.fract() * 256.0) as u32)
        })
        .collect();
    let identity: [u8; 256] = std::array::from_fn(|i| i as u8);
    let lut = lut.unwrap_or(&identity);

    let band = |rows: &mut [u8], first: usize| {
        for (i, row) in rows.chunks_mut(stride).enumerate() {
            let y = first + i;
            if y >= HEIGHT {
                break;
            }
            let sy = (y0 + (y as f32 + 0.5) * step - 0.5).clamp(ymin, ymax);
            let r0 = sy as usize;
            let fy = (sy.fract() * 256.0) as u32;
            let (top, bottom) = (&src[r0 * w * 4..], &src[(r0 + 1).min(h - 1) * w * 4..]);
            for (px, &(a, b, fx)) in row[..WIDTH * 4].chunks_exact_mut(4).zip(&cols) {
                for k in 0..3 {
                    let t = top[a + k] as u32 * (256 - fx) + top[b + k] as u32 * fx;
                    let u = bottom[a + k] as u32 * (256 - fx) + bottom[b + k] as u32 * fx;
                    px[k] = lut[((t * (256 - fy) + u * fy) >> 16) as usize];
                }
                px[3] = 255;
            }
        }
    };
    // Split the rows over a few cores: one frame must take well under 33 ms.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(4);
    let rows_per = HEIGHT.div_ceil(threads);
    std::thread::scope(|scope| {
        for (i, rows) in dst.chunks_mut(stride * rows_per).enumerate() {
            let band = &band;
            scope.spawn(move || band(rows, i * rows_per));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_size_frame_is_copied_with_stride() {
        let src: Vec<u8> = (0..WIDTH * HEIGHT * 4).map(|i| (i % 251) as u8).collect();
        let stride = WIDTH * 4 + 64;
        let mut dst = vec![7u8; stride * HEIGHT];
        render(&src, WIDTH, HEIGHT, &mut dst, stride, 1.0, None);
        for y in [0, HEIGHT / 2, HEIGHT - 1] {
            assert_eq!(&dst[y * stride..y * stride + WIDTH * 4], &src[y * WIDTH * 4..(y + 1) * WIDTH * 4]);
            assert_eq!(dst[y * stride + WIDTH * 4], 7, "padding untouched");
        }
    }

    #[test]
    fn xga_live_view_loses_only_the_letterbox() {
        // 1024x768 with 3:2 content (black bars of 43 rows) as the X-T4 sends
        // it: the 16:9 centre is rows 96..672, all picture, copied 1:1.
        let (w, h) = (1024, 768);
        let mut src = vec![0u8; w * h * 4];
        for y in 43..h - 43 {
            for x in 0..w {
                src[(y * w + x) * 4..][..4].copy_from_slice(&[(y % 200) as u8 + 20, 50, 60, 255]);
            }
        }
        let stride = WIDTH * 4;
        let mut dst = vec![0u8; stride * HEIGHT];
        render(&src, w, h, &mut dst, stride, 1.0, None);
        assert!(dst.chunks_exact(4).all(|p| p[0] >= 20), "no black bar left");
        assert_eq!(dst[0], (96 % 200) as u8 + 20, "first row is source row 96");
    }

    #[test]
    fn small_4x3_frame_is_cropped_and_scaled_up() {
        // 640x480 (older default): the 640x360 centre is scaled to fill.
        let (w, h) = (640, 480);
        let mut src = vec![0u8; w * h * 4];
        for y in 60..420 {
            for x in 0..w {
                src[(y * w + x) * 4..][..4].copy_from_slice(&[180, 180, 180, 255]);
            }
        }
        let stride = WIDTH * 4;
        let mut dst = vec![0u8; stride * HEIGHT];
        render(&src, w, h, &mut dst, stride, 1.0, None);
        assert!(dst.chunks_exact(4).all(|p| p[0] >= 170 && p[3] == 255), "centre band fills the frame");
    }

    #[test]
    fn exposure_lut_is_identity_at_zero_and_monotonic() {
        let l = exposure_lut(0.0);
        assert!(l.iter().enumerate().all(|(i, &v)| (v as i32 - i as i32).abs() <= 1));
        let up = exposure_lut(1.0);
        assert!(up.windows(2).all(|w| w[0] <= w[1]));
        assert!(up[128] > 160 && up[255] == 255 && up[0] == 0);
        assert!(exposure_lut(-1.0)[128] < 100);
    }

    #[test]
    fn zoom_two_magnifies_the_centre() {
        // Left half dark, right half bright: at 2x the centre column is the edge.
        let mut src = vec![0u8; WIDTH * HEIGHT * 4];
        for y in 0..HEIGHT {
            for x in WIDTH / 2..WIDTH {
                src[(y * WIDTH + x) * 4..][..3].copy_from_slice(&[200, 200, 200]);
            }
        }
        let stride = WIDTH * 4;
        let mut dst = vec![0u8; stride * HEIGHT];
        render(&src, WIDTH, HEIGHT, &mut dst, stride, 2.0, None);
        let at = |x: usize| dst[(HEIGHT / 2) * stride + x * 4];
        assert_eq!(at(10), 0);
        assert_eq!(at(WIDTH - 10), 200);
        // At 2x, source x = WIDTH/4 + 40 lands at dst x = 80: still dark.
        assert_eq!(at(80), 0);
        assert_eq!(dst[3], 255, "opaque");
    }

    /// `cargo test --release -- --ignored --nocapture render_speed`
    #[test]
    #[ignore]
    fn render_speed() {
        let (w, h) = (1024, 768);
        let src: Vec<u8> = (0..w * h * 4).map(|i| (i % 253) as u8).collect();
        let mut dst = vec![0u8; WIDTH * HEIGHT * 4];
        let lut = exposure_lut(0.7);
        for (zoom, lut) in [(1.0, None), (1.5, None), (1.5, Some(&lut))] {
            let t = std::time::Instant::now();
            for _ in 0..100 {
                render(&src, w, h, &mut dst, WIDTH * 4, zoom, lut);
            }
            println!("zoom {zoom} curve {}: {:.2} ms/frame", lut.is_some(), t.elapsed().as_secs_f64() * 10.0);
        }
    }
}
