// Compiled with the scaled Observation fixture only for this opt-in check.
import AppKit

// Locate the painted button without consulting AX or the expected coordinates.
func measureMarker(_ file: URL) -> Never {
    let bitmap = NSBitmapImageRep(data: try! Data(contentsOf: file))!
    var rect = CGRect.null
    for y in stride(from: 0, to: bitmap.pixelsHigh, by: 2) {
        for x in stride(from: 0, to: bitmap.pixelsWide, by: 2) {
            guard let c = bitmap.colorAt(x: x, y: y)?.usingColorSpace(.sRGB),
                  c.redComponent > 0.75, c.blueComponent > 0.75, c.greenComponent < 0.3 else { continue }
            rect = rect.union(CGRect(x: x, y: y, width: 1, height: 1))
        }
    }
    guard !rect.isNull else { exit(3) }
    emit(["width": bitmap.pixelsWide, "height": bitmap.pixelsHigh,
          "marker": [rect.minX, rect.minY, rect.maxX, rect.maxY]])
    exit(0)
}

func runSignedObservation() {
    let primary = NSScreen.screens[0]
    let guest = args[3] == "guest"
    let candidates = NSScreen.screens.filter { $0.frame.maxX <= 0 && $0.backingScaleFactor == 1 }
    guard guest ? ProcessInfo.processInfo.environment["SKY_BOX"] == "1"
                : args[3] == "hardware" && candidates.count == 1 && primary.backingScaleFactor == 2
    else { exit(4) }
    let display = guest ? primary : candidates[0]
    let width: CGFloat = guest ? 720 : 1800
    guard display.frame.width >= width + 60 else { exit(5) }

    func logical(_ frame: NSRect) -> [CGFloat] {
        [frame.minX, primary.frame.maxY - frame.maxY, frame.width, frame.height]
    }
    func screen(_ s: NSScreen) -> [String: Any] {
        ["id": s.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")]!,
         "frame": logical(s.frame), "scale": s.backingScaleFactor]
    }

    // Both decoys sit under the sheet. Clipping the owner's left edge shifts
    // the actual capture origin relative to the document by 60 points.
    let frame = NSRect(x: display.frame.minX + 10, y: display.visibleFrame.midY - 220,
                       width: width, height: 460)
    let peer = makeWindow(role == "Cover" ? "Cover" : "Sibling", frame: frame)
    var windows = [peer]
    if role == "Observation" {
        let owner = makeWindow("Owner", frame: frame)
        owner.setFrameOrigin(NSPoint(x: display.frame.minX - 60, y: frame.minY))
        let sheet = makeWindow("Observation", frame: NSRect(x: 0, y: 0, width: 510, height: 330),
                               show: false)
        owner.beginSheet(sheet)
        windows += [owner, sheet]
        app.activate(ignoringOtherApps: true)
    }

    let command = control.appendingPathComponent(role)
    let response = control.appendingPathComponent(role + ".json")
    Timer.scheduledTimer(withTimeInterval: 0.03, repeats: true) { _ in
        guard let request = try? String(contentsOf: command, encoding: .utf8) else { return }
        try! FileManager.default.removeItem(at: command)
        if request == "focus" {
            windows[2].makeKeyAndOrderFront(nil)
            app.activate(ignoringOtherApps: true)
        } else if request == "move" {
            let owner = windows[1]
            owner.setFrameOrigin(NSPoint(x: owner.frame.minX + 100, y: owner.frame.minY))
        }
        let point = CGEvent(source: nil)!.location
        var state: [String: Any] = [
            "pid": ProcessInfo.processInfo.processIdentifier,
            "primary": screen(primary), "display": screen(display), "active": app.isActive,
            "pointer": [point.x, point.y], "buttons": NSEvent.pressedMouseButtons,
            "key": app.keyWindow?.windowNumber ?? -1,
        ]
        for w in windows {
            state[w.label] = ["id": w.windowNumber, "frame": logical(w.frame),
                              "scale": w.backingScaleFactor, "count": w.count, "visible": w.isVisible]
            if w.label == "Observation" {
                let button = w.contentView!.subviews[0]
                let rect = w.convertToScreen(button.convert(button.bounds, to: nil))
                state["button"] = logical(rect)
                let center = NSPoint(x: rect.midX, y: rect.midY)
                state["uncovered"] = NSWindow.windowNumber(at: center, belowWindowWithWindowNumber: 0) == w.windowNumber
                state["attached"] = w.sheetParent == windows[1]
            }
        }
        try! JSONSerialization.data(withJSONObject: state).write(to: response, options: .atomic)
    }
    app.run()
    exit(0)
}
