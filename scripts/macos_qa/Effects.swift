// Synthetic Sky Box app. Only the AppKit target writes the effect ledger.
import AppKit

guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }
let directory = URL(fileURLWithPath: CommandLine.arguments[2], isDirectory: true)
let app = NSApplication.shared
app.setActivationPolicy(.regular)
let words = ["Cedar", "Maple", "Birch", "Willow"]
let home = NSRect(x: 180, y: 240, width: 640, height: 240)
let cue = CheckedLabel(labelWithString: "")
var hits = [[String: Any]]()
var buttons = [Key]()
var windows = [NSWindow]()
var navigate = false
var mode = ""
var callbacks = [UInt64]()
var diverted = false

final class CheckedLabel: NSTextField {
    override func isAccessibilityProtectedContent() -> Bool { mode == "protected" && diverted }

    override func accessibilityValue() -> String? {
        let value = super.accessibilityValue()
        if mode == "getter-move" && !diverted {
            diverted = true
            buttons[0].setFrameOrigin(NSPoint(x: 16, y: 112))
            save()
        }
        if mode == "protected" && !hits.isEmpty && !diverted {
            diverted = true
            save()
        }
        return value
    }
}

final class CheckedWindow: NSWindow {
    override func accessibilityTitle() -> String? {
        let result = super.accessibilityTitle()
        if self === windows.last && !diverted
            && (mode == "getter-before" || (mode == "getter-after" && !hits.isEmpty)) {
            diverted = true
            windows[0].makeKeyAndOrderFront(nil)
            save()
        }
        return result
    }
}

@Sendable func now() -> UInt64 { clock_gettime_nsec_np(CLOCK_MONOTONIC) }

@MainActor func save() {
    let screen = windows.last!.screen!
    let state: [String: Any] = [
        "hits": hits, "callbacks": callbacks, "diverted": diverted, "clock": now(), "thermal": ProcessInfo.processInfo.thermalState.rawValue,
        "display": [screen.frame.width, screen.frame.height, screen.backingScaleFactor],
        "refresh": screen.maximumFramesPerSecond
    ]
    try! JSONSerialization.data(withJSONObject: state).write(
        to: directory.appendingPathComponent("ledger"), options: .atomic)
}

final class Key: NSButton {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func accessibilityPerformPress() -> Bool {
        guard mode == "fast" else { return super.accessibilityPerformPress() }
        pressKey()
        return true
    }

    @objc func pressKey() {
        let callback = now()
        if !mode.isEmpty {
            callbacks.append(callback)
            save()
            if mode == "absent" || mode == "value-absent" { return }
            if mode == "reordered" || mode == "duplicate" {
                NSAccessibility.post(element: window!, notification: .titleChanged)
                NSAccessibility.post(element: window!, notification: .titleChanged)
            }
            if mode == "unrelated" || mode == "ambiguous" {
                windows[0].title = mode == "ambiguous" ? "Keypad 1" : "Sibling 1"
                NSAccessibility.post(element: windows[0], notification: .titleChanged)
            }
            if mode == "redirect" { windows[0].makeKeyAndOrderFront(nil) }
            let delay: Double = ["late": 2.2, "cancel": 0.8, "delayed": 0.25, "value-delayed": 0.25,
                         "reordered": 0.25, "unrelated": 0.25, "ambiguous": 0.25][mode] ?? 0.0
            if delay > 0 {
                DispatchQueue.main.asyncAfter(deadline: .now() + delay) { self.publish(callback) }
                return
            }
        }
        publish(callback)
    }

    private func publish(_ callback: UInt64) {
        let owner = window === windows.last
        window!.title = "\(owner ? "Keypad" : "Sibling") \(hits.count + 1)"
        if mode.hasPrefix("value") || mode == "protected" || mode == "getter-move" { cue.stringValue = "Complete" }
        var row: [String: Any] = ["callback": callback, "ns": now(), "owner": owner, "key": tag]
        if navigate && hits.isEmpty && tag == 0 && owner {
            let selected = Int.random(in: words.indices)
            cue.stringValue = "Select " + words[selected]
            cue.setAccessibilityLabel(cue.stringValue)
            buttons[0].title = words[0]
            window!.displayIfNeeded()
            row["cue"] = now()
            row["choice"] = selected
        }
        hits.append(row)
        if mode == "duplicate" {
            NSAccessibility.post(element: window!, notification: .titleChanged)
            NSAccessibility.post(element: window!, notification: .titleChanged)
        }
        save()
    }
}

for name in ["Sibling", "Keypad"] {
    let window = CheckedWindow(contentRect: home, styleMask: [.titled, .closable],
                          backing: .buffered, defer: false)
    window.title = name
    for (index, word) in words.enumerated() {
        let button = Key(title: word, target: nil, action: #selector(Key.pressKey))
        button.target = button
        button.tag = index
        button.frame = NSRect(x: 16 + index * 154, y: 48, width: 144, height: 58)
        window.contentView!.addSubview(button)
        if name == "Keypad" { buttons.append(button) }
    }
    windows.append(window)
    window.makeKeyAndOrderFront(nil)
}
cue.frame = NSRect(x: 40, y: 150, width: 500, height: 40)
windows.last!.contentView!.addSubview(cue)
let marker = directory.appendingPathComponent("Effects")
@MainActor func consume() {
    guard let command = try? String(contentsOf: marker, encoding: .utf8) else { return }
    let target = windows.last!
    if command.hasPrefix("arm-") {
        mode = String(command.dropFirst(4))
    } else if command == "move" {
        target.setFrameOrigin(NSPoint(x: home.minX + 200, y: home.minY))
    } else {
        hits.removeAll()
        callbacks.removeAll()
        diverted = false
        mode = command.hasPrefix("check-") ? String(command.dropFirst(6)) : ""
        windows[0].title = "Sibling"
        navigate = command == "navigate"
        cue.stringValue = (mode.hasPrefix("value") || mode == "protected" || mode == "getter-move") ? "Ready" : ""
        cue.setAccessibilityLabel("")
        buttons[0].setFrameOrigin(NSPoint(x: 16, y: 48))
        buttons[0].title = navigate ? "Reveal" : words[0]
        target.title = "Keypad"
        target.setFrameOrigin(home.origin)
        target.makeKeyAndOrderFront(nil)
        if command == "covered" { windows[0].makeKeyAndOrderFront(nil) }
        app.activate()
    }
    target.displayIfNeeded()
    save()
    try! FileManager.default.removeItem(at: marker)
}
final class Commands: NSObject {
    @MainActor @objc func tick() { consume() }
}
Timer.scheduledTimer(timeInterval: 0.01, target: Commands(), selector: #selector(Commands.tick),
                     userInfo: nil, repeats: true)
app.run()
