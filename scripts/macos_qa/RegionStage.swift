// A synthetic document whose changes are known exactly. No input is posted.
//
//   RegionStage stage <command>   draws the document, takes "<mode> [tick]"
//   RegionStage cover             an unrelated window over part of it
//
// The mark matches the one in sky-cua-capture's region fixture.
import AppKit

let args = CommandLine.arguments
guard ProcessInfo.processInfo.environment["SKY_BOX"] == "1", args.count >= 2 else { exit(2) }

func emit(_ object: [String: Any]) {
    var data = try! JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
    data.append(0x0A)
    FileHandle.standardOutput.write(data)
}

func mix(_ a: Int, _ b: Int) -> UInt32 {
    var x = UInt32(truncatingIfNeeded: a) &* 0x9E37_79B9 ^ UInt32(truncatingIfNeeded: b) &* 0x85EB_CA6B
    x ^= x >> 15
    x = x &* 0xC2B2_AE35
    return x ^ x >> 13
}

final class Document: NSView {
    static let mark = NSRect(x: 280, y: 40, width: 96, height: 36)
    static let caretArea = NSRect(x: 420, y: 130, width: 2, height: 18)
    static let wordArea = NSRect(x: 230, y: 82, width: 48, height: 10)
    static let noise = NSRect(x: 500, y: 200, width: 200, height: 200)
    static let text = NSRect(x: 200, y: 108, width: 1200, height: 756)
    var tick = 0xC0DE, word = 0, scroll = 0, noiseSeed = 0
    var caret = false, sparse = false, animated = false

    override var isFlipped: Bool { true }
    override var isOpaque: Bool { true }

    static var corners: [NSRect] {
        [(3, 3), (1430, 3), (3, 890), (1430, 890)].map { NSRect(x: $0.0, y: $0.1, width: 5, height: 5) }
    }

    func letters(_ x: CGFloat, _ y: CGFloat, _ count: Int, _ seed: Int, _ dirty: NSRect) {
        guard dirty.intersects(NSRect(x: x, y: y, width: CGFloat(count * 8), height: 12)) else { return }
        NSColor(srgbRed: 0.15, green: 0.16, blue: 0.19, alpha: 1).setFill()
        for letter in 0..<count {
            let shape = mix(seed, letter)
            if shape % 6 == 0 { continue }
            for stroke in 0..<4 {
                let bits = shape >> UInt32(stroke * 5 + 3)
                let tall = bits & 1 == 0
                let dy = min(Int(bits >> 2 & 7), tall ? 2 : 9)
                NSRect(x: x + CGFloat(letter * 8 + Int(bits & 3)), y: y + CGFloat(dy),
                       width: tall ? 1 : 4, height: tall ? 8 : 1).fill()
            }
        }
    }

    override func draw(_ dirty: NSRect) {
        NSGraphicsContext.current!.shouldAntialias = false
        NSColor(srgbRed: 0.96, green: 0.96, blue: 0.95, alpha: 1).setFill()
        dirty.fill()
        for line in 0..<42 {
            letters(Self.text.minX, Self.text.minY + CGFloat(line * 18), 140, 1000 + line + scroll, dirty)
        }
        letters(Self.wordArea.minX, Self.wordArea.minY, 6, 8000 + word, dirty)
        if caret { NSColor.black.setFill(); Self.caretArea.fill() }
        if animated {
            for cell in 0..<400 {
                let shade = CGFloat(mix(cell, noiseSeed) & 255) / 255
                NSColor(srgbRed: shade, green: 1 - shade, blue: shade / 2, alpha: 1).setFill()
                NSRect(x: 500 + cell % 20 * 10, y: 200 + cell / 20 * 10, width: 10, height: 10).fill()
            }
        }
        if sparse { NSColor.red.setFill(); Self.corners.forEach { $0.fill() } }
        let bits = tick << 8 | (tick >> 8 ^ tick ^ 0xA5) & 0xFF
        for index in 0..<24 {
            (bits >> (23 - index) & 1 == 1 ? NSColor.white : .black).setFill()
            NSRect(x: 280 + index % 8 * 12, y: 40 + index / 8 * 12, width: 12, height: 12).fill()
        }
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)

if args[1] == "cover" {
    let cover = NSWindow(contentRect: NSRect(x: 1000, y: 300, width: 200, height: 300), styleMask: [.borderless],
                         backing: .buffered, defer: false)
    cover.backgroundColor = NSColor(srgbRed: 0.1, green: 0.2, blue: 0.9, alpha: 1)
    // The stage can finish launching after this process and regain the front.
    cover.level = .floating
    cover.orderFrontRegardless()
    emit(["window": cover.windowNumber])
    withExtendedLifetime(cover) { app.run() }
}

let full = NSRect(x: 0, y: 0, width: 1440, height: 900)
let window = NSWindow(contentRect: full, styleMask: [.borderless], backing: .buffered, defer: false)
window.title = "Region stage"
window.isReleasedWhenClosed = false
let document = Document(frame: full)
window.contentView = document
window.orderFrontRegardless()
emit(["window": window.windowNumber, "pid": ProcessInfo.processInfo.processIdentifier,
      "scale": window.backingScaleFactor])

var mode = "still"
var step = 0

Timer.scheduledTimer(withTimeInterval: 1.0 / 60, repeats: true) { _ in
    if let command = try? String(contentsOfFile: args[2], encoding: .utf8), !command.isEmpty {
        let words = command.split(separator: " ")
        mode = String(words[0])
        if words.count == 2 {
            document.tick = Int(words[1])!
            document.setNeedsDisplay(Document.mark)
        }
        switch mode {
        case "resize": window.setFrame(NSRect(x: 60, y: 80, width: 1200, height: 800), display: true)
        case "reset": window.setFrame(full, display: true)
        case "sheet":
            window.beginSheet(NSWindow(contentRect: NSRect(x: 0, y: 0, width: 280, height: 130),
                                       styleMask: [.titled], backing: .buffered, defer: false))
        case "dismiss": window.endSheet(window.attachedSheet!)
        default: break
        }
        emit(["command": command])
        try! FileManager.default.removeItem(atPath: args[2])
    }
    step += 1
    switch mode {
    case "caret" where step % 6 == 0:
        document.caret.toggle()
        document.setNeedsDisplay(Document.caretArea)
    case "word" where step % 6 == 0:
        document.word += 1
        document.setNeedsDisplay(Document.wordArea)
    case "mark" where step % 3 == 0, "repaint" where step % 3 == 0:
        document.tick = (document.tick + 1) & 0xFFFF
        // Many applications invalidate everything for one small change.
        document.setNeedsDisplay(mode == "repaint" ? document.bounds : Document.mark)
    case "sparse" where step % 6 == 0:
        document.sparse.toggle()
        Document.corners.forEach(document.setNeedsDisplay)
    case "animate" where step % 2 == 0:
        document.animated = true
        document.noiseSeed += 1
        document.setNeedsDisplay(Document.noise)
    case "scroll" where step % 2 == 0:
        document.scroll += 1
        document.setNeedsDisplay(Document.text)
    default:
        break
    }
}
app.run()
