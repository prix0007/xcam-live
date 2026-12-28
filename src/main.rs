//! xcam: use a Fujifilm X camera as a macOS webcam over USB.

mod background;
mod engine;
mod ic;
mod lab;
mod live;
mod probe;
mod ptp;
mod run;
mod service;
mod sysext;
mod vcam;

use std::process::ExitCode;
use std::time::Duration;

use objc2::MainThreadMarker;

const USAGE: &str = "\
xcam: Fujifilm X camera → macOS webcam

usage:
  xcam run          stream the camera into the \"xcam\" virtual camera
  xcam serve        the engine xcam.app runs (JSON lines on stdin/stdout)
  xcam install      activate the \"xcam\" camera extension
  xcam uninstall    remove the camera extension
  xcam probe [--frames N] [--out file.jpg]
                    check the camera and measure live view";

fn main() -> ExitCode {
    if std::env::var("XPC_SERVICE_NAME").as_deref() == Ok(service::NAME) {
        service::main();
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mtm = MainThreadMarker::new().expect("must run on the main thread");
    match args.first().map(String::as_str) {
        Some("probe") => probe::main(&args[1..]),
        Some("run") => run::main(&args[1..]),
        Some("serve") => engine::main(&args[1..]),
        Some("lab") => lab::main(&args[1..]),
        Some("install") => extension(mtm, true),
        Some("uninstall") => extension(mtm, false),
        _ => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
    }
}

fn extension(mtm: MainThreadMarker, activate: bool) -> ExitCode {
    let exe = std::env::current_exe().unwrap_or_default();
    if !exe.starts_with("/Applications/xcam.app") {
        eprintln!(
            "✗ macOS only installs camera extensions from an app in /Applications.\n  \
             Run: /Applications/xcam.app/Contents/MacOS/xcam {}",
            if activate { "install" } else { "uninstall" }
        );
        return ExitCode::FAILURE;
    }
    match sysext::request(mtm, activate, Duration::from_secs(300)) {
        sysext::Outcome::Done => {
            println!("✓ camera extension {}", if activate { "active" } else { "removed" });
            ExitCode::SUCCESS
        }
        sysext::Outcome::NeedsReboot => {
            println!("✓ done; macOS will finish after a restart");
            ExitCode::SUCCESS
        }
        sysext::Outcome::Failed(e) => {
            eprintln!("✗ {e}");
            ExitCode::FAILURE
        }
    }
}
