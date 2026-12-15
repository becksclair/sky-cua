// Synthetic Sky Box app. Only the AppKit target writes the effect ledger.
import AppKit

guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }
let directory = URL(fileURLWithPath: CommandLine.arguments[2], isDirectory: true)
let app = NSApplication.shared
app.setActivationPolicy(.regular)
let words = ["Cedar", "Maple", "Birch", "Willow"]
let home = NSRect(x: 180, y: 240, width: 640, height: 240)
let cue = NSTextField(labelWithString: "")
var hits = [[String: Any]]()
var buttons = [Key]()
var windows = [NSWindow]()
var navigate = false

@Sendable func now() -> UInt64 { clock_gettime_nsec_np(CLOCK_MONOTONIC) }

@MainActor func save() {
    let screen = windows.last!.screen!
    let state: [String: Any] = [
        "hits": hits, "clock": now(), "thermal": ProcessInfo.processInfo.thermalState.rawValue,
        "display": [screen.frame.width, screen.frame.height, screen.backingScaleFactor],
        "refresh": screen.maximumFramesPerSecond
    ]
    try! JSONSerialization.data(withJSONObject: state).write(
        to: directory.appendingPathComponent("ledger"), options: .atomic)
}

final class Key: NSButton {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    @objc func pressKey() {
        let callback = now()
        let owner = window === windows.last
        window!.title = "\(owner ? "Keypad" : "Sibling") \(hits.count + 1)"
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
        save()
    }
}

for name in ["Sibling", "Keypad"] {
    let window = NSWindow(contentRect: home, styleMask: [.titled, .closable],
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
    if command == "move" {
        target.setFrameOrigin(NSPoint(x: home.minX + 200, y: home.minY))
    } else {
        hits.removeAll()
        navigate = command == "navigate"
        cue.stringValue = ""
        cue.setAccessibilityLabel("")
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
