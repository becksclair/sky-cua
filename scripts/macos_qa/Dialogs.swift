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
        for child in children(window) { print(" child", describe(child)) }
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
let panelSize = NSSize(width: 310, height: 165)

func surface(_ name: String, _ size: NSSize, _ color: NSColor) -> NSView {
    let view = NSView(frame: NSRect(origin: .zero, size: size))
    view.wantsLayer = true
    view.layer!.backgroundColor = color.cgColor
    let button = NSButton(title: name, target: handler, action: #selector(Handler.press(_:)))
    let small = name == "popover" || name == "tiny"
    button.frame = NSRect(x: small ? 6 : 55, y: 38, width: small ? 58 : 170, height: 38)
    if name == "Owner" { button.keyEquivalent = "\r" }
    view.addSubview(button)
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

final class Handler: NSObject {
    var panel: NSPanel?
    var popovers = [NSPopover]()
    var extras = [NSWindow]()

    @objc func press(_ sender: NSButton) {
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
    }

    @objc func command() {
        guard let value = try? String(contentsOf: control, encoding: .utf8) else { return }
        try! FileManager.default.removeItem(at: control)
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
        if value == "deep" {
            var view = owner.contentView!
            for _ in 0..<34 {
                let group = NSView(frame: view.bounds)
                group.setAccessibilityElement(true)
                group.setAccessibilityRole(.group)
                view.addSubview(group)
                view = group
            }
            view.addSubview(surface("Deep", view.frame.size, .green))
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
        if ["popover", "tiny", "double"].contains(value) {
            for x: CGFloat in value == "double" ? [5, 490] : [5] {
                let popup = NSPopover()
                popup.animates = false
                let controller = NSViewController()
                let size = value == "tiny" ? NSSize(width: 70, height: 145) : panelSize
                controller.view = surface(value, size, .magenta)
                popup.contentViewController = controller
                popovers.append(popup)
                popup.show(relativeTo: NSRect(x: x, y: 410, width: 10, height: 10),
                           of: owner.contentView!, preferredEdge: .minY)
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
        DispatchQueue.main.async { app.runModal(for: p) }
    }
}

let handler = Handler()
let sibling = document("Sibling", 745, .green)
let siblingFrame = sibling.frame
let owner = document("Owner", 95, .blue)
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
