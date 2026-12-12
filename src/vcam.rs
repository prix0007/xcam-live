//! Push video frames into the xcam camera extension's sink stream using the
//! CoreMediaIO C API (the same path OBS's virtual camera uses).

#![allow(non_upper_case_globals, non_snake_case)]

use std::ffi::c_void;
use std::ptr;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2_foundation::{NSDictionary, NSNumber, NSObject, NSString};

// Keep in sync with macos/CameraExtension/Provider.swift.
pub const DEVICE_UID: &str = "8C3D5B2E-6A41-4F7B-9E0C-58A2D1F3B7C4";
pub const SINK_STREAM_NAME: &str = "xcam sink";
pub const WIDTH: usize = 640;
pub const HEIGHT: usize = 480;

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
    /// When the extension is behind, the frame is dropped (newest wins next time).
    pub fn push(&mut self, fill: impl FnOnce(&mut [u8], usize)) -> Result<(), String> {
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

/// Copy a decoded BGRA image (`src_w` x `src_h`, tightly packed) into a
/// WIDTH x HEIGHT destination with row stride `dst_stride`, centred, with
/// black borders if smaller and a centre crop if larger.
pub fn blit_centered(src: &[u8], src_w: usize, src_h: usize, dst: &mut [u8], dst_stride: usize) {
    if src_w != WIDTH || src_h != HEIGHT {
        for row in dst.chunks_mut(dst_stride).take(HEIGHT) {
            for px in row[..WIDTH * 4].chunks_exact_mut(4) {
                px.copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    }
    let w = src_w.min(WIDTH);
    let h = src_h.min(HEIGHT);
    let (sx, sy) = ((src_w - w) / 2, (src_h - h) / 2);
    let (dx, dy) = ((WIDTH - w) / 2, (HEIGHT - h) / 2);
    for y in 0..h {
        let s = ((sy + y) * src_w + sx) * 4;
        let d = (dy + y) * dst_stride + dx * 4;
        dst[d..d + w * 4].copy_from_slice(&src[s..s + w * 4]);
    }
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

/// Render a decoded BGRA frame into the WIDTH x HEIGHT destination with
/// digital zoom (`zoom` >= 1 crops the centre and scales it back up,
/// bilinear) and an optional per-channel tone curve. Zoom 1 without a curve
/// on a full-size frame is a plain copy.
pub fn render(src: &[u8], w: usize, h: usize, dst: &mut [u8], stride: usize, zoom: f32, lut: Option<&[u8; 256]>) {
    let zoom = zoom.clamp(1.0, 8.0);
    if zoom <= 1.0 + 1e-3 && lut.is_none() {
        return blit_centered(src, w, h, dst, stride);
    }
    if w < 2 || h < 2 {
        return;
    }
    // Visible source region, centred, then fitted into the destination.
    let (cw, ch) = (w as f32 / zoom, h as f32 / zoom);
    let scale = (WIDTH as f32 / cw).min(HEIGHT as f32 / ch);
    let (ow, oh) = (((cw * scale) as usize).min(WIDTH), ((ch * scale) as usize).min(HEIGHT));
    let (ox, oy) = ((WIDTH - ow) / 2, (HEIGHT - oh) / 2);
    let (x0, y0) = ((w as f32 - cw) / 2.0, (h as f32 - ch) / 2.0);
    let step = 1.0 / scale;
    let identity: [u8; 256] = std::array::from_fn(|i| i as u8);
    let lut = lut.unwrap_or(&identity);

    for (y, row) in dst.chunks_mut(stride).take(HEIGHT).enumerate() {
        let row = &mut row[..WIDTH * 4];
        if y < oy || y >= oy + oh {
            row.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&[0, 0, 0, 255]));
            continue;
        }
        let sy = (y0 + ((y - oy) as f32 + 0.5) * step - 0.5).clamp(0.0, (h - 1) as f32);
        let (r0, fy) = (sy as usize, ((sy.fract()) * 256.0) as u32);
        let r1 = (r0 + 1).min(h - 1);
        for (x, px) in row.chunks_exact_mut(4).enumerate() {
            if x < ox || x >= ox + ow {
                px.copy_from_slice(&[0, 0, 0, 255]);
                continue;
            }
            let sx = (x0 + ((x - ox) as f32 + 0.5) * step - 0.5).clamp(0.0, (w - 1) as f32);
            let (c0, fx) = (sx as usize, ((sx.fract()) * 256.0) as u32);
            let c1 = (c0 + 1).min(w - 1);
            let (a, b) = ((r0 * w + c0) * 4, (r0 * w + c1) * 4);
            let (c, d) = ((r1 * w + c0) * 4, (r1 * w + c1) * 4);
            for k in 0..3 {
                let top = src[a + k] as u32 * (256 - fx) + src[b + k] as u32 * fx;
                let bottom = src[c + k] as u32 * (256 - fx) + src[d + k] as u32 * fx;
                px[k] = lut[((top * (256 - fy) + bottom * fy) >> 16) as usize];
            }
            px[3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blit_same_size_copies_rows_with_stride() {
        let src: Vec<u8> = (0..WIDTH * HEIGHT * 4).map(|i| (i % 251) as u8).collect();
        let stride = WIDTH * 4 + 64;
        let mut dst = vec![7u8; stride * HEIGHT];
        blit_centered(&src, WIDTH, HEIGHT, &mut dst, stride);
        for y in [0, HEIGHT / 2, HEIGHT - 1] {
            assert_eq!(&dst[y * stride..y * stride + WIDTH * 4], &src[y * WIDTH * 4..(y + 1) * WIDTH * 4]);
            assert_eq!(dst[y * stride + WIDTH * 4], 7, "padding untouched");
        }
    }

    #[test]
    fn blit_smaller_image_is_centred_on_black() {
        let (w, h) = (WIDTH / 2, HEIGHT / 2);
        let src = vec![200u8; w * h * 4];
        let stride = WIDTH * 4;
        let mut dst = vec![9u8; stride * HEIGHT];
        blit_centered(&src, w, h, &mut dst, stride);
        assert_eq!(&dst[0..4], &[0, 0, 0, 255], "corner is black");
        let c = (HEIGHT / 2) * stride + (WIDTH / 2) * 4;
        assert_eq!(dst[c], 200, "centre has the image");
    }

    #[test]
    fn blit_larger_image_is_centre_cropped() {
        let (w, h) = (WIDTH + 20, HEIGHT + 10);
        let mut src = vec![0u8; w * h * 4];
        let first = ((5 * w) + 10) * 4; // the pixel that should land at (0,0)
        src[first] = 123;
        let stride = WIDTH * 4;
        let mut dst = vec![0u8; stride * HEIGHT];
        blit_centered(&src, w, h, &mut dst, stride);
        assert_eq!(dst[0], 123);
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

    #[test]
    fn render_without_zoom_or_curve_copies() {
        let src: Vec<u8> = (0..WIDTH * HEIGHT * 4).map(|i| (i % 251) as u8).collect();
        let mut a = vec![0u8; WIDTH * HEIGHT * 4];
        let mut b = a.clone();
        render(&src, WIDTH, HEIGHT, &mut a, WIDTH * 4, 1.0, None);
        blit_centered(&src, WIDTH, HEIGHT, &mut b, WIDTH * 4);
        assert_eq!(a, b);
    }
}
