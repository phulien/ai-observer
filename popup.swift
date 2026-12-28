// A small floating window that shows how many tokens Claude Code and Codex use.
// It only draws the numbers that `token-recount watch` prints.

import AppKit
import Charts
import SwiftUI

struct Usage: Decodable {
    var calls = 0, verified = 0
    var new = 0, cached = 0, response = 0, thinking = 0
    var most_new = 0, most_cached = 0, most_response = 0
    var sent_rate, received_rate: Double?
}

struct Day: Decodable {
    let ts_ms, new, cached, response, thinking: Int
    let sent_rate, received_rate: Double?

    var start: Date { calendar.startOfDay(for: date(ts_ms)) }
}

struct Change: Decodable {
    let ts_ms: Int
    let model: String?
}

struct Period: Decodable {
    let name: String
    // Those in use, "claude" and "codex" for all models of one agent, and ""
    // for all of them.
    let models: [String: Usage]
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
    let days: [String: [Day]]  // the last 30, for the charts
    let changes: [Change]
    let warnings: [String]
}

/// The part of the popup whose chart is open.
enum Part { case new, cached, response, rate }

final class Numbers: ObservableObject {
    @Published var snapshot: Snapshot?
    @Published var running = true
    @Published var working = false
    @Published var open = false  // solid, and its parts react to the mouse
    @Published var part: Part?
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
        var names = current?.models.keys.sorted() ?? []
        // With only one agent, its sum is the same as that of all models.
        if !agents.allSatisfy(names.contains) {
            names.removeAll(where: agents.contains)
        }
        model = after(model, in: names)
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

let agents = ["claude", "codex"]

func agent(_ model: String) -> String {
    model.hasPrefix("claude") ? "claude" : "codex"
}

/// "claude-sonnet-5-6" becomes "Claude · Sonnet 5.6", and "gpt-6-luna" becomes
/// "GPT-6-Luna", as each company writes it.
func title(_ model: String) -> String {
    if model == "" { return "All models" }
    if agents.contains(model) { return model.capitalized }
    var parts = model.split(separator: "-").map(String.init)
    if agent(model) == "codex" {
        let name = parts.map { $0 == "gpt" ? "GPT" : $0.capitalized }
        return name.joined(separator: "-")
    }
    parts.removeFirst()
    parts.removeAll { $0.count == 8 && Int($0) != nil }  // a date
    return "Claude · " + (parts.first ?? "").capitalized + " "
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

func rate(_ value: Double?, digits: Int = 1) -> String {
    value.map { String(format: "%.\(digits)f", $0) } ?? "?"
}

/// Weeks start on Monday, as in the reports.
let calendar = Calendar(identifier: .iso8601)

func date(_ ts_ms: Int) -> Date {
    Date(timeIntervalSince1970: Double(ts_ms) / 1000)
}

/// What every chart shows, whatever the period of the bars is.
func last30Days() -> ClosedRange<Date> {
    let today = calendar.dateInterval(of: .day, for: Date())!
    return calendar.date(byAdding: .day, value: -29, to: today.start)!
        ... today.end
}

/// The tokens of one part of the popup by day.
struct TokenChart: View {
    let days: [Day]
    let value: KeyPath<Day, Int>
    var lighter: KeyPath<Day, Int>?
    let color: Color

    var body: some View {
        let most = days.map { $0[keyPath: value] }.max() ?? 0
        VStack(alignment: .leading, spacing: 6) {
            Text("Tokens by day").foregroundStyle(.secondary)
            Chart(days, id: \.ts_ms) { day in
                let light = lighter.map { day[keyPath: $0] } ?? 0
                BarMark(x: .value("Day", day.start, unit: .day),
                        y: .value("Tokens", day[keyPath: value] - light))
                    .foregroundStyle(color)
                BarMark(x: .value("Day", day.start, unit: .day),
                        y: .value("Thinking", light))
                    .foregroundStyle(color.opacity(0.45))
            }
            .chartXScale(domain: last30Days())
            .chartYScale(domain: 0...max(most, 4))  // whole numbers only
            .chartYAxis {
                AxisMarks(values: .automatic(desiredCount: 3)) { mark in
                    AxisGridLine()
                    AxisValueLabel(short(mark.as(Int.self) ?? 0))
                }
            }
            .explained(Dictionary(days.map {
                ($0.start, "\($0[keyPath: value].formatted()) tokens")
            }, uniquingKeysWith: { $1 }))
            .frame(height: 90)
        }
    }
}

/// Characters per token by day. An orange line marks a day when the same text
/// started to cost more or fewer tokens.
struct RateChart: View {
    let days: [Day]
    let changes: [Change]

    var body: some View {
        let range = last30Days()
        let days = days.filter { $0.received_rate != nil }
        let changed = Set(changes.map {
            calendar.startOfDay(for: date($0.ts_ms))
        }).filter { range.contains($0) }
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text("Chars/token by day")
                Spacer()
                Text("● in").foregroundStyle(.blue)
                Text("● out").foregroundStyle(.green)
            }
            .foregroundStyle(.secondary)
            Chart {
                ForEach(changed.sorted(), id: \.self) { day in
                    RuleMark(x: .value("Day", day, unit: .day))
                        .foregroundStyle(.orange)
                }
                ForEach(days, id: \.ts_ms) { day in
                    if let sent = day.sent_rate {
                        line(day.start, sent, "in")
                    }
                    if let received = day.received_rate {
                        line(day.start, received, "out")
                    }
                }
            }
            .chartForegroundStyleScale(["in": .blue, "out": .green])
            .chartLegend(.hidden)
            .chartXScale(domain: range)
            .chartYScale(domain: .automatic(includesZero: false))
            .chartYAxis {
                AxisMarks(values: .automatic(desiredCount: 3)) { mark in
                    AxisGridLine()
                    AxisValueLabel(rate(mark.as(Double.self), digits: 2))
                }
            }
            .explained(texts(days, changed))
            .frame(height: 90)
        }
    }

    @ChartContentBuilder
    private func line(
        _ day: Date, _ value: Double, _ name: String
    ) -> some ChartContent {
        LineMark(x: .value("Day", day, unit: .day),
                 y: .value("Characters", value))
            .foregroundStyle(by: .value("Text", name))
        PointMark(x: .value("Day", day, unit: .day),
                  y: .value("Characters", value))
            .foregroundStyle(by: .value("Text", name))
            .symbolSize(12)
    }

    private func texts(_ days: [Day], _ changed: Set<Date>) -> [Date: String] {
        var texts: [Date: String] = [:]
        for day in days {
            texts[day.start] = "\(rate(day.sent_rate, digits: 2)) in · "
                + "\(rate(day.received_rate, digits: 2)) out"
        }
        for day in changed {
            texts[day] = [texts[day], "The same text costs more or fewer "
                + "tokens than before."].compactMap { $0 }
                .joined(separator: "\n")
        }
        return texts
    }
}

extension View {
    /// Shows a text for each day of a chart, under the mouse.
    func explained(_ texts: [Date: String]) -> some View {
        chartOverlay { chart in
            GeometryReader { space in
                let plot = chart.plotFrame.map { space[$0] } ?? .zero
                ForEach(texts.keys.sorted(), id: \.self) { start in
                    let end = calendar.dateInterval(of: .day, for: start)!.end
                    let left = chart.position(forX: start) ?? 0
                    let right = chart.position(forX: end) ?? left
                    let day = start.formatted(
                        date: .abbreviated, time: .omitted)
                    Color.clear.contentShape(Rectangle())
                        .frame(width: max(right - left, 0),
                               height: plot.height)
                        .help("\(day): \(texts[start]!)")
                        .offset(x: plot.minX + left, y: plot.minY)
                }
            }
        }
    }

    /// Opens the chart of this part of the popup, or closes it.
    func opens(_ part: Part, _ numbers: Numbers) -> some View {
        contentShape(Rectangle())
            .background {
                RoundedRectangle(cornerRadius: 5)
                    .fill(.quaternary.opacity(numbers.part == part ? 1 : 0))
                    .padding(.horizontal, -5).padding(.vertical, -2)
            }
            .onTapGesture {
                numbers.part = numbers.part == part ? nil : part
            }
    }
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
                Text(title(numbers.model)).bold().lineLimit(1)
                    .onTapGesture { numbers.nextModel() }
                    .help("Click for another model")
                Spacer()
                Text(source).foregroundStyle(.secondary)
                    .help("The proxy saw \(usage.verified) of "
                        + "\(usage.calls) calls, so their numbers come from "
                        + "the server. The others come only from the log of "
                        + "Claude Code or Codex.\(since)")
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
                .opens(.new, numbers)
                .help("\(usage.new.formatted()) tokens of new text that was "
                    + "sent.\n\(likely(0))\(full)")
            Bar(name: "Cached", value: usage.cached, most: usage.most_cached,
                color: .gray)
                .opens(.cached, numbers)
                .help("\(usage.cached.formatted()) tokens of earlier text "
                    + "that was read again. Each call reads the whole "
                    + "conversation, so this grows fast.\n\(full)")
            Bar(name: "Output", value: usage.response,
                most: usage.most_response, lighter: usage.thinking,
                color: .green)
                .opens(.response, numbers)
                .help("\(usage.response.formatted()) tokens in the "
                    + "replies, of which \(usage.thinking.formatted()) are "
                    + "thinking (lighter).\n\(likely(1))\(full)")
            if usage.received_rate != nil {
                HStack {
                    Text("Chars/token")
                    Spacer()
                    Text("\(rate(usage.sent_rate)) in · "
                        + "\(rate(usage.received_rate)) out")
                        .monospacedDigit()
                }
                .foregroundStyle(.secondary)
                .opens(.rate, numbers)
                .help("Characters per token: how much text one of the server's "
                    + "tokens stands for, in new text that was sent (also "
                    + "files and tool results) and in the replies. The "
                    + "lower, the more tokens the same text costs.\n"
                    + "Click for a chart.")
            }
            chart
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

    @ViewBuilder private var chart: some View {
        let days = numbers.snapshot?.days[numbers.model] ?? []
        switch numbers.part {
        case .new:
            TokenChart(days: days, value: \.new, color: .blue)
        case .cached:
            TokenChart(days: days, value: \.cached, color: .gray)
        case .response:
            TokenChart(days: days, value: \.response, lighter: \.thinking,
                       color: .green)
        case .rate where numbers.usage.received_rate != nil:
            RateChart(
                days: days,
                changes: numbers.snapshot?.changes.filter {
                    numbers.model == "" || $0.model == numbers.model
                        || $0.model.map(agent) == numbers.model
                } ?? [])
        default: EmptyView()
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
        return "A full bar is the busiest \(period). Click for a chart."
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

/// Where the popup's top edge is after it moved up to make room for a chart,
/// and how far it moved.
var lifted = (top: 0.0, by: 0.0)

/// The popup grows downward when a chart opens. If it would leave the screen,
/// it moves up, and back when the chart closes, unless you moved it since.
func keepOnScreen() {
    guard let screen = panel.screen?.visibleFrame else { return }
    let moved = abs(panel.frame.maxY - lifted.top) > 1
    let bottom = panel.frame.minY - (moved ? 0 : lifted.by)
    let by = max(screen.minY - bottom, 0)
    panel.setFrameOrigin(NSPoint(x: panel.frame.minX, y: bottom + by))
    lifted = (panel.frame.maxY, by)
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
NotificationCenter.default.addObserver(
    forName: NSWindow.didResizeNotification, object: panel, queue: nil
) { _ in keepOnScreen() }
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
