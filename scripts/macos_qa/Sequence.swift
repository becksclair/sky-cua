// Two guest-only AppKit applications share a recorder and fault controls.
// Their action callbacks know nothing about the order the evaluator expects.
import AppKit

guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }
let directory = URL(fileURLWithPath: CommandLine.arguments[2], isDirectory: true)
let app = NSApplication.shared
app.setActivationPolicy(.regular)
#if KEYPAD
let initial = "Keypad"
let items = ["1", "2", "3", "4"]
#else
let initial = "Reading List"
let items = ["Dune", "Middlemarch", "Persuasion", "Beloved"]
#endif
var hits = [[String: Any]]()
var fault = ""
var buttons = [Choice]()
var documents = [Document]()
var sheet: NSWindow?
let marker = directory.appendingPathComponent(CommandLine.arguments[1])
let gate = directory.appendingPathComponent("gate")
let ledger = directory.appendingPathComponent("ledger")

@MainActor func save() {
    let order = (documents.last!.accessibilityChildren() ?? []).compactMap { ($0 as? Choice)?.title }
    let data: [String: Any] = ["hits": hits, "order": order, "title": documents.last!.title,
        "clock": clock_gettime_nsec_np(CLOCK_MONOTONIC),
        "thermal": ProcessInfo.processInfo.thermalState.rawValue]
    try! JSONSerialization.data(withJSONObject: data).write(to: ledger, options: .atomic)
}

final class Document: NSWindow {
    var choices = [Choice]()
    override func accessibilityChildren() -> [Any]? { choices }
}

final class Choice: NSButton {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func accessibilityTitle() -> String? {
        // A live control read between presses, never the window-title readback.
        if hits.count == 2 && fault == "pause" && window === documents.last {
            fault = ""
            try! Data().write(to: gate)
            Thread.sleep(forTimeInterval: 0.18)
        }
        if hits.count == 2 && fault == "replace" && window === documents.last {
            fault = ""
            window!.title = "Elsewhere"
        }
        return super.accessibilityTitle()
    }
    @objc func selectItem() {
        let start = clock_gettime_nsec_np(CLOCK_MONOTONIC)
        if fault == "late" {
            fault = ""
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { self.apply(start) }
        } else {
            apply(start)
        }
    }
    func apply(_ start: UInt64) {
        let document = window as! Document
        #if KEYPAD
        document.title += title
        document.choices.append(document.choices.removeFirst())
        #else
        document.title = initial + " - " + title
        for row in document.choices {
            row.layer?.backgroundColor = (row === self ? NSColor.selectedControlColor : .clear).cgColor
        }
        #endif
        hits.append(["callback": start, "ns": clock_gettime_nsec_np(CLOCK_MONOTONIC),
                     "window": document.windowNumber, "key": title, "title": document.title])
        if hits.count == 2 {
            switch fault {
            case "removed": document.choices.removeLast().removeFromSuperview()
            case "duplicate": buttons[3].title = items[1]
            case "branch": buttons[3].title = "Continue?"
            case "sheet":
                sheet = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 260, height: 100),
                                 styleMask: [.titled], backing: .buffered, defer: false)
                document.beginSheet(sheet!)
            default: break
            }
        }
        save()
    }
}

for name in ["Sibling", initial] {
    let document = Document(contentRect: NSRect(x: 180, y: 210, width: 480, height: 300),
                            styleMask: [.titled, .closable], backing: .buffered, defer: false)
    document.title = name
    document.tabbingMode = .disallowed
    for (i, label) in items.enumerated() {
        let button = Choice(title: label, target: nil, action: #selector(Choice.selectItem))
        button.target = button
        button.setAccessibilityIdentifier("choice-\(i)")
        #if KEYPAD
        button.frame = NSRect(x: 40 + (i % 2) * 210, y: 160 - (i / 2) * 120, width: 180, height: 90)
        button.bezelStyle = .regularSquare
        #else
        button.frame = NSRect(x: 30, y: 215 - i * 62, width: 420, height: 56)
        button.wantsLayer = true
        button.isBordered = false
        button.alignment = .left
        #endif
        document.choices.append(button)
        document.contentView!.addSubview(button)
    }
    documents.append(document)
    document.makeKeyAndOrderFront(nil)
}
buttons = documents.last!.choices

final class Commands: NSObject {
    @MainActor @objc func tick() {
        guard let command = try? String(contentsOf: marker, encoding: .utf8) else { return }
        let target = documents.last!
        if let old = sheet {
            target.endSheet(old)
            sheet = nil
        }
        fault = command
        hits.removeAll()
        target.title = initial
        target.choices = buttons
        for (i, button) in buttons.enumerated() {
            if button.superview == nil { target.contentView!.addSubview(button) }
            button.title = items[i]
            button.layer?.backgroundColor = NSColor.clear.cgColor
        }
        target.makeKeyAndOrderFront(nil)
        if command == "covered" { documents[0].makeKeyAndOrderFront(nil) }
        app.activate()
        target.displayIfNeeded()
        save()
        try! FileManager.default.removeItem(at: marker)
    }
}
Timer.scheduledTimer(timeInterval: 0.01, target: Commands(), selector: #selector(Commands.tick),
                     userInfo: nil, repeats: true)
app.run()
