// Independent AppKit state and callback ledger for the installed indexed-action suite.
import AppKit

guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }
let directory = URL(fileURLWithPath: CommandLine.arguments[2], isDirectory: true)
// Report another AXFocusedWindow while the old first responder stays put.
final class IndexedApp: NSApplication {
    var deletes = 0
    override func sendEvent(_ event: NSEvent) {
        if event.type == .keyUp && event.keyCode == 51 { deletes += 1 }
        super.sendEvent(event)
    }
    var changedWindow: NSWindow?
    var changedReads = 0
    override func accessibilityFocusedWindow() -> Any? {
        if let changedWindow {
            changedReads += 1
            return changedWindow
        }
        return super.accessibilityFocusedWindow()
    }
}
let app = IndexedApp.shared as! IndexedApp
app.setActivationPolicy(.regular)
let menu = NSMenu()
let edit = menu.addItem(withTitle: "Edit", action: nil, keyEquivalent: "")
edit.submenu = NSMenu(title: "Edit")
edit.submenu!.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
app.mainMenu = menu

func emit(_ event: String, _ window: NSWindow, _ tag: Int) {
    let row: [String: Any] = ["event": event, "window": window.windowNumber, "tag": tag,
                              "ns": clock_gettime_nsec_np(CLOCK_MONOTONIC)]
    print(String(decoding: try! JSONSerialization.data(withJSONObject: row), as: UTF8.self))
    fflush(stdout)
}

final class Key: NSButton, NSMenuDelegate {
    var delay = false
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    @objc func pressed() {
        emit("press", window!, tag)
        if delay {
            try! Data().write(to: directory.appendingPathComponent("callback"))
            Thread.sleep(forTimeInterval: 1.6)
        }
    }
    override func accessibilityPerformShowMenu() -> Bool {
        let options = NSMenu()
        options.addItem(withTitle: "Synthetic option", action: nil, keyEquivalent: "")
        options.delegate = self
        // Let AX return before entering AppKit's nested menu tracking loop.
        RunLoop.main.perform { [self] in
            options.popUp(positioning: nil, at: .zero, in: self)
        }
        return true
    }
    func menuWillOpen(_ menu: NSMenu) {
        let timer = Timer(timeInterval: 0.25, target: self, selector: #selector(checkMenu),
                          userInfo: menu, repeats: false)
        RunLoop.main.add(timer, forMode: .eventTracking)
        RunLoop.main.add(timer, forMode: .common)
    }
    @objc func checkMenu(_ timer: Timer) {
        if NSApp.windows.contains(where: {
            $0.isVisible && $0.level == .popUpMenu && $0.frame.width > 40
        }) {
            emit("menu", window!, tag)
        }
        (timer.userInfo as! NSMenu).cancelTracking()
    }
}

final class Adjust: NSButton {
    override func accessibilityPerformPick() -> Bool { emit("pick", window!, tag); return true }
    override func accessibilityPerformIncrement() -> Bool { emit("increment", window!, tag); return true }
    override func accessibilityPerformDecrement() -> Bool { emit("decrement", window!, tag); return true }
}

// A click-to-edit field keeps the same identity when its setter goes away.
final class Field: NSTextField, NSTextFieldDelegate {
    var clicks = 0
    var clears = 0
    override func accessibilityRole() -> NSAccessibility.Role? { .textField }
    override func accessibilitySubrole() -> NSAccessibility.Subrole? { nil }
    override func accessibilityTitle() -> String? { nil }
    override func accessibilityLabel() -> String? { "Clear field" }
    override func mouseDown(with event: NSEvent) {
        clicks += 1
        isEditable = true
        super.mouseDown(with: event)
    }
    func controlTextDidChange(_ notification: Notification) {
        if stringValue.isEmpty { clears += 1 }
    }
}

// A custom accessibility surface can expose only the first of several
// selections. The backing text view is the independent source of truth.
final class PrimaryRange: NSView {
    let storage = NSTextView()
    var hideAfterWrite = false
    var publishList = false
    override var acceptsFirstResponder: Bool { true }
    override func isAccessibilityElement() -> Bool { true }
    override func accessibilityRole() -> NSAccessibility.Role? { .textArea }
    override func isAccessibilityFocused() -> Bool { window?.firstResponder === self }
    override func isAccessibilityProtectedContent() -> Bool { false }
    override func accessibilityValue() -> Any? { storage.string }
    override func setAccessibilityValue(_ value: Any?) { storage.setAccessibilityValue(value) }
    override func accessibilityNumberOfCharacters() -> Int { storage.string.utf16.count }
    override func accessibilitySelectedTextRange() -> NSRange { storage.selectedRange() }
    override func setAccessibilitySelectedTextRange(_ range: NSRange) {
        emit("range", window!, 0)
        storage.setSelectedRange(range)
        if publishList { expose(storage.selectedRanges) }
        if hideAfterWrite { hideSecondary() }
    }

    // Only the legacy per-instance override removes this attribute entirely.
    // The modern setter with nil leaves it supported and returns AXNoValue.
    func expose(_ ranges: [NSValue]?) {
        _ = accessibilitySetOverrideValue(ranges, forAttribute: .selectedTextRanges)
    }

    func hideSecondary() {
        if publishList { expose(nil) }
        storage.selectedRanges = [NSValue(range: storage.selectedRange()),
                                  NSValue(range: NSRange(location: 8, length: 1))]
    }
}

final class Editor: NSTextView {
    var identifierNumber = 0
    var drift = false
    var deferred = false
    var overrideRange: NSRange?
    weak var redirect: NSTextView?
    var protectOnRead = false
    var switchOnRead = false
    var switchOnPublish = false
    var protectOnFocus = false
    var delayProtection = false
    var delayWrite = false
    var publishLater = false
    var delayedReads = 0
    var clicks = 0
    var withdraw = false
    override func isAccessibilitySelectorAllowed(_ selector: Selector) -> Bool {
        if withdraw && selector == #selector(setAccessibilityValue(_:)) { return false }
        return super.isAccessibilitySelectorAllowed(selector)
    }
    override func mouseDown(with event: NSEvent) {
        clicks += 1
        super.mouseDown(with: event)
    }
    var focusWrites = 0
    var valueWrites = 0
    override func setAccessibilityFocused(_ focused: Bool) {
        focusWrites += 1
        super.setAccessibilityFocused(focused)
        if protectOnFocus { setAccessibilityProtectedContent(true) }
    }
    override func setAccessibilityValue(_ value: Any?) {
        valueWrites += 1
        if publishLater, let replacement = value as? String {
            DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(50)) {
                self.string = replacement
            }
            return
        }
        super.setAccessibilityValue(value)
        if delayWrite { Thread.sleep(forTimeInterval: 1.6) }
    }
    var sensitive: Bool { super.isAccessibilityProtectedContent() }
    override func isAccessibilityProtectedContent() -> Bool {
        if delayProtection {
            delayProtection = false
            delayedReads += 1
            Thread.sleep(forTimeInterval: 1.6)
        }
        let saved = sensitive
        if switchOnRead { app.changedWindow = peer }
        if protectOnRead {
            protectOnRead = false
            setAccessibilityProtectedContent(true)
        }
        return saved
    }
    override func isAccessibilityEnabled() -> Bool { isEditable }
    var rangeFault = ""
    var rangeReads: [[Int]] = []
    var rangeWritten = false
    override func accessibilitySelectedTextRanges() -> [NSValue]? {
        let saved = super.accessibilitySelectedTextRanges()
        guard !rangeFault.isEmpty, rangeFault.hasSuffix("-after") == rangeWritten else {
            return saved
        }
        let current = selectedRange()
        rangeReads.append([current.location, current.length])
        let changed = NSRange(location: 7, length: 0)
        if rangeFault.hasPrefix("move-") {
            // Return the previous singleton while the actual caret moves inside the getter.
            setSelectedRange(changed)
            return saved
        }
        return [NSValue(range: changed)]
    }
    override func setAccessibilitySelectedTextRange(_ range: NSRange) {
        emit("range", window!, identifierNumber)
        let applied = overrideRange ?? range
        if deferred {
            DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(50)) {
                self.setSelectedRange(applied)
                if self.switchOnPublish { app.changedWindow = peer }
                if let redirect = self.redirect { self.window?.makeFirstResponder(redirect) }
            }
            return
        }
        super.setAccessibilitySelectedTextRange(applied)
        rangeWritten = true
        if drift { setSelectedRange(NSRange(location: 0, length: 0)) }
    }
}

@MainActor func key(_ win: NSWindow, _ tag: Int) -> Key {
    let button = Key(title: "Seven", target: nil, action: #selector(Key.pressed))
    button.target = button
    button.tag = tag
    button.frame = NSRect(x: 15 + tag * 140, y: 15, width: 130, height: 36)
    win.contentView!.addSubview(button)
    return button
}

let text = "a😀e\u{301}\nz"
var keys = [Key]()
var editors = [Editor]()
var protected = [NSSecureTextField]()
@MainActor func surface(_ name: String) -> NSWindow {
    let win = NSWindow(contentRect: NSRect(x: 100, y: 190, width: 520, height: 300),
                       styleMask: [.titled, .closable], backing: .buffered, defer: false)
    win.tabbingMode = .disallowed
    win.title = name
    for i in 0...1 {
        keys.append(key(win, i))
        let view = Editor(frame: NSRect(x: 15, y: 70 + 100 * i, width: 260, height: 85))
        view.identifierNumber = i
        view.string = text
        view.setSelectedRange(NSRange(location: 0, length: 0))
        win.contentView!.addSubview(view)
        editors.append(view)
    }
    let adjust = Adjust(title: "Adjust", target: nil, action: nil)
    adjust.frame = NSRect(x: 300, y: 138, width: 190, height: 32)
    adjust.tag = 2
    win.contentView!.addSubview(adjust)
    let plain = NSTextField(frame: NSRect(x: 300, y: 250, width: 190, height: 28))
    plain.setAccessibilityLabel("Ordinary")
    plain.stringValue = "example"
    win.contentView!.addSubview(plain)
    let field = NSSecureTextField(frame: NSRect(x: 300, y: 95, width: 190, height: 36))
    field.setAccessibilityLabel("Protected")
    field.stringValue = "synthetic"
    win.contentView!.addSubview(field)
    protected.append(field)
    let custom = NSView(frame: NSRect(x: 300, y: 175, width: 190, height: 60))
    custom.setAccessibilityElement(true)
    custom.setAccessibilityRole(.group)
    custom.setAccessibilityLabel("Custom")
    custom.setAccessibilityEnabled(true)
    win.contentView!.addSubview(custom)
    win.makeKeyAndOrderFront(nil)
    win.makeFirstResponder(editors[editors.count - 2])
    return win
}

let peer = MainActor.assumeIsolated { surface("Sibling") }
let owner = MainActor.assumeIsolated { surface("Keypad") }
let clear = Field(frame: NSRect(x: 300, y: 70, width: 190, height: 24))
clear.setAccessibilityIdentifier("original")
clear.delegate = clear
let slider = NSSlider(value: 0, minValue: 0, maxValue: 100, target: nil, action: nil)
slider.setAccessibilityLabel("Level")
slider.frame = NSRect(x: 15, y: 50, width: 160, height: 18)
owner.contentView!.addSubview(slider)
// A virtualized list reuses the same labelled view for another record.
let row = NSView(frame: NSRect(x: 300, y: 10, width: 190, height: 60))
row.setAccessibilityElement(true)
row.setAccessibilityRole(.row)
row.setAccessibilityLabel("Record")
let details = Key(title: "Details", target: nil, action: #selector(Key.pressed))
details.frame = NSRect(x: 4, y: 10, width: 165, height: 36)
details.setAccessibilityIdentifier("details")
details.tag = 10
details.target = details
row.addSubview(details)
owner.contentView!.addSubview(row)
var sheet: NSWindow?
var primary: PrimaryRange?
let command = directory.appendingPathComponent("Indexed")
Timer.scheduledTimer(withTimeInterval: 0.02, repeats: true) { _ in
    guard let op = try? String(contentsOf: command, encoding: .utf8) else { return }
    switch op {
    case "primary-single", "primary-disjoint", "primary-after", "list-valid", "list-before", "list-after":
        let frame = NSRect(x: 300, y: 180, width: 185, height: 50)
        let view = PrimaryRange(frame: frame)
        primary = view
        view.storage.string = "123456789"
        view.storage.setSelectedRange(NSRange(location: 5, length: 1))
        view.setAccessibilityLabel("Primary range")
        view.setAccessibilityEnabled(true)
        view.publishList = op.hasPrefix("list-")
        if view.publishList { view.expose(view.storage.selectedRanges) }
        view.hideAfterWrite = op.hasSuffix("-after")
        owner.contentView!.addSubview(view)
        owner.makeFirstResponder(view)
    case "hide-secondary": primary!.hideSecondary()
    case "primary-state":
        let view = primary!
        let state: [String: Any] = [
            "focused": owner.firstResponder === view,
            "unchanged": view.storage.string == "123456789",
            "ranges": view.storage.selectedRanges.map { [$0.rangeValue.location, $0.rangeValue.length] }
        ]
        try! JSONSerialization.data(withJSONObject: state).write(
            to: directory.appendingPathComponent("state"), options: .atomic)
    case "empty", "seed", "field":
        if op == "field" {
            clear.stringValue = "replace"
            owner.contentView!.addSubview(clear)
            app.deletes = 0
        }
        editors[2].string = op == "empty" ? "" : "test"
        editors[2].setAccessibilityLabel("Value test")
        owner.makeFirstResponder(editors[3])
        editors[2].focusWrites = 0
        editors[2].clicks = 0
        editors[2].delayedReads = 0
        editors.forEach { $0.valueWrites = 0 }
        slider.doubleValue = 0
    case "guard-value": editors[2].setAccessibilityProtectedContent(true)
    case "unguard-value": editors[2].setAccessibilityProtectedContent(false)
    case "guard-focus": editors[2].protectOnFocus = true
    case "timeout": editors[2].delayProtection = true
    case "delay-write": editors[2].delayWrite = true
    case "publish-later": editors[2].publishLater = true
    case "noop": editors[2].withdraw = true
    case "withdraw": clear.isEditable = false
    case "value-state":
        let state: [String: Any] = [
            "delayed": editors[2].delayedReads, "clicks": editors[2].clicks,
            "fieldClicks": clear.clicks, "clears": clear.clears, "deletes": app.deletes,
            "fieldEmpty": clear.stringValue.isEmpty, "fieldSeeded": clear.stringValue == "replace",
            "focusWrites": editors[2].focusWrites, "writes": editors.map { $0.valueWrites },
            "empty": editors[2].string.isEmpty, "protected": editors[2].sensitive,
            "matched": editors[2].string == "test", "slider": slider.doubleValue == 75,
            "otherFocused": owner.firstResponder === editors[3]
        ]
        try! JSONSerialization.data(withJSONObject: state).write(
            to: directory.appendingPathComponent("state"), options: .atomic)
    case "read":
        let state: [String: Any] = [
            "ranges": editors.map { [$0.selectedRange().location, $0.selectedRange().length] },
            "texts": editors.map { $0.string == text ? 0 : $0.string == "b😀e\u{301}\nz" ? 1 : -1 },
            "redirected": owner.firstResponder === editors[3],
            "sameEditor": owner.firstResponder === editors[2],
            "changedWindow": app.changedWindow?.windowNumber ?? 0,
            "changedReads": app.changedReads,
            "rangeReads": editors[2].rangeReads,
            "sensitive": editors[2].sensitive,
            "attribute": NSAccessibility.Attribute.containsProtectedContent.rawValue,
            "secure": protected.allSatisfy { $0.stringValue == "synthetic" },
            "sheet": sheet?.windowNumber ?? 0,
            "record": details.tag,
            "frontBundle": NSWorkspace.shared.frontmostApplication?.bundleIdentifier ?? "",
            "display": [owner.screen!.frame.width, owner.screen!.frame.height, owner.backingScaleFactor]
        ]
        try! JSONSerialization.data(withJSONObject: state).write(
            to: directory.appendingPathComponent("state"), options: .atomic)
    case "peer":
        peer.makeKeyAndOrderFront(nil)
        app.activate()
    case "disable": keys[3].isEnabled = false
    case "reuse": keys[3].title = "%"
    case "recycle": details.tag = 11
    case "identified":
        row.setAccessibilityIdentifier("model-B")
        row.setAccessibilityLabel("Record B")
        details.tag = 11
    case "delay": keys[3].delay = true
    case "redirect": owner.makeFirstResponder(editors[3])
    case "drift": editors[2].setSelectedRange(NSRange(location: 1, length: 2))
    case "replace": editors[2].string = "b😀e\u{301}\nz"
    case "normalize": editors[2].drift = true
    case "wrong-range": editors[2].overrideRange = NSRange(location: 3, length: 2)
    case "deferred": editors[2].deferred = true
    case "deferred-wrong":
        editors[2].deferred = true
        editors[2].overrideRange = NSRange(location: 3, length: 4)
    case "deferred-redirect":
        editors[2].deferred = true
        editors[2].redirect = editors[3]
    case "protect-during": editors[2].protectOnRead = true
    case "window-during": editors[2].switchOnRead = true
    case "move-before", "move-after", "contradict-before", "contradict-after":
        editors[2].rangeFault = op
    case "deferred-window":
        editors[2].deferred = true
        editors[2].switchOnPublish = true
    case "sensitive":
        editors[2].setAccessibilityLabel("Private editor")
        editors[2].setAccessibilityProtectedContent(true)
    case "sheet":
        let panel = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 340, height: 90),
                             styleMask: [.titled], backing: .buffered, defer: false)
        MainActor.assumeIsolated { key(panel, 1).title = "Sheet key" }
        sheet = panel
        owner.beginSheet(panel)
    case "dismiss":
        owner.endSheet(sheet!)
        sheet!.orderOut(nil)
        sheet = nil
    default:
        primary?.removeFromSuperview()
        primary = nil
        clear.removeFromSuperview()
        editors[2].rangeFault = ""
        editors[2].rangeReads = []
        editors[2].rangeWritten = false
        editors[2].publishLater = false
        editors[2].delayWrite = false
        editors[2].withdraw = false
        editors[2].delayProtection = false
        editors[2].protectOnFocus = false
        app.changedWindow = nil
        app.changedReads = 0
        editors[2].switchOnRead = false
        editors[2].switchOnPublish = false
        row.setAccessibilityIdentifier(nil)
        row.setAccessibilityLabel("Record")
        details.tag = 10
        keys[3].isEnabled = true
        keys[3].title = "Seven"
        keys[3].delay = false
        editors[2].drift = false
        editors[2].deferred = false
        editors[2].overrideRange = nil
        editors[2].redirect = nil
        editors[2].setAccessibilityLabel(nil)
        editors[2].protectOnRead = false
        editors[2].setAccessibilityProtectedContent(false)
        editors[2].string = text
        owner.makeKeyAndOrderFront(nil)
        owner.makeFirstResponder(editors[2])
        editors[2].setSelectedRange(NSRange(location: 0, length: 0))
        app.activate()
    }
    try! FileManager.default.removeItem(at: command)
}
app.activate()
app.run()
