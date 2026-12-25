// Synthetic windows for the overlay stacking checks. No input is posted.
//
//   OverlayFixture watch <out>        samples the on-screen window order
//   OverlayFixture Target <control>   a target window and a sibling
//   OverlayFixture Menu <control>     a target, sibling and custom window with
//                                     controls that log every callback
//   OverlayFixture Cover <control>    an unrelated window over the target
//
// Each window process takes commands from <control>/<role>.
// OverlayFixture pixels <directory> compares the two pairs of cursor crops.
import AppKit
import Carbon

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
        if command == "cover" {
            cover.setFrame(NSRect(x: 20, y: 80, width: 1000, height: 700), display: true)
            app.activate(ignoringOtherApps: true)
            cover.makeKeyAndOrderFront(nil)
        }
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

if role == "Menu" {
    func log(_ event: [String: Any]) {
        emit(event.merging(["time": Date().timeIntervalSince1970]) { first, _ in first })
    }

    // Counts clicks and advertises nothing to Accessibility.
    final class HitCounter: NSView {
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
        override func isAccessibilityElement() -> Bool { false }
        override func draw(_ dirtyRect: NSRect) { NSColor.systemOrange.setFill(); bounds.fill() }
        override func mouseDown(with event: NSEvent) { log(["effect": "hit", "window": window!.windowNumber]) }
    }

    final class Actions: NSObject {
        @objc func count(_ sender: NSButton) { log(["effect": "count", "window": sender.window!.windowNumber]) }
        @objc func menu(_ sender: NSButton) {
            log(["effect": "menu", "window": sender.window!.windowNumber])
            // Return from the accessibility action before tracking starts.
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.8) {
                let menu = NSMenu()
                for item in ["First action", "Second action", "Third action"] {
                    menu.addItem(withTitle: item, action: nil, keyEquivalent: "")
                }
                menu.popUp(positioning: nil, at: NSPoint(x: -10, y: -10), in: sender)
            }
        }
        @objc func command(_ sender: NSMenuItem) {
            log(["effect": sender.title, "window": app.keyWindow?.windowNumber ?? 0])
            if sender.title.hasPrefix("Make") {
                sender.title = sender.title == "Make Narrow" ? "Make Wide" : "Make Narrow"
            }
            if sender.title == "Grid" { sender.state = sender.state == .on ? .off : .on }
            if sender.title == "Ask…" {
                // A modal panel keeps the action from returning.
                let end = Timer(timeInterval: 2.5, repeats: false) { _ in app.stopModal() }
                RunLoop.main.add(end, forMode: .common)
                let alert = NSAlert()
                alert.messageText = "Synthetic question"
                alert.runModal()
            }
        }
    }

    let actions = Actions()
    let bar = NSMenu()
    func submenu(_ title: String, in menu: NSMenu, _ items: [String]) -> NSMenu {
        let below = NSMenu(title: title)
        menu.addItem(withTitle: title, action: nil, keyEquivalent: "").submenu = below
        for item in items {
            below.addItem(withTitle: item, action: #selector(Actions.command), keyEquivalent: "").target = actions
        }
        return below
    }
    _ = submenu("OverlayFixture", in: bar, ["About"])
    let tools = submenu("Tools", in: bar, ["Make Narrow", "Grid", "Ask…"])
    tools.item(withTitle: "Grid")!.state = .on
    tools.item(withTitle: "Grid")!.keyEquivalent = "g"
    tools.addItem(.separator())
    tools.addItem(withTitle: "Locked", action: nil, keyEquivalent: "")
    _ = submenu("Sizes", in: tools, ["Small"])
    app.mainMenu = bar
    NotificationCenter.default.addObserver(forName: NSTextView.didChangeSelectionNotification, object: nil,
                                           queue: nil) { note in
        let text = note.object as! NSTextView
        log(["effect": "text", "caret": text.selectedRange().location, "window": text.window?.windowNumber ?? 0])
    }
    func controls(_ title: String, _ frame: NSRect, _ style: NSWindow.StyleMask) -> NSWindow {
        let window = NSWindow(contentRect: frame, styleMask: style, backing: .buffered, defer: false)
        window.title = title
        window.isReleasedWhenClosed = false
        window.tabbingMode = .disallowed
        let content = window.contentView!
        let count = NSButton(title: "Count", target: actions, action: #selector(Actions.count))
        count.frame = NSRect(x: 60, y: 60, width: 120, height: 40)
        let context = NSMenu(title: "Context")
        context.addItem(withTitle: "Tag", action: #selector(Actions.command), keyEquivalent: "").target = actions
        count.menu = context
        let menu = NSButton(title: "Show menu", target: actions, action: #selector(Actions.menu))
        menu.frame = NSRect(x: 220, y: 60, width: 120, height: 40)
        let popup = NSPopUpButton(frame: NSRect(x: 380, y: 60, width: 120, height: 40), pullsDown: false)
        popup.addItems(withTitles: ["One", "Two", "Three"])
        let text = NSTextView(frame: NSRect(x: 220, y: 160, width: 280, height: 80))
        text.string = "Click places the caret"
        text.font = .systemFont(ofSize: 24)
        for view in [count, menu, popup, text] { content.addSubview(view) }
        window.orderFront(nil)
        emit(["created": title, "window": window.windowNumber, "pid": ProcessInfo.processInfo.processIdentifier])
        return window
    }
    let titled: NSWindow.StyleMask = [.titled, .closable, .miniaturizable, .resizable]
    // It lies above and left of the others, where a click that makes one of
    // them key must not reach it.
    let sibling = controls("Sibling", NSRect(x: 40, y: 610, width: 560, height: 120), titled)
    sibling.contentView!.addSubview(HitCounter(frame: NSRect(x: 0, y: 0, width: 560, height: 120)))
    let target = controls("Target", NSRect(x: 160, y: 200, width: 600, height: 360), titled)
    target.contentView!.addSubview(HitCounter(frame: NSRect(x: 60, y: 160, width: 120, height: 80)))
    // Its content reaches under the title bar, where the activation point lies.
    let custom = controls("Custom", NSRect(x: 220, y: 240, width: 600, height: 360), titled.union(.fullSizeContentView))
    custom.titlebarAppearsTransparent = true
    let strip = HitCounter(frame: NSRect(x: 0, y: 300, width: 600, height: 60))
    custom.contentView!.addSubview(strip)

    _ = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .leftMouseUp]) { event in
        log(["event": event.type == .leftMouseDown ? "down" : "up", "window": event.windowNumber,
             "point": [event.locationInWindow.x, event.locationInWindow.y]])
        return event
    }
    NotificationCenter.default.addObserver(forName: NSMenu.didBeginTrackingNotification, object: nil, queue: nil) { note in
        let menu = note.object as! NSMenu
        log(["tracking": true])
        if menu.title == "Context" { return }
        let dismiss = Timer(timeInterval: 1.5, repeats: false) { _ in menu.cancelTracking() }
        RunLoop.main.add(dismiss, forMode: .common)
    }
    NotificationCenter.default.addObserver(forName: NSMenu.didEndTrackingNotification, object: nil, queue: nil) { _ in
        log(["tracking": false])
    }

    serve { command in
        let command = command.split(separator: " ")
        let window = command[0] == "Custom" ? custom : target
        let buttons = window.contentView!.subviews.compactMap { $0 as? NSButton }
        switch command[1] {
        case "behind":
            // Leave the other windows behind it, and the sibling above.
            window.orderFront(nil)
            sibling.orderFront(nil)
        case "overlap":
            // The application-wide AX hit test now sees the sibling at the pop-up.
            sibling.setFrameOrigin(NSPoint(x: window.frame.minX + 80, y: window.frame.minY + 20))
            sibling.orderFront(nil)
        case "edge":
            let screen = window.screen!.visibleFrame
            window.setFrameTopLeftPoint(NSPoint(x: screen.minX, y: screen.maxY))
        case "secure": EnableSecureEventInput()
        case "insecure": DisableSecureEventInput()
        case "count": buttons[0].performClick(nil)
        case "menu": buttons[1].performClick(nil)
        case "popup": buttons[2].performClick(nil)
        default: break
        }
        log(["command": command.joined(separator: " ")])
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
