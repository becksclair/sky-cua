// Independent target, sibling and cover in a disposable guest.
import AppKit
import ApplicationServices

guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }
let args = CommandLine.arguments
let role = args[1]
let directory = URL(fileURLWithPath: args[2], isDirectory: true)
let app = NSApplication.shared
app.setActivationPolicy(.regular)

// Query the cover synchronously. A fast AX write can fit between its timer ticks.
func shieldIsKey(_ pid: Int32) -> Bool {
    var window: CFTypeRef?
    var title: CFTypeRef?
    guard AXUIElementCopyAttributeValue(AXUIElementCreateApplication(pid), kAXFocusedWindowAttribute as CFString, &window) == .success,
          AXUIElementCopyAttributeValue(window as! AXUIElement, kAXTitleAttribute as CFString, &title) == .success else { return false }
    return title as? String == "Shield"
}

func desktop(_ pids: [Int32]) -> [String: Any] {
    let rows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements],
                                          kCGNullWindowID) as! [[String: Any]]
    let order = rows.compactMap { row -> Int? in
        guard let pid = row["kCGWindowOwnerPID"] as? Int32, pids.contains(pid),
              row["kCGWindowLayer"] as? Int == 0 else { return nil }
        return row["kCGWindowNumber"] as? Int
    }
    let point = CGEvent(source: nil)!.location
    return ["order": order, "front": NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0,
            "buttons": NSEvent.pressedMouseButtons, "pointer": [point.x, point.y],
            "modifiers": NSEvent.modifierFlags.intersection([.command, .option, .control, .shift]).rawValue]
}

func emit(_ fields: [String: Any]) {
    var row = fields
    row["time"] = Date().timeIntervalSince1970
    print(String(decoding: try! JSONSerialization.data(withJSONObject: row), as: UTF8.self))
    fflush(stdout)
}

final class Surface: NSWindow {
    override func sendEvent(_ event: NSEvent) {
        switch event.type {
        case .leftMouseDown, .leftMouseUp, .rightMouseDown, .rightMouseUp, .mouseMoved,
             .leftMouseDragged, .scrollWheel, .keyDown, .keyUp, .flagsChanged:
            emit(["input": event.type.rawValue, "window": windowNumber, "wheel": event.type == .scrollWheel])
        default: break
        }
        super.sendEvent(event)
    }
    override func becomeKey() {
        emit(["keyChange": true, "window": windowNumber])
        super.becomeKey()
    }
    override func resignKey() {
        emit(["keyChange": false, "window": windowNumber])
        super.resignKey()
    }
}

final class Level: NSSlider {
    // Bind AX to the actual control. AppKit's superclass setter alone can
    // change the AX override while leaving the visible thumb at its old value.
    override func accessibilityValue() -> Any? { NSNumber(value: doubleValue) }

    override func setAccessibilityValue(_ value: Any?) {
        let requested = (value as! NSNumber).doubleValue
        // Model a control that normalizes one input, without a second write.
        doubleValue = requested == 80 ? 79 : requested
        emit(["slider": doubleValue, "requested": requested, "window": window!.windowNumber])
    }
}

final class Raise: NSButton {
    @objc func pressed() {
        emit(["press": window!.windowNumber])
        // Deliberately late. A before/after comparison at reply time misses it.
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.65) {
            self.window!.orderFront(nil)
            emit(["raise": self.window!.windowNumber])
        }
    }
}

var regions: [NSScrollView] = []
func addRegion(_ win: NSWindow, name: String, y: CGFloat) {
    let scroll = NSTextView.scrollableTextView()
    scroll.frame = NSRect(x: 326, y: y, width: 110, height: 110)
    scroll.scrollerStyle = name == "Neighbor" ? .overlay : .legacy
    scroll.hasVerticalScroller = true
    scroll.setAccessibilityLabel(name)
    let text = scroll.documentView as! NSTextView
    text.string = (1...80).map { "Row \($0)" }.joined(separator: "\n")
    text.isEditable = false
    win.contentView!.addSubview(scroll)
    regions.append(scroll)
    let clip = scroll.contentView
    clip.postsBoundsChangedNotifications = true
    NotificationCenter.default.addObserver(
        forName: NSView.boundsDidChangeNotification, object: clip, queue: .main
    ) { _ in
        var event: [String: Any] = ["scroll": name, "window": win.windowNumber,
                                    "offset": clip.bounds.minY]
        if let file = try? String(contentsOf: directory.appendingPathComponent("shield-pid"),
                                   encoding: .utf8), let pid = Int32(file) {
            event["desktop"] = desktop([ProcessInfo.processInfo.processIdentifier, pid])
            event["shieldKey"] = shieldIsKey(pid)
        }
        emit(event)
        if name == "Rows" && win.title == "Background" {
            try! Data().write(to: directory.appendingPathComponent("scrolled"), options: .atomic)
        }
    }
}

var levels: [Level] = []
func surface(_ name: String, _ rect: NSRect) -> NSWindow {
    let win = Surface(contentRect: rect, styleMask: [.titled, .closable],
                      backing: .buffered, defer: false)
    win.title = name
    win.tabbingMode = .disallowed
    win.acceptsMouseMovedEvents = true
    let level = Level(value: 10, minValue: 0, maxValue: 100, target: nil, action: nil)
    level.frame = NSRect(x: 70, y: 170, width: 240, height: 35)
    level.setAccessibilityLabel("Level")
    win.contentView!.addSubview(level)
    levels.append(level)
    let button = Raise(title: "Raise later", target: nil, action: #selector(Raise.pressed))
    button.target = button
    button.frame = NSRect(x: 70, y: 80, width: 180, height: 40)
    win.contentView!.addSubview(button)
    addRegion(win, name: "Rows", y: 145)
    addRegion(win, name: "Neighbor", y: 15)
    win.makeKeyAndOrderFront(nil)
    return win
}

let frame = NSRect(x: 100, y: 130, width: 450, height: 280)
let cover = role == "Shield"
let main = surface(role, cover ? NSScreen.screens[0].visibleFrame.insetBy(dx: 20, dy: 30) : frame)
let sibling = cover ? nil : surface("Peer", frame.offsetBy(dx: 35, dy: 25))
let command = directory.appendingPathComponent(role)
Timer.scheduledTimer(withTimeInterval: 0.02, repeats: true) { _ in
    if let action = try? String(contentsOf: command, encoding: .utf8) {
        if action == "offsets" {
            try! JSONEncoder().encode(regions.map { $0.contentView.bounds.minY }).write(
                to: directory.appendingPathComponent(role + ".json"), options: .atomic)
        } else if action == "shift" {
            regions[0].frame.origin.x -= 5
        } else if action == "read" {
            try! JSONEncoder().encode(levels.map { $0.doubleValue }).write(
                to: directory.appendingPathComponent(role + ".json"), options: .atomic)
        } else {
            (action == "peer" ? sibling! : main).makeKeyAndOrderFront(nil)
            app.activate()
        }
        try! FileManager.default.removeItem(at: command)
    }
    if cover {
        let pids = [ProcessInfo.processInfo.processIdentifier, Int32(args[3])!]
        var tick = desktop(pids)
        tick["key"] = app.keyWindow?.windowNumber ?? -1
        tick["active"] = app.isActive
        emit(tick)
    }
}
app.activate()
app.run()
