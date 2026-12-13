//! Fujifilm USB live view over PTP (measured on X-T4 firmware 2.12):
//!   1. PriorityMode (0xD207) = 2 so the computer, not the body, has control.
//!   2. TerminateOpenCapture to clear a session an earlier run left open
//!      (otherwise InitiateOpenCapture answers Device Busy).
//!   3. InitiateOpenCapture(0, 0).
//!   4. Per frame: GetObject(0x80000001), then DeleteObject on the same handle;
//!      without the delete the camera serves the same image forever.
//!      GetObject answers Invalid Object Handle until the next frame is ready.

use std::time::{Duration, Instant};

use crate::ic::{self, Camera};
use crate::ptp::{self, fuji, op, rc};

const T: Duration = Duration::from_secs(5);
const INVALID_OBJECT_HANDLE: u16 = 0x2009;
const OPERATION_NOT_SUPPORTED: u16 = 0x2005;
const BUSY: &str = "the camera is busy. Close any menu on it; if this persists, turn the camera off and on";

pub struct LiveView<'a> {
    cam: &'a mut Camera,
    open_tx: u32,
    started: bool,
}

pub struct Frame {
    /// The JPEG, with any vendor header removed.
    pub jpeg: Vec<u8>,
    /// How many "not ready yet" answers we got before this frame.
    pub waits: u32,
}

fn tx(cam: &mut Camera, code: u16, params: &[u32], out: Option<&[u8]>) -> Result<(ptp::Response, Vec<u8>), String> {
    let id = cam.next_transaction_id();
    let reply = cam.send(&ptp::command(code, id, params), out, T)?;
    let resp =
        ptp::parse_response(&reply.response).ok_or_else(|| format!("unreadable PTP response for op 0x{code:04X}"))?;
    Ok((resp, ptp::strip_data_header(&reply.data).to_vec()))
}

impl<'a> LiveView<'a> {
    /// Take control of the camera and start live view.
    pub fn start(cam: &'a mut Camera, set_priority: bool) -> Result<Self, String> {
        // Clear a live view left open by a run that was killed; until then the
        // camera answers Device Busy to everything, including the priority change.
        tx(cam, op::TERMINATE_OPEN_CAPTURE, &[0xFFFF_FFFF], None)?;
        if set_priority {
            let mut r = tx(cam, op::SET_DEVICE_PROP_VALUE, &[fuji::PRIORITY_MODE as u32], Some(&2u16.to_le_bytes()))?.0;
            for _ in 0..10 {
                if r.code != rc::DEVICE_BUSY {
                    break;
                }
                ic::pause(Duration::from_millis(300));
                r = tx(cam, op::SET_DEVICE_PROP_VALUE, &[fuji::PRIORITY_MODE as u32], Some(&2u16.to_le_bytes()))?.0;
            }
            if r.code == 0x200A {
                // The X-T4 locks the computer out with its STILL/MOVIE lever on
                // MOVIE (property 0xD201 then reads 8; 4 in STILL). Verified by
                // watching 0xD201 while flipping the lever both ways.
                return Err("set the camera's STILL/MOVIE lever to STILL. The X-T4 only accepts computer \
                            control in stills mode"
                    .into());
            }
            if r.code == rc::DEVICE_BUSY {
                return Err(BUSY.into());
            }
            if !r.is_ok() {
                return Err(format!("camera refused PC priority (0x{:04X} {})", r.code, rc::name(r.code)));
            }
        }
        if set_priority {
            // The biggest live view the camera offers. Cameras without this
            // property refuse it and keep their default size, which is fine.
            let size = fuji::LIVEVIEW_SIZE_XGA.to_le_bytes();
            let _ = tx(cam, op::SET_DEVICE_PROP_VALUE, &[fuji::LIVEVIEW_SIZE as u32], Some(&size));
        }
        let open_tx = open_capture(cam)?;
        Ok(LiveView { cam, open_tx, started: false })
    }

    /// The camera, for read-only queries while live view keeps running.
    pub fn camera(&mut self) -> &mut Camera {
        self.cam
    }

    /// Run `f` with live view stopped, then restart it. The X-T4 answers
    /// Device Busy to every property change while live view is on.
    pub fn paused<R>(&mut self, f: impl FnOnce(&mut Camera) -> R) -> Result<R, String> {
        tx(self.cam, op::TERMINATE_OPEN_CAPTURE, &[self.open_tx], None)?;
        let r = f(self.cam);
        self.open_tx = open_capture(self.cam)?;
        self.started = false;
        Ok(r)
    }

    /// Fetch the next new frame, waiting up to `timeout` for the camera.
    pub fn next(&mut self, timeout: Duration) -> Result<Frame, String> {
        if self.started {
            let (r, _) = tx(self.cam, op::DELETE_OBJECT, &[fuji::LIVEVIEW_HANDLE, 0], None)?;
            if !r.is_ok() && r.code != INVALID_OBJECT_HANDLE {
                return Err(format!("DeleteObject 0x{:04X} {}", r.code, rc::name(r.code)));
            }
        }
        self.started = true;
        let deadline = Instant::now() + timeout;
        let mut waits = 0;
        loop {
            let (r, data) = tx(self.cam, op::GET_OBJECT, &[fuji::LIVEVIEW_HANDLE], None)?;
            if r.is_ok() {
                let jpeg = ptp::find_jpeg(&data)
                    .ok_or_else(|| format!("live-view object of {} bytes has no JPEG", data.len()))?;
                return Ok(Frame { jpeg: jpeg.to_vec(), waits });
            }
            if r.code != INVALID_OBJECT_HANDLE {
                return Err(format!("GetObject 0x{:04X} {}", r.code, rc::name(r.code)));
            }
            if Instant::now() >= deadline {
                return Err(format!("no new frame within {timeout:?}"));
            }
            waits += 1;
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// InitiateOpenCapture, retrying while the camera reports Device Busy.
/// Returns the transaction id, needed to terminate it later.
fn open_capture(cam: &mut Camera) -> Result<u32, String> {
    let mut last = 0;
    for attempt in 0..20u64 {
        let open_tx = cam.next_transaction_id();
        let reply = cam.send(&ptp::command(op::INITIATE_OPEN_CAPTURE, open_tx, &[0, 0]), None, T)?;
        let r = ptp::parse_response(&reply.response).ok_or("unreadable InitiateOpenCapture response")?;
        if r.is_ok() {
            return Ok(open_tx);
        }
        last = r.code;
        if r.code == OPERATION_NOT_SUPPORTED {
            // Seen when the body is in file-transfer (MTP) or card-reader mode.
            return Err("the camera is not in tether mode. On the camera: MENU → CONNECTION SETTING → \
                        CONNECTION MODE → USB TETHER SHOOTING AUTO"
                .into());
        }
        if r.code != rc::DEVICE_BUSY {
            break;
        }
        ic::pause(Duration::from_millis(50 * (attempt + 1).min(6)));
    }
    if last == rc::DEVICE_BUSY {
        return Err(BUSY.into());
    }
    Err(format!(
        "camera would not start live view (0x{last:04X} {}). Close any menu on the camera and check \
         CONNECTION MODE is USB TETHER SHOOTING AUTO",
        rc::name(last)
    ))
}

impl Drop for LiveView<'_> {
    fn drop(&mut self) {
        let _ = tx(self.cam, op::TERMINATE_OPEN_CAPTURE, &[self.open_tx], None);
    }
}
