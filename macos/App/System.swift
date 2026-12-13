import AppKit
import Foundation
import ServiceManagement
import SystemExtensions

/// Installs (or updates) the "xcam" camera extension embedded in the app.
final class ExtensionInstaller: NSObject, ObservableObject, OSSystemExtensionRequestDelegate {
    /// Something the user has to do or know; nil when the camera is installed.
    @Published var problem: String?

    static let identifier = "dev.prix.xcam.camera"

    /// Called once the request is settled (installed, already current, or
    /// failed). The engine starts only then: macOS may not load a new build of
    /// the extension that replaces one still in use, so nothing of ours may
    /// hold the old one open while it is swapped.
    var onSettled: (() -> Void)?

    /// Waiting for the user to allow the extension in System Settings.
    private var awaitingApproval = false
    /// macOS sometimes never starts a new build of the extension: when the old
    /// one is still running at the swap, the camera service submits the new
    /// launchd job before the old one has gone ("Operation already in
    /// progress") and then treats it as already running. Activating the same
    /// build again changes nothing, so the user has to restart the camera.
    func cameraMissing() {
        guard !awaitingApproval, problem == nil else { return }
        problem = "macOS didn't start the updated xcam camera. Switch xcam off and on in System Settings → "
            + "General → Login Items & Extensions → Camera Extensions, or restart your Mac."
    }

    func openCameraExtensionsSettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.LoginItems-Settings.extension") {
            NSWorkspace.shared.open(url)
        }
    }

    private func settle() {
        onSettled?()
        onSettled = nil
    }

    func activate() {
        guard Bundle.main.bundlePath.hasPrefix("/Applications/") else {
            problem = "Move xcam to the Applications folder so it can install its camera."
            settle()
            return
        }
        let request = OSSystemExtensionRequest.activationRequest(forExtensionWithIdentifier: Self.identifier, queue: .main)
        request.delegate = self
        OSSystemExtensionManager.shared.submitRequest(request)
    }

    func request(
        _ request: OSSystemExtensionRequest,
        actionForReplacingExtension existing: OSSystemExtensionProperties,
        withExtension ext: OSSystemExtensionProperties
    ) -> OSSystemExtensionRequest.ReplacementAction {
        // Same build already active: leave it alone so calls in progress keep their camera.
        existing.bundleVersion == ext.bundleVersion && existing.bundleShortVersion == ext.bundleShortVersion
            ? .cancel : .replace
    }

    func requestNeedsUserApproval(_ request: OSSystemExtensionRequest) {
        awaitingApproval = true
        problem = "Allow the xcam camera in System Settings → General → Login Items & Extensions → Camera Extensions."
    }

    func request(_ request: OSSystemExtensionRequest, didFinishWithResult result: OSSystemExtensionRequest.Result) {
        awaitingApproval = false
        problem = result == .willCompleteAfterReboot ? "Restart your Mac to finish installing the xcam camera." : nil
        settle()
    }

    func request(_ request: OSSystemExtensionRequest, didFailWithError error: Error) {
        let e = error as NSError
        if e.domain == OSSystemExtensionErrorDomain, e.code == OSSystemExtensionError.requestCanceled.rawValue {
            problem = nil // we cancelled: this version is already installed
            settle()
            return
        }
        problem = "Couldn't install the xcam camera: \(e.localizedDescription)"
        settle()
    }
}

/// "Launch when camera connected" (a launchd agent that matches Fujifilm USB
/// devices, LaunchAgents/dev.prix.xcam.camera-launch.plist) and "Open at login".
final class LaunchOptions: ObservableObject {
    @Published private(set) var launchOnCamera = false
    @Published private(set) var openAtLogin = false
    @Published var problem: String?

    private let agent = SMAppService.agent(plistName: "dev.prix.xcam.camera-launch.plist")

    /// Both start out off: the App Store doesn't allow code to run at login or
    /// on an event without the user turning it on (App Review Guideline 2.4.5).
    init() { refresh() }

    func setLaunchOnCamera(_ on: Bool) { toggle(agent, on) }
    func setOpenAtLogin(_ on: Bool) { toggle(.mainApp, on) }

    func openLoginItems() { SMAppService.openSystemSettingsLoginItems() }

    private func toggle(_ service: SMAppService, _ on: Bool) {
        do {
            if on { try service.register() } else { try service.unregister() }
            problem = nil
        } catch {
            problem = "Couldn't change this: \(error.localizedDescription)"
        }
        if service.status == .requiresApproval {
            problem = "Allow xcam in System Settings → General → Login Items."
        }
        refresh()
    }

    private func refresh() {
        launchOnCamera = agent.status == .enabled
        openAtLogin = SMAppService.mainApp.status == .enabled
    }
}
