// Covers the whole display before a browser starts and records every window
// the window server shows, so a cold start can prove it was never exposed.
// Posts no input and sends no Accessibility request.
import AppKit

guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }

func emit(_ object: [String: Any]) {
    let data = try! JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
    print(String(decoding: data, as: UTF8.self))
    fflush(stdout)
}

final class CoverWindow: NSWindow {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { true }

    override func sendEvent(_ event: NSEvent) {
        switch event.type {
        case .leftMouseDown, .rightMouseDown, .otherMouseDown, .keyDown, .scrollWheel:
            emit(["input": event.type.rawValue])
        default:
            super.sendEvent(event)
        }
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let cover = CoverWindow(contentRect: NSScreen.screens[0].frame, styleMask: [.borderless],
                        backing: .buffered, defer: false)
cover.title = "Cold cover"
cover.isOpaque = true
cover.backgroundColor = .darkGray
// New windows of an activating browser open above every normal window.
cover.level = .floating
cover.makeKeyAndOrderFront(nil)
app.activate()

Timer.scheduledTimer(withTimeInterval: 0.005, repeats: true) { _ in
    let rows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements],
                                          kCGNullWindowID) as! [[String: Any]]
    let point = CGEvent(source: nil)!.location
    emit([
        "time": Date().timeIntervalSince1970,
        "active": app.isActive,
        "pointer": [point.x, point.y],
        "windows": rows.map { row -> [String: Any] in
            ["id": row["kCGWindowNumber"]!, "pid": row["kCGWindowOwnerPID"]!,
             "layer": row["kCGWindowLayer"]!, "alpha": row["kCGWindowAlpha"] ?? -1,
             "title": row["kCGWindowName"] ?? "", "bounds": row["kCGWindowBounds"]!]
        }
    ])
}
app.run()
