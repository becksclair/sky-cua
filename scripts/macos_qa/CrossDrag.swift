// Two disposable applications. Only AppKit's dragging pasteboard carries the token.
import AppKit

let args = CommandLine.arguments
guard args.count == 5 else { exit(2) }
let role = args[1]
let source = role == "DragSource"
let directory = URL(fileURLWithPath: args[2], isDirectory: true)
let token = args[3]
let mode = args[4]
let app = NSApplication.shared
app.setActivationPolicy(.regular)
let screens = NSScreen.screens
let primary = screens[0]
let seam: CGFloat
let y: CGFloat
if mode == "guest" {
  guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1", screens.count == 1 else { exit(2) }
  seam = primary.frame.midX
  // Keep the entire gesture below system reminder panels on the guest display.
  y = primary.visibleFrame.minY + 70
} else {
  guard ["to-left", "to-right"].contains(mode), screens.count == 2,
    primary.frame.minX == 0, primary.backingScaleFactor == 2,
    screens[1].frame.minX < 0, screens[1].frame.maxX == 0,
    screens[1].backingScaleFactor == 1, primary.visibleFrame.width >= 360,
    screens[1].visibleFrame.width >= 360
  else { exit(3) }
  let bottom = max(primary.visibleFrame.minY, screens[1].visibleFrame.minY)
  let top = min(primary.visibleFrame.maxY, screens[1].visibleFrame.maxY)
  guard top - bottom > 440 else { exit(3) }
  seam = 0
  y = floor((top + bottom) / 2) - 100
}
let left = source != (mode == "to-left")
let rect = NSRect(x: seam - (left ? 360 : 0), y: y, width: 360, height: 200)
let tokenType = NSPasteboard.PasteboardType("org.sky-cua.qa.cross-window")
let owner = NSWindow(contentRect: rect, styleMask: [.titled], backing: .buffered, defer: false)
owner.title = role
owner.tabbingMode = .disallowed
owner.isReleasedWhenClosed = false

@MainActor func record(_ event: String, _ win: NSWindow) {
  let point = CGEvent(source: nil)!.location
  let row: [String: Any] = [
    "event": event, "window": win.windowNumber,
    "time": Date().timeIntervalSince1970, "pointer": [point.x, point.y],
    "buttons": NSEvent.pressedMouseButtons, "scale": win.backingScaleFactor,
    "frame": [
      win.frame.minX, primary.frame.maxY - win.frame.maxY, win.frame.width, win.frame.height,
    ],
    "center_x": win.frame.midX, "center_y": primary.frame.maxY - (win.frame.minY + 100),
    "front": NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0,
  ]
  print(String(decoding: try! JSONSerialization.data(withJSONObject: row), as: UTF8.self))
  fflush(stdout)
}

final class Pad: NSView, NSDraggingSource {
  var name = ""
  var received = [String]()
  var armed = false
  override func draw(_ dirty: NSRect) {
    let color: NSColor =
      name == "Source"
      ? .systemBlue
      : (name == "Accept" ? (received.isEmpty ? .systemGray : .systemGreen) : .systemRed)
    color.setFill()
    bounds.fill()
    (name as NSString).draw(
      at: NSPoint(x: 10, y: 30), withAttributes: [.foregroundColor: NSColor.white])
  }

  override func mouseDown(with event: NSEvent) {
    armed = name == "Source"
    record(armed ? "down" : "unexpected", window!)
  }
  override func mouseUp(with event: NSEvent) {
    armed = false
    record("up", window!)
  }
  override func mouseDragged(with event: NSEvent) {
    guard armed else { return }
    armed = false
    let item = NSPasteboardItem()
    item.setString(token, forType: tokenType)
    let drag = NSDraggingItem(pasteboardWriter: item)
    let image = NSImage(size: bounds.size, flipped: false) { area in
      NSColor.systemBlue.setFill()
      area.fill()
      return true
    }
    drag.setDraggingFrame(bounds, contents: image)
    let session = beginDraggingSession(with: [drag], event: event, source: self)
    session.animatesToStartingPositionsOnCancelOrFail = false
  }
  func draggingSession(
    _ session: NSDraggingSession, sourceOperationMaskFor context: NSDraggingContext
  ) -> NSDragOperation {
    context == .outsideApplication ? .copy : []
  }
  func draggingSession(_ session: NSDraggingSession, willBeginAt point: NSPoint) {
    record("session", window!)
  }
  func draggingSession(
    _ session: NSDraggingSession, endedAt point: NSPoint, operation: NSDragOperation
  ) {
    record(operation == .copy ? "finished" : "cancelled", window!)
  }
  override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
    record(name, window!)
    return name == "Reject" ? [] : .copy
  }
  override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
    record("perform-" + name, window!)
    guard sender.draggingSource == nil, sender.draggingPasteboard.pasteboardItems?.count == 1,
      let value = sender.draggingPasteboard.string(forType: tokenType)
    else { return false }
    received.append(value)
    needsDisplay = true
    return true
  }
}

@MainActor func pad(_ win: NSWindow, _ name: String, _ frame: NSRect) -> Pad {
  let view = Pad(frame: frame)
  view.name = name
  view.setAccessibilityElement(true)
  view.setAccessibilityRole(.group)
  view.setAccessibilityLabel(name)
  if name != "Source" { view.registerForDraggedTypes([tokenType]) }
  win.contentView!.addSubview(view)
  return view
}
MainActor.assumeIsolated {
  let active = pad(
    owner, source ? "Source" : "Accept", NSRect(x: 115, y: 60, width: 130, height: 80))
  if !source { _ = pad(owner, "Reject", NSRect(x: left ? 10 : 270, y: 60, width: 80, height: 80)) }
  let cover = NSWindow(
    contentRect: NSRect(x: rect.minX + 115, y: y + 260, width: 130, height: 80),
    styleMask: [.borderless], backing: .buffered, defer: false)
  cover.level = .popUpMenu
  cover.title = "Decoy"
  let decoy = pad(cover, "Decoy", NSRect(x: 0, y: 0, width: 130, height: 80))
  if !source { cover.orderFrontRegardless() }
  owner.makeKeyAndOrderFront(nil)
  app.activate()
  // AppKit can initially place a negative-x window on the primary display.
  owner.setFrameOrigin(rect.origin)
  record("ready", owner)
  let initial = owner.frame
  var pressed = false
  let timer = Timer(timeInterval: 0.01, repeats: true) { _ in
    MainActor.assumeIsolated {
      if !source {
        let held = NSEvent.pressedMouseButtons & 1 != 0
        if held != pressed {
          record(held ? "pressed" : "released", owner)
          pressed = held
        }
      }
      let file = directory.appendingPathComponent(role)
      guard let command = try? String(contentsOf: file, encoding: .utf8) else { return }
      switch command {
      case "front":
        owner.makeKeyAndOrderFront(nil)
        app.activate()
      case "reset":
        owner.setFrame(initial, display: true)
        cover.setFrameOrigin(NSPoint(x: rect.minX + 115, y: y + 260))
        active.received = []
        active.needsDisplay = true
      case "backstop":
        cover.setFrameOrigin(NSPoint(x: seam + (left ? 115 : -245), y: y + 60))
        cover.orderFrontRegardless()
      case "block":
        cover.setFrameOrigin(NSPoint(x: rect.minX + 115, y: y + 60))
        cover.orderFrontRegardless()
      case "shift": owner.setFrameOrigin(NSPoint(x: initial.minX, y: initial.minY - 50))
      case "close": owner.close()
      case "read":
        record("state", owner)
        try! JSONSerialization.data(withJSONObject: [active.received, decoy.received]).write(
          to: directory.appendingPathComponent(role + ".json"), options: .atomic)
      default: fatalError("invalid command")
      }
      try! FileManager.default.removeItem(at: file)
    }
  }
  RunLoop.main.add(timer, forMode: .common)
  app.run()
}
