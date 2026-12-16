// Two guest-only AppKit applications share a recorder and fault controls.
// Their action callbacks know nothing about the order the evaluator expects.
import AppKit

guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }
let directory = URL(fileURLWithPath: CommandLine.arguments[2], isDirectory: true)
let app = NSApplication.shared
app.setActivationPolicy(.regular)
#if KEYPAD
let initial = "Keypad"
let nextTarget = "4"
let items = ["1", "2", "3", "4"]
#else
let initial = "Reading List"
let nextTarget = "Persuasion"
let items = ["Dune", "Middlemarch", "Persuasion", "Beloved"]
#endif
var hits = [[String: Any]]()
let caption = NSTextField(labelWithString: initial)
var fault = ""
var buttons = [Choice]()
var documents = [Document]()
var sheet: NSWindow?
let marker = directory.appendingPathComponent(CommandLine.arguments[1])
let gate = directory.appendingPathComponent("gate")
let resume = directory.appendingPathComponent("resume")
let ledger = directory.appendingPathComponent("ledger")

// Inspect only this fixture's own AppKit objects. A same-named label need
// not be the title. Record object identity without exporting pointers.
@MainActor func titleInfo(_ window: Document) -> [String: Any] {
    let title = window.accessibilityTitleUIElement() as? NSObject
    let children = window.accessibilityChildren() ?? []
    func describe(_ item: Any) -> [String: Any] {
        guard let element = item as? NSAccessibilityProtocol else { return [:] }
        return [
            "role": element.accessibilityRole()?.rawValue ?? "",
            "subrole": element.accessibilitySubrole()?.rawValue ?? "",
            "identifier": element.accessibilityIdentifier() ?? "",
            "title": element.accessibilityTitle() ?? "",
            "value": element.accessibilityValue() as? String ?? "",
            "frame": NSStringFromRect(element.accessibilityFrame()),
            "isTitleUIElement": (item as AnyObject) === title,
            "isEcho": (item as AnyObject) === caption
        ]
    }
    return ["AXTitleUIElement": title.map(describe) ?? [:], "hasLink": title != nil,
            "children": children.map(describe)]
}

@MainActor func save(inspectOrder: Bool = false) {
    let document = documents.last!
    var data: [String: Any] = ["hits": hits, "title": document.title,
        "documentOrder": document.choices.map { $0.title },
        "clock": clock_gettime_nsec_np(CLOCK_MONOTONIC),
        "thermal": ProcessInfo.processInfo.thermalState.rawValue]
    #if KEYPAD
    data["order"] = (document.accessibilityChildren() ?? []).compactMap { ($0 as? Choice)?.title }
    #else
    // AppKit proxy getters inside an action can change the AX reply. Read
    // them only on a separate command after the final observation.
    if inspectOrder {
        data["order"] = (document.accessibilityChildren() ?? []).compactMap { child -> String? in
            guard let item = child as? NSAccessibilityProtocol,
                  item.accessibilityRole() == .button,
                  item.accessibilitySubrole() == nil else { return nil }
            return item.accessibilityTitle()
        }
    }
    #endif
    if hits.isEmpty { data["initialLabels"] = titleInfo(document) }
    try! JSONSerialization.data(withJSONObject: data).write(to: ledger, options: .atomic)
}

final class Document: NSWindow {
    var choices = [Choice]()
    override func accessibilityTitle() -> String? {
        if fault == "move" && hits.count == 2 && self === documents.last {
            fault = ""
            let button = buttons[items.firstIndex(of: nextTarget)!]
            let previous = button.frame.origin
            button.setFrameOrigin(NSPoint(x: previous.x + 64, y: previous.y))
            try! Data().write(to: gate)
        }
        // This getter answers the second press's readback. Holding it lets
        // the harness unplug a display before the third press is checked.
        if fault == "unplug" && hits.count == 2 && self === documents.last {
            fault = ""
            try! Data().write(to: gate)
            for _ in 0..<80 where !FileManager.default.fileExists(atPath: resume.path) {
                Thread.sleep(forTimeInterval: 0.01)
            }
        }
        return super.accessibilityTitle()
    }
    #if KEYPAD
    override func accessibilityChildren() -> [Any]? {
        var children: [Any] = choices
        if caption.window === self { children.append(caption) }
        return children
    }
    #endif
}

final class Choice: NSButton {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func accessibilityTitle() -> String? {
        // A live control read between presses, never the window-title readback.
        if hits.count == 2 && fault == "pause" && self === buttons[2] {
            fault = ""
            try! Data().write(to: gate)
            Thread.sleep(forTimeInterval: 0.18)
        }
        if hits.count == 2 && fault == "replace" && self === buttons[2] {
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
        let changed = clock_gettime_nsec_np(CLOCK_MONOTONIC)
        let selected = document.choices.filter {
            $0.layer?.backgroundColor == NSColor.selectedControlColor.cgColor
        }.map { $0.title }
        hits.append(["callback": start, "ns": changed,
                     "window": document.windowNumber, "key": title, "title": document.title,
                     "selected": selected, "order": document.choices.map { $0.title }])
        if hits.count == 2 {
            switch fault {
            case "removed": document.choices.removeLast().removeFromSuperview()
            case "duplicate": buttons[3].title = items[1]
            case "echo": caption.stringValue = document.title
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
let origins = buttons.map { $0.frame.origin }

final class Commands: NSObject {
    @MainActor @objc func tick() {
        guard let command = try? String(contentsOf: marker, encoding: .utf8) else { return }
        if command == "inspect-order" {
            save(inspectOrder: true)
            try! FileManager.default.removeItem(at: marker)
            return
        }
        let target = documents.last!
        if let old = sheet {
            target.endSheet(old)
            sheet = nil
        }
        // An editable control rules out a sequence. Its other controls still work.
        let editable = command.hasPrefix("editable")
        fault = editable ? String(command.dropFirst("editable-".count)) : command
        hits.removeAll()
        target.title = initial
        caption.removeFromSuperview()
        caption.isEditable = editable
        if command == "echo" || editable {
            caption.stringValue = editable ? "Notes" : initial
            caption.frame = NSRect(x: 8, y: 275, width: 250, height: 20)
            target.contentView!.addSubview(caption)
        }
        target.choices = buttons
        for (i, button) in buttons.enumerated() {
            if button.superview == nil { target.contentView!.addSubview(button) }
            button.setFrameOrigin(origins[i])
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
