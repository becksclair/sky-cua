// Synthetic windows for the overlay stacking checks. No input is posted.
//
//   OverlayFixture watch <out>        samples the on-screen window order
//   OverlayFixture Target <control>   a target window and a sibling
//   OverlayFixture Cover <control>    an unrelated window over the target
//
// Each window process takes commands from <control>/<role>.
// OverlayFixture pixels <directory> compares the two pairs of cursor crops.
import AppKit

let args = CommandLine.arguments
guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1", args.count == 3 else { exit(2) }

func emit(_ object: [String: Any], to handle: FileHandle = .standardOutput) {
    var data = try! JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
    data.append(0x0A)
    handle.write(data)
}

if args[1] == "pixels" {
    // At 1x the cover edge bisects each 120 x 100 point crop. Count only
    // high-contrast changes near the cursor, ignoring its faint glow.
    func pixels(_ name: String) -> NSBitmapImageRep {
        let path = URL(fileURLWithPath: args[2]).appendingPathComponent(name + ".png")
        return NSBitmapImageRep(data: try! Data(contentsOf: path))!
    }
    for phase in ["clipped", "exposed"] {
        let before = pixels(phase + "-hidden")
        let after = pixels(phase)
        precondition(before.pixelsWide == 120 && before.pixelsHigh == 100)
        precondition(after.size == before.size)
        var counts = [0, 0]
        for x in 20..<100 {
            for y in 20..<80 {
                let a = before.colorAt(x: x, y: y)!.usingColorSpace(.deviceRGB)!
                let b = after.colorAt(x: x, y: y)!.usingColorSpace(.deviceRGB)!
                if abs(a.greenComponent - b.greenComponent) > 0.15 {
                    counts[x < 60 ? 0 : 1] += 1
                }
            }
        }
        emit(["phase": phase, "left": counts[0], "right": counts[1]])
    }
    exit(0)
}

if args[1] == "watch" {
    // Front to back, include elevated panels and menus too.
    FileManager.default.createFile(atPath: args[2], contents: nil)
    let out = FileHandle(forWritingAtPath: args[2])!
    Timer.scheduledTimer(withTimeInterval: 0.02, repeats: true) { _ in
        let rows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
            as? [[String: Any]] ?? []
        let order = rows.map { row in
            ["layer": row["kCGWindowLayer"]!, "id": row["kCGWindowNumber"]!, "pid": row["kCGWindowOwnerPID"]!,
             "owner": row["kCGWindowOwnerName"] ?? "", "bounds": row["kCGWindowBounds"]!]
        }
        let pointer = CGEvent(source: nil)!.location
        emit(["time": Date().timeIntervalSince1970, "order": order,
              "front": NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0,
              "pointer": [pointer.x, pointer.y]], to: out)
    }
    RunLoop.main.run()
}

let role = args[1]
let control = URL(fileURLWithPath: args[2], isDirectory: true)
let app = NSApplication.shared
app.setActivationPolicy(.regular)

func makeWindow(_ title: String, _ frame: NSRect) -> NSWindow {
    let window = NSWindow(contentRect: frame, styleMask: [.titled, .closable, .miniaturizable, .resizable],
                          backing: .buffered, defer: false)
    window.title = title
    window.isReleasedWhenClosed = false
    window.tabbingMode = .disallowed
    window.orderFront(nil)
    emit(["created": title, "window": window.windowNumber,
          "pid": ProcessInfo.processInfo.processIdentifier])
    return window
}

func serve(_ handle: @escaping (String) -> Void) -> Never {
    Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { _ in
        let request = control.appendingPathComponent(role)
        guard let command = try? String(contentsOf: request, encoding: .utf8) else { return }
        try? FileManager.default.removeItem(at: request)
        handle(command)
    }
    app.run()
    exit(0)
}

if role == "Cover" {
    // The cover ends at x=340, through the visual check's cursor.
    let cover = makeWindow("Cover", NSRect(x: 40, y: 200, width: 300, height: 300))
    cover.backgroundColor = .systemBlue
    serve { command in
        if command == "aside" { cover.setFrameOrigin(NSPoint(x: 950, y: 200)) }
        if command == "activate" {
            cover.setFrameOrigin(NSPoint(x: 40, y: 200))
            app.activate(ignoringOtherApps: true)
            cover.makeKeyAndOrderFront(nil)
        }
        guard command == "front" else { return }
        // macOS 14+ may decline activation, which left the cover behind the
        // target on a guest that had run other suites. This phase only tests
        // window ordering, so the cover is raised directly.
        cover.orderFrontRegardless()
        emit(["command": command])
    }
}

let sibling = makeWindow("Sibling", NSRect(x: 700, y: 140, width: 420, height: 300))
let target = makeWindow("Target", NSRect(x: 200, y: 160, width: 600, height: 420))

final class MenuAction: NSObject {
    @objc func openMenu(_ sender: NSButton) {
        let window = sender.window!
        window.title = "Menu opened"
        emit(["menu": window.windowNumber, "front": NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0])
        // Return from the accessibility action before starting menu tracking.
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) {
            let menu = NSMenu()
            for item in ["First action", "Second action", "Third action"] {
                menu.addItem(withTitle: item, action: nil, keyEquivalent: "")
            }
            let dismiss = Timer(timeInterval: 3, repeats: false) { _ in menu.cancelTracking() }
            RunLoop.main.add(dismiss, forMode: .common)
            menu.popUp(positioning: nil, at: NSPoint(x: -10, y: -10), in: sender)
        }
    }
}

let action = MenuAction()
let button = NSButton(title: "Show menu", target: action, action: #selector(MenuAction.openMenu))
button.frame = NSRect(x: 240, y: 190, width: 120, height: 40)
target.contentView!.addSubview(button)
let sheet = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 360, height: 160),
                     styleMask: [.titled], backing: .buffered, defer: false)
let child = NSWindow(contentRect: NSRect(x: 520, y: 260, width: 200, height: 140),
                     styleMask: [.titled], backing: .buffered, defer: false)
child.title = "Child"
child.isReleasedWhenClosed = false

serve { command in
    switch command {
    case "minimize": target.miniaturize(nil)
    case "restore": target.deminiaturize(nil)
    case "close": target.close()
    case "fullscreen":
        app.activate(ignoringOtherApps: true)
        target.makeKeyAndOrderFront(nil)
        target.toggleFullScreen(nil)
    case "sheet": target.beginSheet(sheet)
    case "endsheet": target.endSheet(sheet)
    case "child": target.addChildWindow(child, ordered: .above)
    case "unchild":
        target.removeChildWindow(child)
        child.orderOut(nil)
    case "sibling": sibling.orderFront(nil)
    case "target": target.orderFront(nil)
    default: break
    }
    emit(["command": command, "sheet": sheet.windowNumber, "child": child.windowNumber,
          "sheetVisible": sheet.isVisible, "childVisible": child.isVisible])
}
