// Synthetic windows for desktop MCP tests. No input is posted by the fixture.
import AppKit
import ApplicationServices

let args = CommandLine.arguments
#if SIGNED_OBSERVATION
if args.count == 3 && args[1] == "pixels" { measureMarker(URL(fileURLWithPath: args[2])) }
guard args.count == 4 && ["Observation", "Cover"].contains(args[1]) else { exit(2) }
#else
guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }
#endif

func emit(_ object: [String: Any]) {
    let data = try! JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
    print(String(decoding: data, as: UTF8.self))
    fflush(stdout)
}

// Ignore tiny helper surfaces consistently in both snapshots and the trace.
func visibleWindows() -> [[String: Any]] {
    let rows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements],
                                         kCGNullWindowID) as! [[String: Any]]
    return rows.filter { row in
        guard let bounds = row["kCGWindowBounds"] as? [String: Double],
              let width = bounds["Width"], let height = bounds["Height"] else { return false }
        return width > 50 && height > 50
    }
}

// Independent of both the daemon's window list and its notion of focus.
func sample(at point: [Float]) -> [String: Any] {
    // NSScreen never notices a new display in a process without an NSApplication.
    var displays: UInt32 = 0
    CGGetActiveDisplayList(0, nil, &displays)
    var sample: [String: Any] = [
        "buttons": NSEvent.pressedMouseButtons,
        "modifiers": NSEvent.modifierFlags.intersection([.command, .control, .shift, .option]).rawValue,
        "front": NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0,
        "displays": displays,
        "windows": visibleWindows().map { row -> [String: Any] in
            return ["id": row["kCGWindowNumber"]!, "pid": row["kCGWindowOwnerPID"]!,
                    "alpha": row["kCGWindowAlpha"] ?? -1, "owner": row["kCGWindowOwnerName"] ?? "", "layer": row["kCGWindowLayer"]!,
                    "title": row["kCGWindowName"] ?? "", "bounds": row["kCGWindowBounds"]!]
        }
    ]
    if let point = CGEvent(source: nil)?.location {
        sample["pointer"] = [point.x, point.y]
    }
    if point.count == 2, AXIsProcessTrusted() {
        var hit: AXUIElement?
        let status = AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(),
                                                      point[0], point[1], &hit)
        sample["hitStatus"] = status.rawValue
        if let hit = hit {
            var pid: pid_t = 0
            AXUIElementGetPid(hit, &pid)
            sample["hit"] = pid
        }
    }
    return sample
}

if args[1] == "front" {
    let pid = Int32(args[2])!
    guard let target = NSRunningApplication(processIdentifier: pid),
          target.bundleIdentifier == "org.sky-cua.qa." + args[3] else { exit(3) }
    let status = AXUIElementSetAttributeValue(AXUIElementCreateApplication(pid),
                                              kAXFrontmostAttribute as CFString, kCFBooleanTrue)
    emit(["activation": status.rawValue])
    exit(0)
}
if args[1] == "sample" {
    emit(sample(at: args.dropFirst(2).map { Float($0)! }))
    exit(0)
}
// One JSON line for each request line, which is empty or "x y". Ends at EOF.
if args[1] == "sample-serve" {
    while let line = readLine() {
        // NSWorkspace keeps its last answer until the run loop delivers the
        // changes that happened since the previous request.
        while CFRunLoopRunInMode(.defaultMode, 0, true) == .handledSource {}
        emit(autoreleasepool { sample(at: line.split(separator: " ").map { Float($0)! }) })
    }
    exit(0)
}

// Reused guests keep the last trial's pointer. Warping posts no input event.
if args[1] == "park" {
    exit(CGWarpMouseCursorPosition(CGPoint(x: 10, y: 10)) == .success ? 0 : 4)
}

let role = args[1]
let control = URL(fileURLWithPath: args[2], isDirectory: true)
let app = NSApplication.shared
app.setActivationPolicy(.regular)

final class TestWindow: NSWindow {
    var label = ""
    var count = 0
    var editor: NSTextField?
    var text: NSTextView?
    var selections: [String] {
        (editor?.currentEditor() as? NSTextView)?.selectedRanges.map { NSStringFromRange($0.rangeValue) } ?? []
    }

    override func sendEvent(_ event: NSEvent) {
        if label == "Takeover" {
            let ns = clock_gettime_nsec_np(CLOCK_MONOTONIC)
            switch event.type {
            case .leftMouseDown, .leftMouseUp:
                let down = event.type == .leftMouseDown
                if !down { count += 1; title = "Released \(count)" }
                emit(["event": down ? "down" : "up", "ns": ns, "count": count])
                return
            case .flagsChanged:
                emit(["event": event.modifierFlags.contains(.shift) ? "shift" : "unshift", "ns": ns])
            case .keyDown, .keyUp:
                super.sendEvent(event)
                emit(["event": event.type == .keyDown ? "key" : "keyup", "ns": ns,
                      "length": editor?.currentEditor()?.string.utf16.count ?? -1])
                return
            default: break
            }
        }
        if event.type == .keyDown, (role == "Repl" || role == "Cover"),
           let mode = try? String(contentsOf: control.appendingPathComponent("plain-typing"), encoding: .utf8) {
            // Only synthetic fixture windows. Record delivery without storing key contents,
            // except for the fixed text that the focused one-line editor must never receive.
            let started = ProcessInfo.processInfo.systemUptime
            let active = app.isActive, key = app.keyWindow?.windowNumber ?? -1
            let length = editor?.currentEditor()?.string.utf16.count ?? -1
            var swallowed = false
            if mode == "swallow", label == "Repl", let editor, editor.isEditable, let field = editor.currentEditor() {
                swallowed = firstResponder === field
            }
            if !swallowed { super.sendEvent(event) }
            var row: [String: Any] = [
                "plain": label, "window": windowNumber, "uptime": started, "keyWindow": key,
                "active": active, "units": event.characters?.utf16.count ?? 0,
                "before": length, "after": editor?.currentEditor()?.string.utf16.count ?? -1,
                "field": editor?.stringValue.utf16.count ?? -1, "selections": selections
            ]
            if swallowed { row["swallowed"] = event.characters ?? "" }
            emit(row)
            return
        }
        if label == "Cover" && [.keyDown, .keyUp, .flagsChanged].contains(event.type) {
            emit(["key": event.keyCode, "flags": event.modifierFlags.rawValue])
        }
        if event.type == .leftMouseDown || event.type == .rightMouseDown {
            #if SIGNED_OBSERVATION
            let p = convertPoint(toScreen: event.locationInWindow)
            emit(["down": label, "point": [p.x, NSScreen.screens[0].frame.maxY - p.y]])
            #else
            emit(["down": label, "button": event.buttonNumber, "window": windowNumber])
            #endif
        }
        if role == "Repl" && event.type == .leftMouseDown {
            try! Data().write(to: control.appendingPathComponent("drag-started"))
        }
        if role == "Repl" && event.type == .leftMouseUp {
            emit(["release_x": event.locationInWindow.x, "window": windowNumber])
        }
        if role == "Repl", event.type == .keyDown,
           let delay = try? String(contentsOf: control.appendingPathComponent("redirect"), encoding: .utf8) {
            // Log every key on either window, then let it through. Only the
            // Return that moves focus stops here.
            emit(["typed": event.characters ?? "", "window": windowNumber,
                  "uptime": ProcessInfo.processInfo.systemUptime])
            if label == "Repl", event.keyCode == 36 {
                // A delay leaves the run loop free, so accessibility still
                // answers with this window until the focus really moves.
                if let seconds = Double(delay), seconds > 0 {
                    DispatchQueue.main.asyncAfter(deadline: .now() + seconds) { redirectFocus() }
                } else {
                    redirectFocus()
                }
                return
            }
        }
        if event.type == .keyDown && event.charactersIgnoringModifiers == "k" {
            count += 1
            title = "\(label) key \(count)"
            if role == "Repl" { emit(["key": label, "value": count]) }
            return
        }
        if event.type == .scrollWheel {
            emit(["wheel": label, "window": windowNumber])
        }
        super.sendEvent(event)
    }
}

func redirectFocus() {
    let before = app.keyWindow?.windowNumber ?? -1
    windows[0].makeKeyAndOrderFront(nil)
    emit(["redirect": windows[0].windowNumber, "keyBefore": before,
          "keyWindow": app.keyWindow?.windowNumber ?? -1,
          "uptime": ProcessInfo.processInfo.systemUptime])
}

final class Counter: NSButton {
    #if SIGNED_OBSERVATION
    override func draw(_ dirtyRect: NSRect) {
        guard title == "Count Observation" else { super.draw(dirtyRect); return }
        NSColor.magenta.setFill()
        bounds.fill()
        (title as NSString).draw(at: NSPoint(x: 12, y: 18), withAttributes: [.foregroundColor: NSColor.black])
    }
    #endif

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func rightMouseDown(with event: NSEvent) { increment() }

    @objc func increment() {
        let target = window as! TestWindow
        target.count += 1
        // Lets a checked press wait for its title until "publish".
        let hold = control.appendingPathComponent("hold-title").path
        if role != "Repl" || !FileManager.default.fileExists(atPath: hold) {
            target.title = "\(target.label) \(target.count)"
        }
        emit(["changed": target.label, "value": target.count, "window": target.windowNumber])
    }

    override func accessibilityLabel() -> String? {
        let prefix = role == "Observation" ? "observation-" : ""
        let marker = control.appendingPathComponent(prefix + "armed")
        if (role == "Slow" || title == "Delayed"), FileManager.default.fileExists(atPath: marker.path) {
            try! FileManager.default.moveItem(at: marker, to: control.appendingPathComponent(prefix + "waiting"))
            Thread.sleep(forTimeInterval: 5)
            try! Data().write(to: control.appendingPathComponent(prefix + "answered"))
        }
        return title
    }
}

// Click-to-edit, so the value setter can go away after an observation. Select
// All waits on the run loop while accessibility keeps reporting the old caret.
// A "replacement-drop" control file makes it ignore Select All ("select-all"),
// every key ("keys") or each key after a Return ("after-return").
final class HeldEditor: NSTextView {
    var held = false
    var chordEnded = false
    var returned = false
    var reads = [String]()
    var selections: [String] { selectedRanges.map { NSStringFromRange($0.rangeValue) } }

    // AppKit can change these while the text is not editable.
    override func accessibilityRole() -> NSAccessibility.Role? { .textArea }
    override func accessibilitySubrole() -> NSAccessibility.Subrole? { nil }
    override func isAccessibilityEnabled() -> Bool { true }

    override func becomeFirstResponder() -> Bool {
        isEditable = true
        return super.becomeFirstResponder()
    }

    func note(_ phase: String, _ extra: [String: Any] = [:]) {
        let state: [String: Any] = ["edit": phase, "text": string, "selections": selections,
                                    "uptime": ProcessInfo.processInfo.systemUptime]
        emit(state.merging(extra) { $1 })
    }

    override func accessibilitySelectedTextRanges() -> [NSValue]? {
        // Only reads after the whole chord can be waiting for its effect.
        if held && chordEnded { reads += selections }
        return super.accessibilitySelectedTextRanges()
    }

    override func flagsChanged(with event: NSEvent) {
        if held && !event.modifierFlags.contains(.command) { chordEnded = true }
        super.flagsChanged(with: event)
    }

    var drop: String {
        (try? String(contentsOf: control.appendingPathComponent("replacement-drop"), encoding: .utf8)) ?? ""
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        guard window?.firstResponder === self, event.modifierFlags.contains(.command),
              event.charactersIgnoringModifiers == "a" else {
            return super.performKeyEquivalent(with: event)
        }
        if drop == "select-all" {
            note("ignored")
            return true
        }
        note("hold")
        held = true
        DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(65)) {
            self.held = false
            self.note("release", ["reads": self.reads])
            self.selectAll(nil)
            self.note("selected")
        }
        return true
    }

    override func keyDown(with event: NSEvent) {
        let mode = drop
        if mode == "keys" || (mode == "after-return" && returned) {
            note("dropped", ["typed": event.characters ?? ""])
            return
        }
        note("key", ["typed": event.characters ?? ""])
        super.keyDown(with: event)
        returned = returned || event.keyCode == 36
        // When the edit was applied, on the clock the driver compares with its reply.
        emit(["applied": string.utf16.count, "uptime": ProcessInfo.processInfo.systemUptime])
    }
}

func makeWindow(_ name: String, frame: NSRect, show: Bool = true) -> TestWindow {
    let window = TestWindow(contentRect: frame, styleMask: [.titled, .closable, .resizable],
                            backing: .buffered, defer: false)
    window.label = name
    window.title = "\(name) 0"
    window.isReleasedWhenClosed = false
    window.tabbingMode = .disallowed
    let content = window.contentView!
    let button = Counter(title: "Count \(name)", target: nil, action: #selector(Counter.increment))
    button.target = button
    button.bezelStyle = .regularSquare
    button.frame = name == "Cover" ? content.bounds : NSRect(x: 60, y: 120, width: 200, height: 72)
    if name == "Cover" { button.autoresizingMask = [.width, .height] }
    content.addSubview(button)
    if role == "Repl" || role == "Takeover" {
        let editor = NSTextField(string: role == "Takeover" ? "" : "\(name) original")
        editor.setAccessibilityLabel("Edit \(name)")
        editor.frame = NSRect(x: 55, y: 48, width: 280, height: 28)
        content.addSubview(editor)
        window.editor = editor
    }
    if name == "Observation" {
        button.frame = NSRect(x: 312, y: 223, width: 168, height: 54)
        let delayed = Counter(title: "Delayed", target: nil, action: nil)
        delayed.frame = NSRect(x: 32, y: 35, width: 150, height: 48)
        content.addSubview(delayed)
        content.setAccessibilityChildren([button, delayed])
    }
    if show { window.makeKeyAndOrderFront(nil) }
    emit(["created": name, "window": window.windowNumber,
          "pid": ProcessInfo.processInfo.processIdentifier])
    return window
}

#if SIGNED_OBSERVATION
runSignedObservation()
#endif

let screen = NSScreen.screens[0].visibleFrame.insetBy(dx: 10, dy: 20)
let partial = NSRect(x: 25, y: 380, width: 385, height: 430)
var windows = [TestWindow]()
if role == "Target" || role == "Repl" {
    windows.append(makeWindow("Sibling", frame: NSRect(x: 220, y: 120, width: 420, height: 310)))
}
let frame = NSRect(x: 120, y: 120, width: 510, height: 330)
let cover = args.count > 3 && args[3] != "full" ? partial : screen
let main = makeWindow(role, frame: role == "Cover" ? cover : frame)
windows.append(main)
if role == "Takeover" {
    main.makeFirstResponder(main.editor)
    let display = main.screen!
    emit(["width": display.frame.width, "height": display.frame.height, "scale": display.backingScaleFactor])
}
// Opt-in: a real text view, where Return is an edit, with the caret inside its text.
@MainActor func addTextView(_ mode: String) {
    precondition(main.text == nil)
    let scroll = NSTextView.scrollableTextView()
    scroll.frame = NSRect(x: 55, y: 210, width: 280, height: 90)
    if mode == "replacement" {
        scroll.documentView = HeldEditor(frame: NSRect(origin: .zero, size: scroll.contentSize))
    }
    let text = scroll.documentView as! NSTextView
    text.isRichText = false
    text.enabledTextCheckingTypes = 0
    text.isAutomaticTextCompletionEnabled = false
    text.inlinePredictionType = .no
    text.setAccessibilityLabel("Multiline Repl")
    text.string = "start end"
    text.setSelectedRange(NSRange(location: 5, length: 0))
    main.contentView!.addSubview(scroll)
    main.text = text
    main.makeFirstResponder(text)
}
if role == "Repl", let mode = args.dropFirst(3).first, ["multiline", "replacement"].contains(mode) {
    MainActor.assumeIsolated { addTextView(mode) }
}
// The cover's run loop keeps sampling while the MCP call blocks the driver.
// Limit the trace to the two fixture processes and normal-layer windows.
if role == "Cover", args.count >= 5, let target = Int32(args[4]) {
    let owner = ProcessInfo.processInfo.processIdentifier
    let gestures = args.dropFirst(5).first == "gestures"
    let system = AXUIElementCreateSystemWide()
    // Keep sequential two-point hit-testing below verify_sampling's 0.2 s gap
    // ceiling without parking Cover's main run loop on off-main AX calls.
    AXUIElementSetMessagingTimeout(system, 0.04)
    _ = NotificationCenter.default.addObserver(forName: NSApplication.didResignActiveNotification,
                                                object: app, queue: nil) { _ in
        emit(["resigned": true, "time": Date().timeIntervalSince1970])
    }
    Timer.scheduledTimer(withTimeInterval: 0.01, repeats: true) { _ in
        let order = visibleWindows().compactMap { row -> Int? in
            guard let pid = row["kCGWindowOwnerPID"] as? Int32, pid == owner || pid == target,
                  row["kCGWindowLayer"] as? Int == 0 else { return nil }
            return row["kCGWindowNumber"] as? Int
        }
        let point = CGEvent(source: nil)!.location
        var tick: [String: Any] = [
            "order": order, "active": app.isActive, "buttons": NSEvent.pressedMouseButtons,
            "pointer": [point.x, point.y], "time": Date().timeIntervalSince1970
        ]
        if gestures,
           let data = try? Data(contentsOf: control.appendingPathComponent("gesture-points")),
           let points = try? JSONDecoder().decode([[Float]].self, from: data) {
            tick["front"] = NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0
            tick["hits"] = points.map { point -> Int32 in
                guard point.count >= 2 else { return 0 }
                var hit: AXUIElement?
                var pid: pid_t = 0
                if AXUIElementCopyElementAtPosition(system, point[0], point[1], &hit) == .success,
                   let hit {
                    AXUIElementGetPid(hit, &pid)
                }
                return pid
            }
        }
        emit(tick)
    }
}
app.activate()
let timer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { _ in
    let request = control.appendingPathComponent(role)
    guard let command = try? String(contentsOf: request, encoding: .utf8) else { return }
    try? FileManager.default.removeItem(at: request)
    if role == "Takeover", command == "before" || command == "after" {
        // Render the app's own content without launching a capture helper
        // or changing the window's activation or ordering.
        let view = main.contentView!
        let bitmap = view.bitmapImageRepForCachingDisplay(in: view.bounds)!
        view.cacheDisplay(in: view.bounds, to: bitmap)
        let png = bitmap.representation(using: .png, properties: [:])!
        emit(["snapshot": command, "active": app.isActive, "released": main.count,
              "length": main.editor?.currentEditor()?.string.utf16.count ?? -1])
        try! png.write(to: control.appendingPathComponent(command + ".png"), options: .atomic)
        return
    }
    if role == "Repl" {
        if command == "read" {
            if FileManager.default.fileExists(atPath: control.appendingPathComponent("plain-typing").path) {
                emit(["read": main.label, "selections": main.selections,
                      "uptime": ProcessInfo.processInfo.systemUptime])
            }
            let state = windows.map { window in
                [window.label, String(window.count), window.editor!.stringValue]
                    + (window.text.map { [$0.string, $0.selectedRanges.map { NSStringFromRange($0.rangeValue) }.joined(separator: " ")] } ?? [])
            }
            try! JSONSerialization.data(withJSONObject: state).write(
                to: control.appendingPathComponent("readback"), options: .atomic)
            return
        }
        if command == "multiline" {
            MainActor.assumeIsolated { addTextView(command) }
            return
        }
        if command == "publish" {
            main.title = "\(main.label) \(main.count)"
            return
        }
        if command == "withdraw" {
            // Focus another field, so that only a click can make this one editable.
            main.makeFirstResponder(main.editor)
            main.text!.isEditable = false
            return
        }
        if command == "sheet" {
            let sheet = TestWindow(contentRect: NSRect(x: 0, y: 0, width: 260, height: 120),
                                   styleMask: [.titled], backing: .buffered, defer: false)
            sheet.label = "Sheet"
            main.beginSheet(sheet)
            return
        }
        if command == "shift" {
            main.setFrameOrigin(NSPoint(x: main.frame.minX + 35, y: main.frame.minY))
            return
        }
    }
    if command == "full" {
        main.setFrame(main.frameRect(forContentRect: screen), display: true)
    } else if command == "partial" {
        main.setFrame(main.frameRect(forContentRect: partial), display: true)
    }
    main.level = command == "float" ? .floating : .normal
    main.makeKeyAndOrderFront(nil)
    app.activate()
    emit(["command": command, "active": app.isActive, "level": main.level.rawValue])
}
app.run()
