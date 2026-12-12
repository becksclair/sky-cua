// Synthetic scroll windows for desktop MCP tests. Window titles report each
// region's first visible line or offset.
import AppKit

let args = CommandLine.arguments
guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }

func emit(_ object: [String: Any]) {
    let data = try! JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
    print(String(decoding: data, as: UTF8.self))
    fflush(stdout)
}

// The issue's reproduction: a wheel event carrying the same window fields and
// window-local location as a working background click, posted to the process.
if args[1] == "wheel" {
    let (pid, window) = (Int32(args[2])!, Int64(args[3])!)
    let (x, y, originX, originY) = (Double(args[4])!, Double(args[5])!, Double(args[6])!, Double(args[7])!)
    typealias SetWindowLocation = @convention(c) (CGEvent, CGPoint) -> Void
    guard let symbol = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "CGEventSetWindowLocation"),
          let event = CGEvent(scrollWheelEvent2Source: nil, units: .line, wheelCount: 1,
                              wheel1: Int32(args[8])!, wheel2: 0, wheel3: 0)
    else { exit(4) }
    event.location = CGPoint(x: x, y: y)
    event.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: window)
    event.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: window)
    unsafeBitCast(symbol, to: SetWindowLocation.self)(event, CGPoint(x: x - originX, y: y - originY))
    event.postToPid(pid)
    emit(["posted": window])
    exit(0)
}

let role = args[1]
let app = NSApplication.shared
app.setActivationPolicy(.regular)

func numbered(_ prefix: String, _ count: Int) -> String {
    (1...count).map { String(format: "%@ line %03d", prefix, $0) }.joined(separator: "\n")
}

final class Flipped: NSView {
    override var isFlipped: Bool { true }
}

/// A region whose first visible line or vertical offset is reported.
final class Region {
    let name: String
    let scroll: NSScrollView
    init(_ name: String, _ scroll: NSScrollView) {
        self.name = name
        self.scroll = scroll
    }

    var state: String {
        let clip = scroll.contentView
        if let text = scroll.documentView as? NSTextView,
           let layout = text.layoutManager, let container = text.textContainer
        {
            let glyph = layout.glyphIndex(for: NSPoint(x: 1, y: clip.bounds.minY + 1), in: container)
            let index = layout.characterIndexForGlyph(at: glyph)
            let prefix = (text.string as NSString).substring(to: index)
            return "\(name)=\(prefix.filter { $0 == "\n" }.count + 1)"
        }
        return "\(name)=\(Int(clip.bounds.minY.rounded()))"
    }
}

final class ScrollWindow: NSWindow {
    var label = ""
    var regions: [Region] = []

    func publish(_ changed: String?) {
        title = ([label] + regions.map(\.state)).joined(separator: " ")
        if let changed { emit(["scrolled": changed, "title": title, "window": windowNumber]) }
    }

    override func sendEvent(_ event: NSEvent) {
        if event.type == .scrollWheel {
            emit(["wheel": label, "dy": event.scrollingDeltaY, "window": windowNumber])
        }
        super.sendEvent(event)
    }
}

func textRegion(_ name: String, _ lines: Int, _ frame: NSRect) -> Region {
    let scroll = NSTextView.scrollableTextView()
    scroll.frame = frame
    scroll.hasVerticalScroller = true
    scroll.scrollerStyle = .legacy
    let text = scroll.documentView as! NSTextView
    text.string = numbered(name.capitalized, lines)
    text.font = NSFont.monospacedSystemFont(ofSize: 13, weight: .regular)
    text.isEditable = false
    text.setAccessibilityLabel(name.capitalized)
    return Region(name, scroll)
}

func watch(_ window: ScrollWindow, _ region: Region) {
    let clip = region.scroll.contentView
    clip.postsBoundsChangedNotifications = true
    NotificationCenter.default.addObserver(
        forName: NSView.boundsDidChangeNotification, object: clip, queue: .main
    ) { _ in window.publish(region.name) }
}

func makeWindow(_ label: String, frame: NSRect, nested: Bool) -> ScrollWindow {
    let window = ScrollWindow(contentRect: frame, styleMask: [.titled, .closable, .resizable],
                              backing: .buffered, defer: false)
    window.label = label
    window.isReleasedWhenClosed = false
    window.tabbingMode = .disallowed
    let content = window.contentView!
    let height = frame.height
    let doc = textRegion("doc", 400, NSRect(x: 0, y: 0, width: nested ? 300 : frame.width, height: height))
    content.addSubview(doc.scroll)
    window.regions = [doc]
    if nested {
        // An outer scroller whose content holds labels and an inner text scroller.
        let outer = NSScrollView(frame: NSRect(x: 320, y: 0, width: frame.width - 320, height: height))
        outer.hasVerticalScroller = true
        outer.scrollerStyle = .legacy
        let page = Flipped(frame: NSRect(x: 0, y: 0, width: frame.width - 340, height: 1600))
        for row in 0..<40 {
            let field = NSTextField(labelWithString: String(format: "Outer row %02d", row + 1))
            field.frame = NSRect(x: 8, y: CGFloat(row) * 40 + (row >= 3 ? 220 : 0), width: 200, height: 20)
            page.addSubview(field)
        }
        let inner = textRegion("inner", 200, NSRect(x: 8, y: 130, width: frame.width - 360, height: 200))
        page.addSubview(inner.scroll)
        outer.documentView = page
        content.addSubview(outer)
        window.regions += [Region("outer", outer), inner]
    }
    window.regions.forEach { watch(window, $0) }
    window.publish(nil)
    window.makeKeyAndOrderFront(nil)
    emit(["created": label, "window": window.windowNumber,
          "pid": ProcessInfo.processInfo.processIdentifier])
    return window
}

let sibling = makeWindow("ScrollSibling", frame: NSRect(x: 560, y: 80, width: 420, height: 300), nested: false)
let target = makeWindow("ScrollTarget", frame: NSRect(x: 120, y: 200, width: 660, height: 440), nested: true)
_ = sibling
_ = target
app.activate()
app.run()
