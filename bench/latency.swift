// Measures the time from a key press to the changed window being displayed (T2). macOS only.
//
//     swiftc -O -swift-version 5 bench/latency.swift -o target/latency
//     target/latency PID [KEYS]
//
// PID must own a terminal window that echoes keys and is otherwise still. Keys go to that process
// only. Needs the screen recording and accessibility permissions.
//
// The window is brought to the front, because terminals may draw less often in the background. The
// run fails if another app takes over. Discard runs that report missing keys.

import AppKit
import ScreenCaptureKit

func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data("\(message)\n".utf8))
    exit(1)
}

var timebase = mach_timebase_info_data_t()
mach_timebase_info(&timebase)
let msPerTick = Double(timebase.numer) / Double(timebase.denom) / 1e6

final class Frames: NSObject, SCStreamOutput {
    private let lock = NSLock()
    private var displayed: [UInt64] = []
    private var unchanged = 0
    private var last: [UInt8] = []
    private static let titleBar = 33

    func stream(_: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of _: SCStreamOutputType) {
        let all = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false)
        guard let info = (all as? [[SCStreamFrameInfo: Any]])?.first,
            info[.status] as? Int == SCFrameStatus.complete.rawValue,
            let time = info[.displayTime] as? UInt64,
            let image = sample.imageBuffer
        else { return }
        // A terminal may redraw the same content before the echo arrives.
        let pixels = Self.pixels(of: image)
        lock.withLock {
            if Self.differ(pixels, last) {
                displayed.append(time)
            } else {
                unchanged += 1
            }
            last = pixels
        }
    }

    /// Ignores faint changes, such as macOS tinting the whole window. A glyph differs far more.
    private static func differ(_ a: [UInt8], _ b: [UInt8]) -> Bool {
        guard a.count == b.count else { return true }
        return a.withUnsafeBufferPointer { a in
            b.withUnsafeBufferPointer { b in
                a.indices.contains { abs(Int(a[$0]) - Int(b[$0])) > 64 }
            }
        }
    }

    /// Everything below the title bar, which macOS animates on its own.
    private static func pixels(of image: CVPixelBuffer) -> [UInt8] {
        CVPixelBufferLockBaseAddress(image, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(image, .readOnly) }
        let base = CVPixelBufferGetBaseAddress(image)!
        let width = CVPixelBufferGetWidth(image) * 4
        var pixels: [UInt8] = []
        pixels.reserveCapacity(width * CVPixelBufferGetHeight(image))
        for row in min(titleBar, CVPixelBufferGetHeight(image))..<CVPixelBufferGetHeight(image) {
            let start = base + row * CVPixelBufferGetBytesPerRow(image)
            pixels.append(contentsOf: UnsafeRawBufferPointer(start: start, count: width))
        }
        return pixels
    }

    /// Frames that changed the picture, and redraws that did not.
    var counts: (changed: Int, unchanged: Int) {
        lock.withLock { (displayed.count, unchanged) }
    }

    /// The first changed frame displayed after `start`.
    func first(after start: UInt64) -> UInt64? {
        lock.withLock { displayed.first { $0 > start } }
    }
}

// At the top level these calls would pick the overloads that neither wait nor report errors.
func start(_ stream: SCStream) async throws { try await stream.startCapture() }
func stop(_ stream: SCStream) async throws { try await stream.stopCapture() }

guard CommandLine.arguments.count > 1, let pid = pid_t(CommandLine.arguments[1]) else {
    fail("usage: latency PID [KEYS]")
}
let keys = CommandLine.arguments.count > 2 ? Int(CommandLine.arguments[2])! : 200
guard CGPreflightScreenCaptureAccess(), CGPreflightPostEventAccess() else {
    fail("needs the screen recording and accessibility permissions")
}
let session = CGSessionCopyCurrentDictionary() as? [String: Any]
if session?["CGSSessionScreenIsLocked"] as? Bool == true { fail("unlock the screen first") }
_ = NSApplication.shared

/// Asks the window server, because NSWorkspace only updates while a run loop is running.
func isFrontmost() -> Bool {
    let options: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]
    let windows = CGWindowListCopyWindowInfo(options, kCGNullWindowID) as? [[String: Any]] ?? []
    let top = windows.first { $0[kCGWindowLayer as String] as? Int == 0 }
    return top?[kCGWindowOwnerPID as String] as? pid_t == pid
}

NSRunningApplication(processIdentifier: pid)?.activate(options: .activateAllWindows)
try await Task.sleep(for: .seconds(1))
guard isFrontmost() else { fail("could not bring the window to the front") }

let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
guard
    let window = content.windows
        .filter({ $0.owningApplication?.processID == pid && $0.windowLayer == 0 })
        .max(by: { $0.frame.width * $0.frame.height < $1.frame.width * $1.frame.height })
else { fail("process \(pid) has no window on screen") }

let config = SCStreamConfiguration()
config.width = Int(window.frame.width)
config.height = Int(window.frame.height)
config.minimumFrameInterval = .zero
config.showsCursor = false
config.pixelFormat = kCVPixelFormatType_32BGRA
let frames = Frames()
let stream = SCStream(
    filter: SCContentFilter(desktopIndependentWindow: window), configuration: config, delegate: nil)
try stream.addStreamOutput(frames, type: .screen, sampleHandlerQueue: DispatchQueue(label: "frames"))
try await start(stream)
try await Task.sleep(for: .seconds(1))
let before = frames.counts
try await Task.sleep(for: .seconds(2))
let idle = frames.counts
guard idle.changed == before.changed else { fail("the window changes without any key") }

// A digit, because an input method would compose letters.
let digitOne: CGKeyCode = 18
var times: [Double] = []
var missing = 0
for _ in 0..<keys {
    // Random, so that keys do not stay in step with the display refresh.
    try await Task.sleep(for: .microseconds(Int.random(in: 80_000...120_000)))
    guard isFrontmost() else { fail("another app came to the front") }
    let start = mach_absolute_time()
    for down in [true, false] {
        CGEvent(keyboardEventSource: nil, virtualKey: digitOne, keyDown: down)!.postToPid(pid)
    }
    var shown: UInt64?
    while shown == nil, Double(mach_absolute_time() - start) * msPerTick < 500 {
        try await Task.sleep(for: .milliseconds(2))
        shown = frames.first(after: start)
    }
    if let shown {
        times.append(Double(shown - start) * msPerTick)
    } else {
        missing += 1
    }
}
try await stop(stream)
let end = frames.counts

guard !times.isEmpty else { fail("no key changed the window") }
times.sort()
let at = { (percent: Int) in times[min(times.count * percent / 100, times.count - 1)] }
print(
    String(
        format: "p50 %.1f ms  p99 %.1f ms  missing %d/%d  frames changed %d, unchanged %d",
        at(50), at(99), missing, keys, end.changed - idle.changed, end.unchanged - idle.unchanged))
