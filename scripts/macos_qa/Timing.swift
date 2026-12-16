// Disposable AppKit receiver. Emit event kinds, monotonic times and
// verified state changes only. Never print entered characters.
import AppKit
import Carbon

let args = CommandLine.arguments
guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }
@Sendable func ns() -> UInt64 { clock_gettime_nsec_np(CLOCK_MONOTONIC) }
@Sendable func emit(_ values: [String: Any]) {
    print(String(decoding: try! JSONSerialization.data(withJSONObject: values), as: UTF8.self))
    fflush(stdout)
}

func selectLayout(_ name: String) {
    let sourceID = "com.apple.keylayout." + name
    let filter = [kTISPropertyInputSourceID as String: sourceID] as CFDictionary
    let list = TISCreateInputSourceList(filter, true).takeRetainedValue() as! [TISInputSource]
    guard let source = list.first, TISEnableInputSource(source) == noErr,
          TISSelectInputSource(source) == noErr else { exit(3) }
    let current = TISCopyCurrentKeyboardInputSource().takeRetainedValue()
    guard CFEqual(source, current) else { exit(4) }
}
if args[1] == "select" {
    selectLayout(args[2])
    exit(0)
}
if args[1] == "front" {
    let app = NSRunningApplication(processIdentifier: Int32(args[2])!)!
    guard ["com.brave.Browser", "com.github.Electron"].contains(app.bundleIdentifier ?? "") else { exit(3) }
    let target = AXUIElementCreateApplication(app.processIdentifier)
    var windows: CFTypeRef?
    AXUIElementCopyAttributeValue(target, kAXWindowsAttribute as CFString, &windows)
    for window in windows as! [AXUIElement] {
        var title: CFTypeRef?
        AXUIElementCopyAttributeValue(window, kAXTitleAttribute as CFString, &title)
        if (title as? String)?.contains("SkyTarget") == true {
            AXUIElementPerformAction(window, kAXRaiseAction as CFString)
            AXUIElementSetAttributeValue(target, kAXFrontmostAttribute as CFString, kCFBooleanTrue)
            exit(0)
        }
    }
    exit(4)
}
if args[1] == "press" {
    let app = AXUIElementCreateApplication(Int32(args[2])!)
    var button: AXUIElement?
    guard AXUIElementCopyElementAtPosition(app, Float(args[3])!, Float(args[4])!, &button) == .success,
          let button else { exit(5) }
    let start = ns()
    guard AXUIElementPerformAction(button, kAXPressAction as CFString) == .success else { exit(6) }
    emit(["dispatch": start, "end": ns(), "posts": [], "held": false, "ms": NSNull()])
    exit(0)
}

let app = NSApplication.shared
let control = URL(fileURLWithPath: args[2]).appendingPathComponent("Timing")
var mode = ""
var count = 0
var cursor = 0
var entered = ""
var hoverAt: UInt64?
var dragged = false
var ready = false
var held: CGEvent?

func note(_ kind: String) {
    emit(["kind": kind, "ns": ns(), "count": count])
}

func effect() {
    count += 1
    window.title = "Timing \(count)"
    note("effect")
}

final class Pad: NSView, NSTextFieldDelegate {
    func controlTextDidChange(_ notification: Notification) {
        note(mode == "fallback" && peer.stringValue.isEmpty ? "cleared" : "wrong")
    }
    override var acceptsFirstResponder: Bool { true }
    override func resignFirstResponder() -> Bool {
        if mode == "budget" { note("lostFocus") }
        return super.resignFirstResponder()
    }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func mouseMoved(with event: NSEvent) {
        hoverAt = event.locationInWindow.x > 50 ? ns() : nil
        note("hover")
    }
    override func mouseDown(with event: NSEvent) {
        dragged = false
        note("d\(event.clickCount)")
        ready = hoverAt.map { ns() - $0 >= 22_000_000 } ?? false
        if mode == "hover" && !ready {
            note("early")
        }
    }
    override func mouseDragged(with event: NSEvent) {
        if event.locationInWindow.x >= 220 { dragged = true }
        note("move")
    }
    override func mouseUp(with event: NSEvent) {
        note("u\(event.clickCount)")
        switch mode {
        case "click": effect()
        case "double": if event.clickCount == 2 { effect() }
        case "hover": if ready { effect() }
        case "drag": if dragged { effect() }
        default: break
        }
    }
    override func scrollWheel(with event: NSEvent) {
        cursor += Int(-event.scrollingDeltaY)
        note("wheel")
        if cursor >= 12 { cursor = 0; effect() }
    }
    override func flagsChanged(with event: NSEvent) {
        note(event.modifierFlags.contains(.shift) ? "shift" : "release")
    }
    override func keyDown(with event: NSEvent) {
        note("key")
        if mode == "navigation" {
            if event.keyCode == 125 { cursor += 1 }
            if cursor == 2 && event.characters == "x" { effect() }
        } else if mode == "chord" && event.keyCode == 123 && event.modifierFlags.contains(.shift) {
            cursor += 1
            effect()
        } else if mode == "text" {
            entered += event.characters ?? ""
            if entered == "01234567890123456789界" { entered = ""; effect() }
        } else if mode == "literal" && event.characters == "e\u{301}界" {
            effect()
        } else if mode == "switch" {
            entered += event.characters ?? ""
            if entered == "01234567890123456789" {
                selectLayout("French")
                note("changed")
            }
            if entered == "01234567890123456789界" { effect() }
        } else if mode == "redirect" && event.characters == "01234567890123456789" {
            Thread.sleep(forTimeInterval: 0.045)
            precondition(window?.makeFirstResponder(peer) == true)
            note("redirect")
        } else if mode == "position" && event.keyCode == 0 && event.characters == "q" {
            effect()
        } else if (mode == "direct-a" && event.characters == "a") ||
                  (mode == "direct-w" && event.characters == "w") {
            effect()
        }
    }
    override func keyUp(with event: NSEvent) { note("up") }
    @objc func pressed() { note("press"); effect() }
}

app.setActivationPolicy(.regular)
let window = NSWindow(contentRect: NSRect(x: 96, y: 120, width: 460, height: 300),
                      styleMask: [.titled, .closable], backing: .buffered, defer: false)
let pad = Pad(frame: window.contentView!.bounds)
pad.setAccessibilityElement(true)
pad.setAccessibilityRole(.group)
pad.wantsLayer = true
pad.layer?.backgroundColor = NSColor.systemTeal.cgColor
window.contentView = pad
let press = NSButton(title: "Accept", target: pad, action: #selector(Pad.pressed))
press.frame = NSRect(x: 290, y: 64, width: 120, height: 42)
pad.addSubview(press)
// Report the value as non-settable only after observation, to exercise
// the focus, select-all and Backspace fallback in the real service.
final class Field: NSTextField {
    // AppKit otherwise changes the role to static text while the value
    // setter is unavailable. This is the same click-to-edit field.
    override func accessibilityRole() -> NSAccessibility.Role? { .textField }
    override func accessibilitySubrole() -> NSAccessibility.Subrole? { nil }
    override func accessibilityTitle() -> String? { nil }
    override func accessibilityLabel() -> String? { "Clear field" }

    override func mouseDown(with event: NSEvent) {
        note("field")
        isEditable = true
        super.mouseDown(with: event)
    }
}
let mainMenu = NSMenu()
let edit = mainMenu.addItem(withTitle: "Edit", action: nil, keyEquivalent: "")
let editMenu = NSMenu(title: "Edit")
editMenu.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
edit.submenu = editMenu
app.mainMenu = mainMenu
let peer = Field(frame: NSRect(x: 290, y: 120, width: 120, height: 24))
peer.setAccessibilityIdentifier("original")
pad.addSubview(peer)
peer.delegate = pad
window.acceptsMouseMovedEvents = true
window.title = "Timing 0"
window.makeKeyAndOrderFront(nil)
window.makeFirstResponder(pad)
app.activate()
final class ProtectedEditor: NSTextView {
    var divert = false
    override func isAccessibilityProtectedContent() -> Bool {
        let saved = super.isAccessibilityProtectedContent()
        if divert {
            divert = false
            precondition(window?.makeFirstResponder(pad) == true)
            note("divert")
        }
        return saved
    }
    override func keyDown(with event: NSEvent) {
        note("editorKey")
        super.keyDown(with: event)
    }
}
let editor = ProtectedEditor(frame: NSRect(x: 24, y: 190, width: 200, height: 44))
let timer = Timer.scheduledTimer(withTimeInterval: 0.02, repeats: true) { _ in
    guard let request = try? String(contentsOf: control, encoding: .utf8) else { return }
    mode = request
    cursor = 0
    entered = ""
    if request == "normal" {
        window.makeKeyAndOrderFront(nil)
        window.makeFirstResponder(pad)
        app.activate()
    }
    if request == "plainEditor" {
        editor.string = ""
        pad.addSubview(editor)
        editor.setAccessibilityProtectedContent(false)
        precondition(window.makeFirstResponder(editor))
    }
    if request == "divert" { editor.divert = true }
    if request == "protectEditor" {
        precondition(editor.string == "x")
        editor.string = ""
        editor.setAccessibilityProtectedContent(true)
        precondition(editor.accessibilitySubrole() != .secureTextField && window.firstResponder === editor)
        note("protected")
    }
    if request == "endEditor" {
        editor.divert = false
        note(editor.string.isEmpty ? "empty" : "wrong")
        window.makeFirstResponder(pad)
        editor.removeFromSuperview()
    }
    if request == "seed" { peer.stringValue = "replace" }
    if request == "budget" { precondition(window.firstResponder === pad) }
    if request == "checkBudget" {
        note(window.firstResponder === pad && peer.stringValue == "replace" ? "untouched" : "wrong")
    }
    if request == "fallback" || request == "replacePeer" { peer.isEditable = false }
    if request == "replacePeer" { peer.setAccessibilityIdentifier("other") }
    if request == "unchangedPeer" {
        note(peer.stringValue == "replace" ? "unchanged" : "wrong")
    }
    if request == "resetPeer" {
        peer.setAccessibilityIdentifier("original")
        peer.isEditable = true
        window.makeFirstResponder(pad)
        peer.stringValue = ""
    }
    if request == "checkPeer" {
        note(peer.stringValue.isEmpty ? "empty" : "wrong")
        window.makeFirstResponder(pad)
    }
    if request == "hold" {
        precondition(held == nil && !CGEventSource.flagsState(.combinedSessionState).contains(.maskShift))
        let source = CGEventSource(stateID: .hidSystemState)!
        let down = CGEvent(keyboardEventSource: source, virtualKey: 56, keyDown: true)!
        let up = CGEvent(keyboardEventSource: source, virtualKey: 56, keyDown: false)!
        down.flags = .maskShift
        up.flags = []
        held = up
        down.post(tap: .cghidEventTap)
    }
    if request == "release" {
        held?.post(tap: .cghidEventTap)
        held = nil
    }
    if request == "secure" { precondition(EnableSecureEventInput() == noErr) }
    if request == "unsecure" { precondition(DisableSecureEventInput() == noErr) }
    try! FileManager.default.removeItem(at: control)
}
app.run()
