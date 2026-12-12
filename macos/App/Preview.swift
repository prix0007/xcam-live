import AVFoundation
import AppKit
import SwiftUI

/// Live preview of the "xcam" camera: exactly what video-call apps
/// receive, zoom and exposure included. Frames are drawn straight into a
/// layer (their IOSurface, no copy), and counted for the live fps readout.
final class PreviewModel: NSObject, ObservableObject, AVCaptureVideoDataOutputSampleBufferDelegate {
    /// Shown over the preview when there is no picture to show.
    @Published var status = ""
    /// Frames per second the preview is receiving, updated twice a second.
    @Published var fps: Double = 0

    /// The layer the preview view shows; frames are set as its contents.
    let layer: CALayer = {
        let l = CALayer()
        l.contentsGravity = .resizeAspect
        l.backgroundColor = NSColor.black.cgColor
        return l
    }()

    private let session = AVCaptureSession()
    private let output = AVCaptureVideoDataOutput()
    private let queue = DispatchQueue(label: "dev.prix.xcam.preview")
    private var wanted = false
    private var observer: NSObjectProtocol?
    private var counted = 0
    private var countSince = Date()

    /// The virtual camera's device UID (Provider.swift, src/vcam.rs).
    static let deviceUID = "8C3D5B2E-6A41-4F7B-9E0C-58A2D1F3B7C4"

    override init() {
        super.init()
        output.videoSettings = [kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA]
        output.alwaysDiscardsLateVideoFrames = true
        output.setSampleBufferDelegate(self, queue: queue)
    }

    func start() {
        wanted = true
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .notDetermined:
            AVCaptureDevice.requestAccess(for: .video) { granted in
                DispatchQueue.main.async {
                    if granted { self.start() } else { self.denied() }
                }
            }
            return
        case .denied, .restricted:
            denied()
            return
        default:
            break
        }
        if observer == nil {
            observer = NotificationCenter.default.addObserver(
                forName: .AVCaptureDeviceWasConnected, object: nil, queue: .main
            ) { [weak self] _ in
                if self?.wanted == true { self?.start() }
            }
        }
        queue.async { [weak self] in self?.connect() }
    }

    func stop() {
        wanted = false
        queue.async { [weak self] in
            self?.session.stopRunning()
            DispatchQueue.main.async { self?.fps = 0 }
        }
    }

    private func denied() {
        status = "To see the preview, allow xcam in System Settings → Privacy & Security → Camera."
    }

    private func connect() {
        guard let device = Self.findDevice() else {
            DispatchQueue.main.async { self.status = "The xcam camera isn't installed yet." }
            return
        }
        if !session.inputs.contains(where: { ($0 as? AVCaptureDeviceInput)?.device == device }) {
            session.beginConfiguration()
            session.inputs.forEach(session.removeInput)
            if let input = try? AVCaptureDeviceInput(device: device), session.canAddInput(input) {
                session.addInput(input)
            }
            if session.outputs.isEmpty, session.canAddOutput(output) {
                session.addOutput(output)
            }
            session.commitConfiguration()
        }
        if !session.isRunning { session.startRunning() }
        DispatchQueue.main.async { self.status = "" }
    }

    func captureOutput(_ output: AVCaptureOutput, didOutput sample: CMSampleBuffer, from connection: AVCaptureConnection) {
        guard let pixels = CMSampleBufferGetImageBuffer(sample),
              let surface = CVPixelBufferGetIOSurface(pixels)?.takeUnretainedValue() else { return }
        counted += 1
        let now = Date()
        let elapsed = now.timeIntervalSince(countSince)
        var rate: Double?
        if elapsed >= 0.5 {
            rate = Double(counted) / elapsed
            counted = 0
            countSince = now
        }
        DispatchQueue.main.async {
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            self.layer.contents = surface
            CATransaction.commit()
            if let rate { self.fps = rate }
        }
    }

    static func findDevice() -> AVCaptureDevice? {
        let types: [AVCaptureDevice.DeviceType]
        if #available(macOS 14.0, *) {
            types = [.external]
        } else {
            types = [.externalUnknown]
        }
        return AVCaptureDevice.DiscoverySession(deviceTypes: types, mediaType: .video, position: .unspecified)
            .devices
            .first { $0.uniqueID == deviceUID || $0.localizedName == "xcam" }
    }
}

struct PreviewView: NSViewRepresentable {
    let layer: CALayer

    func makeNSView(context: Context) -> NSView {
        let view = NSView()
        view.wantsLayer = true
        view.layer?.backgroundColor = NSColor.black.cgColor
        layer.frame = view.bounds
        layer.autoresizingMask = [.layerWidthSizable, .layerHeightSizable]
        view.layer?.addSublayer(layer)
        return view
    }

    func updateNSView(_ view: NSView, context: Context) {}
}
