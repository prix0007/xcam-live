import AppKit
import SwiftUI

/// Names for the X-T4's film simulation values (property 0xD001). The order
/// matches the camera's menu; the groups were confirmed by measuring colour.
let filmSimulations: [Int: String] = [
    1: "PROVIA / Standard", 2: "Velvia / Vivid", 3: "ASTIA / Soft",
    4: "PRO Neg. Hi", 5: "PRO Neg. Std",
    6: "Monochrome", 7: "Monochrome + Ye", 8: "Monochrome + R", 9: "Monochrome + G",
    10: "Sepia", 11: "Classic Chrome",
    12: "ACROS", 13: "ACROS + Ye", 14: "ACROS + R", 15: "ACROS + G",
    16: "ETERNA / Cinema", 17: "Classic Neg.", 18: "ETERNA Bleach Bypass",
]

/// White balance values (property 0x5005). Fourteen values, matching the
/// X-T4's fourteen white balance choices.
let whiteBalances: [Int: String] = [
    2: "Auto", 0x8020: "Auto (white priority)", 0x8021: "Auto (ambience priority)",
    0x8008: "Custom 1", 0x8009: "Custom 2", 0x800A: "Custom 3",
    0x8007: "Color temperature",
    4: "Daylight", 0x8006: "Shade",
    0x8001: "Fluorescent 1", 0x8002: "Fluorescent 2", 0x8003: "Fluorescent 3",
    6: "Incandescent", 8: "Underwater",
]
let colorTemperatureMode = 0x8007

/// Focus modes (standard PTP property 0x500A).
let focusModes: [Int: String] = [1: "Manual", 0x8001: "AF-S (single)", 0x8002: "AF-C (continuous)"]

struct ControlPanel: View {
    @ObservedObject var engine: Engine
    @ObservedObject var installer: ExtensionInstaller
    @ObservedObject var launch: LaunchOptions
    @StateObject private var preview = PreviewModel()
    /// Slider positions while being dragged; the camera is only told on release.
    @State private var dragging: [String: Double] = [:]

    private var live: Bool { engine.state == .streaming }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            header
            ZStack {
                PreviewView(layer: preview.layer)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                if !preview.status.isEmpty {
                    Text(preview.status).font(.callout).foregroundStyle(.white).multilineTextAlignment(.center).padding()
                }
            }
            // Panel width 340 − 2 × 14 padding = 312 wide; 16:9 like the camera → 176 high.
            .frame(width: 312, height: 176)
            .background(Color.black)
            .clipShape(RoundedRectangle(cornerRadius: 8))
            stats
            BackgroundPicker(engine: engine)

            if let problem = installer.problem {
                note(problem)
                Button("Open Camera Extensions settings") { installer.openCameraExtensionsSettings() }
                    .controlSize(.small)
            }
            if let notice = engine.notice {
                note(notice) { engine.notice = nil }
            }

            HStack {
                Button("Instant AF") {}
                    .disabled(true)
                    .help("The X-T4's focus command over USB leaves it stuck until restarted. Use AF-C below: the camera then keeps refocusing by itself.")
                Button("AE Lock") {}
                    .disabled(true)
                    .help("The X-T4 doesn't offer AE lock over USB.")
            }

            Group {
                slider("Digital zoom", value: $engine.zoom, in: 1...4, step: 0.1) { String(format: "×%.1f", $0) }
                slider("Exposure compensation", value: $engine.exposure, in: -3...3, step: 1.0 / 3) { ev in
                    abs(ev) < 0.05 ? "±0" : String(format: "%+.1f EV", ev)
                }
                picker("Focus mode", "focus_mode", names: focusModes)
                picker("Film simulation", "film_simulation", names: filmSimulations)
                picker("White balance", "white_balance", names: whiteBalances)
                stepped("Color temperature", "color_temperature", unit: " K",
                        enabled: engine.props["white_balance"]?.value == colorTemperatureMode,
                        disabledHelp: "Set white balance to Color temperature to choose one.")
                stepped("White balance shift: red", "wb_shift_red", unit: "")
                stepped("White balance shift: blue", "wb_shift_blue", unit: "")
            }

            Divider()
            Toggle("Launch when camera connected", isOn: Binding(get: { launch.launchOnCamera }, set: { launch.setLaunchOnCamera($0) }))
            Toggle("Open at login", isOn: Binding(get: { launch.openAtLogin }, set: { launch.setOpenAtLogin($0) }))
            if let problem = launch.problem {
                note(problem)
                Button("Open Login Items Settings") { launch.openLoginItems() }
            }
            HStack {
                Spacer()
                Button("Quit xcam") { NSApp.terminate(nil) }
            }
        }
        .padding(14)
        .frame(width: 340)
        .onAppear { preview.start() }
        .onDisappear { preview.stop() }
    }

    private var header: some View {
        HStack(alignment: .top, spacing: 8) {
            Circle().fill(statusColor).frame(width: 9, height: 9).padding(.top, 4)
            VStack(alignment: .leading, spacing: 2) {
                Text(engine.cameraName.map { "FUJIFILM \($0)" } ?? "xcam").font(.headline)
                Text(engine.message).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            Spacer()
        }
    }

    /// Live readout, refreshed twice a second: what the camera delivers and
    /// what this preview receives from the virtual camera.
    private var stats: some View {
        HStack(spacing: 12) {
            stat("Camera", live ? String(format: "%.1f fps", engine.fps) : "—", good: engine.fps >= 25)
            stat("Preview", preview.fps > 0 ? String(format: "%.1f fps", preview.fps) : "—", good: preview.fps >= 25)
            stat("Size", live ? engine.resolution : "—", good: true)
            stat("Dropped", live ? "\(engine.dropped)" : "—", good: engine.dropped == 0)
        }
        .font(.caption.monospacedDigit())
    }

    private func stat(_ label: String, _ value: String, good: Bool) -> some View {
        VStack(alignment: .leading, spacing: 1) {
            Text(label).foregroundStyle(.secondary).font(.caption2)
            Text(value).foregroundStyle(value == "—" || good ? Color.primary : Color.orange)
        }
    }

    private var statusColor: Color {
        switch engine.state {
        case .streaming: .green
        case .error, .stopped, .noVirtualCamera: .red
        default: .orange
        }
    }

    private func note(_ text: String, dismiss: (() -> Void)? = nil) -> some View {
        HStack(alignment: .top) {
            Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.yellow)
            Text(text).font(.caption).fixedSize(horizontal: false, vertical: true)
            Spacer()
            if let dismiss {
                Button(action: dismiss) { Image(systemName: "xmark") }.buttonStyle(.plain)
            }
        }
    }

    private func row<V: View>(_ title: String, _ value: String, @ViewBuilder control: () -> V) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack {
                Text(title).font(.caption).foregroundStyle(.secondary)
                Spacer()
                Text(value).font(.caption.monospacedDigit())
            }
            control()
        }
    }

    /// Software controls: applied by the engine immediately.
    private func slider(_ title: String, value: Binding<Double>, in range: ClosedRange<Double>, step: Double,
                        format: @escaping (Double) -> String) -> some View {
        let snapped = Binding(get: { value.wrappedValue }, set: { value.wrappedValue = ($0 / step).rounded() * step })
        return row(title, format(value.wrappedValue)) {
            Slider(value: snapped, in: range).controlSize(.small)
        }
    }

    @ViewBuilder
    private func picker(_ title: String, _ name: String, names: [Int: String]) -> some View {
        if let prop = engine.props[name], !prop.values.isEmpty {
            row(title, "") {
                Picker(title, selection: Binding(get: { prop.value }, set: { engine.set(name, $0) })) {
                    ForEach(prop.values, id: \.self) { v in Text(names[v] ?? "Value \(v)").tag(v) }
                }
                .labelsHidden()
                .disabled(!live || !prop.writable)
            }
        } else {
            row(title, "—") { EmptyView() }
        }
    }

    /// A camera setting with many ordered values, as a slider that sends on release.
    @ViewBuilder
    private func stepped(_ title: String, _ name: String, unit: String, enabled: Bool = true,
                         disabledHelp: String = "") -> some View {
        if let prop = engine.props[name], prop.values.count > 1 {
            let values = prop.values
            let current = Double(values.firstIndex(of: prop.value) ?? 0)
            let index = dragging[name] ?? current
            let shown = values[min(values.count - 1, max(0, Int(index)))]
            row(title, "\(shown > 0 && unit.isEmpty ? "+" : "")\(shown)\(unit)") {
                Slider(
                    value: Binding(get: { index }, set: { dragging[name] = $0.rounded() }),
                    in: 0...Double(values.count - 1),
                    onEditingChanged: { editing in
                        if !editing, let i = dragging[name] {
                            engine.set(name, values[Int(i)])
                            dragging[name] = nil
                        }
                    }
                )
                .controlSize(.small)
                .disabled(!live || !prop.writable || !enabled)
                .help(enabled ? "" : disabledHelp)
            }
        } else {
            row(title, "—") { EmptyView() }
        }
    }
}
