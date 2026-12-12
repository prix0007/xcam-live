//! Thin blocking wrapper over Apple's ImageCaptureCore.
//!
//! Talking to the camera through ImageCaptureCore means our PTP traffic is
//! routed via macOS's own `ptpcamerad`, instead of fighting it for the USB
//! interface the way a raw-USB driver has to.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, define_class, msg_send};
use objc2_foundation::{NSData, NSDate, NSError, NSObject, NSObjectProtocol, NSRunLoop};
use objc2_image_capture_core::{
    ICCameraDevice, ICDevice, ICDeviceBrowser, ICDeviceBrowserDelegate, ICDeviceDelegate, ICDeviceLocationTypeMask,
    ICDeviceTypeMask,
};

define_class!(
    // ImageCaptureCore requires delegates; we poll state instead of reacting here.
    // Stateless, so it is not tied to the main thread.
    #[unsafe(super(NSObject))]
    #[name = "XcamDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl ICDeviceBrowserDelegate for Delegate {
        #[unsafe(method(deviceBrowser:didAddDevice:moreComing:))]
        fn did_add(&self, _b: &ICDeviceBrowser, _d: &ICDevice, _more: bool) {}

        #[unsafe(method(deviceBrowser:didRemoveDevice:moreGoing:))]
        fn did_remove(&self, _b: &ICDeviceBrowser, _d: &ICDevice, _more: bool) {}
    }

    unsafe impl ICDeviceDelegate for Delegate {
        #[unsafe(method(device:didCloseSessionWithError:))]
        fn did_close(&self, _d: &ICDevice, _e: Option<&NSError>) {}

        #[unsafe(method(didRemoveDevice:))]
        fn removed(&self, _d: &ICDevice) {}

        #[unsafe(method(device:didOpenSessionWithError:))]
        fn did_open(&self, _d: &ICDevice, _e: Option<&NSError>) {}
    }
);

impl Delegate {
    fn new() -> Retained<Self> {
        let this = Self::alloc().set_ivars(());
        unsafe { msg_send![super(this), init] }
    }
}

/// Pump this thread's run loop until `done` returns Some or the timeout passes.
fn pump_until<T>(timeout: Duration, mut done: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(v) = done() {
            return Some(v);
        }
        if Instant::now() >= deadline {
            return None;
        }
        NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.02));
    }
}

/// Wait while keeping ImageCaptureCore callbacks flowing.
pub fn pause(d: Duration) {
    pump_until(d, || None::<()>);
}

fn describe(err: *mut NSError) -> Option<String> {
    (!err.is_null()).then(|| unsafe { &*err }.localizedDescription().to_string())
}

pub const FUJIFILM_USB_VENDOR: i32 = 0x04CB;

pub struct Browser {
    browser: Retained<ICDeviceBrowser>,
    delegate: Retained<Delegate>,
}

impl Browser {
    pub fn start() -> Self {
        let delegate = Delegate::new();
        let browser = unsafe { ICDeviceBrowser::new() };
        unsafe {
            browser.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            browser.setBrowsedDeviceTypeMask(ICDeviceTypeMask(
                ICDeviceTypeMask::Camera.0 | ICDeviceLocationTypeMask::Local.0,
            ));
            browser.start();
        }
        Browser { browser, delegate }
    }

    fn cameras(&self) -> Vec<Retained<ICCameraDevice>> {
        unsafe { self.browser.devices() }
            .map(|ds| ds.iter().filter_map(|d| d.downcast::<ICCameraDevice>().ok()).collect())
            .unwrap_or_default()
    }

    /// Every camera ImageCaptureCore currently sees, as "name (vendor:product)".
    pub fn list(&self) -> Vec<String> {
        self.cameras()
            .iter()
            .map(|c| unsafe {
                let name = c.name().map(|n| n.to_string()).unwrap_or_default();
                format!("{name} ({:04x}:{:04x})", c.usbVendorID(), c.usbProductID())
            })
            .collect()
    }

    /// Wait for a Fujifilm camera (USB vendor 0x04CB) to appear. Matching on the
    /// vendor, not the name: the body calls itself just "X-T4", and phones or
    /// other PTP devices must never be picked up by mistake.
    pub fn find_fujifilm(&self, timeout: Duration) -> Option<Camera> {
        let found = pump_until(timeout, || {
            self.cameras().into_iter().find(|c| unsafe { c.usbVendorID() } == FUJIFILM_USB_VENDOR)
        })?;
        unsafe { found.setDelegate(Some(ProtocolObject::from_ref(&*self.delegate))) };
        Some(Camera { dev: found, next_tx: 1 })
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        unsafe { self.browser.stop() };
    }
}

pub struct Camera {
    dev: Retained<ICCameraDevice>,
    next_tx: u32,
}

/// Raw result of one PTP transaction.
pub struct Reply {
    pub data: Vec<u8>,
    pub response: Vec<u8>,
}

impl Camera {
    pub fn name(&self) -> String {
        unsafe { self.dev.name() }.map(|n| n.to_string()).unwrap_or_default()
    }

    pub fn open_session(&self, timeout: Duration) -> Result<(), String> {
        let slot: Arc<Mutex<Option<Option<String>>>> = Arc::default();
        let s = slot.clone();
        let block = RcBlock::new(move |err: *mut NSError| {
            *s.lock().unwrap() = Some(describe(err));
        });
        unsafe { self.dev.requestOpenSessionWithOptions_completion(None, &block) };
        match pump_until(timeout, || slot.lock().unwrap().take()) {
            Some(None) => Ok(()),
            Some(Some(e)) => Err(e),
            None => Err(format!("no answer within {timeout:?}")),
        }
    }

    pub fn close_session(&self) {
        let block = RcBlock::new(|_err: *mut NSError| {});
        unsafe { self.dev.requestCloseSessionWithOptions_completion(None, &block) };
        pump_until(Duration::from_millis(500), || None::<()>);
    }

    pub fn next_transaction_id(&mut self) -> u32 {
        let t = self.next_tx;
        self.next_tx = self.next_tx.wrapping_add(1).max(1);
        t
    }

    /// Send one PTP command container (see `ptp::command`), with an optional
    /// outgoing data phase. Blocks until the camera answers or `timeout`.
    pub fn send(&self, command: &[u8], out: Option<&[u8]>, timeout: Duration) -> Result<Reply, String> {
        // ImageCaptureCore answers on a background queue, so wait on a condvar
        // (wakes immediately) instead of polling the main run loop, which cost
        // ~20 ms of dead time per command.
        let slot: Arc<(Mutex<Option<Result<Reply, String>>>, Condvar)> = Arc::default();
        let s = slot.clone();
        // The generated binding types both NSData arguments as non-null, but
        // ImageCaptureCore passes nil for the data phase of commands that send
        // data to the camera. Declare them nullable and call the selector directly.
        let block = RcBlock::new(move |data: *mut NSData, resp: *mut NSData, err: *mut NSError| {
            let bytes = |p: *mut NSData| unsafe { p.as_ref() }.map(NSData::to_vec).unwrap_or_default();
            let r = match describe(err) {
                Some(e) => Err(e),
                None => Ok(Reply { data: bytes(data), response: bytes(resp) }),
            };
            let (lock, cv) = &*s;
            *lock.lock().unwrap() = Some(r);
            cv.notify_one();
        });
        let cmd = NSData::with_bytes(command);
        let out = out.map(NSData::with_bytes);
        let out_ptr: *const NSData = out.as_deref().map_or(std::ptr::null(), |d| d);
        let dev: &ICCameraDevice = &self.dev;
        unsafe {
            let _: () = msg_send![dev, requestSendPTPCommand: &*cmd, outData: out_ptr, completion: &*block];
        }
        let (lock, cv) = &*slot;
        let deadline = Instant::now() + timeout;
        let mut guard = lock.lock().unwrap();
        loop {
            if let Some(r) = guard.take() {
                return r;
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(format!("camera did not answer within {timeout:?}"));
            }
            guard = cv.wait_timeout(guard, (deadline - now).min(Duration::from_millis(5))).unwrap().0;
            if guard.is_none() {
                // Service anything ImageCaptureCore queued on the main thread.
                drop(guard);
                NSRunLoop::currentRunLoop().runUntilDate(&NSDate::now());
                guard = lock.lock().unwrap();
            }
        }
    }
}
