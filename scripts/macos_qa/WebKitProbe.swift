import AppKit
import ApplicationServices
import Carbon
import WebKit

guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }

let protectedKey = NSAccessibility.Attribute.containsProtectedContent.rawValue

func axCopy(_ el: AXUIElement, _ attr: String) -> (AXError, CFTypeRef?) {
    var val: CFTypeRef?
    let err = AXUIElementCopyAttributeValue(el, attr as CFString, &val)
    return (err, val)
}

func describe(_ el: AXUIElement) -> [String: Any] {
    let (roleErr, roleVal) = axCopy(el, kAXRoleAttribute)
    let (subErr, subVal) = axCopy(el, kAXSubroleAttribute)
    let (descErr, descVal) = axCopy(el, kAXDescriptionAttribute)
    let (titleErr, titleVal) = axCopy(el, kAXTitleAttribute)
    let (protErr, protVal) = axCopy(el, protectedKey)
    let (focusErr, focusVal) = axCopy(el, kAXFocusedAttribute)

    var namesRef: CFArray?
    let namesErr = AXUIElementCopyAttributeNames(el, &namesRef)
    let names = (namesRef as? [String]) ?? []

    var protDesc = "err(\(protErr.rawValue))"
    if protErr == .success, let v = protVal {
        if CFGetTypeID(v) == CFBooleanGetTypeID() {
            protDesc = "bool(\(v as! Bool))"
        } else {
            protDesc = "other"
        }
    } else if protErr == .attributeUnsupported {
        protDesc = "attributeUnsupported(-25205)"
    } else if protErr == .noValue {
        protDesc = "noValue(-25212)"
    }

    return [
        "role": roleErr == .success ? (roleVal as? String ?? "?") : "err(\(roleErr.rawValue))",
        "subrole": subErr == .success ? (subVal as? String ?? "?") : "err(\(subErr.rawValue))",
        "desc": descErr == .success ? (descVal as? String ?? "") : "",
        "title": titleErr == .success ? (titleVal as? String ?? "") : "",
        "focused": focusErr == .success ? (focusVal as? Bool ?? false) : false,
        "protected": protDesc,
        "protectedErr": protErr.rawValue,
        "namesErr": namesErr.rawValue,
        "namesCount": names.count,
        "namesHasProtected": names.contains(protectedKey),
        "namesHasRole": names.contains(kAXRoleAttribute),
        "secureEventInput": IsSecureEventInputEnabled(),
    ]
}

func printJSON(_ obj: Any) {
    let data = try! JSONSerialization.data(withJSONObject: obj, options: [.sortedKeys])
    print(String(decoding: data, as: UTF8.self))
    fflush(stdout)
}

let args = CommandLine.arguments
if args.count >= 3 && args[1] == "inspect" {
    let pid = Int32(args[2])!
    let app = AXUIElementCreateApplication(pid)
    let (fErr, fVal) = axCopy(app, kAXFocusedUIElementAttribute)
    var focusedInfo: Any = ["err": fErr.rawValue]
    if fErr == .success, let el = fVal {
        focusedInfo = describe(el as! AXUIElement)
    }
    printJSON([
        "pid": pid,
        "secureEventInput": IsSecureEventInputEnabled(),
        "focused": focusedInfo,
    ])
    exit(0)
}

if args.count >= 3 && args[1] == "host" {
    let urlString = args[2]
    let app = NSApplication.shared
    app.setActivationPolicy(.regular)

    let mainMenu = NSMenu()
    let appItem = NSMenuItem()
    let editItem = NSMenuItem()
    let editMenu = NSMenu(title: "Edit")
    editMenu.addItem(withTitle: "Select All", action: #selector(NSResponder.selectAll(_:)), keyEquivalent: "a")
    editItem.submenu = editMenu
    mainMenu.addItem(appItem)
    mainMenu.addItem(editItem)
    app.mainMenu = mainMenu

    let window = NSWindow(
        contentRect: NSRect(x: 80, y: 80, width: 760, height: 640),
        styleMask: [.titled, .closable, .resizable],
        backing: .buffered,
        defer: false
    )
    window.title = "WebKitProbeHost"

    let content = NSView(frame: window.contentView!.bounds)
    content.autoresizingMask = [.width, .height]
    window.contentView = content

    let webView = WKWebView(frame: NSRect(x: 10, y: 200, width: 740, height: 420))
    content.addSubview(webView)

    let normalTV = NSTextView(frame: NSRect(x: 10, y: 110, width: 220, height: 80))
    normalTV.string = "normal appkit"
    normalTV.setAccessibilityLabel("AppKit normal")
    content.addSubview(normalTV)

    let protTV = NSTextView(frame: NSRect(x: 250, y: 110, width: 220, height: 80))
    protTV.string = "protected appkit"
    protTV.setAccessibilityLabel("AppKit protected")
    protTV.setAccessibilityProtectedContent(true)
    content.addSubview(protTV)

    let secField = NSSecureTextField(frame: NSRect(x: 490, y: 150, width: 220, height: 30))
    secField.stringValue = "secret"
    secField.setAccessibilityLabel("AppKit secure")
    content.addSubview(secField)

    webView.load(URLRequest(url: URL(string: urlString)!))
    window.makeKeyAndOrderFront(nil)
    app.activate(ignoringOtherApps: true)

    DispatchQueue.global().async {
        while let line = readLine() {
            let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed == "quit" {
                DispatchQueue.main.async { NSApp.terminate(nil) }
                break
            } else if trimmed == "focus:appkit_protected" {
                DispatchQueue.main.async {
                    protTV.string = "protected appkit"
                    protTV.setSelectedRange(NSRange(location: 2, length: 0))
                    window.makeFirstResponder(protTV)
                    window.makeKeyAndOrderFront(nil)
                    app.activate(ignoringOtherApps: true)
                    printJSON(["ok": true, "value": protTV.string, "sel": [protTV.selectedRange().location, protTV.selectedRange().length]])
                }
            } else if trimmed == "read:appkit_protected" {
                DispatchQueue.main.async {
                    printJSON(["ok": true, "value": protTV.string, "sel": [protTV.selectedRange().location, protTV.selectedRange().length]])
                }
            } else if trimmed == "focus:web" {
                DispatchQueue.main.async {
                    window.makeFirstResponder(webView)
                    window.makeKeyAndOrderFront(nil)
                    app.activate(ignoringOtherApps: true)
                    printJSON(["ok": true])
                }
            } else if trimmed.hasPrefix("js:") {
                let script = String(trimmed.dropFirst(3))
                DispatchQueue.main.async {
                    webView.evaluateJavaScript(script) { res, err in
                        if let err {
                            printJSON(["ok": false, "error": "\(err)"])
                        } else if let str = res as? String {
                            printJSON(["ok": true, "result": str])
                        } else {
                            printJSON(["ok": true, "result": ""])
                        }
                    }
                }
            }
        }
    }

    print("READY:\(ProcessInfo.processInfo.processIdentifier)")
    fflush(stdout)
    app.run()
}
