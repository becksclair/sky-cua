// Synthetic windows and independent readers for panel_recovery.py. Posts no input.
//
//   PanelRecovery displays                      prints the display layout once
//   PanelRecovery left <pid>...                 counts windows those processes still show
//   PanelRecovery watch <out> <host> <id=role>...   samples the window order
//   PanelRecovery windows <role>...             shows flat windows, driven by stdin
//   PanelRecovery pixels                        compares regions of listed windows only
//
// The last three end when stdin closes, so none can outlive the runner.
// Unrelated windows are written as "other": no owner, title, identifier or bounds.
import AppKit
import ScreenCaptureKit

let args = CommandLine.arguments
let environment = ProcessInfo.processInfo.environment
guard environment["SKY_BOX"] == "1" || environment["SKY_CUA_PANEL_RECOVERY"] == "1", args.count >= 2
else { exit(2) }

func emit(_ object: [String: Any], to handle: FileHandle = .standardOutput) {
    var data = try! JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
    data.append(0x0A)
    handle.write(data)
}

func list(_ r: CGRect) -> [Double] { [r.minX, r.minY, r.width, r.height].map { Double($0) } }

func rect(_ words: ArraySlice<String>) -> CGRect {
    let n = words.map { Double($0)! }
    return CGRect(x: n[0], y: n[1], width: n[2], height: n[3])
}

/// Read from the window server each time, so a detached display is gone at once.
func displays() -> [[String: Any]] {
    var ids = [CGDirectDisplayID](repeating: 0, count: 16)
    var count: UInt32 = 0
    CGGetActiveDisplayList(16, &ids, &count)
    return ids.prefix(Int(count)).map { id in
        let mode = CGDisplayCopyDisplayMode(id)
        let scale = mode.map { Double($0.pixelWidth) / Double(max($0.width, 1)) } ?? 0
        return ["id": Int(id), "bounds": list(CGDisplayBounds(id)), "scale": scale,
                "main": CGDisplayIsMain(id) != 0]
    }
}

func windowList() -> [[String: Any]] {
    CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
        as? [[String: Any]] ?? []
}

func number(_ row: [String: Any], _ key: String) -> Int { (row[key] as? NSNumber)?.intValue ?? 0 }

func bounds(_ row: [String: Any]) -> CGRect {
    (row["kCGWindowBounds"] as? NSDictionary).flatMap { CGRect(dictionaryRepresentation: $0) } ?? .null
}

/// Calls `handle` on the main thread for each line, and exits at end of file.
func readCommands(_ handle: @escaping ([String]) -> Void) {
    Thread.detachNewThread {
        while let line = readLine() {
            let words = line.split(separator: " ").map(String.init)
            DispatchQueue.main.async { handle(words) }
        }
        exit(0)
    }
}

switch args[1] {
case "displays":
    // Before AppKit starts, this process can report unified Spaces even when
    // a full-screen window leaves the other display on its own Space.
    _ = NSApplication.shared
    emit(["displays": displays(), "separate_spaces": NSScreen.screensHaveSeparateSpaces,
          "screen_capture": CGPreflightScreenCaptureAccess()])
    exit(0)

case "left":
    let pids = Set(args.dropFirst(2).map { Int($0)! })
    emit(["windows": windowList().filter { pids.contains(number($0, "kCGWindowOwnerPID")) }.count])
    exit(0)

case "watch":
    watch()
case "windows":
    showWindows()
case "pixels":
    comparePixels()
default:
    exit(2)
}

// WindowServer can interleave the lists for two displays differently on
// entering full screen. Keep the global change, and check if any reversed
// pair shared a display in either sample. No foreign window IDs leave here.
struct UnrelatedOrder {
    private var previous: [Int] = []
    private var screens: [Set<Int>] = []
    private(set) var global = 0
    private(set) var sameDisplay = 0

    mutating func sample(_ current: [Int], on areas: [Set<Int>]) {
        let kept = Set(previous).intersection(current)
        let before = previous.filter(kept.contains), after = current.filter(kept.contains)
        if before != after {
            global += 1
            if (screens + areas).contains(where: { before.filter($0.contains) != after.filter($0.contains) }) {
                sameDisplay += 1
            }
        }
        previous = current
        screens = areas
    }
}

// AppKit can leave the hidden title bar between the panel and our full-screen
// target on a display with a camera housing. A visible or foreign row counts.
func hiddenTitlebar(_ row: [String: Any], target: [String: Any]?, screens: [CGRect]) -> Bool {
    guard let target, row["kCGWindowAlpha"] as? Double == 0,
          let pid = row["kCGWindowOwnerPID"] as? Int, pid > 0,
          pid == number(target, "kCGWindowOwnerPID") else { return false }
    let bar = bounds(row), window = bounds(target)
    guard bar.origin == window.origin, bar.width == window.width,
          bar.height > 0, bar.height <= 50 else { return false }
    return screens.contains { area in
        window.minX == area.minX && window.width == area.width && window.maxY == area.maxY
            && (0...50).contains(window.minY - area.minY)
    }
}

func watch() -> Never {
    FileManager.default.createFile(atPath: args[2], contents: nil, attributes: [.posixPermissions: 0o600])
    let out = FileHandle(forWritingAtPath: args[2])!
    let host = Int(args[3])!
    var roles: [Int: String] = [:]
    for pair in args.dropFirst(4) {
        let parts = pair.split(separator: "=")
        roles[Int(parts[0])!] = String(parts[1])
    }
    var pidRoles = [host: "host"]
    let pointer = CGEvent(source: nil)?.location ?? .zero
    var front: pid_t?
    var frontChanges = 0
    var others = UnrelatedOrder()
    let targetID = roles.first { $0.value == "target" }?.key
    let anyInput = CGEventType(rawValue: ~0)!

    let app = NSApplication.shared
    app.setActivationPolicy(.prohibited)
    readCommands { _ in }
    Timer.scheduledTimer(withTimeInterval: 0.02, repeats: true) { _ in
        let time = Date().timeIntervalSince1970
        let attached = displays()
        let areas = attached.map { display in
            let b = display["bounds"] as! [Double]
            return CGRect(x: b[0], y: b[1], width: b[2], height: b[3])
        }
        let rows = windowList()
        let target = rows.first { number($0, "kCGWindowNumber") == targetID }
        var titlebars = 0
        var known: [(String, CGRect)] = []
        var panels: [[String: Any]] = [], frames: [String: Any] = [:], layers: [String: Int] = [:]
        var unrelated: [Int] = []
        var onScreen = Array(repeating: Set<Int>(), count: areas.count)
        for row in rows {
            let id = number(row, "kCGWindowNumber"), pid = number(row, "kCGWindowOwnerPID")
            let layer = number(row, "kCGWindowLayer"), frame = bounds(row)
            if pid == host {
                known.append(("panel", frame))
                panels.append(["window": id, "bounds": list(frame), "layer": layer,
                               "sharing": number(row, "kCGWindowSharingState")])
            } else if let role = roles[id] {
                pidRoles[pid] = role
                known.append((role, frame))
                frames[role] = list(frame)
                layers[role] = layer
            } else if layer == 0 {
                if hiddenTitlebar(row, target: target, screens: areas) {
                    titlebars += 1
                    continue
                }
                known.append(("other", frame))
                unrelated.append(id)
                for i in areas.indices where frame.intersects(areas[i]) { onScreen[i].insert(id) }
            }
        }
        others.sample(unrelated, on: onScreen)

        var orders: [String: [String]] = [:]
        for (display, area) in zip(attached, areas) {
            var order: [String] = []
            for (role, frame) in known where frame.intersects(area) {
                // A panel belongs to one display. Any other is reported by its bounds.
                if role == "panel" && frame != area { continue }
                if role != "other" || order.last != "other" { order.append(role) }
            }
            orders[String(display["id"] as! Int)] = order
        }
        // The whole list, in which the panels of all displays belong together.
        var whole: [String] = []
        for (role, frame) in known {
            let owner = attached.first { ($0["bounds"] as! [Double]) == list(frame) }?["id"] as? Int
            let name = role == "panel" ? "panel:\(owner ?? 0)" : role
            if name != "other" || whole.last != "other" { whole.append(name) }
        }
        let active = NSWorkspace.shared.frontmostApplication?.processIdentifier
        if let front, front != active { frontChanges += 1 }
        front = active
        let now = CGEvent(source: nil)?.location ?? pointer
        emit(["time": time, "displays": attached, "orders": orders, "order": whole, "panels": panels, "frames": frames,
              "layers": layers, "front": pidRoles[Int(active ?? 0)] ?? "other", "front_changes": frontChanges,
              "others_reordered": others.global, "same_display_reorders": others.sameDisplay,
              "hidden_titlebars": titlebars, "pointer_moved": hypot(now.x - pointer.x, now.y - pointer.y) > 1,
              "input_idle": CGEventSource.secondsSinceLastEventType(.hidSystemState, eventType: anyInput)],
             to: out)
    }
    // Only a running application can read the mode of a display attached later.
    app.run()
    exit(0)
}

/// Keeps the exact frame it is given, so a window can straddle two displays.
final class FlatWindow: NSWindow {
    override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect { frameRect }
}

final class Observer: NSObject, NSWindowDelegate {
    var done: (() -> Void)?
    func windowDidEnterFullScreen(_ notification: Notification) { done?(); done = nil }
    func windowDidExitFullScreen(_ notification: Notification) { done?(); done = nil }
}

func showWindows() -> Never {
    let app = NSApplication.shared
    app.setActivationPolicy(.regular)
    let colours: [String: NSColor] = [
        "target": NSColor(srgbRed: 0.10, green: 0.55, blue: 0.35, alpha: 1),
        "sibling": NSColor(srgbRed: 0.45, green: 0.45, blue: 0.10, alpha: 1),
        "cover": NSColor(srgbRed: 0.15, green: 0.30, blue: 0.70, alpha: 1),
        "menu": NSColor(srgbRed: 0.40, green: 0.40, blue: 0.45, alpha: 1),
        "bystander": NSColor(srgbRed: 0.10, green: 0.55, blue: 0.35, alpha: 1),
    ]
    let observer = Observer()
    var windows: [String: NSWindow] = [:]
    var events = 0

    // CoreGraphics counts down from the main display's top edge, AppKit up from its bottom.
    func appKit(_ r: CGRect) -> NSRect {
        NSRect(x: r.minX, y: CGDisplayBounds(CGMainDisplayID()).height - r.maxY, width: r.width, height: r.height)
    }
    for role in args.dropFirst(2) {
        let menu = role == "menu"
        let window = FlatWindow(contentRect: NSRect(x: 0, y: 0, width: 200, height: 200),
                                styleMask: menu ? [.borderless] : [.titled, .resizable],
                                backing: .buffered, defer: false)
        window.title = "Sky panel check"
        window.isReleasedWhenClosed = false
        window.tabbingMode = .disallowed
        window.animationBehavior = .none
        window.titlebarAppearsTransparent = true
        window.backgroundColor = colours[role]!
        window.isOpaque = true
        window.hasShadow = false
        window.delegate = observer
        if menu { window.level = .popUpMenu }
        windows[role] = window
    }
    // Nothing here posts input, so any event in these windows is someone else's.
    _ = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown, .keyDown, .scrollWheel]) {
        events += 1
        return $0
    }

    readCommands { words in
        func reply(_ extra: [String: Any] = [:]) {
            emit(["done": words[0], "events": events, "time": Date().timeIntervalSince1970]
                .merging(extra) { first, _ in first })
        }
        guard words.count >= 2, let window = windows[words[1]] else { return reply(["error": "unknown window"]) }
        switch words[0] {
        case "spaces":
            reply(["separate_spaces": NSScreen.screensHaveSeparateSpaces])
        case "frame":
            window.setFrame(appKit(rect(words[2...])), display: true)
            window.orderFrontRegardless()
            reply(["window": window.windowNumber])
        case "front":
            window.orderFrontRegardless()
            reply()
        case "out":
            window.orderOut(nil)
            reply()
        case "slide":
            let to = appKit(rect(words[2...5])).origin, from = window.frame.origin
            let steps = Int(words[6])!
            var step = 0
            Timer.scheduledTimer(withTimeInterval: 0.025, repeats: true) { timer in
                step += 1
                let part = CGFloat(step) / CGFloat(steps)
                window.setFrameOrigin(NSPoint(x: from.x + (to.x - from.x) * part, y: from.y + (to.y - from.y) * part))
                if step >= steps { timer.invalidate(); reply() }
            }
        case "fullscreen", "windowed":
            let full = window.styleMask.contains(.fullScreen)
            if full == (words[0] == "fullscreen") { return reply() }
            observer.done = { reply() }
            if !full {
                app.activate(ignoringOtherApps: true)
                window.makeKeyAndOrderFront(nil)
            }
            window.toggleFullScreen(nil)
        default:
            reply(["error": "unknown command"])
        }
    }
    app.run()
    exit(0)
}

/// Holds regions in memory and prints only how they differ. The filter lists
/// this check's windows, so nothing else can be part of an image.
func comparePixels() -> Never {
    struct Shot { let width: Int, height: Int, pixels: [UInt8] }
    var shots: [String: Shot] = [:]

    func capture(_ region: CGRect, _ ids: Set<CGWindowID>) async throws -> (Shot, Int) {
        let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
        let windows = content.windows.filter { ids.contains($0.windowID) }
        guard let display = content.displays.first(where: { $0.frame.contains(region) }) else {
            throw NSError(domain: "region is not on one display", code: 1)
        }
        let scale = CGDisplayCopyDisplayMode(display.displayID).map { CGFloat($0.pixelWidth) / CGFloat($0.width) } ?? 1
        let settings = SCStreamConfiguration()
        settings.sourceRect = region.offsetBy(dx: -display.frame.minX, dy: -display.frame.minY)
        settings.width = Int(region.width * scale)
        settings.height = Int(region.height * scale)
        settings.showsCursor = false
        let image = try await SCScreenshotManager.captureImage(
            contentFilter: SCContentFilter(display: display, including: windows), configuration: settings)
        var pixels = [UInt8](repeating: 0, count: image.width * image.height * 4)
        let context = CGContext(data: &pixels, width: image.width, height: image.height, bitsPerComponent: 8,
                                bytesPerRow: image.width * 4, space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
        context.draw(image, in: CGRect(x: 0, y: 0, width: image.width, height: image.height))
        return (Shot(width: image.width, height: image.height, pixels: pixels), windows.count)
    }

    /// Whether each half is one flat colour, as only uncovered fixtures are.
    func flat(_ shot: Shot) -> Bool {
        for half in 0..<2 {
            let from = half * shot.width / 2 + 2, to = (half + 1) * shot.width / 2 - 2
            let first = (shot.height / 2 * shot.width + (from + to) / 2) * 4
            for y in 0..<shot.height {
                for x in from..<to {
                    let at = (y * shot.width + x) * 4
                    for c in 0..<3 where abs(Int(shot.pixels[at + c]) - Int(shot.pixels[first + c])) > 6 { return false }
                }
            }
        }
        return true
    }

    readCommands { words in
        if words[0] == "take" {
            let region = rect(words[2...5]), ids = Set(words[6...].map { CGWindowID($0)! })
            Task { @MainActor in
                do {
                    let (shot, count) = try await capture(region, ids)
                    shots[words[1]] = shot
                    emit(["done": "take", "flat": flat(shot), "windows": count,
                          "scale": Double(shot.width) / region.width])
                } catch {
                    let error = error as NSError
                    emit(["done": "take", "error": "\(error.domain) \(error.code)"])
                }
            }
        } else {
            let a = shots[words[1]]!, b = shots[words[2]]!
            guard a.width == b.width, a.height == b.height else { return emit(["done": "diff", "error": "sizes differ"]) }
            var halves = [0, 0]
            for index in 0..<(a.width * a.height) {
                let change = (0..<3).map { abs(Int(a.pixels[index * 4 + $0]) - Int(b.pixels[index * 4 + $0])) }.max()!
                if change > 48 { halves[index % a.width < a.width / 2 ? 0 : 1] += 1 }
            }
            emit(["done": "diff", "left": halves[0], "right": halves[1]])
        }
    }
    NSApplication.shared.setActivationPolicy(.prohibited)
    RunLoop.main.run()
    exit(0)
}
