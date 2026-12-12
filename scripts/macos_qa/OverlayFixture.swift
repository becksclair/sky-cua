// Synthetic windows for the overlay stacking checks. No input is posted.
//
//   OverlayFixture watch <out>        samples the on-screen window order
//   OverlayFixture Target <control>   a target window and a sibling
//   OverlayFixture Cover <control>    an unrelated window over the target
//
// Each process takes commands from <control>/<role>. Target: sheet, endsheet,
// child, unchild, sibling (raise the sibling), target (raise the target).
// Cover: front (raise the cover above every normal window).
import AppKit

let args = CommandLine.arguments
guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1", args.count == 3 else { exit(2) }

func emit(_ object: [String: Any], to handle: FileHandle = .standardOutput) {
    var data = try! JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
    data.append(0x0A)
    handle.write(data)
}

if args[1] == "watch" {
    // Front to back, every on-screen window at the normal level.
    FileManager.default.createFile(atPath: args[2], contents: nil)
    let out = FileHandle(forWritingAtPath: args[2])!
    Timer.scheduledTimer(withTimeInterval: 0.02, repeats: true) { _ in
        let rows = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID)
            as? [[String: Any]] ?? []
        let order = rows.filter { $0["kCGWindowLayer"] as? Int == 0 }.map { row in
            ["id": row["kCGWindowNumber"]!, "pid": row["kCGWindowOwnerPID"]!,
             "owner": row["kCGWindowOwnerName"] ?? "", "bounds": row["kCGWindowBounds"]!]
        }
        emit(["time": Date().timeIntervalSince1970, "order": order], to: out)
    }
    RunLoop.main.run()
}

let role = args[1]
let control = URL(fileURLWithPath: args[2], isDirectory: true)
let app = NSApplication.shared
app.setActivationPolicy(.regular)

func makeWindow(_ title: String, _ frame: NSRect) -> NSWindow {
    let window = NSWindow(contentRect: frame, styleMask: [.titled, .closable, .resizable],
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
    // Over the target's left edge, so the cursor at its centre stays uncovered.
    let cover = makeWindow("Cover", NSRect(x: 40, y: 200, width: 300, height: 300))
    serve { command in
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
let sheet = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 360, height: 160),
                     styleMask: [.titled], backing: .buffered, defer: false)
let child = NSWindow(contentRect: NSRect(x: 520, y: 260, width: 200, height: 140),
                     styleMask: [.titled], backing: .buffered, defer: false)
child.title = "Child"
child.isReleasedWhenClosed = false

serve { command in
    switch command {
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
