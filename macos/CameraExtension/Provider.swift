// xcam camera extension: a thin relay. The Rust host app pushes frames into
// the sink stream; this extension republishes them on a steady 30 fps source
// stream that video-call apps read. It never touches USB, so it cannot fight
// macOS's ptpcamerad for the camera.

import CoreMediaIO
import CoreText
import CoreVideo
import Foundation
import VideoToolbox
import os.log

// Keep in sync with src/vcam.rs.
let kDeviceUID = "8C3D5B2E-6A41-4F7B-9E0C-58A2D1F3B7C4"
let kSourceStreamUID = "1F0A3E5C-7B2D-4C8E-9A61-3D5F7B9C1E20"
let kSinkStreamUID = "6B8D0F2A-4C6E-48A1-B3D5-7F9A1C3E5B70"
let kSinkStreamName = "xcam sink"

/// What video apps get: 720p, scaled up from the host's frames.
let kWidth: Int32 = 1280
let kHeight: Int32 = 720
/// What the host writes to the sink: the 16:9 centre of the camera's 1024x768
/// live view. Keep in sync with WIDTH/HEIGHT in src/vcam.rs.
let kSinkWidth: Int32 = 1024
let kSinkHeight: Int32 = 576
let kFPS: Int32 = 30
/// Show the placeholder once the host has been silent this long.
let kStaleAfterNanos: UInt64 = 2_000_000_000

let log = Logger(subsystem: "dev.prix.xcam.camera", category: "extension")

func hostTimeNanos() -> UInt64 {
    let t = CMClockGetTime(CMClockGetHostTimeClock())
    return UInt64(max(0, t.seconds) * Double(NSEC_PER_SEC))
}

// MARK: - Device

final class DeviceSource: NSObject, CMIOExtensionDeviceSource {
    private(set) var device: CMIOExtensionDevice!
    private var source: StreamSource!
    private var sink: StreamSource!

    private let queue = DispatchQueue(label: "dev.prix.xcam.camera.frames", qos: .userInteractive)
    private var timer: DispatchSourceTimer?
    private var sourceClients = 0
    private var sinkClient: CMIOExtensionClient?
    private var sinking = false
    private var latest: CVPixelBuffer?
    private var latestAt: UInt64 = 0
    private var placeholder: CVPixelBuffer?
    /// Video apps get NV12 ('420v'): Chrome, Brave and other Chromium browsers
    /// hide cameras that only offer BGRA. The host still sends BGRA to the sink.
    private var formatDescription: CMVideoFormatDescription?
    private var transfer: VTPixelTransferSession?
    private var nv12Pool: CVPixelBufferPool?

    init(localizedName: String) {
        super.init()
        device = CMIOExtensionDevice(
            localizedName: localizedName,
            deviceID: UUID(uuidString: kDeviceUID)!,
            legacyDeviceID: kDeviceUID,
            source: self)

        VTPixelTransferSessionCreate(allocator: kCFAllocatorDefault, pixelTransferSessionOut: &transfer)
        if let transfer {
            VTSessionSetProperty(transfer, key: kVTPixelTransferPropertyKey_DestinationYCbCrMatrix,
                                 value: kCVImageBufferYCbCrMatrix_ITU_R_709_2)
            VTSessionSetProperty(transfer, key: kVTPixelTransferPropertyKey_DestinationColorPrimaries,
                                 value: kCVImageBufferColorPrimaries_ITU_R_709_2)
            VTSessionSetProperty(transfer, key: kVTPixelTransferPropertyKey_DestinationTransferFunction,
                                 value: kCVImageBufferTransferFunction_ITU_R_709_2)
        }
        let poolAttrs: [String: Any] = [
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelBufferWidthKey as String: Int(kWidth),
            kCVPixelBufferHeightKey as String: Int(kHeight),
            kCVPixelBufferIOSurfacePropertiesKey as String: [:],
        ]
        CVPixelBufferPoolCreate(kCFAllocatorDefault, nil, poolAttrs as CFDictionary, &nv12Pool)

        // The placeholder is the first NV12 frame; the source format is taken
        // from it so every frame sent matches the advertised format exactly.
        placeholder = makePlaceholder().flatMap(toNV12)
        if let placeholder {
            CMVideoFormatDescriptionCreateForImageBuffer(
                allocator: kCFAllocatorDefault, imageBuffer: placeholder, formatDescriptionOut: &formatDescription)
        } else {
            CMVideoFormatDescriptionCreate(
                allocator: kCFAllocatorDefault, codecType: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                width: kWidth, height: kHeight, extensions: nil, formatDescriptionOut: &formatDescription)
        }
        var sinkDescription: CMVideoFormatDescription?
        CMVideoFormatDescriptionCreate(
            allocator: kCFAllocatorDefault, codecType: kCVPixelFormatType_32BGRA,
            width: kSinkWidth, height: kSinkHeight, extensions: nil, formatDescriptionOut: &sinkDescription)
        let duration = CMTime(value: 1, timescale: kFPS)
        func streamFormat(_ d: CMVideoFormatDescription) -> CMIOExtensionStreamFormat {
            CMIOExtensionStreamFormat(
                formatDescription: d, maxFrameDuration: duration, minFrameDuration: duration,
                validFrameDurations: nil)
        }

        source = StreamSource(
            name: "xcam video", id: kSourceStreamUID, format: streamFormat(formatDescription!), owner: self,
            direction: .source)
        sink = StreamSource(
            name: kSinkStreamName, id: kSinkStreamUID, format: streamFormat(sinkDescription!), owner: self,
            direction: .sink)
        do {
            try device.addStream(source.stream)
            try device.addStream(sink.stream)
        } catch {
            log.error("addStream failed: \(error.localizedDescription, privacy: .public)")
        }
    }

    /// Convert a BGRA frame of any size to 720p NV12 (BT.709, video range),
    /// scaling on the GPU in the same pass.
    private func toNV12(_ bgra: CVPixelBuffer) -> CVPixelBuffer? {
        guard let transfer, let nv12Pool else { return nil }
        var out: CVPixelBuffer?
        guard CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, nv12Pool, &out) == kCVReturnSuccess,
              let out, VTPixelTransferSessionTransferImage(transfer, from: bgra, to: out) == noErr
        else { return nil }
        CVBufferSetAttachment(out, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2, .shouldPropagate)
        CVBufferSetAttachment(out, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2, .shouldPropagate)
        CVBufferSetAttachment(out, kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2, .shouldPropagate)
        return out
    }

    var availableProperties: Set<CMIOExtensionProperty> { [.deviceTransportType, .deviceModel] }

    func deviceProperties(forProperties properties: Set<CMIOExtensionProperty>) throws
        -> CMIOExtensionDeviceProperties
    {
        let p = CMIOExtensionDeviceProperties(dictionary: [:])
        if properties.contains(.deviceTransportType) {
            p.transportType = 0x7669_7274  // 'virt' (kIOAudioDeviceTransportTypeVirtual)
        }
        if properties.contains(.deviceModel) { p.model = "xcam" }
        return p
    }

    func setDeviceProperties(_ deviceProperties: CMIOExtensionDeviceProperties) throws {}

    // MARK: Source (what video-call apps read)

    func startSource() {
        queue.async {
            self.sourceClients += 1
            guard self.timer == nil else { return }
            let t = DispatchSource.makeTimerSource(flags: .strict, queue: self.queue)
            t.schedule(deadline: .now(), repeating: .nanoseconds(Int(1_000_000_000 / kFPS)), leeway: .milliseconds(1))
            t.setEventHandler { [weak self] in self?.tick() }
            t.resume()
            self.timer = t
            log.info("source started")
        }
    }

    func stopSource() {
        queue.async {
            self.sourceClients = max(0, self.sourceClients - 1)
            if self.sourceClients == 0 {
                self.timer?.cancel()
                self.timer = nil
                log.info("source stopped")
            }
        }
    }

    private func tick() {
        let now = hostTimeNanos()
        let fresh = latest != nil && now &- latestAt < kStaleAfterNanos
        guard let pixels = fresh ? latest : placeholder, let format = formatDescription else { return }
        var timing = CMSampleTimingInfo(
            duration: CMTime(value: 1, timescale: kFPS),
            presentationTimeStamp: CMTime(value: CMTimeValue(now), timescale: 1_000_000_000),
            decodeTimeStamp: .invalid)
        var sample: CMSampleBuffer?
        let err = CMSampleBufferCreateForImageBuffer(
            allocator: kCFAllocatorDefault, imageBuffer: pixels, dataReady: true,
            makeDataReadyCallback: nil, refcon: nil, formatDescription: format,
            sampleTiming: &timing, sampleBufferOut: &sample)
        if err == noErr, let sample {
            source.stream.send(sample, discontinuity: [], hostTimeInNanoseconds: now)
        }
    }

    // MARK: Sink (what the xcam host app writes)

    func authorizeSink(_ client: CMIOExtensionClient) {
        queue.async { self.sinkClient = client }
    }

    func startSink() {
        queue.async {
            self.sinking = true
            log.info("sink started")
            self.consume()
        }
    }

    func stopSink() {
        queue.async {
            self.sinking = false
            self.latest = nil
            log.info("sink stopped")
        }
    }

    private func consume() {
        guard sinking, let client = sinkClient else { return }
        sink.stream.consumeSampleBuffer(from: client) { [weak self] sample, sequence, _, _, _ in
            guard let self else { return }
            self.queue.async {
                if let sample, let pixels = CMSampleBufferGetImageBuffer(sample) {
                    let now = hostTimeNanos()
                    if let nv12 = self.toNV12(pixels) {
                        self.latest = nv12
                        self.latestAt = now
                    }
                    self.sink.stream.notifyScheduledOutputChanged(
                        CMIOExtensionScheduledOutput(sequenceNumber: sequence, hostTimeInNanoseconds: now))
                    self.consume()
                } else {
                    // Nothing queued yet; ask again shortly rather than spinning.
                    self.queue.asyncAfter(deadline: .now() + .milliseconds(4)) { self.consume() }
                }
            }
        }
    }

    // MARK: Placeholder

    private func makePlaceholder() -> CVPixelBuffer? {
        var buffer: CVPixelBuffer?
        let attrs: [String: Any] = [kCVPixelBufferIOSurfacePropertiesKey as String: [:]]
        CVPixelBufferCreate(
            kCFAllocatorDefault, Int(kWidth), Int(kHeight), kCVPixelFormatType_32BGRA,
            attrs as CFDictionary, &buffer)
        guard let buffer else { return nil }
        CVPixelBufferLockBaseAddress(buffer, [])
        defer { CVPixelBufferUnlockBaseAddress(buffer, []) }
        guard
            let ctx = CGContext(
                data: CVPixelBufferGetBaseAddress(buffer), width: Int(kWidth), height: Int(kHeight),
                bitsPerComponent: 8, bytesPerRow: CVPixelBufferGetBytesPerRow(buffer),
                space: CGColorSpaceCreateDeviceRGB(),
                bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue
                    | CGBitmapInfo.byteOrder32Little.rawValue)
        else { return buffer }
        ctx.setFillColor(CGColor(red: 0.08, green: 0.09, blue: 0.11, alpha: 1))
        ctx.fill(CGRect(x: 0, y: 0, width: Int(kWidth), height: Int(kHeight)))
        drawCentered(ctx, "xcam", size: 72, y: CGFloat(kHeight) / 2 + 20, alpha: 0.9)
        drawCentered(ctx, "Waiting for your Fujifilm camera. Open xcam to start.", size: 26, y: CGFloat(kHeight) / 2 - 44, alpha: 0.6)
        return buffer
    }

    private func drawCentered(_ ctx: CGContext, _ text: String, size: CGFloat, y: CGFloat, alpha: CGFloat) {
        let font = CTFontCreateWithName("Helvetica Neue" as CFString, size, nil)
        let attrs: [NSAttributedString.Key: Any] = [
            NSAttributedString.Key(kCTFontAttributeName as String): font,
            NSAttributedString.Key(kCTForegroundColorAttributeName as String): CGColor(gray: 1, alpha: alpha),
        ]
        let line = CTLineCreateWithAttributedString(NSAttributedString(string: text, attributes: attrs))
        let width = CTLineGetTypographicBounds(line, nil, nil, nil)
        ctx.textPosition = CGPoint(x: (CGFloat(kWidth) - CGFloat(width)) / 2, y: y)
        CTLineDraw(line, ctx)
    }
}

// MARK: - Streams

final class StreamSource: NSObject, CMIOExtensionStreamSource {
    private(set) var stream: CMIOExtensionStream!
    private let format: CMIOExtensionStreamFormat
    private unowned let owner: DeviceSource
    private let direction: CMIOExtensionStream.Direction

    init(name: String, id: String, format: CMIOExtensionStreamFormat, owner: DeviceSource,
         direction: CMIOExtensionStream.Direction)
    {
        self.format = format
        self.owner = owner
        self.direction = direction
        super.init()
        stream = CMIOExtensionStream(
            localizedName: name, streamID: UUID(uuidString: id)!, direction: direction,
            clockType: .hostTime, source: self)
    }

    var formats: [CMIOExtensionStreamFormat] { [format] }

    var availableProperties: Set<CMIOExtensionProperty> {
        var p: Set<CMIOExtensionProperty> = [.streamActiveFormatIndex, .streamFrameDuration]
        if direction == .sink {
            p.formUnion([.streamSinkBufferQueueSize, .streamSinkBuffersRequiredForStartup,
                         .streamSinkBufferUnderrunCount, .streamSinkEndOfData])
        }
        return p
    }

    func streamProperties(forProperties properties: Set<CMIOExtensionProperty>) throws
        -> CMIOExtensionStreamProperties
    {
        let p = CMIOExtensionStreamProperties(dictionary: [:])
        if properties.contains(.streamActiveFormatIndex) { p.activeFormatIndex = 0 }
        if properties.contains(.streamFrameDuration) { p.frameDuration = CMTime(value: 1, timescale: kFPS) }
        // Keep the sink queue short: newest frame wins, lowest latency.
        if properties.contains(.streamSinkBufferQueueSize) { p.sinkBufferQueueSize = 2 }
        if properties.contains(.streamSinkBuffersRequiredForStartup) { p.sinkBuffersRequiredForStartup = 1 }
        return p
    }

    func setStreamProperties(_ streamProperties: CMIOExtensionStreamProperties) throws {}

    func authorizedToStartStream(for client: CMIOExtensionClient) -> Bool {
        if direction == .sink { owner.authorizeSink(client) }
        return true
    }

    func startStream() throws {
        direction == .sink ? owner.startSink() : owner.startSource()
    }

    func stopStream() throws {
        direction == .sink ? owner.stopSink() : owner.stopSource()
    }
}

// MARK: - Provider

final class ProviderSource: NSObject, CMIOExtensionProviderSource {
    private(set) var provider: CMIOExtensionProvider!
    private var deviceSource: DeviceSource!

    init(clientQueue: DispatchQueue?) {
        super.init()
        provider = CMIOExtensionProvider(source: self, clientQueue: clientQueue)
        deviceSource = DeviceSource(localizedName: "xcam")
        do {
            try provider.addDevice(deviceSource.device)
        } catch {
            log.error("addDevice failed: \(error.localizedDescription, privacy: .public)")
        }
    }

    func connect(to client: CMIOExtensionClient) throws {}
    func disconnect(from client: CMIOExtensionClient) {}

    var availableProperties: Set<CMIOExtensionProperty> { [.providerManufacturer] }

    func providerProperties(forProperties properties: Set<CMIOExtensionProperty>) throws
        -> CMIOExtensionProviderProperties
    {
        let p = CMIOExtensionProviderProperties(dictionary: [:])
        if properties.contains(.providerManufacturer) { p.manufacturer = "xcam" }
        return p
    }

    func setProviderProperties(_ providerProperties: CMIOExtensionProviderProperties) throws {}
}
