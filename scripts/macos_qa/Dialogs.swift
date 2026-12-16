// Guest-only AppKit dialog fixture and independent AX and pixel probes.
import AppKit
import ApplicationServices

let args = CommandLine.arguments
guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }

func attribute(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
    var value: CFTypeRef?
    AXUIElementCopyAttributeValue(element, name as CFString, &value)
    return value
}

func children(_ element: AXUIElement) -> [AXUIElement] {
    attribute(element, "AXChildren") as? [AXUIElement] ?? []
}

if args[1] == "rename" || args[1] == "inspect" {
    let pid = Int32(args[2])!
    let target = AXUIElementCreateApplication(pid)
    if args[1] == "rename" {
        guard NSRunningApplication(processIdentifier: pid)?.bundleIdentifier == "com.apple.TextEdit",
              let menu = attribute(target, "AXMenuBar") else { exit(3) }
        let items = children(menu as! AXUIElement).flatMap(children).flatMap(children)
        let rename = items.filter { (attribute($0, "AXTitle") as? String)?.hasPrefix("Rename") == true }
        guard rename.count == 1, AXUIElementPerformAction(rename[0], kAXPressAction as CFString) == .success
        else { exit(4) }
        exit(0)
    }
    func describe(_ element: AXUIElement) -> String {
        let keys = ["AXRole", "AXSubrole", "AXTitle", "AXModal", "AXPosition", "AXSize"]
        return keys.map { attribute(element, $0).map { String(describing: $0) } ?? "-" }
            .joined(separator: " ")
    }
    for window in attribute(target, "AXWindows") as? [AXUIElement] ?? [] {
        print("window", describe(window))
        for child in children(window) {
            print(" child", describe(child))
            if attribute(child, "AXRole") as? String == "AXButton" {
                for popup in children(child) { print(" anchored", describe(popup)) }
            }
        }
    }
    if args.count == 5 {
        var hit: AXUIElement?
        AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(), Float(args[3])!, Float(args[4])!, &hit)
        for _ in 0..<12 {
            guard let element = hit else { break }
            print("hit", describe(element))
            guard let parent = attribute(element, "AXParent") else { break }
            hit = (parent as! AXUIElement)
        }
    }
    for key in ["AXFocusedWindow", "AXFocusedUIElement"] {
        var current = attribute(target, key)
        for _ in 0..<12 {
            guard let node = current else { break }
            let element = node as! AXUIElement
            print(key, describe(element))
            current = attribute(element, "AXParent")
        }
    }
    exit(0)
}

if args[1] == "pixel" {
    let bitmap = NSBitmapImageRep(data: try! Data(contentsOf: URL(fileURLWithPath: args[2])))!
    let color = bitmap.colorAt(x: Int(args[3])!, y: Int(args[4])!)!.usingColorSpace(.sRGB)!
    print([color.redComponent, color.greenComponent, color.blueComponent].map { Int($0 * 255) })
    exit(0)
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let control = URL(fileURLWithPath: args[1])
let tracking = args.contains("track")
let panelSize = NSSize(width: 310, height: 165)

func surface(_ name: String, _ size: NSSize, _ color: NSColor) -> NSView {
    let view = NSView(frame: NSRect(origin: .zero, size: size))
    view.wantsLayer = true
    view.layer!.backgroundColor = color.cgColor
    let button = NSButton(title: name, target: handler, action: #selector(Handler.press(_:)))
    let small = ["popover", "tiny", "Front"].contains(name)
    button.frame = NSRect(x: small ? 6 : 55, y: 38, width: small ? 58 : 170, height: 38)
    if name == "Owner" { button.keyEquivalent = "\r" }
    view.addSubview(button)
    if tracking {
        let field = NSTextField(frame: NSRect(x: 55, y: 112, width: 170, height: 25))
        field.setAccessibilityLabel("Edit " + name)
        view.addSubview(field)
        handler.fields[name] = field
    }
    return view
}

func document(_ name: String, _ x: CGFloat, _ color: NSColor) -> NSWindow {
    let rect = NSRect(x: x, y: 205, width: 545, height: 495)
    let w = NSWindow(contentRect: rect, styleMask: [.titled, .closable], backing: .buffered, defer: false)
    w.tabbingMode = .disallowed
    w.title = name
    w.contentView = surface(name, rect.size, color)
    w.makeKeyAndOrderFront(nil)
    return w
}

// Inventory reads the group's role and frame. The subsequent tree walk
// discovers a new popover only when it asks for the group's children.
final class LateGroup: NSView {
    override func accessibilityChildren() -> [Any]? {
        if subviews.isEmpty {
            let child = surface("Late", panelSize, .magenta)
            child.setAccessibilityElement(true)
            child.setAccessibilityRole(.popover)
            addSubview(child)
        }
        return super.accessibilityChildren()
    }
}

final class Handler: NSObject {
    var panel: NSPanel?
    var popovers = [NSPopover]()
    var extras = [NSWindow]()
    var hiddenGroups = [NSView]()
    var fields = [String: NSTextField]()
    var presses = [String]()
    var input = [String]()

    @objc func press(_ sender: NSButton) {
        if tracking {
            presses.append(sender.title)
            return
        }
        print(sender.title)
        fflush(stdout)
        dismiss()
    }

    func dismiss() {
        if let panel {
            if panel.sheetParent != nil { owner.endSheet(panel) }
            if app.modalWindow == panel { app.stopModal() }
            panel.orderOut(nil)
            self.panel = nil
        }
        for popup in popovers { popup.close() }
        popovers.removeAll()
        if tracking { owner.setFrameOrigin(ownerOrigin) }
    }

    @objc func command() {
        guard let value = try? String(contentsOf: control, encoding: .utf8), !value.isEmpty else { return }
        try! FileManager.default.removeItem(at: control)
        if value == "read" {
            let state: [String: Any] = [
                "presses": presses, "input": input, "values": fields.mapValues { $0.stringValue }
            ]
            try! JSONSerialization.data(withJSONObject: state).write(
                to: control.deletingLastPathComponent().appendingPathComponent("readback"), options: .atomic)
            return
        }
        if value == "focus-rear", let field = fields["Rear"] {
            field.window?.makeKeyAndOrderFront(nil)
            field.window?.makeFirstResponder(field)
            return
        }
        if value == "sibling" { sibling.makeKeyAndOrderFront(nil); return }
        if value == "dismiss" { dismiss(); return }
        if value == "cover-owner" {
            sibling.setFrameOrigin(NSPoint(x: owner.frame.minX + 30, y: owner.frame.minY))
            sibling.makeKeyAndOrderFront(nil)
            return
        }
        if value == "overlap" {
            sibling.title = owner.title
            sibling.setFrame(owner.frame, display: true)
            return
        }
        if value == "separate" {
            sibling.title = "Sibling"
            sibling.setFrame(siblingFrame, display: true)
            return
        }
        owner.makeKeyAndOrderFront(nil)
        if value == "move" {
            owner.setFrameOrigin(NSPoint(x: owner.frame.minX + 35, y: owner.frame.minY))
            return
        }
        if value == "late" {
            let group = LateGroup(frame: NSRect(origin: NSPoint(x: 50, y: 180), size: panelSize))
            group.setAccessibilityElement(true)
            group.setAccessibilityRole(.group)
            owner.contentView!.addSubview(group)
            return
        }
        if value == "large" {
            // Exceed one node's child limit across several ordinary groups.
            for window in [owner, sibling] {
                for column in 0..<2 {
                    let group = NSView(frame: NSRect(x: 270 + column * 100, y: 30, width: 90, height: 360))
                    group.setAccessibilityElement(true)
                    group.setAccessibilityRole(.group)
                    window.contentView!.addSubview(group)
                    for row in 0..<150 {
                        let label = NSTextField(labelWithString: "Row \(column)-\(row)")
                        label.frame = NSRect(x: 0, y: row * 2, width: 90, height: 2)
                        group.addSubview(label)
                    }
                }
            }
            return
        }
        if value == "deep" {
            // Keep the entire view hierarchy attached. Reparenting a view
            // invalidates its AX handle before we can test the parent limit.
            var view = owner.contentView!
            for i in 0..<68 {
                let group = NSView(frame: view.bounds)
                group.setAccessibilityRole(.group)
                group.setAccessibilityElement(i >= 34)
                if i < 34 { hiddenGroups.append(group) }
                view.addSubview(group)
                view = group
            }
            view.addSubview(surface("Deep", view.bounds.size, .green))
            return
        }
        if value == "extend-depth" {
            for group in hiddenGroups { group.setAccessibilityElement(true) }
            return
        }
        if value == "activate-modal" {
            guard let panel, panel.title == "modal", app.modalWindow === panel else { return }
            app.activate(ignoringOtherApps: true)
            panel.makeKeyAndOrderFront(nil)
            return
        }
        if value == "partial" {
            owner.setFrameOrigin(NSPoint(x: -60, y: owner.frame.minY))
            return
        }
        if value == "many" {
            for i in 0..<63 {
                let w = document("Extra \(i)", 415, .gray)
                extras.append(w)
            }
            sibling.makeKeyAndOrderFront(nil)
            return
        }
        if ["popover", "tiny", "double", "pair", "twins", "nested"].contains(value) {
            var anchors: [(String, CGFloat)] = [(value, 5)]
            if value == "double" { anchors.append((value, 490)) }
            if value == "pair" || value == "twins" {
                owner.setFrameOrigin(NSPoint(x: 360, y: owner.frame.minY))
                anchors = [("Rear", value == "pair" ? 205 : 5), ("Front", 5)]
            }
            for (name, x) in anchors {
                let popup = NSPopover()
                popup.animates = false
                let controller = NSViewController()
                let size = value == "tiny" ? NSSize(width: 70, height: 145) : panelSize
                controller.view = surface(name, size, name == "Rear" ? .cyan : .magenta)
                popup.contentViewController = controller
                popovers.append(popup)
                let anchor = value == "nested" ? panel!.contentView! : owner.contentView!
                let rect = NSRect(x: x, y: anchor.bounds.height - 85, width: 10, height: 10)
                if tracking {
                    let button = NSButton(title: "Anchor " + name, target: nil, action: nil)
                    button.frame = rect
                    anchor.addSubview(button)
                    popup.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
                } else {
                    popup.show(relativeTo: rect, of: anchor, preferredEdge: .minY)
                }
            }
            if let field = fields[value == "nested" ? "nested" : "Front"] {
                field.window?.makeKeyAndOrderFront(nil)
                field.window?.makeFirstResponder(field)
            }
            if value == "double" { sibling.makeKeyAndOrderFront(nil) }
            return
        }
        let p = NSPanel(contentRect: NSRect(origin: NSPoint(x: 350, y: 305), size: panelSize),
                        styleMask: [.titled, .closable], backing: .buffered, defer: false)
        p.title = value
        p.contentView = surface(value, panelSize, .magenta)
        panel = p
        if value == "sheet" { owner.beginSheet(p); return }
        p.level = .floating
        p.makeKeyAndOrderFront(nil)
        if value != "utility" { DispatchQueue.main.async { app.runModal(for: p) } }
    }
}

let handler = Handler()
let sibling = document("Sibling", 745, .green)
let siblingFrame = sibling.frame
let owner = document("Owner", 95, .blue)
let ownerOrigin = owner.frame.origin
if tracking {
    NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .keyDown, .scrollWheel]) { event in
        handler.input.append("\(event.type) \(event.windowNumber)")
        return event
    }
}
NSEvent.addLocalMonitorForEvents(matching: .scrollWheel) { event in
    print("wheel", event.windowNumber)
    fflush(stdout)
    return event
}
let timer = Timer(timeInterval: 0.05, target: handler, selector: #selector(Handler.command),
                  userInfo: nil, repeats: true)
RunLoop.main.add(timer, forMode: .common)
RunLoop.main.add(timer, forMode: .modalPanel)
app.activate(ignoringOtherApps: true)
app.run()
