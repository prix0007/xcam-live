import AppKit
import SwiftUI
import XPC

/// xcam.app: a menu-bar app that runs the Rust engine (Contents/MacOS/xcam-engine),
/// installs the "xcam" camera, and offers the camera controls.
@main
struct XcamApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var app

    init() {
        // When launchd starts us because a Fujifilm camera was plugged in
        // (LaunchAgents/dev.prix.xcam.camera-launch.plist), the event must be
        // received, or launchd keeps relaunching. Nothing else to do with it:
        // the engine finds the camera on its own.
        xpc_set_event_stream_handler("com.apple.iokit.matching", DispatchQueue.main) { _ in }
    }

    var body: some Scene {
        MenuBarExtra {
            ControlPanel(engine: app.engine, installer: app.installer, launch: app.launch)
        } label: {
            MenuBarIcon(engine: app.engine)
        }
        .menuBarExtraStyle(.window)
    }
}

struct MenuBarIcon: View {
    @ObservedObject var engine: Engine

    var body: some View {
        Image(systemName: engine.state == .streaming ? "camera.aperture" : "camera")
    }
}

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    let engine = Engine()
    let installer = ExtensionInstaller()
    let launch = LaunchOptions()

    func applicationDidFinishLaunching(_ notification: Notification) {
        // Writing to an engine that just exited must not kill the app.
        signal(SIGPIPE, SIG_IGN)

        startWhenAlone(deadline: Date().addingTimeInterval(5))
    }

    /// One xcam at a time: the camera can only stream to one engine. A copy
    /// that is quitting (an update being installed, a relaunch) takes a second
    /// or two to end live view, so wait for it before giving up.
    private func startWhenAlone(deadline: Date) {
        let others = NSRunningApplication.runningApplications(withBundleIdentifier: Bundle.main.bundleIdentifier ?? "")
            .filter { $0 != .current && !$0.isTerminated }
        if !others.isEmpty {
            if Date() < deadline {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { self.startWhenAlone(deadline: deadline) }
            } else {
                NSApp.terminate(nil)
            }
            return
        }
        installer.onSettled = { [engine] in engine.start() }
        engine.onCameraMissing = { [installer] in installer.cameraMissing() }
        installer.activate()

        // `xcam --window`: the panel in an ordinary window, for checking it
        // without clicking the menu bar (screenshots, debugging).
        if CommandLine.arguments.contains("--window") {
            let w = NSWindow(contentRect: NSRect(x: 200, y: 200, width: 340, height: 700),
                             styleMask: [.titled, .closable], backing: .buffered, defer: false)
            w.title = "xcam"
            w.contentViewController = NSHostingController(rootView: ControlPanel(engine: engine, installer: installer, launch: launch))
            w.isReleasedWhenClosed = false
            w.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            panelWindow = w
        }
    }

    private var panelWindow: NSWindow?

    func applicationWillTerminate(_ notification: Notification) {
        engine.stop()
    }
}
