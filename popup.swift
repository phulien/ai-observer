// A small floating window that shows how many tokens Claude uses.
// It only draws the numbers that `token-recount watch` prints.

import AppKit
import SwiftUI

struct Usage: Decodable {
    var calls = 0, verified = 0
    var new = 0, cached = 0, response = 0, thinking = 0
    var most_new = 0, most_cached = 0, most_response = 0
    var sent_rate, received_rate: Double?
}

struct Period: Decodable {
    let name: String
    let models: [String: Usage]  // those in use, and "" for all of them
}

struct LastCall: Decodable {
    let ts_ms, new, response: Int
}

struct Likely: Decodable {
    let least, most: [Int]  // request and response
}

struct Snapshot: Decodable {
    let since: Int?  // the first start, or else the last reset
    let periods: [Period]
    let likely: Likely?
    let last: LastCall?
    let warnings: [String]
}

final class Numbers: ObservableObject {
    @Published var snapshot: Snapshot?
    @Published var running = true
    @Published var working = false
    @Published var open = false  // solid, and its parts react to the mouse
    @Published var period = UserDefaults.standard.string(forKey: "period")
        ?? "Today"
    @Published var model = UserDefaults.standard.string(forKey: "model") ?? ""
    private var lastLine = Data()

    /// Runs `token-recount watch`, and starts it again if it stops.
    func start() {
        let process = program("watch")
        let output = Pipe()
        process.standardOutput = output
        var unread = Data()
        output.fileHandleForReading.readabilityHandler = { handle in
            let data = handle.availableData
            if data.isEmpty {  // it stopped
                handle.readabilityHandler = nil
                DispatchQueue.main.async { self.restart() }
                return
            }
            unread += data
            while let end = unread.firstIndex(of: UInt8(ascii: "\n")) {
                let line = Data(unread[..<end])
                unread = Data(unread[(end + 1)...])
                DispatchQueue.main.async { self.read(line) }
            }
        }
        do {
            try process.run()
        } catch {
            output.fileHandleForReading.readabilityHandler = nil
            restart()
        }
    }

    /// Sets all numbers to zero. `token-recount watch` notices it.
    func reset() {
        try? program("reset").run()
    }

    private func program(_ command: String) -> Process {
        let process = Process()
        process.executableURL = Bundle.main.executableURL?
            .deletingLastPathComponent().appendingPathComponent("token-recount")
        process.arguments = [command] + CommandLine.arguments.dropFirst()
        return process
    }

    private func restart() {
        running = false
        DispatchQueue.main.asyncAfter(deadline: .now() + 5) { self.start() }
    }

    private func read(_ line: Data) {
        if line != lastLine {
            lastLine = line
            snapshot = try? JSONDecoder().decode(Snapshot.self, from: line)
        }
        if running != (snapshot != nil) { running = snapshot != nil }
        let age = Date().timeIntervalSince1970
            - Double(snapshot?.last?.ts_ms ?? 0) / 1000
        if working != (age < 60) { working = age < 60 }
    }

    var usage: Usage {
        current?.models[model] ?? Usage()
    }

    private var current: Period? {
        snapshot?.periods.first { $0.name == period }
    }

    func nextPeriod() {
        period = after(period, in: snapshot?.periods.map(\.name) ?? [])
        UserDefaults.standard.set(period, forKey: "period")
    }

    func nextModel() {
        model = after(model, in: current?.models.keys.sorted() ?? [])
        UserDefaults.standard.set(model, forKey: "model")
    }

    private func after(_ name: String, in names: [String]) -> String {
        guard let at = names.firstIndex(of: name) else {
            return names.first ?? name
        }
        return names[(at + 1) % names.count]
    }

    var warnings: [String] {
        running ? snapshot?.warnings ?? [] : ["token-recount has stopped."]
    }
}

/// "claude-sonnet-5-6" becomes "Sonnet 5.6".
func title(_ model: String) -> String {
    var parts = model.split(separator: "-").map(String.init)
    if parts.first == "claude" { parts.removeFirst() }
    parts.removeAll { $0.count == 8 && Int($0) != nil }  // a date
    guard let name = parts.first else { return "All models" }
    return name.capitalized + " "
        + parts.dropFirst().joined(separator: ".")
}

func short(_ n: Int) -> String {
    switch n {
    case 999_950_000...: String(format: "%.1fB", Double(n) / 1e9)
    case 999_950...: String(format: "%.1fM", Double(n) / 1e6)
    case 1000...: String(format: "%.1fk", Double(n) / 1e3)
    default: String(n)
    }
}

func rate(_ value: Double?) -> String {
    value.map { String(format: "%.1f", $0) } ?? "?"
}

struct Bar: View {
    let name: String
    let value: Int
    let most: Int
    var lighter = 0  // the part of the value to draw in a lighter shade
    let color: Color

    var body: some View {
        HStack {
            Text(name).frame(width: 46, alignment: .leading)
            GeometryReader { space in
                let scale = space.size.width / Double(max(most, 1))
                ZStack(alignment: .leading) {
                    Capsule().fill(.quaternary)
                    HStack(spacing: 0) {
                        color.frame(width: Double(value - lighter) * scale)
                        color.opacity(0.45)
                            .frame(width: Double(lighter) * scale)
                    }
                    .clipShape(Capsule())
                }
            }
            .frame(height: 8)
            Text(short(value)).monospacedDigit()
                .frame(width: 52, alignment: .trailing)
        }
        .contentShape(Rectangle())
    }
}

struct Popup: View {
    @ObservedObject var numbers: Numbers

    var body: some View {
        let usage = numbers.usage
        let warnings = numbers.warnings
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text(face).monospaced()
                    .foregroundStyle(warnings.isEmpty ? .primary : Color.orange)
                    .help(warnings.isEmpty
                        ? "No warnings" : warnings.joined(separator: "\n"))
                Text("Claude · \(title(numbers.model))").bold()
                    .onTapGesture { numbers.nextModel() }
                    .help("Click for another model")
                Spacer()
                Text(source).foregroundStyle(.secondary)
                    .help("The proxy saw \(usage.verified) of "
                        + "\(usage.calls) calls, so their numbers come from "
                        + "Anthropic's server. The others come only from "
                        + "Claude's own log.\(since)")
                Button { numbers.reset() } label: {
                    Image(systemName: "arrow.counterclockwise")
                }
                .buttonStyle(.plain)
                .foregroundStyle(.secondary)
                .help("Reset: set all numbers to zero, and count only from "
                    + "now on")
            }
            Bar(name: "Input", value: usage.new, most: usage.most_new,
                color: .blue)
                .help("\(usage.new.formatted()) tokens of new text sent to "
                    + "Claude.\n\(likely(0))\(full)")
            Bar(name: "Cached", value: usage.cached, most: usage.most_cached,
                color: .gray)
                .help("\(usage.cached.formatted()) tokens of earlier text "
                    + "that Claude read again. Each call reads the whole "
                    + "conversation, so this grows fast.\n\(full)")
            Bar(name: "Output", value: usage.response,
                most: usage.most_response, lighter: usage.thinking,
                color: .green)
                .help("\(usage.response.formatted()) tokens in Claude's "
                    + "replies, of which \(usage.thinking.formatted()) are "
                    + "thinking (lighter).\n\(likely(1))\(full)")
            if usage.received_rate != nil {
                HStack {
                    Text("Characters per token")
                    Spacer()
                    Text("\(rate(usage.sent_rate)) in · "
                        + "\(rate(usage.received_rate)) out")
                        .monospacedDigit()
                }
                .foregroundStyle(.secondary)
                .contentShape(Rectangle())
                .help("How much text one of Anthropic's tokens stands for, "
                    + "in new text sent to Claude (also files and tool "
                    + "results) and in its replies. The lower, the more "
                    + "tokens the same text costs.")
            }
            HStack {
                if let last = numbers.snapshot?.last {
                    Text("Last call  +\(short(last.new)) / "
                        + "+\(short(last.response))")
                        .monospacedDigit()
                        .help("New input and output tokens of the last call")
                }
                Spacer()
                Text(numbers.period).bold()
                    .onTapGesture { numbers.nextPeriod() }
                    .help("Click for another period")
            }
            .foregroundStyle(.secondary)
        }
        .font(.system(size: 12))
        .padding(12)
        .frame(width: 310)
        .allowsHitTesting(numbers.open)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 12))
        .contentShape(Rectangle())
        .onTapGesture {
            numbers.open = true
            fade()
        }
        .gesture(WindowDragGesture())
        .allowsWindowActivationEvents(true)
        .contextMenu {
            Button("Hide") { panel.toggle() }
            Button("Close") { NSApp.terminate(nil) }
        }
    }

    private var since: String {
        guard let ms = numbers.snapshot?.since else { return "" }
        let day = Date(timeIntervalSince1970: Double(ms) / 1000)
        return "\nCounted since "
            + day.formatted(date: .abbreviated, time: .shortened)
            + ", while token-recount was on."
    }

    private var source: String {
        let usage = numbers.usage
        if usage.calls == 0 { return "no calls yet" }
        if usage.verified == 0 { return "log only" }
        return "\(100 * usage.verified / usage.calls)% verified"
    }

    /// Only for today and all models together.
    private func likely(_ bar: Int) -> String {
        guard numbers.period == "Today", numbers.model == "",
            let likely = numbers.snapshot?.likely
        else { return "" }
        return "Likely \(short(likely.least[bar])) to "
            + "\(short(likely.most[bar])) by midnight. "
    }

    private var full: String {
        let period = switch numbers.period {
        case "Session": "session in 30 days"
        case "Week": "week in 90 days"
        case "Month": "month in a year"
        default: "day in 30 days"
        }
        return "A full bar is the busiest \(period)."
    }

    private var face: String {
        if !numbers.warnings.isEmpty { return "(•︵•)" }
        return numbers.working ? "(•‿•)" : "(–‿–)"
    }
}

/// Reacts to the first click, although the window is never the active one.
final class ClickableView: NSHostingView<Popup> {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
}

extension NSPanel {
    @objc func toggle() {
        if isVisible { orderOut(nil) } else { orderFrontRegardless() }
    }
}

/// The popup is see-through, so that it does not hide your work. A click
/// makes it solid until the mouse leaves. A warning makes it easier to see.
func fade() {
    // Only if something changes, because each time draws the popup again.
    if numbers.open, !panel.frame.contains(NSEvent.mouseLocation) {
        numbers.open = false
    }
    let alpha = numbers.open ? 1 : numbers.warnings.isEmpty ? 0.25 : 0.7
    if abs(panel.alphaValue - alpha) > 0.01 {
        panel.animator().alphaValue = alpha
    }
}

// Explain things almost at once. The usual wait is more than a second.
UserDefaults.standard.register(defaults: ["NSInitialToolTipDelay": 100])

let app = NSApplication.shared
let numbers = Numbers()
let view = ClickableView(rootView: Popup(numbers: numbers))
let panel = NSPanel(
    contentRect: NSRect(origin: .zero, size: view.fittingSize),
    styleMask: [.borderless, .nonactivatingPanel],
    backing: .buffered, defer: false)
panel.contentView = view
panel.level = .floating
panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
panel.hidesOnDeactivate = false
panel.allowsToolTipsWhenApplicationIsInactive = true
panel.backgroundColor = .clear
panel.isOpaque = false
panel.hasShadow = true
panel.center()
panel.setFrameAutosaveName("popup")  // remembers where you put it
// An update can make the popup wider. Keep it on the screen.
if let edge = panel.screen?.visibleFrame.maxX {
    let x = min(panel.frame.minX, edge - view.fittingSize.width)
    panel.setFrameOrigin(NSPoint(x: x, y: panel.frame.minY))
}
fade()
panel.orderFrontRegardless()
Timer.scheduledTimer(withTimeInterval: 0.5, repeats: true) { _ in fade() }

// The menu bar icon hides the popup and brings it back.
let icon = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
icon.button?.image = NSImage(
    systemSymbolName: "gauge.with.needle",
    accessibilityDescription: "Show or hide token-recount")
icon.button?.target = panel
icon.button?.action = #selector(NSPanel.toggle)

numbers.start()
app.run()
