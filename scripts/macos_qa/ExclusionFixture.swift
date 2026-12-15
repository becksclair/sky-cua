// A flat, full-display stage for the cursor exclusion check. No input is posted.
//
//   ExclusionFixture stage            shows the stage until terminated
//   ExclusionFixture watch <out>      samples the windows over the measured region
//   ExclusionFixture crop <image>     prints the measured region as RGB
//
// The region and the tick layout are defined in scanout.py.
import AppKit

let args = CommandLine.arguments
guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1", args.count >= 2 else { exit(2) }

let display = CGSize(width: 1440, height: 900)
let region = CGRect(x: 0, y: 450, width: 480, height: 140)

func emit(_ object: [String: Any], to handle: FileHandle = .standardOutput) {
    var data = try! JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
    data.append(0x0A)
    handle.write(data)
}

switch args[1] {
case "crop":
    // Every capture is scaled to display points, so one detector reads them all.
    let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: args[2]) as CFURL, nil)!
    let image = CGImageSourceCreateImageAtIndex(source, 0, nil)!
    // The preview probe saves only a 1200 x 140 strip of synthetic pixels.
    let preview = args.count == 4 && args[3] == "preview"
    let width = Int(region.width), height = Int(region.height)
    var pixels = [UInt8](repeating: 0, count: width * height * 4)
    let context = CGContext(data: &pixels, width: width, height: height, bitsPerComponent: 8,
                            bytesPerRow: width * 4, space: CGColorSpace(name: CGColorSpace.sRGB)!,
                            bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
    context.interpolationQuality = .high
    // CoreGraphics counts up from the bottom edge.
    let frame = preview ? CGRect(x: 0, y: 0, width: 1200, height: 140)
                        : CGRect(x: -region.minX, y: region.maxY - display.height,
                                 width: display.width, height: display.height)
    context.draw(image, in: frame)
    var rgb = Data(capacity: width * height * 3)
    for index in stride(from: 0, to: pixels.count, by: 4) { rgb.append(contentsOf: pixels[index..<index + 3]) }
    var result: [String: Any] = ["width": image.width, "height": image.height, "rgb": rgb.base64EncodedString()]
    if preview {
        context.draw(image, in: frame.offsetBy(dx: -1100, dy: 0))
        result["cover"] = Array(pixels[(70 * width * 4)...].prefix(3))
    }
    emit(result)
    exit(0)

case "watch":
    FileManager.default.createFile(atPath: args[2], contents: nil)
    let out = FileHandle(forWritingAtPath: args[2])!
    while true {
        let rows = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
        // Front to back, whatever the layer, so a cover cannot go unnoticed.
        let windows = rows.compactMap { row -> [String: Any]? in
            guard let bounds = CGRect(dictionaryRepresentation: row["kCGWindowBounds"] as! CFDictionary),
                  bounds.intersects(region) else { return nil }
            return ["id": row["kCGWindowNumber"]!, "owner": row["kCGWindowOwnerName"] ?? "",
                    "layer": row["kCGWindowLayer"]!]
        }
        emit(["time": Date().timeIntervalSince1970, "windows": windows], to: out)
        usleep(10_000)
    }

case "stage":
    break
default:
    exit(2)
}

final class Anchor: NSView {
    // The service presses this through Accessibility. It draws nothing, so
    // the stage stays flat under the cursor.
    override func isAccessibilityElement() -> Bool { true }
    override func accessibilityRole() -> NSAccessibility.Role? { .button }
    override func accessibilityLabel() -> String? { "Anchor" }
    override func accessibilityPerformPress() -> Bool { emit(["pressed": true]); return true }
}

final class Stage: NSView {
    var tick = 0
    var frozen = false
    override var isFlipped: Bool { true }

    override func draw(_ dirty: NSRect) {
        NSColor(srgbRed: 0.10, green: 0.55, blue: 0.35, alpha: 1).setFill()
        bounds.fill()
        let top = args.count == 3 ? 610 : 480
        let check = (tick >> 8 ^ tick ^ 0xA5) & 0xFF
        let bits = tick << 8 | check
        for index in 0..<24 {
            (bits >> (23 - index) & 1 == 1 ? NSColor.white : .black).setFill()
            NSRect(x: 280 + index % 8 * 24, y: top + index / 8 * 24, width: 24, height: 24).fill()
        }
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let window = NSWindow(contentRect: NSRect(origin: .zero, size: display), styleMask: [.borderless],
                      backing: .buffered, defer: false)
window.title = "Exclusion stage"
window.isReleasedWhenClosed = false
let stage = Stage(frame: NSRect(origin: .zero, size: display))
let anchor = Anchor(frame: NSRect(x: 110, y: 505, width: 60, height: 30))
stage.addSubview(anchor)
window.contentView = stage
window.orderFrontRegardless()
emit(["window": window.windowNumber, "pid": ProcessInfo.processInfo.processIdentifier,
      "scale": window.backingScaleFactor])
Timer.scheduledTimer(withTimeInterval: 0.01, repeats: true) { _ in
    if args.count == 3, let command = try? String(contentsOfFile: args[2], encoding: .utf8) {
        switch command {
        case "freeze":
            stage.frozen = true
            stage.tick = 0xC0DE
            stage.needsDisplay = true
        case "resume": stage.frozen = false
        case "busy": break
        case "resize": window.setContentSize(NSSize(width: 1200, height: 800))
        case "reset": window.setFrame(NSRect(origin: .zero, size: display), display: true)
        case "sheet":
            let sheet = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 280, height: 130),
                                 styleMask: [.titled], backing: .buffered, defer: false)
            sheet.title = "Preview sheet"
            window.beginSheet(sheet)
        case "dismiss": window.endSheet(window.attachedSheet!)
        case "withdraw": window.orderOut(nil)
        default: return
        }
        emit(["command": command, "width": window.frame.width])
        try! FileManager.default.removeItem(atPath: args[2])
        if command == "busy" { usleep(650_000) }
    }
    let tick = Int(Date().timeIntervalSince1970 * 20) & 0xFFFF
    if !stage.frozen && tick != stage.tick { stage.tick = tick; stage.needsDisplay = true }
}
app.run()
