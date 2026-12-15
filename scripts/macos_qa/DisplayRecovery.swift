// One throwaway window per process. Only this process receives commands. No input is posted.
import AppKit
import ApplicationServices

let args = CommandLine.arguments


@Sendable func emit(_ object: [String: Any]) {
    var data = try! JSONSerialization.data(withJSONObject: object)
    data.append(10)
    FileHandle.standardOutput.write(data)
}

// A separate process can hit-test both fixtures without blocking their main loops.
if args.count == 4 && args[1] == "hit" {
    guard AXIsProcessTrusted() else { exit(4) }
    var element: AXUIElement?
    var pid: pid_t = 0
    var role: CFTypeRef?
    if AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(), Float(args[2])!,
                                        Float(args[3])!, &element) == .success, let element {
        AXUIElementGetPid(element, &pid)
        AXUIElementCopyAttributeValue(element, kAXRoleAttribute as CFString, &role)
    }
    emit(["pid": pid, "role": role as? String ?? "unknown"])
    exit(0)
}
guard args.count == 2 else { exit(2) }
if args[1] == "measure" {
    let bitmap = NSBitmapImageRep(data: FileHandle.standardInput.readDataToEndOfFile())!
    let w = bitmap.pixelsWide, h = bitmap.pixelsHigh
    let color = bitmap.colorAt(x: w/8, y: h/2)!.usingColorSpace(.sRGB)!
    emit(["size": [w, h], "blue": color.blueComponent > max(color.redComponent, color.greenComponent) + 0.4])
    exit(0)
}

guard ["Target", "Decoy"].contains(args[1]) else { exit(2) }
let app = NSApplication.shared
app.setActivationPolicy(.regular)

// Block one AX read in the guest so cancellation is observed while input is queued.
final class Counter: NSButton {
    var delay: URL?

    override func accessibilityLabel() -> String? {
        if let marker = delay {
            delay = nil
            try! Data().write(to: marker)
            Thread.sleep(forTimeInterval: 3)
        }
        return title
    }
}

final class TestWindow: NSWindow {
    var continued = false

    @objc func resumeTest() {
        continued = true
    }

    var downs = 0
    var presses = 0
    var lastDown: [String: [CGFloat]]?

    override func sendEvent(_ event: NSEvent) {
        if event.type == .leftMouseDown {
            downs += 1
            let pointer = CGEvent(source: nil)!.location
            let point = convertPoint(toScreen: event.locationInWindow)
            lastDown = [
                "event": [point.x, NSScreen.screens[0].frame.maxY - point.y],
                "pointer": [pointer.x, pointer.y],
            ]
        }
        super.sendEvent(event)
    }

    @objc func pressed() {
        presses += 1
        title = "\(args[1]) \(presses)"
    }
}

let window = TestWindow(contentRect: NSRect(x: 100, y: 120, width: 360, height: 200),
                        styleMask: [.titled], backing: .buffered, defer: false)
window.tabbingMode = .disallowed
window.title = args[1]
window.backgroundColor = args[1] == "Target" ? .blue : .red
let button = Counter(title: args[1], target: window, action: #selector(TestWindow.pressed))
button.bezelStyle = .regularSquare
button.frame = NSRect(x: 140, y: 50, width: 160, height: 60)
window.contentView!.addSubview(button)
window.makeKeyAndOrderFront(nil)

@Sendable func rect(_ r: CGRect) -> [CGFloat] { [r.minX, r.minY, r.width, r.height] }

@MainActor func sample(_ command: String) {
    let parts = command.split(separator: " ")
    guard let session = CGSessionCopyCurrentDictionary() as? [String: Any] else { exit(3) }
    let locked = session["CGSSessionScreenIsLocked"] as? Bool ?? false
    if command == "session" || locked {
        emit(["locked": locked, "continued": window.continued])
        return
    }
    if parts[0] == "delay" {
        button.delay = URL(fileURLWithPath: String(parts[1]))
    }
    if command == "resume" {
        let resume = NSButton(title: "Continue", target: window, action: #selector(TestWindow.resumeTest))
        resume.frame = NSRect(x: 12, y: 145, width: 120, height: 36)
        window.contentView!.addSubview(resume)
    }
    let top = NSScreen.screens[0].frame.maxY
    if parts[0] == "place" {
        window.setFrameTopLeftPoint(NSPoint(x: Double(parts[1])!, y: top - Double(parts[2])!))
        window.makeKeyAndOrderFront(nil)
        app.activate()
    }
    let screens = NSScreen.screens.map { screen -> [String: Any] in
        let r = screen.frame
        return ["id": String(screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as! UInt32),
                "frame": [r.minX, top - r.maxY, r.width, r.height], "scale": screen.backingScaleFactor]
    }
    let frame = window.frame
    let point = CGEvent(source: nil)!.location
    var result: [String: Any] = [
        "window": window.windowNumber, "frame": [frame.minX, top - frame.maxY, frame.width, frame.height],
        "scale": window.backingScaleFactor, "screens": screens, "pointer": [point.x, point.y],
        "buttons": NSEvent.pressedMouseButtons, "active": app.isActive && window.isKeyWindow,
        "visible": window.isVisible && window.isOnActiveSpace && window.occlusionState.contains(.visible),
        "blue": window.backgroundColor == .blue,
        "modifiers": NSEvent.modifierFlags.intersection([.command, .control, .shift, .option]).rawValue,
        "downs": window.downs, "presses": window.presses,
        "locked": locked
    ]
    if let down = window.lastDown { result["down"] = down }
    // Keep only the test window and overlay geometry, never window titles or foreign IDs.
    let rows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements],
                                         kCGNullWindowID) as! [[String: Any]]
    var order: [String] = []
    var panels: [[CGFloat]] = []
    for row in rows {
        guard let bounds = CGRect(dictionaryRepresentation: row["kCGWindowBounds"] as! CFDictionary) else { continue }
        if row["kCGWindowOwnerName"] as? String == "sky-cua-overlay-host" {
            panels.append(rect(bounds))
            result["overlay_pid"] = row["kCGWindowOwnerPID"]
            order.append("panel")
            continue
        }
        let own = row["kCGWindowNumber"] as? Int == window.windowNumber
            && row["kCGWindowOwnerPID"] as? Int32 == ProcessInfo.processInfo.processIdentifier
        if own { order.append(args[1]) }
        if parts[0] == "hit", result["hit"] == nil, row["kCGWindowLayer"] as? Int == 0,
           bounds.contains(CGPoint(x: Double(parts[1])!, y: Double(parts[2])!)) {
            result["hit"] = own
        }
    }
    result["panels"] = panels
    result["order"] = order
    emit(result)
}

DispatchQueue.global().async {
    while let command = readLine() {
        DispatchQueue.main.async { sample(command) }
    }
    exit(0)
}
app.run()
