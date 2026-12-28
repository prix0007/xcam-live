import AppKit
import XPC
import os.log

/// Engine events in the system log (Console, subsystem dev.prix.xcam), so a
/// stall or stop can be traced afterwards.
private let log = Logger(subsystem: "dev.prix.xcam", category: "engine")

/// One camera setting as the engine reports it.
struct CameraProp: Equatable {
    var value: Int
    /// The values the camera accepts: its option list, or every step of its range.
    var values: [Int]
    var writable: Bool
}

/// Runs and talks to the Rust engine, the XPC service
/// Contents/XPCServices/xcam-engine.xpc, over JSON lines on a socket it is
/// handed at start (src/service.rs). See src/engine.rs for the protocol.
@MainActor
final class Engine: ObservableObject {
    enum State: String {
        case starting, searching, connecting, streaming, error, stopped
        case noVirtualCamera = "no_virtual_camera"
    }

    @Published private(set) var state: State = .starting
    @Published private(set) var message = "Starting…"
    @Published private(set) var cameraName: String?
    @Published private(set) var props: [String: CameraProp] = [:]
    @Published private(set) var fps: Double = 0
    @Published private(set) var resolution = ""
    @Published private(set) var dropped = 0
    /// The last command the camera rejected, for the panel to show.
    @Published var notice: String?

    /// Digital zoom, 1–4, applied by the engine (crop and scale).
    @Published var zoom: Double {
        didSet {
            UserDefaults.standard.set(zoom, forKey: "zoom")
            send(["cmd": "zoom", "value": zoom])
        }
    }

    /// Exposure compensation in EV, −3…+3, applied by the engine as a tone
    /// curve (the X-T4 doesn't allow exposure control over USB).
    @Published var exposure: Double {
        didSet {
            UserDefaults.standard.set(exposure, forKey: "exposure")
            send(["cmd": "exposure", "value": exposure])
        }
    }

    /// What is behind the person, applied by the engine.
    @Published var background: BackgroundChoice {
        didSet {
            UserDefaults.standard.set(background.key, forKey: "background")
            sendBackground()
        }
    }

    /// The user's own backdrop, once they have chosen one.
    @Published private(set) var backgroundPicture: NSImage?
    private var backgroundJPEG: Data?

    private var connection: xpc_connection_t?
    private var socket: FileHandle?
    private var buffer = Data()
    private var quitting = false

    init() {
        let defaults = UserDefaults.standard
        zoom = max(1, defaults.double(forKey: "zoom"))
        exposure = defaults.double(forKey: "exposure")
        background = BackgroundChoice(key: defaults.string(forKey: "background"))
        backgroundJPEG = BackdropPicture.load()
        backgroundPicture = backgroundJPEG.flatMap(NSImage.init(data:))
    }

    func start() {
        guard socket == nil, !quitting else { return }
        var fds: [Int32] = [-1, -1]
        guard socketpair(AF_UNIX, SOCK_STREAM, 0, &fds) == 0 else {
            state = .error
            message = "Couldn't start the engine: \(String(cString: strerror(errno)))"
            return
        }
        // A write after the engine exited must fail with EPIPE, not kill the app.
        var on: Int32 = 1
        setsockopt(fds[0], SOL_SOCKET, SO_NOSIGPIPE, &on, socklen_t(MemoryLayout<Int32>.size))
        // launchd starts the service; the socket's far end is all it needs.
        let conn = xpc_connection_create("dev.prix.xcam.engine", nil)
        xpc_connection_set_event_handler(conn) { _ in }
        xpc_connection_resume(conn)
        let hello = xpc_dictionary_create(nil, nil, 0)
        xpc_dictionary_set_fd(hello, "fd", fds[1])
        // Sent expecting a reply that the engine holds back: until it replies,
        // macOS lends the engine this app's priority instead of throttling it
        // as a background service (see src/service.rs).
        xpc_connection_send_message_with_reply(conn, hello, nil) { _ in }
        close(fds[1])

        let handle = FileHandle(fileDescriptor: fds[0], closeOnDealloc: true)
        // End of stream: the engine exited (or never started).
        handle.readabilityHandler = { [weak self] h in
            let data = h.availableData
            if data.isEmpty { h.readabilityHandler = nil }
            Task { @MainActor in
                if data.isEmpty { self?.exited() } else { self?.receive(data) }
            }
        }
        connection = conn
        socket = handle
        // A menu-bar app looks idle to macOS, which would nap it and slow the
        // preview and the engine's messages; keep it responsive while running.
        if activity == nil {
            activity = ProcessInfo.processInfo.beginActivity(
                options: [.userInitiatedAllowingIdleSystemSleep, .latencyCritical],
                reason: "Streaming the camera to the xcam camera")
        }
        state = .starting
        message = "Starting…"
        // First, so that the engine never shows the room before it knows.
        sendBackground()
        send(["cmd": "zoom", "value": zoom])
        send(["cmd": "exposure", "value": exposure])
    }

    /// Ask the engine to finish cleanly (it ends live view on the camera).
    func stop() {
        quitting = true
        send(["cmd": "quit"])
        guard let socket else { return }
        // Let what is queued go out before closing, but don't hang on a stuck engine.
        let sent = DispatchSemaphore(value: 0)
        writes.async { sent.signal() }
        _ = sent.wait(timeout: .now() + 1)
        // Wait up to 2 s for the engine to close its end, which it does on exit.
        socket.readabilityHandler = nil
        let fd = socket.fileDescriptor
        shutdown(fd, SHUT_WR)
        var buf = [UInt8](repeating: 0, count: 4096)
        let deadline = Date().addingTimeInterval(2)
        while Date() < deadline {
            var p = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
            if poll(&p, 1, 100) > 0, read(fd, &buf, buf.count) <= 0 { break }
        }
        if let connection { xpc_connection_cancel(connection) }
    }

    func set(_ name: String, _ value: Int) {
        guard props[name]?.value != value else { return }
        props[name]?.value = value
        send(["cmd": "set", "name": name, "value": value])
    }

    /// Keep a copy of the picture at `url` and show it behind the person.
    func usePicture(at url: URL) {
        Task {
            do {
                let jpeg = try await Task.detached { try BackdropPicture.save(from: url) }.value
                backgroundJPEG = jpeg
                backgroundPicture = NSImage(data: jpeg)
                background = .picture
            } catch {
                notice = "Couldn't use that picture: \(error.localizedDescription)"
            }
        }
    }

    private func sendBackground() {
        var command: [String: Any] = ["cmd": "background"]
        switch background {
        case .none:
            command["mode"] = "none"
        case .lightBlur, .strongBlur:
            command["mode"] = "blur"
            command["strength"] = background == .lightBlur ? "light" : "strong"
        case .gradient(let id):
            guard let backdrop = backdrops.first(where: { $0.id == id }) else { return }
            command["mode"] = "gradient"
            command["top"] = backdrop.top
            command["bottom"] = backdrop.bottom
        case .photo, .picture:
            var jpeg = backgroundJPEG
            if case .photo(let id) = background { jpeg = Photo.jpeg(id) }
            if let jpeg {
                command["mode"] = "image"
                command["jpeg"] = jpeg.base64EncodedString()
            } else {
                // The copy is gone; blur rather than show the room.
                command["mode"] = "blur"
                command["strength"] = "strong"
                notice = "That background picture is missing, so the background is blurred. Choose another."
            }
        }
        send(command)
    }

    /// Commands go out in order on their own queue: a background picture is
    /// larger than the socket's buffer, so writing it waits for the engine.
    private let writes = DispatchQueue(label: "dev.prix.xcam.engine-writes", qos: .userInitiated)

    private func send(_ command: [String: Any]) {
        guard let input = socket, var data = try? JSONSerialization.data(withJSONObject: command) else { return }
        data.append(0x0A)
        writes.async { [data] in try? input.write(contentsOf: data) }
    }

    private var activity: NSObjectProtocol?

    /// Called when fresh engines keep failing to find the xcam camera.
    var onCameraMissing: (() -> Void)?
    /// Engines in a row that exited without finding the xcam camera.
    private var missingRuns = 0

    private func exited() {
        guard socket != nil else { return }
        // Each engine is a new process, so its view of the cameras is fresh:
        // two in a row without the xcam camera means it really isn't running.
        missingRuns = state == .noVirtualCamera ? missingRuns + 1 : 0
        if missingRuns == 2 {
            log.notice("the xcam camera is missing after two engine runs")
            onCameraMissing?()
        }
        log.notice("engine exited (quitting: \(self.quitting, privacy: .public), last state: \(self.state.rawValue, privacy: .public))")
        if let connection { xpc_connection_cancel(connection) }
        connection = nil
        socket = nil
        buffer.removeAll()
        guard !quitting else { return }
        // "Camera not installed" stays more useful than "restarting" while
        // the engine retries until the extension is approved.
        if state != .noVirtualCamera {
            state = .stopped
            message = "The engine stopped; restarting…"
        }
        fps = 0
        DispatchQueue.main.asyncAfter(deadline: .now() + 2) { [weak self] in self?.start() }
    }

    private func receive(_ data: Data) {
        buffer.append(data)
        while let newline = buffer.firstIndex(of: 0x0A) {
            let line = Data(buffer[buffer.startIndex..<newline])
            buffer.removeSubrange(buffer.startIndex...newline)
            if let event = try? JSONSerialization.jsonObject(with: line) as? [String: Any] {
                handle(event)
            }
        }
    }

    private func handle(_ event: [String: Any]) {
        switch event["event"] as? String {
        case "status":
            state = State(rawValue: event["state"] as? String ?? "") ?? .error
            message = event["message"] as? String ?? ""
            log.notice("status \(self.state.rawValue, privacy: .public): \(self.message, privacy: .public)")
            if state != .streaming { fps = 0 }
            if state == .searching {
                cameraName = nil
                props = [:]
            }
        case "camera":
            cameraName = event["name"] as? String
            var parsed: [String: CameraProp] = [:]
            for (name, raw) in event["props"] as? [String: [String: Any]] ?? [:] {
                var values = (raw["options"] as? [NSNumber])?.map(\.intValue) ?? []
                if let r = raw["range"] as? [String: NSNumber],
                   let lo = r["min"]?.intValue, let hi = r["max"]?.intValue, lo <= hi {
                    let step = max(1, r["step"]?.intValue ?? 1)
                    values = Array(stride(from: lo, through: hi, by: step))
                }
                parsed[name] = CameraProp(
                    value: (raw["value"] as? NSNumber)?.intValue ?? 0,
                    values: values,
                    writable: raw["writable"] as? Bool ?? true
                )
            }
            props = parsed
        case "stats":
            fps = (event["fps"] as? NSNumber)?.doubleValue ?? 0
            dropped = (event["dropped"] as? NSNumber)?.intValue ?? 0
            if let w = event["width"] as? NSNumber, let h = event["height"] as? NSNumber {
                resolution = "\(w.intValue)×\(h.intValue)"
            }
        case "error":
            notice = event["message"] as? String
            log.error("engine error: \(self.notice ?? "", privacy: .public)")
        default:
            break
        }
    }
}
