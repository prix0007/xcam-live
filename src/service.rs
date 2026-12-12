//! The engine as xcam.app's XPC service (Contents/XPCServices/xcam-engine.xpc).
//!
//! The Mac App Store requires every executable to be sandboxed. A sandboxed
//! app's child process can only inherit the app's sandbox, and an inheriting
//! process may hold no entitlement of its own; but ptpcamerad only talks to a
//! process that itself holds com.apple.security.device.usb. An XPC service is
//! started by launchd with its own entitlements, so the engine runs as one.
//!
//! The app sends one message, {"fd": <socket>}, and the engine then speaks
//! the same JSON lines as `xcam serve` over that socket: it becomes stdin and
//! stdout. ImageCaptureCore delivers the device list on the main thread, so
//! the engine keeps the main thread (pumping its run loop, as under `xcam
//! serve`) and the XPC listener runs on a dispatch queue instead of `xpc_main`.

use std::ffi::{CString, c_char, c_int, c_void};
use std::sync::mpsc;

use block2::{Block, RcBlock};

use crate::engine;

/// The service's bundle identifier; launchd puts it in XPC_SERVICE_NAME.
pub const NAME: &str = "dev.prix.xcam.engine";

type Xpc = *mut c_void;
const XPC_CONNECTION_MACH_SERVICE_LISTENER: u64 = 1;

unsafe extern "C" {
    fn xpc_connection_create_mach_service(name: *const c_char, queue: *mut c_void, flags: u64) -> Xpc;
    fn xpc_connection_set_event_handler(conn: Xpc, handler: &Block<dyn Fn(Xpc)>);
    fn xpc_connection_resume(conn: Xpc);
    fn xpc_get_type(obj: Xpc) -> *const c_void;
    fn xpc_dictionary_dup_fd(obj: Xpc, key: *const c_char) -> c_int;
    fn xpc_retain(obj: Xpc) -> Xpc;
    static _xpc_type_connection: [u8; 0];
    static _xpc_type_dictionary: [u8; 0];
    fn dup2(from: c_int, to: c_int) -> c_int;
    fn close(fd: c_int) -> c_int;
}

fn is(obj: Xpc, ty: *const [u8; 0]) -> bool {
    unsafe { xpc_get_type(obj) == ty.cast() }
}

pub fn main() -> ! {
    // Wait for the app's socket on a dispatch queue, then run the engine here.
    let (tx, rx) = mpsc::channel::<c_int>();
    let name = CString::new(NAME).unwrap();
    let on_peer = RcBlock::new(move |peer: Xpc| {
        if !is(peer, &raw const _xpc_type_connection) {
            return;
        }
        let tx = tx.clone();
        // Errors (the app went away) need no handling: the socket closes too,
        // and the engine treats end of input as quit.
        let on_message = RcBlock::new(move |msg: Xpc| {
            if !is(msg, &raw const _xpc_type_dictionary) {
                return;
            }
            let fd = unsafe { xpc_dictionary_dup_fd(msg, c"fd".as_ptr()) };
            if fd >= 0 && tx.send(fd).is_err() {
                unsafe { close(fd) };
            }
        });
        unsafe {
            // Keep the peer alive for the life of the process.
            let peer = xpc_retain(peer);
            xpc_connection_set_event_handler(peer, &on_message);
            xpc_connection_resume(peer);
        }
    });
    unsafe {
        let listener = xpc_connection_create_mach_service(
            name.as_ptr(),
            std::ptr::null_mut(),
            XPC_CONNECTION_MACH_SERVICE_LISTENER,
        );
        xpc_connection_set_event_handler(listener, &on_peer);
        xpc_connection_resume(listener);
    }
    // One engine per process; the app starts a new service after this one exits.
    let Ok(fd) = rx.recv() else { std::process::exit(1) };
    unsafe {
        dup2(fd, 0);
        dup2(fd, 1);
        close(fd);
    }
    let _ = engine::main(&[]);
    std::process::exit(0);
}
