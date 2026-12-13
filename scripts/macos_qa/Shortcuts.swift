import AppKit

guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }
let args = CommandLine.arguments
let control = URL(fileURLWithPath: args[2], isDirectory: true)
let app = NSApplication.shared
app.setActivationPolicy(.regular)

func log(_ object: [String: Any]) {
    print(String(decoding: try! JSONSerialization.data(withJSONObject: object), as: UTF8.self))
    fflush(stdout)
}

final class Editor: NSTextView {
    var label = ""
    var effects = 0

    override func selectAll(_ sender: Any?) {
        super.selectAll(sender)
        record("menu")
    }

    override func setAccessibilitySelectedTextRange(_ range: NSRange) {
        if FileManager.default.fileExists(atPath: control.appendingPathComponent("delay").path) {
            Thread.sleep(forTimeInterval: 1.6)
        }
        super.setAccessibilitySelectedTextRange(range)
        record("select")
    }

    override func doCommand(by selector: Selector) {
        super.doCommand(by: selector)
        record(NSStringFromSelector(selector))
    }

    func record(_ action: String) {
        let time = Date().timeIntervalSince1970
        effects += 1
        let range = selectedRange()
        window!.title = "\(label) \(effects) \(range.location):\(range.length)"
        // A fast AX write can fit between two ticks of the cover's timer.
        let point = CGEvent(source: nil)!.location
        let rows = CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID) as! [[String: Any]]
        log(["time": time, "action": action, "editor": label, "count": effects, "window": window!.windowNumber,
             "front": NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0,
             "pointer": [point.x, point.y], "order": rows.compactMap { $0["kCGWindowNumber"] as? Int }])
    }
}

let bar = NSMenu()
let edit = NSMenu(title: "Edit")
edit.autoenablesItems = false
bar.addItem(withTitle: "Shortcuts", action: nil, keyEquivalent: "").submenu = NSMenu()
bar.addItem(withTitle: "Edit", action: nil, keyEquivalent: "").submenu = edit
let select = edit.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
app.mainMenu = bar
var windows: [NSWindow] = []
var editors: [Editor] = []
for (name, x) in [("Peer", 215), ("Editor", 115)] {
    let win = NSWindow(contentRect: NSRect(x: x, y: 170, width: 420, height: 245),
                       styleMask: [.titled, .closable], backing: .buffered, defer: false)
    win.title = name + " 0"
    win.tabbingMode = .disallowed
    for i in 0...1 {
        let view = Editor(frame: NSRect(x: 20, y: 130 - i * 100, width: 375, height: 85))
        view.label = i == 0 ? name : name + "Other"
        view.string = "sky🌙text"
        view.setSelectedRange(NSRange(location: 5, length: 0))
        win.contentView!.addSubview(view)
        editors.append(view)
    }
    win.makeKeyAndOrderFront(nil)
    win.makeFirstResponder(editors[editors.count - 2])
    windows.append(win)
}
app.activate()
var redirect = false
_ = NotificationCenter.default.addObserver(forName: NSApplication.didBecomeActiveNotification,
                                            object: app, queue: nil) { _ in
    if redirect {
        precondition(windows[1].makeFirstResponder(editors[3]))
        log(["redirected": true])
    }
}
let timer = Timer.scheduledTimer(withTimeInterval: 0.04, repeats: true) { _ in
    let request = control.appendingPathComponent("Shortcuts")
    guard let command = try? String(contentsOf: request, encoding: .utf8) else { return }
    switch command {
    case "read-timeout":
        try! FileManager.default.removeItem(at: request)
        Thread.sleep(forTimeInterval: 2)
        return
    case "disable": select.isEnabled = false
    case "duplicate": edit.addItem(withTitle: "Other", action: select.action, keyEquivalent: "a")
    case "custom":
        let item = edit.addItem(withTitle: "Custom", action: select.action, keyEquivalent: "a")
        item.keyEquivalentModifierMask = .control
    case "focus": windows[1].makeFirstResponder(editors[3])
    case "redirect":
        editors[2].setSelectedRange(NSRange(location: 2, length: 1))
        redirect = true
    case "large":
        for i in 0..<520 { edit.addItem(withTitle: "Extra \(i)", action: nil, keyEquivalent: "") }
    case "selected": editors[2].setSelectedRange(NSRange(location: 0, length: 9))
    case "rename": select.title = "Other"
    case "sheet": windows[1].beginSheet(NSWindow(contentRect: NSRect(x: 0, y: 0, width: 240, height: 110), styleMask: .titled, backing: .buffered, defer: false))
    case "normal", "reset":
        select.title = "Select All"
        select.isEnabled = true
        for item in edit.items where item !== select && item.keyEquivalent == "a" { edit.removeItem(item) }
        windows[1].makeFirstResponder(editors[2])
        editors[2].setSelectedRange(NSRange(location: 5, length: 0))
    default: fatalError("Unknown fixture command")
    }
    try! FileManager.default.removeItem(at: request)
}
app.run()
