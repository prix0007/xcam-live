//! Activate / deactivate the xcam camera extension with OSSystemExtensionManager.
//! Only works when this binary runs from inside /Applications/xcam.app.

use std::cell::RefCell;
use std::time::Duration;

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_foundation::{NSDate, NSError, NSObject, NSObjectProtocol, NSRunLoop, NSString};
use objc2_system_extensions::{
    OSSystemExtensionManager, OSSystemExtensionProperties, OSSystemExtensionReplacementAction,
    OSSystemExtensionRequest, OSSystemExtensionRequestDelegate, OSSystemExtensionRequestResult,
};

pub const EXTENSION_ID: &str = "dev.prix.xcam.camera";

#[derive(Debug, Clone)]
pub enum Outcome {
    Done,
    NeedsReboot,
    Failed(String),
}

#[derive(Default)]
pub struct Ivars {
    outcome: RefCell<Option<Outcome>>,
    asked_user: RefCell<bool>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "XcamSysextDelegate"]
    #[ivars = Ivars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl OSSystemExtensionRequestDelegate for Delegate {
        #[unsafe(method(request:actionForReplacingExtension:withExtension:))]
        fn replace(
            &self,
            _r: &OSSystemExtensionRequest,
            _old: &OSSystemExtensionProperties,
            _new: &OSSystemExtensionProperties,
        ) -> OSSystemExtensionReplacementAction {
            OSSystemExtensionReplacementAction::Replace
        }

        #[unsafe(method(requestNeedsUserApproval:))]
        fn needs_approval(&self, _r: &OSSystemExtensionRequest) {
            if !self.ivars().asked_user.replace(true) {
                println!(
                    "→ Approve it: System Settings → General → Login Items & Extensions → \
                     Camera Extensions → turn on \"xcam Camera\". Waiting…"
                );
            }
        }

        #[unsafe(method(request:didFinishWithResult:))]
        fn finished(&self, _r: &OSSystemExtensionRequest, result: OSSystemExtensionRequestResult) {
            let o = if result == OSSystemExtensionRequestResult::WillCompleteAfterReboot {
                Outcome::NeedsReboot
            } else {
                Outcome::Done
            };
            *self.ivars().outcome.borrow_mut() = Some(o);
        }

        #[unsafe(method(request:didFailWithError:))]
        fn failed(&self, _r: &OSSystemExtensionRequest, error: &NSError) {
            let msg = format!("{} (code {})", error.localizedDescription(), error.code());
            *self.ivars().outcome.borrow_mut() = Some(Outcome::Failed(msg));
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        unsafe { msg_send![super(this), init] }
    }
}

/// Submit an activation (`activate = true`) or deactivation request and wait.
pub fn request(mtm: MainThreadMarker, activate: bool, timeout: Duration) -> Outcome {
    let delegate = Delegate::new(mtm);
    let id = NSString::from_str(EXTENSION_ID);
    let queue = DispatchQueue::main();
    let req = unsafe {
        if activate {
            OSSystemExtensionRequest::activationRequestForExtension_queue(&id, queue)
        } else {
            OSSystemExtensionRequest::deactivationRequestForExtension_queue(&id, queue)
        }
    };
    unsafe {
        req.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        OSSystemExtensionManager::sharedManager().submitRequest(&req);
    }
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(o) = delegate.ivars().outcome.borrow().clone() {
            return o;
        }
        if std::time::Instant::now() >= deadline {
            return Outcome::Failed(format!("no answer from macOS within {timeout:?}"));
        }
        NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.1));
    }
}
