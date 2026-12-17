// Guest-only fixture for #174 compact control maps and targeted AX detail reads.
import AppKit

guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }
let app = NSApplication.shared
app.setActivationPolicy(.regular)
let root = URL(fileURLWithPath: CommandLine.arguments[2])
let command = root.appendingPathComponent("command")
let ledger = root.appendingPathComponent("ledger")

let window = NSWindow(
    contentRect: NSRect(x: 80, y: 100, width: 640, height: 500),
    styleMask: [.titled, .closable],
    backing: .buffered,
    defer: false
)
window.title = "Compact Context Fixture"
let content = window.contentView!

let output = NSTextField(labelWithString: "Result 0")
output.frame = NSRect(x: 20, y: 455, width: 220, height: 28)
output.setAccessibilityIdentifier("output")
content.addSubview(output)

@MainActor final class Handler: NSObject {
    var received = [String]()
    var activeMenu: NSMenu? = nil
    @objc func pressed(_ sender: NSButton) {
        let tag = sender.identifier?.rawValue ?? sender.title
        received.append(tag)
        try! received.joined(separator: ",").write(to: ledger, atomically: true, encoding: .utf8)
        output.stringValue = "Result " + received.joined(separator: ",")
        NSAccessibility.post(element: output, notification: .valueChanged)
    }

    @objc func menuItemChosen(_ sender: NSMenuItem) {
        received.append("menu:" + sender.title)
        try! received.joined(separator: ",").write(to: ledger, atomically: true, encoding: .utf8)
    }

    @objc func menuBegan(_ note: Notification) {
        activeMenu = note.object as? NSMenu
    }

    @objc func menuEnded(_ note: Notification) {
        activeMenu = nil
    }
}
let handler = Handler()

@MainActor func makeButton(_ title: String, _ id: String, _ x: Int, _ y: Int, _ w: Int = 96) -> NSButton {
    let b = NSButton(title: title, target: handler, action: #selector(Handler.pressed(_:)))
    b.identifier = NSUserInterfaceItemIdentifier(id)
    b.frame = NSRect(x: x, y: y, width: w, height: 32)
    return b
}

let seven = makeButton("7", "seven", 20, 410)
let percent = makeButton("%", "percent", 126, 410)
let plus = makeButton("+", "plus", 232, 410)
let equals = makeButton("=", "equals", 338, 410)

let billingBox = NSBox(frame: NSRect(x: 20, y: 315, width: 200, height: 80))
billingBox.title = "Billing"
billingBox.setAccessibilityLabel("Billing")
billingBox.contentView!.addSubview(makeButton("Delete", "delete-billing", 12, 12, 120))

let shippingBox = NSBox(frame: NSRect(x: 236, y: 315, width: 200, height: 80))
shippingBox.title = "Shipping"
shippingBox.setAccessibilityLabel("Shipping")
shippingBox.contentView!.addSubview(makeButton("Delete", "delete-shipping", 12, 12, 120))

let secureField = NSSecureTextField(frame: NSRect(x: 20, y: 270, width: 260, height: 28))
secureField.stringValue = "SKY_SENTINEL_SECRET_174_DO_NOT_LEAK"
secureField.setAccessibilityLabel("Vault Password")
secureField.setAccessibilityIdentifier("vault-password")

final class ToggleableTextView: NSTextView {
    var isProtectedContent = false
    var protectOnStringForRange = false
    override func isAccessibilityProtectedContent() -> Bool {
        return isProtectedContent
    }
    override func accessibilityString(for range: NSRange) -> String? {
        if protectOnStringForRange {
            protectOnStringForRange = false
            isProtectedContent = true
            return "SKY_SENTINEL_SECRET_174_DO_NOT_LEAK"
        }
        return super.accessibilityString(for: range)
    }
}

let notes = ToggleableTextView(frame: NSRect(x: 20, y: 150, width: 416, height: 105))
notes.string = "Line zero alpha\nLine one beta 🦀\nLine two gamma\nLine three delta"
notes.setAccessibilityLabel("Document Notes")
notes.setAccessibilityIdentifier("document-notes")

let recycledRow = NSView(frame: NSRect(x: 292, y: 266, width: 144, height: 36))
recycledRow.setAccessibilityElement(true)
recycledRow.setAccessibilityRole(.row)
recycledRow.setAccessibilityLabel("Folder A")
recycledRow.setAccessibilityIdentifier("recycled-row")
let rowDetails = makeButton("Details", "row-details", 4, 2, 120)
recycledRow.addSubview(rowDetails)
recycledRow.setAccessibilityChildren([rowDetails])

let listContainer = NSView(frame: NSRect(x: 452, y: 20, width: 170, height: 460))
listContainer.setAccessibilityElement(false)
var listItems = [NSButton]()
for i in 0..<80 {
    let item = makeButton(String(format: "Item %02d", i), String(format: "item-%02d", i), 4, 420 - i * 36, 150)
    listContainer.addSubview(item)
    listItems.append(item)
}

let popupButton = NSPopUpButton(frame: NSRect(x: 20, y: 96, width: 180, height: 32), pullsDown: false)
popupButton.addItems(withTitles: ["Alpha Option", "Beta Option", "Gamma Option"])
popupButton.setAccessibilityLabel("Action Choice")
popupButton.setAccessibilityIdentifier("action-choice")

let popoverButton = makeButton("Show Popover", "show-popover", 216, 96, 140)

// Give the app a standard permanent menu bar so tests can confirm closed
// menu-bar menus are never mistaken for open window menus.
let mainMenu = NSMenu()
let appMenuItem = NSMenuItem()
mainMenu.addItem(appMenuItem)
let appMenu = NSMenu(title: "CompactContext")
appMenu.addItem(withTitle: "About CompactContext", action: nil, keyEquivalent: "")
appMenuItem.submenu = appMenu
let fileMenuItem = NSMenuItem()
mainMenu.addItem(fileMenuItem)
let fileMenu = NSMenu(title: "File")
fileMenu.addItem(withTitle: "Bar Open", action: nil, keyEquivalent: "")
fileMenu.addItem(withTitle: "Bar Close", action: nil, keyEquivalent: "")
fileMenuItem.submenu = fileMenu
app.mainMenu = mainMenu

let popover = NSPopover()
popover.behavior = .semitransient
popover.animates = false
let popoverController = NSViewController()
let popoverView = NSView(frame: NSRect(x: 0, y: 0, width: 200, height: 96))
let popoverApply = makeButton("Popover Apply", "popover-apply", 20, 32, 160)
popoverView.addSubview(popoverApply)
popoverController.view = popoverView
popover.contentViewController = popoverController

NotificationCenter.default.addObserver(
    handler,
    selector: #selector(Handler.menuBegan(_:)),
    name: NSMenu.didBeginTrackingNotification,
    object: nil
)
NotificationCenter.default.addObserver(
    handler,
    selector: #selector(Handler.menuEnded(_:)),
    name: NSMenu.didEndTrackingNotification,
    object: nil
)

for v: NSView in [seven, percent, plus, equals, billingBox, shippingBox, secureField, recycledRow, notes, listContainer, popupButton, popoverButton] {
    content.addSubview(v)
}

@MainActor func setKeypadOrder(_ keys: [NSButton]) {
    let top: [NSView] = [output] + keys + [billingBox, shippingBox, secureField, recycledRow, notes, listContainer, popupButton, popoverButton]
    content.setAccessibilityChildren(top)
    NSAccessibility.post(element: window, notification: .layoutChanged)
}
setKeypadOrder([seven, percent, plus, equals])

// Sibling window with an AX-poor custom drawing canvas and zero actionable controls.
final class CanvasView: NSView {
    override func draw(_ dirtyRect: NSRect) {
        NSColor.systemIndigo.setFill()
        NSRect(x: 20, y: 20, width: 120, height: 80).fill()
    }
}
let sibling = NSWindow(
    contentRect: NSRect(x: 740, y: 100, width: 300, height: 220),
    styleMask: [.titled, .closable],
    backing: .buffered,
    defer: false
)
sibling.title = "Compact Context Sibling"
let canvas = CanvasView(frame: NSRect(x: 0, y: 0, width: 300, height: 220))
canvas.setAccessibilityElement(true)
canvas.setAccessibilityRole(.image)
sibling.contentView!.addSubview(canvas)

sibling.orderFront(nil)
window.makeKeyAndOrderFront(nil)
app.activate(ignoringOtherApps: true)

extension Handler {
    @objc func tick() {
        guard let op = try? String(contentsOf: command, encoding: .utf8) else { return }
        switch op {
        case "swap":
            seven.setFrameOrigin(NSPoint(x: 126, y: 410))
            percent.setFrameOrigin(NSPoint(x: 20, y: 410))
            setKeypadOrder([percent, seven, plus, equals])
        case "protect-on-read":
            notes.isProtectedContent = false
            notes.protectOnStringForRange = true
        case "protect-notes":
            notes.isProtectedContent = true
            notes.string = "SKY_SENTINEL_SECRET_174_DO_NOT_LEAK"
            NSAccessibility.post(element: notes, notification: .valueChanged)
        case "recycle-row":
            recycledRow.setAccessibilityLabel("Folder B")
            NSAccessibility.post(element: recycledRow, notification: .layoutChanged)
        case "open-popup":
            try! FileManager.default.removeItem(at: command)
            DispatchQueue.main.async {
                popupButton.performClick(nil)
            }
            return
        case "open-context-menu":
            try! FileManager.default.removeItem(at: command)
            DispatchQueue.main.async {
                let menu = NSMenu(title: "Row Actions")
                for title in ["Menu Copy", "Menu Duplicate", "Delete"] {
                    let item = menu.addItem(withTitle: title, action: #selector(Handler.menuItemChosen(_:)), keyEquivalent: "")
                    item.target = handler
                }
                menu.popUp(positioning: nil, at: NSPoint(x: 40, y: 40), in: content)
            }
            return
        case "open-popover":
            popover.show(relativeTo: NSRect(x: 20, y: 96, width: 10, height: 10), of: content, preferredEdge: .maxY)
        case "close-overlays":
            handler.activeMenu?.cancelTrackingWithoutAnimation()
            handler.activeMenu = nil
            if popover.isShown {
                popover.close()
            }
        default:
            exit(3)
        }
        try! FileManager.default.removeItem(at: command)
    }
}
let tickTimer = Timer(timeInterval: 0.015, target: handler, selector: #selector(Handler.tick), userInfo: nil, repeats: true)
RunLoop.main.add(tickTimer, forMode: .common)
app.run()
