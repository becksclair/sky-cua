// Guest-only fixture with a drawn counter and a separate Accessibility
// counter. Standard output records every pair that existed, so an AppShot
// that combines two states is recognizable without asking the service.
//
//   Fence Fence <control folder> [chrome]
//
// The window has no title bar buttons, because a screenshot and a preview
// stream can draw those differently. `chrome` adds them and a system button.
import AppKit

guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }
let root = URL(fileURLWithPath: CommandLine.arguments[2])
let chrome = CommandLine.arguments.contains("chrome")
let command = root.appendingPathComponent("Fence")
let app = NSApplication.shared
app.setActivationPolicy(.regular)

@MainActor func emit(_ fields: [String: Any]) {
    var row = fields
    row["time"] = ProcessInfo.processInfo.systemUptime
    var data = try! JSONSerialization.data(withJSONObject: row, options: [.sortedKeys])
    data.append(0x0A)
    FileHandle.standardOutput.write(data)
}

// Sixteen bits and a checksum, in blocks that survive lossy encoding.
final class Marker: NSView {
    var count = 0
    override var isFlipped: Bool { true }
    override func draw(_ dirty: NSRect) {
        NSColor(srgbRed: 0.10, green: 0.35, blue: 0.75, alpha: 1).setFill()
        bounds.fill()
        let bits = count << 8 | ((count >> 8 ^ count ^ 0xA5) & 0xFF)
        for index in 0..<24 {
            (bits >> (23 - index) & 1 == 1 ? NSColor.white : .black).setFill()
            NSRect(x: 16 + index % 8 * 24, y: 16 + index / 8 * 24, width: 24, height: 24).fill()
        }
    }
}

final class Meter: NSView {
    var count = 0
    override func isAccessibilityElement() -> Bool { true }
    override func accessibilityRole() -> NSAccessibility.Role? { .staticText }
    override func accessibilityIdentifier() -> String { "meter" }
    override func accessibilityValue() -> Any? {
        let value = "Semantic \(count)"
        // The read that got this value is still in progress.
        if let operation = scene.armed {
            scene.armed = nil
            emit(["event": "trap", "operation": operation])
            scene.run(operation)
        }
        return value
    }
}

// A button that draws one flat color in every state.
final class Key: NSView {
    let title: String
    var action: () -> Void = {}
    init(_ title: String) {
        self.title = title
        super.init(frame: .zero)
    }
    required init?(coder: NSCoder) { nil }
    override func draw(_ dirty: NSRect) {
        NSColor(srgbRed: 0.75, green: 0.75, blue: 0.75, alpha: 1).setFill()
        bounds.fill()
    }
    override func mouseDown(with event: NSEvent) { action() }
    override func isAccessibilityElement() -> Bool { true }
    override func accessibilityRole() -> NSAccessibility.Role? { .button }
    override func accessibilityTitle() -> String? { title }
    override func isAccessibilityEnabled() -> Bool { true }
    override func accessibilityPerformPress() -> Bool {
        action()
        return true
    }
}

@MainActor final class Scene: NSObject {
    let window: NSWindow
    let marker = Marker(frame: NSRect(x: 20, y: 150, width: 224, height: 104))
    let meter = Meter(frame: NSRect(x: 20, y: 110, width: 200, height: 24))
    var twin: NSWindow?
    var armed: String?
    var churning = false
    var due = 0.0
    var next = 1
    var generator = SystemRandomNumberGenerator()

    override init() {
        window = Scene.document(NSRect(x: 180, y: 260, width: 420, height: 300))
        super.init()
        window.contentView!.addSubview(marker)
        window.contentView!.addSubview(meter)
        window.contentView!.addSubview(button("Count", 1))
        if !chrome {
            let rename = Key("Rename")
            rename.frame = NSRect(x: 200, y: 40, width: 120, height: 40)
            rename.action = { [unowned self] in
                self.window.title = "Renamed"
                emit(["event": "renamed", "window": self.window.windowNumber])
            }
            window.contentView!.addSubview(rename)
        }
    }

    static func document(_ frame: NSRect) -> NSWindow {
        let window = NSWindow(contentRect: frame, styleMask: chrome ? [.titled, .closable] : .titled,
                              backing: .buffered, defer: false)
        window.title = "Fence"
        if !chrome {
            for kind in [NSWindow.ButtonType.closeButton, .miniaturizeButton, .zoomButton] {
                window.standardWindowButton(kind)?.isHidden = true
            }
        }
        window.isReleasedWhenClosed = false
        return window
    }

    func button(_ title: String, _ tag: Int) -> NSView {
        let control: NSView
        if chrome {
            let system = NSButton(title: title, target: self, action: #selector(pressed(_:)))
            system.tag = tag
            control = system
        } else {
            let key = Key(title)
            control = key
            key.action = { [unowned key] in self.report(tag, key) }
        }
        control.frame = NSRect(x: 20, y: 40, width: 120, height: 40)
        return control
    }

    @objc func pressed(_ sender: NSButton) { report(sender.tag, sender) }

    func report(_ tag: Int, _ view: NSView) {
        emit(["event": "pressed", "tag": tag, "window": view.window!.windowNumber])
    }

    // Both counters change in one turn of the main thread, so no
    // Accessibility request can see half of it.
    func show(pixels: Int? = nil, semantics: Int? = nil, silent: Bool = false) {
        if let pixels { marker.count = pixels }
        if let semantics { meter.count = semantics }
        marker.needsDisplay = true
        window.displayIfNeeded()
        CATransaction.flush()
        if semantics != nil, !silent {
            NSAccessibility.post(element: meter, notification: .valueChanged)
        }
        emit(["event": "state", "pixels": marker.count, "semantics": meter.count,
              "silent": silent])
    }

    func fresh() -> Int {
        next = next % 0xFFFF + 1
        return next
    }

    func later(_ seconds: Double, _ body: @escaping @MainActor () -> Void) {
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds) { MainActor.assumeIsolated(body) }
    }

    // A state that exists only briefly, without any notification.
    func flash(_ seconds: Double) {
        let before = (marker.count, meter.count)
        let value = fresh()
        show(pixels: value, semantics: value, silent: true)
        later(seconds) { self.show(pixels: before.0, semantics: before.1, silent: true) }
    }

    func churn() {
        guard churning, ProcessInfo.processInfo.systemUptime >= due else { return }
        switch Int.random(in: 0..<5, using: &generator) {
        case 0: show(pixels: fresh())
        case 1: show(semantics: fresh())
        case 2: flash(0.03)
        default:
            let value = fresh()
            show(pixels: value, semantics: value)
        }
        let hold = [0.06, 0.15, 0.4, 1.2].randomElement(using: &generator)!
        due = ProcessInfo.processInfo.systemUptime + hold
    }

    func run(_ operation: String) {
        switch operation {
        case "pixels": show(pixels: fresh())
        case "semantics": show(semantics: fresh())
        case "both":
            let value = fresh()
            show(pixels: value, semantics: value)
        case "flash": flash(0.03)
        // During the second read, the wait after it, or the screenshot. In
        // the guest a change shows about 65 ms after its delay.
        case "late":
            later(Double.random(in: 0..<0.07, using: &generator)) {
                self.show(pixels: self.fresh())
            }
        case "sheet":
            later(0) {
                let sheet = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 260, height: 120),
                                     styleMask: [.titled], backing: .buffered, defer: false)
                sheet.contentView!.addSubview(self.button("Sheet", 2))
                self.window.beginSheet(sheet)
            }
        case "replace":
            later(0) {
                if let sheet = self.window.attachedSheet { self.window.endSheet(sheet) }
                self.later(0.05) { self.run("sheet") }
            }
        case "dismiss":
            if let sheet = window.attachedSheet { window.endSheet(sheet) }
        case "move": window.setFrameOrigin(NSPoint(x: window.frame.minX + 24, y: window.frame.minY))
        case "twin":
            let other = Scene.document(window.contentRect(forFrameRect: window.frame))
            other.contentView!.addSubview(button("Count", 3))
            other.order(.below, relativeTo: window.windowNumber)
            twin = other
        case "restore": window.title = "Fence"
        case "untwin":
            twin?.close()
            twin = nil
        default: exit(3)
        }
        emit(["event": operation, "window": window.windowNumber,
              "x": window.frame.minX, "width": window.frame.width])
    }

    @objc func tick() {
        churn()
        guard let text = try? String(contentsOf: command, encoding: .utf8) else { return }
        let words = text.split(separator: " ").map(String.init)
        switch words.first {
        case "arm": armed = words[1]
        case "churn": churning = true
        case "rest":
            churning = false
            later(0.1) { self.run("both") }
        default: run(text)
        }
        try! FileManager.default.removeItem(at: command)
    }
}

let scene = Scene()
scene.window.makeKeyAndOrderFront(nil)
app.activate(ignoringOtherApps: true)
emit(["event": "ready", "window": scene.window.windowNumber,
      "pid": ProcessInfo.processInfo.processIdentifier, "scale": scene.window.backingScaleFactor])
scene.show(pixels: 1, semantics: 1)
let timer = Timer(timeInterval: 0.01, target: scene, selector: #selector(Scene.tick),
                  userInfo: nil, repeats: true)
RunLoop.main.add(timer, forMode: .common)
app.run()
