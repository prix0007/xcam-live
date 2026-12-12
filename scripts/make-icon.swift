// Draws xcam's app icon (an aperture on a dark rounded square) at every size
// macOS needs, into macos/App/Assets.xcassets/AppIcon.appiconset.
// Run from the repo root: swift scripts/make-icon.swift
import AppKit

let set = URL(fileURLWithPath: "macos/App/Assets.xcassets/AppIcon.appiconset")
try FileManager.default.createDirectory(at: set, withIntermediateDirectories: true)

func draw(_ px: Int) -> Data {
    let s = CGFloat(px)
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: px, pixelsHigh: px, bitsPerSample: 8,
                               samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                               colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    let cg = NSGraphicsContext.current!.cgContext
    // macOS icon grid: an 824/1024 body with a continuous-corner radius of ~185/1024.
    let body = CGRect(x: s * 100 / 1024, y: s * 100 / 1024, width: s * 824 / 1024, height: s * 824 / 1024)
    let shape = CGPath(roundedRect: body, cornerWidth: s * 185 / 1024, cornerHeight: s * 185 / 1024, transform: nil)
    cg.saveGState()
    cg.setShadow(offset: CGSize(width: 0, height: -s * 10 / 1024), blur: s * 28 / 1024,
                 color: NSColor.black.withAlphaComponent(0.35).cgColor)
    cg.addPath(shape); cg.setFillColor(NSColor.black.cgColor); cg.fillPath()
    cg.restoreGState()
    cg.saveGState()
    cg.addPath(shape); cg.clip()
    let bg = CGGradient(colorsSpace: CGColorSpaceCreateDeviceRGB(),
                        colors: [NSColor(red: 0.20, green: 0.21, blue: 0.24, alpha: 1).cgColor,
                                 NSColor(red: 0.07, green: 0.07, blue: 0.09, alpha: 1).cgColor] as CFArray,
                        locations: [0, 1])!
    cg.drawLinearGradient(bg, start: CGPoint(x: 0, y: body.maxY), end: CGPoint(x: 0, y: body.minY), options: [])

    let c = CGPoint(x: s / 2, y: s / 2)
    let r = s * 300 / 1024
    // Lens barrel.
    cg.setFillColor(NSColor(white: 0.03, alpha: 1).cgColor)
    cg.fillEllipse(in: CGRect(x: c.x - r, y: c.y - r, width: 2 * r, height: 2 * r))
    cg.setStrokeColor(NSColor(white: 0.55, alpha: 1).cgColor)
    cg.setLineWidth(s * 22 / 1024)
    let ring = r - s * 11 / 1024
    cg.strokeEllipse(in: CGRect(x: c.x - ring, y: c.y - ring, width: 2 * ring, height: 2 * ring))
    // Six aperture blades around a hexagonal opening, in warm film tones.
    let inner = r * 0.84, hole = r * 0.30
    let tones: [NSColor] = [
        NSColor(red: 0.96, green: 0.62, blue: 0.18, alpha: 1), NSColor(red: 0.91, green: 0.42, blue: 0.20, alpha: 1),
        NSColor(red: 0.80, green: 0.26, blue: 0.28, alpha: 1), NSColor(red: 0.30, green: 0.55, blue: 0.52, alpha: 1),
        NSColor(red: 0.22, green: 0.42, blue: 0.62, alpha: 1), NSColor(red: 0.98, green: 0.80, blue: 0.32, alpha: 1),
    ]
    func pt(_ radius: CGFloat, _ deg: CGFloat) -> CGPoint {
        let a = deg * .pi / 180
        return CGPoint(x: c.x + radius * cos(a), y: c.y + radius * sin(a))
    }
    cg.saveGState()
    cg.addEllipse(in: CGRect(x: c.x - inner, y: c.y - inner, width: 2 * inner, height: 2 * inner)); cg.clip()
    for i in 0..<6 {
        let a = CGFloat(i) * 60 + 90
        let blade = CGMutablePath()
        blade.move(to: pt(hole, a))
        blade.addLine(to: pt(hole, a + 60))
        blade.addLine(to: pt(inner * 1.6, a + 60 - 18))
        blade.addLine(to: pt(inner * 1.6, a - 18))
        blade.closeSubpath()
        cg.addPath(blade); cg.setFillColor(tones[i].cgColor); cg.fillPath()
        cg.addPath(blade); cg.setStrokeColor(NSColor.black.withAlphaComponent(0.45).cgColor)
        cg.setLineWidth(max(1, s * 6 / 1024)); cg.strokePath()
    }
    cg.restoreGState()
    cg.restoreGState()
    NSGraphicsContext.current = nil
    return rep.representation(using: .png, properties: [:])!
}

var images: [[String: String]] = []
for pt in [16, 32, 128, 256, 512] {
    for scale in [1, 2] {
        let name = "icon_\(pt)x\(pt)\(scale == 2 ? "@2x" : "").png"
        try draw(pt * scale).write(to: set.appendingPathComponent(name))
        images.append(["idiom": "mac", "size": "\(pt)x\(pt)", "scale": "\(scale)x", "filename": name])
    }
}
let contents: [String: Any] = ["images": images, "info": ["version": 1, "author": "xcode"]]
try JSONSerialization.data(withJSONObject: contents, options: [.prettyPrinted, .sortedKeys])
    .write(to: set.appendingPathComponent("Contents.json"))
try #"{"info":{"version":1,"author":"xcode"}}"#.write(
    to: set.deletingLastPathComponent().appendingPathComponent("Contents.json"), atomically: true, encoding: .utf8)
print("wrote \(images.count) icons to \(set.path)")
