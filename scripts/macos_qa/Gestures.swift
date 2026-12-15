// Local AppKit tracking, contextual menu and drag session. No input injection.
import AppKit

guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }
let control = URL(fileURLWithPath: CommandLine.arguments[2], isDirectory: true)
let app = NSApplication.shared
app.setActivationPolicy(.regular)
let token = NSPasteboard.PasteboardType("org.sky-cua.qa.in-window-token")
let start = NSRect(x: 0, y: 0, width: 60, height: 80)
let middle = NSRect(x: 90, y: 0, width: 60, height: 80)
let finish = NSRect(x: 180, y: 0, width: 60, height: 80)

final class Track: NSView, NSMenuDelegate, NSDraggingSource {
    var hover = false
    var dropped = false
    var armed = false
    var interruption = ""
    var popup: NSMenu?

    func record(_ kind: String, _ at: NSPoint? = nil) {
        let pointer = CGEvent(source: nil)!.location
        var event: [String: Any] = [
            "event": kind, "time": Date().timeIntervalSince1970, "window": window!.windowNumber,
            "pointer": [pointer.x, pointer.y], "buttons": NSEvent.pressedMouseButtons,
            "front": NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0
        ]
        if let at { event["x"] = at.x; event["y"] = at.y }
        print(String(decoding: try! JSONSerialization.data(withJSONObject: event), as: UTF8.self))
        fflush(stdout)
    }

    override func draw(_ dirty: NSRect) {
        NSColor.lightGray.setFill()
        bounds.fill()
        (hover ? NSColor.systemYellow : NSColor.white).setFill()
        middle.fill()
        NSColor.systemBlue.setFill()
        (dropped ? finish : start).fill()
    }

    override func mouseEntered(with event: NSEvent) {
        hover = true
        needsDisplay = true
        record("entered", convert(event.locationInWindow, from: nil))
    }

    override func mouseExited(with event: NSEvent) {
        hover = false
        needsDisplay = true
        record("exited")
    }

    override func mouseMoved(with event: NSEvent) {
        record("moved", convert(event.locationInWindow, from: nil))
    }

    override func rightMouseDown(with event: NSEvent) {
        record("secondary", convert(event.locationInWindow, from: nil))
        let menu = NSMenu()
        menu.addItem(withTitle: "Inspect token", action: nil, keyEquivalent: "")
        menu.delegate = self
        popup = menu
        NSMenu.popUpContextMenu(menu, with: event, for: self)
        popup = nil
    }

    func menuWillOpen(_ menu: NSMenu) { record("menu") }
    func menuDidClose(_ menu: NSMenu) { record("dismissed") }

    override func mouseDown(with event: NSEvent) {
        let location = convert(event.locationInWindow, from: nil)
        record("down", location)
        armed = start.contains(location)
        guard armed else { return }
        if interruption == "shift" {
            window!.setFrameOrigin(NSPoint(x: window!.frame.minX + 60, y: window!.frame.minY))
        } else if interruption == "close" {
            window!.close()
        }
    }

    override func mouseUp(with event: NSEvent) {
        armed = false
        record("up", convert(event.locationInWindow, from: nil))
    }

    override func mouseDragged(with event: NSEvent) {
        guard armed else { return }
        armed = false
        let item = NSPasteboardItem()
        item.setString("token", forType: token)
        let drag = NSDraggingItem(pasteboardWriter: item)
        let image = NSImage(size: start.size, flipped: false) { rect in
            NSColor.systemBlue.setFill()
            rect.fill()
            return true
        }
        drag.setDraggingFrame(start, contents: image)
        record("drag", convert(event.locationInWindow, from: nil))
        let session = beginDraggingSession(with: [drag], event: event, source: self)
        session.animatesToStartingPositionsOnCancelOrFail = false
    }

    func draggingSession(_ session: NSDraggingSession, sourceOperationMaskFor context: NSDraggingContext) -> NSDragOperation {
        context == .withinApplication ? .move : []
    }

    func draggingSession(_ session: NSDraggingSession, endedAt point: NSPoint, operation: NSDragOperation) {
        record(operation == .move ? "finished" : "cancelled")
    }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        draggingUpdated(sender)
    }

    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation {
        guard sender.draggingSource as? Track === self else { return [] }
        return finish.contains(convert(sender.draggingLocation, from: nil)) ? .move : []
    }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        guard draggingUpdated(sender) == .move,
              sender.draggingPasteboard.string(forType: token) == "token" else { return false }
        dropped = true
        needsDisplay = true
        record("drop", convert(sender.draggingLocation, from: nil))
        return true
    }
}

func makeWindow(_ name: String, x: CGFloat) -> Track {
    let win = NSWindow(contentRect: NSRect(x: x, y: 180, width: 510, height: 280),
                       styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
    win.title = name
    win.isReleasedWhenClosed = false
    win.tabbingMode = .disallowed
    win.acceptsMouseMovedEvents = true
    let track = Track(frame: NSRect(x: 135, y: 100, width: 240, height: 80))
    track.registerForDraggedTypes([token])
    track.addTrackingArea(NSTrackingArea(rect: middle, options: [.activeAlways, .mouseEnteredAndExited, .mouseMoved],
                                         owner: track, userInfo: nil))
    track.setAccessibilityElement(true)
    track.setAccessibilityRole(.group)
    track.setAccessibilityLabel("Gesture track")
    win.contentView!.addSubview(track)
    win.makeKeyAndOrderFront(nil)
    return track
}

let sibling = makeWindow("Gesture sibling", x: 190)
let target = makeWindow("Gesture target", x: 120)
let owner = target.window!
let peer = sibling.window!
let obstruction = NSWindow(contentRect: .zero, styleMask: [.borderless], backing: .buffered, defer: false)
obstruction.title = "Drag obstruction"
obstruction.level = .floating
app.activate()

let timer = Timer(timeInterval: 0.02, repeats: true) { _ in
    let file = control.appendingPathComponent("Gestures")
    guard let command = try? String(contentsOf: file, encoding: .utf8) else { return }
    switch command {
    case "sibling": peer.makeKeyAndOrderFront(nil); app.activate()
    case "normal": owner.makeKeyAndOrderFront(nil); app.activate()
    case "block":
        let area = target.convert(NSRect(x: 160, y: 0, width: 90, height: 80), to: nil)
        obstruction.setFrame(owner.convertToScreen(area), display: true)
        obstruction.orderFrontRegardless()
    case "unblock": obstruction.orderOut(nil)
    case "relocate": owner.setFrameOrigin(NSPoint(x: 120, y: owner.frame.minY))
    case "reset": target.dropped = false; target.interruption = ""; target.needsDisplay = true
    case "dismiss": target.popup?.cancelTracking()
    case "read":
        let state = [target, sibling].map { [$0.hover, $0.popup != nil, $0.dropped] }
        try! JSONSerialization.data(withJSONObject: state).write(
            to: control.appendingPathComponent("gesture-state"), options: .atomic)
    case "shift", "close": target.interruption = command
    default: fatalError("unexpected gesture command")
    }
    try! FileManager.default.removeItem(at: file)
}
RunLoop.main.add(timer, forMode: .common)
app.run()
