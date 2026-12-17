// One guest-only window for an operator session. It logs every effect and
// every input event on its own, and knows nothing about what a plan expects.
// "person" runs a separate process that stands in for the person at the Mac.
import AppKit
import Carbon

guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1" else { exit(2) }

func now() -> UInt64 { clock_gettime_nsec_np(CLOCK_MONOTONIC) }

func emit(_ row: [String: Any]) {
    let data = try! JSONSerialization.data(withJSONObject: row, options: [.sortedKeys])
    print(String(decoding: data, as: UTF8.self))
    fflush(stdout)
}

/// Counts installed event taps of one process. Looking changes none of them.
func taps(of pid: pid_t) -> Int {
    var count: UInt32 = 0
    precondition(CGGetEventTapList(0, nil, &count) == .success)
    var taps = [CGEventTapInformation](repeating: CGEventTapInformation(), count: Int(count) + 8)
    precondition(CGGetEventTapList(UInt32(taps.count), &taps, &count) == .success)
    return taps.prefix(Int(count)).filter { $0.tappingProcess == pid }.count
}

/// Counts keys, modifiers and buttons that the login session sees as down.
func held() -> Int {
    let state = CGEventSourceStateID.combinedSessionState
    let keys = (0..<128).filter { CGEventSource.keyState(state, key: CGKeyCode($0)) }
    let buttons = (0..<32).filter { CGEventSource.buttonState(state, button: CGMouseButton(rawValue: $0)!) }
    return keys.count + buttons.count
}

if CommandLine.arguments[1] == "person" {
    let source = CGEventSource(stateID: .hidSystemState)!
    source.localEventsSuppressionInterval = 0
    while let line = readLine() {
        let words = line.split(separator: " ")
        let value = Int32(words[1])!
        switch words[0] {
        case "key":
            let events = [true, false].map { down in
                CGEvent(keyboardEventSource: source, virtualKey: CGKeyCode(value), keyDown: down)!
            }
            let posted = now()
            for event in events {
                event.flags = []
                event.post(tap: .cghidEventTap)
            }
            emit(["posted": posted])
        case "taps": emit(["taps": taps(of: value)])
        case "held": emit(["held": held()])
        default: exit(3)
        }
    }
    exit(0)
}

let role = CommandLine.arguments[1]
let directory = URL(fileURLWithPath: CommandLine.arguments[2], isDirectory: true)
let marker = directory.appendingPathComponent(role)
let gate = directory.appendingPathComponent("gate")
let resume = directory.appendingPathComponent("resume")
let names = ["North", "South", "East", "West"]
let app = NSApplication.shared
app.setActivationPolicy(.regular)
var count = 0
/// Holds the control read that follows this press.
var holdAfter: Int?

final class Document: NSWindow {
    override func sendEvent(_ event: NSEvent) {
        switch event.type {
        case .keyDown, .keyUp:
            emit(["event": "key", "code": event.keyCode, "down": event.type == .keyDown, "ns": now()])
        case .flagsChanged, .scrollWheel, .leftMouseDown, .leftMouseUp, .rightMouseDown,
             .rightMouseUp, .otherMouseDown, .otherMouseUp:
            emit(["event": "other", "type": event.type.rawValue, "ns": now()])
        default: super.sendEvent(event)
        }
    }
}

final class Choice: NSButton {
    override func accessibilityTitle() -> String? {
        // Only a control read between two presses gets here. The readback of
        // the press before it asks for the window title alone.
        if count == holdAfter && title == names[2] {
            holdAfter = nil
            let start = now()
            try! Data().write(to: gate)
            var released = false
            for _ in 0..<80 where !released {
                Thread.sleep(forTimeInterval: 0.01)
                released = FileManager.default.fileExists(atPath: resume.path)
            }
            emit(["event": "held", "ns": start, "until": now(), "released": released])
        }
        return super.accessibilityTitle()
    }

    @objc func choose() {
        let start = now()
        count += 1
        window!.title = "Operator \(count) \(title)"
        emit(["event": "press", "n": count, "key": title, "window": window!.windowNumber,
              "start": start, "ns": now()])
    }
}

let document = Document(contentRect: NSRect(x: 180, y: 210, width: 480, height: 300),
                        styleMask: [.titled, .closable], backing: .buffered, defer: false)
document.title = "Operator 0"
document.tabbingMode = .disallowed
for (i, name) in names.enumerated() {
    let button = Choice(title: name, target: nil, action: #selector(Choice.choose))
    button.target = button
    button.bezelStyle = .regularSquare
    button.frame = NSRect(x: 40 + (i % 2) * 210, y: 160 - (i / 2) * 120, width: 180, height: 90)
    document.contentView!.addSubview(button)
}
document.makeKeyAndOrderFront(nil)
emit(["event": "window", "window": document.windowNumber])

Timer.scheduledTimer(withTimeInterval: 0.01, repeats: true) { _ in
    guard let command = try? String(contentsOf: marker, encoding: .utf8) else { return }
    switch command {
    case "hold": holdAfter = count + 2
    // While an app asks for secure input, no monitor may arm.
    case "secure": precondition(EnableSecureEventInput() == noErr)
    case "unsecure": precondition(DisableSecureEventInput() == noErr)
    default:
        document.makeKeyAndOrderFront(nil)
        app.activate()
    }
    try! FileManager.default.removeItem(at: marker)
}
app.run()
