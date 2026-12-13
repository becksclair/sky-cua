// Throwaway apps for desktop_launch_app checks. Launch Services starts them
// without arguments or the Sky Box environment, so the bundle identifier picks
// the behaviour and every record lands beside the bundle:
//   launches.log      one JSON line per process start, written independently
//   <Role>.state      the Increment button's press count
// Roles: NoWindow shows no window; any other role shows one window with an
// Increment button. No input is posted by the fixture.
import AppKit

let bundle = Bundle.main
let identifier = bundle.bundleIdentifier ?? ""
let prefix = "org.sky-cua.qa.launch."
guard identifier.hasPrefix(prefix) else { exit(2) }
let role = String(identifier.dropFirst(prefix.count))
let records = bundle.bundleURL.deletingLastPathComponent()

func append(_ line: String, to name: String) {
    let url = records.appendingPathComponent(name)
    let data = Data((line + "\n").utf8)
    if let handle = try? FileHandle(forWritingTo: url) {
        handle.seekToEndOfFile()
        handle.write(data)
        try? handle.close()
    } else {
        try? data.write(to: url)
    }
}

append("{\"role\":\"\(role)\",\"pid\":\(getpid())}", to: "launches.log")

final class Counter: NSObject {
    var presses = 0
    @objc func increment(_ sender: NSButton) {
        presses += 1
        try? "\(presses)".write(to: records.appendingPathComponent("\(role).state"),
                                atomically: true, encoding: .utf8)
        sender.title = "Increment \(presses)"
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let counter = Counter()
var window: NSWindow?
if role != "NoWindow" {
    let frame = NSRect(x: 240, y: 240, width: 360, height: 160)
    let created = NSWindow(contentRect: frame, styleMask: [.titled], backing: .buffered, defer: false)
    created.title = "\(role) window"
    let button = NSButton(title: "Increment", target: counter, action: #selector(Counter.increment(_:)))
    button.frame = NSRect(x: 110, y: 60, width: 140, height: 32)
    created.contentView?.addSubview(button)
    created.isReleasedWhenClosed = false
    created.orderFrontRegardless()
    window = created
}
app.run()
