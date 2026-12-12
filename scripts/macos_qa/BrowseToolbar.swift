// Exercise only the public toolbar controls of the guest's disposable Chromium profile.
import AppKit
import ApplicationServices

let args = CommandLine.arguments
guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1", args.count == 3,
      let pid = Int32(args[1]),
      let app = NSRunningApplication(processIdentifier: pid),
      app.executableURL?.path == args[2], app.isActive else { exit(2) }
guard AXIsProcessTrusted() else {
    print("Guest AX unavailable for the Browse toolbar fixture")
    exit(3)
}

func value(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
    var result: CFTypeRef?
    AXUIElementCopyAttributeValue(element, name as CFString, &result)
    return result
}

func buttons(_ element: AXUIElement, depth: Int = 0) -> [(String, AXUIElement)] {
    let role = value(element, "AXRole") as? String
    if depth > 25 || role == "AXWebArea" { return [] }
    var matches: [(String, AXUIElement)] = []
    if ["AXButton", "AXMenuButton", "AXMenuItem", "AXPopUpButton", "AXCheckBox"].contains(role ?? "") {
        matches = ["AXTitle", "AXDescription", "AXHelp"].compactMap { key in
            guard let label = value(element, key) as? String else { return nil }
            return (label, element)
        }
    }
    let children = value(element, "AXChildren") as? [AXUIElement] ?? []
    return matches + children.flatMap { buttons($0, depth: depth + 1) }
}

let target = AXUIElementCreateApplication(pid)
AXUIElementSetAttributeValue(target, "AXManualAccessibility" as CFString, kCFBooleanTrue)
Thread.sleep(forTimeInterval: 0.3)
var opened = false
for _ in 0..<12 {
    let windows = value(target, "AXWindows") as? [AXUIElement] ?? []
    let controls = windows.flatMap { buttons($0) }
    if let (_, button) = controls.first(where: { $0.0.hasPrefix("OpenCode Browse") && !$0.0.contains("More actions") }) {
        guard app.isActive, AXUIElementPerformAction(button, kAXPressAction as CFString) == .success
        else { exit(4) }
        exit(0)
    }
    if !opened, let (_, menu) = controls.first(where: { $0.0.hasPrefix("Extensions") }) {
        opened = true
        guard AXUIElementPerformAction(menu, kAXPressAction as CFString) == .success else { exit(5) }
    }
    Thread.sleep(forTimeInterval: 0.15)
}
print("Browse toolbar action unavailable")
exit(6)
