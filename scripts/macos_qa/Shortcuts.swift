import AppKit
import ApplicationServices
import WebKit

guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }
let args = CommandLine.arguments
// A covered WKWebView can expose focus in its document even when the
// application's AXFocusedUIElement has no value. Follow only the fixture's
// exact visible window and single text area, without reading editor text.
func webEditor(_ owner: AXUIElement, _ pid: Int32, _ number: Int) -> AXUIElement {
    func read(_ element: AXUIElement, _ attribute: String) -> CFTypeRef {
        var object: CFTypeRef?
        let status = AXUIElementCopyAttributeValue(element, attribute as CFString, &object)
        guard status == .success, let object else {
            FileHandle.standardError.write(Data("Reading \(attribute) failed: \(status.rawValue)\n".utf8))
            exit(6)
        }
        return object
    }
    let rows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements],
                                         kCGNullWindowID) as! [[String: Any]]
    guard let row = rows.first(where: { $0["kCGWindowNumber"] as? Int == number }),
          row["kCGWindowOwnerPID"] as? Int32 == pid, row["kCGWindowLayer"] as? Int == 0,
          let alpha = row["kCGWindowAlpha"] as? Double, alpha > 0,
          let title = row["kCGWindowName"] as? String, title.hasPrefix("Editor "),
          let windows = read(owner, "AXWindows") as? [AXUIElement], windows.count == 2 else { exit(7) }
    let matches = windows.filter { read($0, "AXTitle") as? String == title }
    guard matches.count == 1 else { exit(8) }
    // The projected tree can omit raw WebKit containers. Search the
    // complete window, counting documents separately from native editors.
    var visited = 0, documents = 0
    var incomplete = false
    var editors: [AXUIElement] = []
    func visit(_ node: AXUIElement, _ depth: Int, inPage: Bool) {
        visited += 1
        guard visited <= 64, depth <= 12,
              let role = read(node, "AXRole") as? String else { exit(9) }
        let document = role == "AXWebArea"
        if document { documents += 1 }
        if inPage && role == "AXTextArea" { editors.append(node) }
        var object: CFTypeRef?
        let key = kAXChildrenAttribute as CFString
        let status = AXUIElementCopyAttributeValue(node, key, &object)
        if status == .attributeUnsupported { return }
        guard status == .success, let children = object as? [AXUIElement],
              children.count <= 64 - visited else {
            // Some AppKit leaves report no value instead of an empty array.
            // Confirm an empty child list independently. This never applies
            // to the protected-content flag.
            var count: CFIndex = -1
            let result = AXUIElementGetAttributeValueCount(node, key, &count)
            if status == .noValue && result == .success && count == 0 { return }
            let known = ["AXWebArea", "AXTextArea", "AXGroup", "AXScrollArea", "AXButton", "AXStaticText"]
            let kind = known.contains(role) ? role : "other"
            let failure = "Incomplete \(kind) at depth \(depth), children \(status.rawValue), count \(count) (\(result.rawValue))\n"
            FileHandle.standardError.write(Data(failure.utf8))
            incomplete = true
            return
        }
        for child in children { visit(child, depth + 1, inPage: inPage || document) }
    }
    visit(matches[0], 0, inPage: false)
    guard !incomplete, documents == 1, editors.count == 1 else {
        FileHandle.standardError.write(Data("Found \(documents) documents and \(editors.count) text areas in \(visited) nodes\n".utf8))
        exit(10)
    }
    let editor = editors[0]
    guard read(editor, "AXFocused") as? Bool == true,
          read(editor, "AXEnabled") as? Bool == true else { exit(11) }
    return editor
}

if args[1] == "protection" || args[1] == "web-protection" {
    // Read the same synthetic editor from outside its process. Never request its text.
    let pid = Int32(args[2])!
    let owner = AXUIElementCreateApplication(pid)
    let field: AXUIElement
    if args[1] == "web-protection" {
        field = webEditor(owner, pid, Int(args[3])!)
    } else {
        var focused: CFTypeRef?
        guard AXUIElementCopyAttributeValue(owner, kAXFocusedUIElementAttribute as CFString, &focused) == .success else { exit(3) }
        field = focused as! AXUIElement
    }
    var role: CFTypeRef?
    var subrole: CFTypeRef?
    var flag: CFTypeRef?
    guard AXUIElementCopyAttributeValue(field, kAXRoleAttribute as CFString, &role) == .success,
          role as? String == kAXTextAreaRole else { exit(4) }
    let substatus = AXUIElementCopyAttributeValue(field, kAXSubroleAttribute as CFString, &subrole)
    guard [.success, .noValue, .attributeUnsupported].contains(substatus),
          subrole as? String != kAXSecureTextFieldSubrole else { exit(5) }
    let key = NSAccessibility.Attribute.containsProtectedContent.rawValue
    let status = AXUIElementCopyAttributeValue(field, key as CFString, &flag)
    var state = "error"
    if status == .attributeUnsupported { state = "unsupported" }
    if status == .noValue { state = "empty" }
    if status == .success, let flag, CFGetTypeID(flag) == CFBooleanGetTypeID() {
        state = (flag as! Bool) ? "protected" : "unprotected"
    }
    var report: [String: Any] = ["state": state, "status": status.rawValue]
    if args[1] == "web-protection" {
        // The document may expose a focused field while the application
        // reports no focus. This separate sample cannot identify the exact
        // check that caused a refusal in the service.
        var focused: CFTypeRef?
        let result = AXUIElementCopyAttributeValue(owner, kAXFocusedUIElementAttribute as CFString, &focused)
        let matches = result == .success && focused.map { CFEqual(field, $0) } == true
        report["applicationFocus"] = ["status": result.rawValue, "sameEditor": matches] as [String: Any]
        var names: CFArray?
        let listed = AXUIElementCopyAttributeNames(field, &names)
        let attributes = names as? [String]
        report["attributeCatalog"] = [
            "status": listed.rawValue, "count": attributes?.count ?? 0,
            "listsProtection": attributes?.contains(key) == true,
            "listsRole": attributes?.contains(kAXRoleAttribute) == true
        ] as [String: Any]
    }
    log(report)
    exit(0)
}
let control = URL(fileURLWithPath: args[2], isDirectory: true)
let app = NSApplication.shared
app.setActivationPolicy(.regular)

func log(_ object: [String: Any]) {
    print(String(decoding: try! JSONSerialization.data(withJSONObject: object), as: UTF8.self))
    fflush(stdout)
}

// Query the cover synchronously. A fast AX write can fit between its timer ticks.
func shieldIsKey(_ pid: Int32) -> Bool {
    var window: CFTypeRef?
    var title: CFTypeRef?
    guard AXUIElementCopyAttributeValue(AXUIElementCreateApplication(pid), kAXFocusedWindowAttribute as CFString, &window) == .success,
          AXUIElementCopyAttributeValue(window as! AXUIElement, kAXTitleAttribute as CFString, &title) == .success else { return false }
    return title as? String == "Shield"
}

final class Editor: NSTextView {
    var label = ""
    var effects = 0
    var redirectOnLine = false
    var protectOnLine = false
    // Keep callback logging independent of AppKit's active AX setter.
    // The test reads the real flag separately from inside and outside the app.
    var protectedForTrial = false {
        didSet { setAccessibilityProtectedContent(protectedForTrial) }
    }
    var lineReads = 0

    override func accessibilityInsertionPointLineNumber() -> Int {
        let saved = super.accessibilityInsertionPointLineNumber()
        lineReads += 1
        if protectOnLine && lineReads == 2 {
            protectOnLine = false
            protectedForTrial = true
        }
        if redirectOnLine {
            if lineReads == 2 {
                redirectOnLine = false
                precondition(window?.makeFirstResponder(editors[3]) == true)
            }
            log(["lineRead": lineReads, "time": Date().timeIntervalSince1970])
        }
        return saved
    }

    var redirectOnRead = ""
    var reads = 0

    func protect() {
        protectedForTrial = true
        log(["protect": true, "time": Date().timeIntervalSince1970])
    }

    override func accessibilityValue() -> String? {
        if protectedForTrial {
            log(["protectedRead": true, "time": Date().timeIntervalSince1970])
            return nil
        }
        let saved = super.accessibilityValue()
        if !redirectOnRead.isEmpty {
            reads += 1
            log(["valueRead": reads, "time": Date().timeIntervalSince1970])
            if redirectOnRead != "count-reads" && reads == (redirectOnRead == "suffix" ? 4 : 2) {
                let mode = redirectOnRead
                redirectOnRead = ""
                switch mode {
                case "late-peer": windows[0].makeKey()
                case "late-selection": setSelectedRange(NSRange(location: 0, length: 1))
                default: precondition(window?.makeFirstResponder(editors[3]) == true)
                }
                try! Data(String(reads).utf8).write(to: control.appendingPathComponent("read-redirect"), options: .atomic)
            }
        }
        return saved
    }

    override func insertText(_ value: Any, replacementRange: NSRange) {
        super.insertText(value, replacementRange: replacementRange)
        record("insert")
        let marker = control.appendingPathComponent("insert-started")
        if !FileManager.default.fileExists(atPath: marker.path) {
            try! Data().write(to: marker, options: .atomic)
            if let mode = try? String(contentsOf: control.appendingPathComponent("insert-mode"), encoding: .utf8) {
                switch mode {
                case "redirect": window!.makeFirstResponder(editors[3])
                case "protect-prefix": protect()
                case "delay": Thread.sleep(forTimeInterval: 0.6)
                default: break
                }
            }
        }
    }

    override func moveToEndOfDocument(_ sender: Any?) {
        super.moveToEndOfDocument(sender)
        record(sender is NSMenuItem ? "end" : "responder-end")
    }

    override func moveToBeginningOfDocument(_ sender: Any?) {
        super.moveToBeginningOfDocument(sender)
        record(sender is NSMenuItem ? "start" : "responder-start")
    }

    override func selectAll(_ sender: Any?) {
        super.selectAll(sender)
        record("menu")
    }

    func delaySelection() {
        if let mode = try? String(contentsOf: control.appendingPathComponent("delay"), encoding: .utf8) {
            try! Data().write(to: control.appendingPathComponent("selection-started"), options: .atomic)
            Thread.sleep(forTimeInterval: mode == "interrupt" ? 0.5 : 1.6)
        }
    }

    override func setAccessibilitySelectedTextRange(_ range: NSRange) {
        delaySelection()
        super.setAccessibilitySelectedTextRange(range)
        record("select")
    }

    override func doCommand(by selector: Selector) {
        delaySelection()
        super.doCommand(by: selector)
        record(NSStringFromSelector(selector))
    }

    func record(_ action: String) {
        let time = Date().timeIntervalSince1970
        effects += 1
        if protectedForTrial {
            log(["time": time, "protectedEffect": effects, "action": action])
            return
        }
        let range = selectedRange()
        window!.title = "\(label) \(effects) \(range.location):\(range.length)"
        // A fast AX write can fit between two ticks of the cover's timer.
        let point = CGEvent(source: nil)!.location
        let rows = CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID) as! [[String: Any]]
        let shield = try? String(contentsOf: control.appendingPathComponent("shield-pid"), encoding: .utf8)
        let shieldKey = shield.flatMap { Int32($0) }.map(shieldIsKey) ?? false
        log(["shieldKey": shieldKey, "time": time, "action": action, "editor": label, "count": effects, "window": window!.windowNumber,
             "range": [range.location, range.length], "text": string,
             "front": NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0,
             "buttons": NSEvent.pressedMouseButtons,
             "modifiers": NSEvent.modifierFlags.intersection([.command, .option, .control, .shift]).rawValue,
             "pointer": [point.x, point.y], "order": rows.compactMap { $0["kCGWindowNumber"] as? Int }])
    }
}

// Count pairs inside the two fixture windows. Never log the key itself.
final class TestWindow: NSWindow {
    override func sendEvent(_ event: NSEvent) {
        if (event.type == .keyDown || event.type == .keyUp)
           && FileManager.default.fileExists(atPath: control.appendingPathComponent("insert-mode").path) {
            log(["pair": event.type == .keyDown ? "down" : "up",
                 "time": Date().timeIntervalSince1970, "window": windowNumber])
        }
        super.sendEvent(event)
        if event.type == .keyUp,
           (try? String(contentsOf: control.appendingPathComponent("insert-mode"), encoding: .utf8)) == "peer" {
            windows[0].makeKey()
        }
    }
}

let bar = NSMenu()
let edit = NSMenu(title: "Edit")
edit.autoenablesItems = false
bar.addItem(withTitle: "Shortcuts", action: nil, keyEquivalent: "").submenu = NSMenu()
bar.addItem(withTitle: "Edit", action: nil, keyEquivalent: "").submenu = edit
let select = edit.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
let arrow = String(UnicodeScalar(NSDownArrowFunctionKey)!)
let end = edit.addItem(withTitle: "Document End", action: #selector(NSResponder.moveToEndOfDocument(_:)), keyEquivalent: arrow)
let upArrow = String(UnicodeScalar(NSUpArrowFunctionKey)!)
let start = edit.addItem(withTitle: "Document Start", action: #selector(NSResponder.moveToBeginningOfDocument(_:)), keyEquivalent: upArrow)
app.mainMenu = bar
var windows: [NSWindow] = []
var editors: [Editor] = []
for (name, x) in [("Peer", 215), ("Editor", 115)] {
    let win = TestWindow(contentRect: NSRect(x: x, y: 170, width: 420, height: 245),
                       styleMask: [.titled, .closable], backing: .buffered, defer: false)
    win.title = name + " 0"
    win.tabbingMode = .disallowed
    for i in 0...1 {
        let view = Editor(frame: NSRect(x: 20, y: 130 - i * 100, width: 375, height: 85))
        view.label = i == 0 ? name : name + "Other"
        view.string = "sky🌙text"
        view.setSelectedRange(NSRange(location: 5, length: 0))
        win.contentView!.addSubview(view)
        editors.append(view)
    }
    win.makeKeyAndOrderFront(nil)
    win.makeFirstResponder(editors[editors.count - 2])
    windows.append(win)
}
app.activate()
var changeOnActivation: String?
_ = NotificationCenter.default.addObserver(forName: NSApplication.didBecomeActiveNotification,
                                            object: app, queue: nil) { _ in
    guard let change = changeOnActivation else { return }
    changeOnActivation = nil
    switch change {
    case "redirect": precondition(windows[1].makeFirstResponder(editors[3]))
    case "reselect": editors[2].setSelectedRange(NSRange(location: 0, length: 1))
    case "rebind": end.keyEquivalentModifierMask = .option
    case "deactivate-item": end.isEnabled = false
    default: fatalError("Unknown activation change")
    }
    log(["activated": change])
}
// Only the strict WebKit refusal control creates a web view.
var web: WKWebView?
let timer = Timer.scheduledTimer(withTimeInterval: 0.04, repeats: true) { _ in
    let request = control.appendingPathComponent("Shortcuts")
    guard let command = try? String(contentsOf: request, encoding: .utf8) else { return }
    switch command {
    case "protect", "protect-on-read":
        let editor = editors[2]
        editor.lineReads = 0
        if command == "protect" {
            editor.protectedForTrial = true
        } else {
            editor.protectOnLine = true
        }
    case "protection-state":
        let editor = editors[2]
        let state: [String: Any] = [
            "protected": editor.isAccessibilityProtectedContent(),
            "focused": windows[1].firstResponder === editor,
            "unchanged": editor.selectedRange() == NSRange(location: 5, length: 0),
            "lineReads": editor.lineReads,
        ]
        try! JSONSerialization.data(withJSONObject: state).write(
            to: control.appendingPathComponent("protection-state.json"), options: .atomic)
    case "ctrl-getter":
        editors[2].lineReads = 0
        editors[2].redirectOnLine = true
    case "web":
        let host = windows[1].contentView!
        let view = WKWebView(frame: host.bounds)
        web = view
        host.addSubview(view)
        windows[1].makeFirstResponder(view)
        view.loadHTMLString("""
            <textarea id="test" aria-label="Web editor" autofocus>sample</textarea>
            <script>
              test.focus()
              test.setSelectionRange(2, 2)
              window.visibleEditor = () => {
                const r = test.getBoundingClientRect()
                return document.querySelectorAll("textarea").length === 1 && !window.frames.length &&
                  test.checkVisibility({checkOpacity:true, checkVisibilityCSS:true}) &&
                  document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2) === test
              }
              window.changed = false
              document.onselectionchange = () => {
                if (test.selectionStart !== 2 || test.selectionEnd !== 2) window.changed = true
              }
            </script>
        """, baseURL: nil)
    case "web-check":
        web!.evaluateJavaScript("window.visibleEditor() && document.activeElement === test && test.selectionStart === 2 && test.selectionEnd === 2 && !window.changed") { result, _ in
            if result as? Bool == true {
                try! Data().write(to: control.appendingPathComponent("web-unchanged"), options: .atomic)
            }
        }
    case "read-timeout":
        try! FileManager.default.removeItem(at: request)
        Thread.sleep(forTimeInterval: 2)
        return
    case "select-missing": edit.removeItem(select)
    case "disable": select.isEnabled = false
    case "duplicate": edit.addItem(withTitle: "Other", action: select.action, keyEquivalent: "a")
    case "custom":
        let item = edit.addItem(withTitle: "Custom", action: select.action, keyEquivalent: "a")
        item.keyEquivalentModifierMask = .control
    case "count-reads", "late", "late-peer", "late-selection", "suffix":
        editors[2].reads = 0
        editors[2].redirectOnRead = command
    case "explicit":
        editors[2].protect()
    case "editor-key":
        if editors[2].protectedForTrial {
            editors[2].protectedForTrial = false
        }
        editors[2].redirectOnRead = ""
        windows[1].makeKeyAndOrderFront(nil)
    case "focus": windows[1].makeFirstResponder(editors[3])
    case "end-disabled": end.isEnabled = false
    case "end-duplicate": edit.addItem(withTitle: "Other", action: end.action, keyEquivalent: arrow)
    case "end-custom": end.action = #selector(NSResponder.moveToBeginningOfDocument(_:))
    case "end-modifier": end.keyEquivalentModifierMask = .option
    case "start-disabled": start.isEnabled = false
    case "start-duplicate": edit.addItem(withTitle: "Other", action: start.action, keyEquivalent: upArrow)
    case "start-custom": start.action = #selector(NSResponder.moveToEndOfDocument(_:))
    case "start-modifier": start.keyEquivalentModifierMask = .option
    case "start-missing": edit.removeItem(start)
    case "protected": editors[2].setAccessibilitySubrole(.secureTextField)
    case "multiline", "multiline-caret":
        editors[2].string = "one 🌙\ntwo\nthree"
        // The selection spans a surrogate pair and a line break.
        let selected = command == "multiline" ? NSRange(location: 2, length: 8) : NSRange(location: 13, length: 0)
        editors[2].setSelectedRange(selected)
    case "at-start": editors[2].setSelectedRange(NSRange(location: 0, length: 0))
    case "at-end": editors[2].setSelectedRange(NSRange(location: 9, length: 0))
    case "redirect", "reselect", "rebind", "deactivate-item":
        editors[2].setSelectedRange(NSRange(location: 2, length: 1))
        changeOnActivation = command
    case "large":
        for i in 0..<520 { edit.addItem(withTitle: "Extra \(i)", action: nil, keyEquivalent: "") }
    case "selected": editors[2].setSelectedRange(NSRange(location: 0, length: 9))
    case "rename": select.title = "Other"
    case "sheet", "modal":
        let panel = NSPanel(contentRect: NSRect(x: 150, y: 310, width: 240, height: 110),
                            styleMask: .titled, backing: .buffered, defer: false)
        if command == "sheet" {
            let editor = Editor(frame: panel.contentView!.bounds)
            editor.label = "Sheet"
            editor.string = "sky🌙text"
            panel.contentView = editor
            windows[1].beginSheet(panel)
            precondition(panel.makeFirstResponder(editor))
        } else {
            panel.title = "Blocking dialog"
            panel.makeKeyAndOrderFront(nil)
            DispatchQueue.main.async { app.runModal(for: panel) }
        }
    case "sheet-focus": precondition(windows[1].attachedSheet?.firstResponder is Editor)
    case "normal", "reset":
        select.title = "Select All"
        select.isEnabled = true
        end.isEnabled = true
        end.action = #selector(NSResponder.moveToEndOfDocument(_:))
        end.keyEquivalentModifierMask = .command
        start.isEnabled = true
        start.action = #selector(NSResponder.moveToBeginningOfDocument(_:))
        start.keyEquivalentModifierMask = .command
        for item in edit.items where item !== select && item !== end && item !== start { edit.removeItem(item) }
        if select.menu == nil { edit.addItem(select) }
        if start.menu == nil { edit.addItem(start) }
        if editors[2].accessibilitySubrole() == .secureTextField {
            // The service keeps refusing an element that was a password field.
            let fresh = Editor(frame: editors[2].frame)
            fresh.label = editors[2].label
            fresh.effects = editors[2].effects
            editors[2].superview!.replaceSubview(editors[2], with: fresh)
            editors[2] = fresh
        }
        editors[2].redirectOnLine = false
        editors[2].protectOnLine = false
        if editors[2].isAccessibilityProtectedContent() {
            editors[2].protectedForTrial = false
        }
        editors[2].string = "sky🌙text"
        windows[1].makeFirstResponder(editors[2])
        editors[2].setSelectedRange(NSRange(location: 5, length: 0))
    default: fatalError("Unknown fixture command")
    }
    try! FileManager.default.removeItem(at: request)
}
app.run()
