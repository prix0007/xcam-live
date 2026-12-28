import AppKit
import ImageIO
import SwiftUI
import UniformTypeIdentifiers

/// What the xcam camera shows behind the person. The engine does the work
/// (src/background.rs); this is the choice, and how it is remembered.
enum BackgroundChoice: Hashable {
    case none, lightBlur, strongBlur
    case gradient(String)
    case photo(String)
    case picture

    /// As kept in UserDefaults.
    var key: String {
        switch self {
        case .none: "none"
        case .lightBlur: "blur-light"
        case .strongBlur: "blur-strong"
        case .gradient(let id): "gradient-\(id)"
        case .photo(let id): "photo-\(id)"
        case .picture: "picture"
        }
    }

    init(key: String?) {
        switch key {
        case nil, "none": self = .none
        case "blur-light": self = .lightBlur
        case "picture": self = .picture
        case let key? where backdrops.contains { key == "gradient-\($0.id)" }:
            self = .gradient(String(key.dropFirst("gradient-".count)))
        case let key? where photos.contains { key == "photo-\($0.id)" }:
            self = .photo(String(key.dropFirst("photo-".count)))
        // Something was chosen, so keep the room covered even if this version doesn't know it.
        default: self = .strongBlur
        }
    }
}

/// A built-in backdrop: two RGB colours, top to bottom.
struct Backdrop: Identifiable {
    let id: String
    let name: String
    let top: [Int]
    let bottom: [Int]

    var gradient: LinearGradient {
        func color(_ c: [Int]) -> Color {
            Color(.sRGB, red: Double(c[0]) / 255, green: Double(c[1]) / 255, blue: Double(c[2]) / 255)
        }
        return LinearGradient(colors: [color(top), color(bottom)], startPoint: .top, endPoint: .bottom)
    }
}

let backdrops = [
    Backdrop(id: "studio", name: "Studio grey", top: [98, 102, 110], bottom: [38, 40, 46]),
    Backdrop(id: "paper", name: "Warm paper", top: [240, 232, 218], bottom: [205, 190, 168]),
    Backdrop(id: "dusk", name: "Dusk", top: [44, 52, 98], bottom: [214, 126, 108]),
    Backdrop(id: "sea", name: "Sea", top: [120, 176, 196], bottom: [28, 74, 104]),
    Backdrop(id: "forest", name: "Forest", top: [104, 138, 112], bottom: [26, 50, 42]),
    Backdrop(id: "plum", name: "Plum", top: [122, 82, 128], bottom: [38, 24, 52]),
]

/// A built-in photo: Backgrounds/<id>.jpg, already in the engine's frame size.
struct Photo: Identifiable {
    let id: String
    let name: String
    let image: NSImage?

    init(id: String, name: String) {
        self.id = id
        self.name = name
        image = Self.jpeg(id).flatMap(NSImage.init(data:))
    }

    static func jpeg(_ id: String) -> Data? {
        Bundle.main.url(forResource: id, withExtension: "jpg").flatMap { try? Data(contentsOf: $0) }
    }
}

let photos = [
    Photo(id: "living-room", name: "Living room"),
    Photo(id: "river", name: "River"),
    Photo(id: "sunset", name: "Sunset"),
    Photo(id: "night-road", name: "Night road"),
    Photo(id: "pansies", name: "Pansies"),
    Photo(id: "hibiscus", name: "Hibiscus"),
]

/// The user's own backdrop picture: a copy in the app's container, already in
/// the engine's frame size (vcam.rs WIDTH x HEIGHT).
enum BackdropPicture {
    private static let width = 1024, height = 576

    private static var file: URL? {
        try? FileManager.default
            .url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
            .appendingPathComponent("background.jpg")
    }

    static func load() -> Data? { file.flatMap { try? Data(contentsOf: $0) } }

    /// Crop and scale the picture at `url` to fill the frame, and keep it.
    static func save(from url: URL) throws -> Data {
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true, // upright, as Photos shows it
            kCGImageSourceThumbnailMaxPixelSize: 4096,
        ]
        guard let source = CGImageSourceCreateWithURL(url as CFURL, nil),
              let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary),
              let context = CGContext(data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: 0,
                                      space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                      bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
        else { throw CocoaError(.fileReadCorruptFile) }
        let scale = max(Double(width) / Double(image.width), Double(height) / Double(image.height))
        let (w, h) = (Double(image.width) * scale, Double(image.height) * scale)
        context.interpolationQuality = .high
        context.draw(image, in: CGRect(x: (Double(width) - w) / 2, y: (Double(height) - h) / 2, width: w, height: h))

        let data = NSMutableData()
        guard let result = context.makeImage(),
              let out = CGImageDestinationCreateWithData(data, UTType.jpeg.identifier as CFString, 1, nil)
        else { throw CocoaError(.fileWriteUnknown) }
        CGImageDestinationAddImage(out, result, [kCGImageDestinationLossyCompressionQuality: 0.9] as CFDictionary)
        guard CGImageDestinationFinalize(out), let file else { throw CocoaError(.fileWriteUnknown) }
        try (data as Data).write(to: file, options: .atomic)
        return data as Data
    }
}

/// Thumbnails to choose the background from.
struct BackgroundPicker: View {
    @ObservedObject var engine: Engine

    private let columns = Array(repeating: GridItem(.flexible(), spacing: 6), count: 6)

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("Background").font(.caption).foregroundStyle(.secondary)
            LazyVGrid(columns: columns, spacing: 6) {
                tile("None", .none) { symbol("person.slash") }
                tile("Light blur", .lightBlur) { symbol("drop") }
                tile("Strong blur", .strongBlur) { symbol("drop.fill") }
                ForEach(backdrops) { b in
                    tile(b.name, .gradient(b.id)) { b.gradient }
                }
                ForEach(photos) { p in
                    tile(p.name, .photo(p.id)) { thumbnail(p.image) }
                }
                if let picture = engine.backgroundPicture {
                    tile("Your picture", .picture) { thumbnail(picture) }
                }
                Button(action: choosePicture) { frame(selected: false) { symbol("plus") } }
                    .buttonStyle(.plain)
                    .help("Choose picture…")
                    .accessibilityLabel("Choose a background picture")
            }
        }
    }

    private func tile<V: View>(_ name: String, _ choice: BackgroundChoice, @ViewBuilder content: () -> V) -> some View {
        let selected = engine.background == choice
        return Button { engine.background = choice } label: { frame(selected: selected, content: content) }
            .buttonStyle(.plain)
            .help(name)
            .accessibilityLabel("\(name) background")
            .accessibilityAddTraits(selected ? .isSelected : [])
    }

    private func frame<V: View>(selected: Bool, @ViewBuilder content: () -> V) -> some View {
        let shape = RoundedRectangle(cornerRadius: 5)
        return Color.primary.opacity(0.08)
            .frame(height: 27)
            .overlay { content() }
            .clipShape(shape)
            .overlay {
                shape.strokeBorder(selected ? Color.accentColor : Color.primary.opacity(0.15), lineWidth: selected ? 2 : 1)
            }
            .contentShape(shape)
    }

    @ViewBuilder private func thumbnail(_ picture: NSImage?) -> some View {
        if let picture { Image(nsImage: picture).resizable().aspectRatio(contentMode: .fill) }
    }

    private func symbol(_ name: String) -> some View {
        Image(systemName: name).font(.system(size: 12))
    }

    private func choosePicture() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.image]
        panel.message = "Choose a picture to show behind you"
        NSApp.activate(ignoringOtherApps: true)
        panel.begin { [engine] response in
            guard response == .OK, let url = panel.url else { return }
            Task { @MainActor in engine.usePicture(at: url) }
        }
    }
}
