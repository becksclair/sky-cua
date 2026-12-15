// Guest-only fixture. The ledger records recipient callbacks independently
// of the AX tree, its traversal order and the request outcome.
import AppKit

guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }
let app = NSApplication.shared
app.setActivationPolicy(.regular)
let root = URL(fileURLWithPath: CommandLine.arguments[2])
let command = root.appendingPathComponent("command")
let ledger = root.appendingPathComponent("ledger")
let window = NSWindow(contentRect: NSRect(x: 100, y: 120, width: 540, height: 440),
                      styleMask: [.titled, .closable], backing: .buffered, defer: false)
window.title = "Revision keypad"
let content = window.contentView!
let output = NSTextField(labelWithString: "Result 0")
output.frame = NSRect(x: 28, y: 345, width: 250, height: 32)
output.setAccessibilityIdentifier("output")
content.addSubview(output)

@MainActor final class Handler: NSObject {
    var received = [String]()
    var rows = [String]()
    @objc func pressed(_ sender: NSButton) {
        if sender === details {
            rows.append(row.accessibilityLabel()!)
            try! rows.joined(separator: ",").write(to: root.appendingPathComponent("row-ledger"),
                                                  atomically: true, encoding: .utf8)
            return
        }
        received.append(sender.identifier!.rawValue)
        try! received.joined(separator: ",").write(to: ledger, atomically: true, encoding: .utf8)
        output.stringValue = "Result " + received.joined(separator: ",")
        NSAccessibility.post(element: output, notification: .valueChanged)
    }
}
let handler = Handler()

@MainActor func button(_ title: String, _ id: String, _ x: Int, _ y: Int) -> NSButton {
    let control = NSButton(title: title, target: handler, action: #selector(Handler.pressed(_:)))
    control.identifier = NSUserInterfaceItemIdentifier(id)
    control.frame = NSRect(x: x, y: y, width: 125, height: 40)
    return control
}

let group = NSBox(frame: NSRect(x: 350, y: 272, width: 172, height: 85))
group.title = "Folder actions"
let nested = button("Details", "details", 8, 4)
group.contentView!.addSubview(nested)
content.addSubview(group)
let seven = button("7", "seven", 25, 280)
let percent = button("%", "percent", 175, 280)
let folders = (0..<8).map { button("Folder \($0)", "row\($0)", 25 + ($0 % 3) * 145, 210 - ($0 / 3) * 55) }
for control in [seven, percent] + folders { content.addSubview(control) }
@MainActor func order(_ keys: [NSButton], _ rows: [NSButton]) {
    let children: [NSView] = [output] + keys + rows
    content.setAccessibilityChildren(children + [group])
    NSAccessibility.post(element: window, notification: .layoutChanged)
}
order([seven, percent], folders)
let sibling = NSWindow(contentRect: NSRect(x: 675, y: 120, width: 300, height: 260),
                       styleMask: [.titled, .closable], backing: .buffered, defer: false)
sibling.title = "Revision sibling"
sibling.contentView!.addSubview(button("7", "sibling", 25, 100))
let editor = NSTextView(frame: NSRect(x: 25, y: 30, width: 215, height: 50))
editor.string = "Start"
editor.setAccessibilityLabel("Notes")
sibling.contentView!.addSubview(editor)
let row = NSView(frame: NSRect(x: 25, y: 170, width: 215, height: 65))
row.setAccessibilityElement(true)
row.setAccessibilityRole(.row)
row.setAccessibilityLabel("Folder A")
row.setAccessibilityIdentifier("generic-row")
let details = button("Details", "details", 8, 4)
row.addSubview(details)
row.setAccessibilityChildren([details])
sibling.contentView!.addSubview(row)
sibling.orderFront(nil)
window.makeKeyAndOrderFront(nil)
app.activate(ignoringOtherApps: true)

@MainActor func showSheet(_ id: String) {
    let sheet = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 300, height: 140),
                         styleMask: [.titled], backing: .buffered, defer: false)
    sheet.contentView!.addSubview(button("Apply", id, 80, 46))
    window.beginSheet(sheet)
}

extension Handler {
    @objc func tick() {
        guard let op = try? String(contentsOf: command, encoding: .utf8) else { return }
        switch op {
        case "equals":
            seven.setFrameOrigin(NSPoint(x: 175, y: 280))
            percent.setFrameOrigin(NSPoint(x: 25, y: 280))
            order([percent, seven], folders)
        case "folders":
            let replacement = button("Folder 9", "row9", 25, 210)
            nested.removeFromSuperview()
            group.contentView!.addSubview(button("Details", "details", 8, 4))
            folders[0].removeFromSuperview()
            content.addSubview(replacement)
            order([percent, seven], [replacement] + folders.dropFirst())
        case "reuse":
            seven.title = "%"
        case "unidentified":
            row.setAccessibilityIdentifier("")
        case "recycle-row":
            row.setAccessibilityLabel(row.accessibilityLabel() == "Folder A" ? "Folder B" : "Folder A")
            NSAccessibility.post(element: row, notification: .layoutChanged)
        case "check-editor":
            try! editor.string.write(to: root.appendingPathComponent("notes"), atomically: true, encoding: .utf8)
        case "sheet":
            showSheet("oldSheet")
        case "replace":
            window.endSheet(window.attachedSheet!)
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { showSheet("newSheet") }
        default:
            exit(3)
        }
        try! FileManager.default.removeItem(at: command)
    }
}
Timer.scheduledTimer(timeInterval: 0.015, target: handler, selector: #selector(Handler.tick),
                     userInfo: nil, repeats: true)
app.run()
