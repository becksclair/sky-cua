// Native scaling from one 2x window to RGB rows ready for a CPU encoder.
// Synthetic pixels only. It opens no window and captures nothing.
//
//   swiftc -O scripts/macos_qa/RegionTransfer.swift -o RegionTransfer && ./RegionTransfer
//
// Compare with `region_costs` in sky-cua-capture on the same machine.
import Accelerate
import CoreImage
import VideoToolbox

let source = (width: 2880, height: 1800), target = (width: 1440, height: 900)
let runs = 60
let bgra = kCVPixelFormatType_32BGRA

func pool(_ width: Int, _ height: Int) -> CVPixelBufferPool {
    var pool: CVPixelBufferPool?
    let buffer = [kCVPixelBufferPixelFormatTypeKey: bgra, kCVPixelBufferWidthKey: width,
                  kCVPixelBufferHeightKey: height, kCVPixelBufferIOSurfacePropertiesKey: [:]] as [CFString: Any]
    precondition(CVPixelBufferPoolCreate(nil, nil, buffer as CFDictionary, &pool) == 0)
    return pool!
}

// A pool never holds more than two outputs. Reaching the limit is an error.
func take(_ pool: CVPixelBufferPool) -> CVPixelBuffer {
    var buffer: CVPixelBuffer?
    let limit = [kCVPixelBufferPoolAllocationThresholdKey: 2] as CFDictionary
    precondition(CVPixelBufferPoolCreatePixelBufferWithAuxAttributes(nil, pool, limit, &buffer) == 0)
    return buffer!
}

func view(_ buffer: CVPixelBuffer) -> vImage_Buffer {
    vImage_Buffer(data: CVPixelBufferGetBaseAddress(buffer), height: vImagePixelCount(CVPixelBufferGetHeight(buffer)),
                  width: vImagePixelCount(CVPixelBufferGetWidth(buffer)), rowBytes: CVPixelBufferGetBytesPerRow(buffer))
}

func rgb(_ image: vImage_Buffer) -> [UInt8] {
    var image = image
    let width = Int(image.width), height = Int(image.height)
    return [UInt8](unsafeUninitializedCapacity: width * height * 3) { bytes, count in
        var out = vImage_Buffer(data: bytes.baseAddress, height: image.height, width: image.width, rowBytes: width * 3)
        precondition(vImageConvert_BGRA8888toRGB888(&image, &out, 0) == 0)
        count = width * height * 3
    }
}

func read(_ buffer: CVPixelBuffer) -> [UInt8] {
    CVPixelBufferLockBaseAddress(buffer, .readOnly)
    defer { CVPixelBufferUnlockBaseAddress(buffer, .readOnly) }
    return rgb(view(buffer))
}

func cpu() -> Double { Double(clock_gettime_nsec_np(CLOCK_PROCESS_CPUTIME_ID)) / 1e6 }
func wall() -> Double { Double(clock_gettime_nsec_np(CLOCK_UPTIME_RAW)) / 1e6 }

func percentiles(_ values: [Double]) -> String {
    let sorted = values.sorted()
    return [50, 95].map { String(format: "%7.2f", sorted[(sorted.count * $0 + 99) / 100 - 1]) }.joined(separator: " ")
}

func measure(_ name: String, retained: Int, _ work: () -> Double?) {
    var walls = [Double](), cpus = [Double](), gpus = [Double]()
    for run in 0..<(runs + 1) {
        autoreleasepool {
            let start = (wall(), cpu())
            let gpu = work()
            // The first call also builds sessions and shaders.
            if run == 0 { print(name, "first call", String(format: "%.2f ms", wall() - start.0)); return }
            walls.append(wall() - start.0)
            cpus.append(cpu() - start.1)
            if let gpu { gpus.append(gpu) }
        }
    }
    print(name, "wall", percentiles(walls), "process CPU", percentiles(cpus),
          gpus.isEmpty ? "" : "GPU " + percentiles(gpus), "retained", retained, "bytes")
}

// Text-like strokes, so a resampler has edges to blend.
let window = take(pool(source.width, source.height))
CVPixelBufferLockBaseAddress(window, [])
var image = view(window)
var state: UInt32 = 175
for y in 0..<source.height {
    let row = image.data.advanced(by: y * image.rowBytes).assumingMemoryBound(to: UInt32.self)
    for x in 0..<source.width {
        if y % 2 == 0 && x % 2 == 0 { state ^= state << 13; state ^= state >> 17; state ^= state << 5 }
        row[x] = (y / 18) % 2 == 0 && (x / 16) % 6 != 0 && state % 4 == 0 ? 0xFF26_2A30 : 0xFFF6_F6F4
    }
}
CVPixelBufferUnlockBaseAddress(window, [])

func vimage(_ input: vImage_Buffer, _ width: Int, _ height: Int) -> [UInt8] {
    var input = input, scaled = vImage_Buffer()
    precondition(vImageBuffer_Init(&scaled, vImagePixelCount(height), vImagePixelCount(width), 32, 0) == 0)
    defer { free(scaled.data) }
    precondition(vImageScale_ARGB8888(&input, &scaled, nil, 0) == 0)
    return rgb(scaled)
}

func locked<R>(_ work: () -> R) -> R {
    CVPixelBufferLockBaseAddress(window, .readOnly)
    defer { CVPixelBufferUnlockBaseAddress(window, .readOnly) }
    image = view(window)
    return work()
}

measure("Accelerate", retained: 0) { locked { _ = vimage(image, target.width, target.height) }; return nil }

let outputs = pool(target.width, target.height)
let outputBytes = CVPixelBufferGetDataSize(take(outputs))
var session: VTPixelTransferSession?
precondition(VTPixelTransferSessionCreate(allocator: nil, pixelTransferSessionOut: &session) == 0)
measure("VideoToolbox", retained: outputBytes) {
    let output = take(outputs)
    precondition(VTPixelTransferSessionTransferImage(session!, from: window, to: output) == 0)
    _ = read(output)
    return nil
}

let context = CIContext(options: [.workingColorSpace: NSNull(), .outputColorSpace: NSNull(), .cacheIntermediates: false])
measure("Core Image", retained: outputBytes) {
    let output = take(outputs)
    let scaled = CIImage(cvPixelBuffer: window).applyingFilter(
        "CILanczosScaleTransform", parameters: [kCIInputScaleKey: 0.5, kCIInputAspectRatioKey: 1.0])
    let destination = CIRenderDestination(pixelBuffer: output)
    let info = try! context.startTask(toRender: scaled, to: destination).waitUntilCompleted()
    _ = read(output)
    return info.kernelExecutionTime * 1000
}

// Scale a patch alone and compare it with the same area of the whole image.
let patch = (x: 301, y: 203, width: 160, height: 96)
let (whole, alone) = locked {
    let start = image.data.advanced(by: patch.y * 2 * image.rowBytes + patch.x * 8)
    let crop = vImage_Buffer(data: start, height: vImagePixelCount(patch.height * 2),
                             width: vImagePixelCount(patch.width * 2), rowBytes: image.rowBytes)
    return (vimage(image, target.width, target.height), vimage(crop, patch.width, patch.height))
}
var wrong = 0, worst = 0
for y in 0..<patch.height {
    for x in 0..<(patch.width * 3) {
        let expected = whole[((patch.y + y) * target.width + patch.x) * 3 + x]
        let error = abs(Int(expected) - Int(alone[y * patch.width * 3 + x]))
        wrong += error > 0 ? 1 : 0
        worst = max(worst, error)
    }
}
print("Accelerate patch against whole image:", wrong, "of", alone.count, "channels differ, worst", worst)
