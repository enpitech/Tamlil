// tamlil-capture: ScreenCaptureKit helper for Tamlil's screen recording on macOS.
//
// Compiled by build/capture.rs (swiftc, macOS 13+) and bundled as a sidecar.
// The Rust recorder (src/video_recording/recorder.rs) drives it:
//
//   tamlil-capture list
//       prints JSON {"displays":[{id,name,width,height,main}],"windows":[{id,app,title,width,height}]}
//   tamlil-capture record --source display:<id>|window:<id> --output <file.mov>
//                         [--codec hevc|h264] [--scale 1|0.5|0.25] [--fps N] [--bitrate <kbps>] [--cursor 1|0]
//       records until 'q' arrives on stdin (or stdin closes, or SIGTERM), then finishes the file.
//
// The file is a fragmented QuickTime movie so a crash still leaves playable
// video; the Rust side joins segments and muxes the meeting audio with ffmpeg.

import AppKit
import AVFoundation
import CoreMedia
import Foundation
import ScreenCaptureKit

struct DisplayInfo: Encodable {
    let id: String
    let name: String
    let width: Int
    let height: Int
    let main: Bool
}

struct WindowInfo: Encodable {
    let id: String
    let app: String
    let title: String
    let width: Int
    let height: Int
}

struct Listing: Encodable {
    let displays: [DisplayInfo]
    let windows: [WindowInfo]
}

func log(_ message: String) {
    FileHandle.standardError.write(Data((message + "\n").utf8))
}

func fail(_ message: String, code: Int32 = 1) -> Never {
    log("error: " + message)
    exit(code)
}

// MARK: - Shareable content

func shareableContent() -> SCShareableContent {
    let semaphore = DispatchSemaphore(value: 0)
    var content: SCShareableContent?
    var failure: Error?
    SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true) { result, error in
        content = result
        failure = error
        semaphore.signal()
    }
    semaphore.wait()
    if let error = failure {
        fail("cannot list screens and windows (allow screen recording for Tamlil in System Settings → Privacy & Security): \(error.localizedDescription)", code: 2)
    }
    guard let found = content else {
        fail("no screens or windows available", code: 2)
    }
    return found
}

/// Pixels per point of a display (2 on Retina screens).
func pixelScale(of display: SCDisplay) -> Double {
    guard display.width > 0, let mode = CGDisplayCopyDisplayMode(display.displayID) else { return 2 }
    let scale = Double(mode.pixelWidth) / Double(display.width)
    return scale > 0 ? scale : 2
}

func displayName(_ display: SCDisplay, index: Int) -> String {
    let key = NSDeviceDescriptionKey("NSScreenNumber")
    let screen = NSScreen.screens.first { screen in
        (screen.deviceDescription[key] as? NSNumber)?.uint32Value == display.displayID
    }
    if let name = screen?.localizedName, !name.isEmpty {
        return name
    }
    return "Display \(index + 1)"
}

/// Windows worth offering: real application windows that are on screen,
/// big enough to matter, and not Tamlil's own (the parent process).
func listableWindows(_ content: SCShareableContent) -> [SCWindow] {
    let parent = getppid()
    let windows = content.windows.filter { window in
        guard window.isOnScreen, window.windowLayer == 0 else { return false }
        guard window.frame.width >= 120, window.frame.height >= 80 else { return false }
        guard let app = window.owningApplication else { return false }
        if app.processID == parent { return false }
        let title = window.title ?? ""
        return !title.isEmpty || !app.applicationName.isEmpty
    }
    return windows.sorted { a, b in
        let appA = a.owningApplication?.applicationName ?? ""
        let appB = b.owningApplication?.applicationName ?? ""
        if appA != appB {
            return appA.localizedCaseInsensitiveCompare(appB) == .orderedAscending
        }
        return (a.title ?? "").localizedCaseInsensitiveCompare(b.title ?? "") == .orderedAscending
    }
}

func list() {
    let content = shareableContent()
    let mainDisplay = CGMainDisplayID()
    let displays = content.displays.enumerated().map { index, display -> DisplayInfo in
        let scale = pixelScale(of: display)
        return DisplayInfo(
            id: "display:\(display.displayID)",
            name: displayName(display, index: index),
            width: Int(Double(display.width) * scale),
            height: Int(Double(display.height) * scale),
            main: display.displayID == mainDisplay
        )
    }
    let windows = listableWindows(content).map { window in
        WindowInfo(
            id: "window:\(window.windowID)",
            app: window.owningApplication?.applicationName ?? "",
            title: window.title ?? "",
            width: Int(window.frame.width),
            height: Int(window.frame.height)
        )
    }
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.sortedKeys]
    guard let data = try? encoder.encode(Listing(displays: displays, windows: windows)) else {
        fail("cannot encode the listing")
    }
    FileHandle.standardOutput.write(data)
    FileHandle.standardOutput.write(Data("\n".utf8))
}

// MARK: - Recording

struct Options {
    var source = ""
    var output = ""
    var codec = "hevc"
    var scale = 1.0
    var fps = 10
    var bitrateKbps = 3000
    var cursor = true
}

func parseOptions(_ args: [String]) -> Options {
    var options = Options()
    var i = 0
    func value(_ flag: String) -> String {
        i += 1
        guard i < args.count else { fail("\(flag) needs a value") }
        return args[i]
    }
    while i < args.count {
        let flag = args[i]
        switch flag {
        case "--source": options.source = value(flag)
        case "--output": options.output = value(flag)
        case "--codec": options.codec = value(flag).lowercased()
        case "--scale": options.scale = Double(value(flag)) ?? 1.0
        case "--fps": options.fps = Int(value(flag)) ?? 10
        case "--bitrate": options.bitrateKbps = Int(value(flag)) ?? 3000
        case "--cursor": options.cursor = value(flag) != "0"
        default: fail("unknown option \(flag)")
        }
        i += 1
    }
    if options.source.isEmpty || options.output.isEmpty {
        fail("record needs --source and --output")
    }
    options.scale = min(1.0, max(0.1, options.scale))
    options.fps = min(60, max(1, options.fps))
    options.bitrateKbps = max(100, options.bitrateKbps)
    return options
}

final class Recorder: NSObject, SCStreamOutput, SCStreamDelegate {
    private let writer: AVAssetWriter
    private let input: AVAssetWriterInput
    private let queue = DispatchQueue(label: "tamlil.capture.frames")
    private var stream: SCStream?
    private var sessionStarted = false
    private var finished = false
    private var lastBuffer: CMSampleBuffer?
    private var lastTime = CMTime.invalid
    private var frames = 0
    private var keepAlive: DispatchSourceTimer?
    private let stopOnce = NSLock()
    private var stopRequested = false
    let done = DispatchSemaphore(value: 0)
    private(set) var exitCode: Int32 = 0

    init(output: URL, codec: AVVideoCodecType, width: Int, height: Int, bitrateKbps: Int, fps: Int) throws {
        writer = try AVAssetWriter(outputURL: output, fileType: .mov)
        writer.movieFragmentInterval = CMTime(seconds: 2, preferredTimescale: 600)
        var compression: [String: Any] = [
            AVVideoAverageBitRateKey: bitrateKbps * 1000,
            AVVideoExpectedSourceFrameRateKey: fps,
            AVVideoMaxKeyFrameIntervalKey: fps * 2,
            AVVideoAllowFrameReorderingKey: false,
        ]
        if codec == .h264 {
            compression[AVVideoProfileLevelKey] = AVVideoProfileLevelH264HighAutoLevel
        }
        let settings: [String: Any] = [
            AVVideoCodecKey: codec,
            AVVideoWidthKey: width,
            AVVideoHeightKey: height,
            AVVideoCompressionPropertiesKey: compression,
        ]
        input = AVAssetWriterInput(mediaType: .video, outputSettings: settings)
        input.expectsMediaDataInRealTime = true
        super.init()
        guard writer.canAdd(input) else {
            throw NSError(domain: "tamlil-capture", code: 1, userInfo: [NSLocalizedDescriptionKey: "the encoder settings are not supported"])
        }
        writer.add(input)
    }

    func start(filter: SCContentFilter, configuration: SCStreamConfiguration) throws {
        let stream = SCStream(filter: filter, configuration: configuration, delegate: self)
        try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
        self.stream = stream
        let semaphore = DispatchSemaphore(value: 0)
        var failure: Error?
        stream.startCapture { error in
            failure = error
            semaphore.signal()
        }
        semaphore.wait()
        if let error = failure {
            throw error
        }
        // ScreenCaptureKit sends nothing while the picture is still; repeat the
        // last frame so the file's duration keeps tracking real time.
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + 1, repeating: 1)
        timer.setEventHandler { [weak self] in self?.repeatLastFrameIfIdle() }
        timer.resume()
        keepAlive = timer
    }

    // SCStreamOutput
    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen, sampleBuffer.isValid, !finished else { return }
        guard let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
              let info = attachments.first,
              let statusValue = info[.status] as? Int,
              let status = SCFrameStatus(rawValue: statusValue),
              status == .complete
        else { return }
        append(sampleBuffer, at: CMSampleBufferGetPresentationTimeStamp(sampleBuffer))
    }

    // SCStreamDelegate
    func stream(_ stream: SCStream, didStopWithError error: Error) {
        log("capture stopped by the system: \(error.localizedDescription)")
        stop(reason: "stream ended")
    }

    private func append(_ buffer: CMSampleBuffer, at time: CMTime) {
        if !sessionStarted {
            guard writer.startWriting() else {
                fail("cannot start writing: \(writer.error?.localizedDescription ?? "unknown error")", code: 3)
            }
            writer.startSession(atSourceTime: time)
            sessionStarted = true
            log("recording")
        }
        guard input.isReadyForMoreMediaData else { return }
        if lastTime.isValid && time <= lastTime { return }
        if input.append(buffer) {
            lastBuffer = buffer
            lastTime = time
            frames += 1
        } else {
            log("warning: a frame was dropped: \(writer.error?.localizedDescription ?? "")")
        }
    }

    private func appendCopy(of buffer: CMSampleBuffer, at time: CMTime) {
        var timing = CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: time, decodeTimeStamp: .invalid)
        var copy: CMSampleBuffer?
        let status = CMSampleBufferCreateCopyWithNewTiming(
            allocator: kCFAllocatorDefault,
            sampleBuffer: buffer,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleBufferOut: &copy
        )
        guard status == noErr, let fresh = copy else { return }
        append(fresh, at: time)
    }

    private func repeatLastFrameIfIdle() {
        guard sessionStarted, !finished, let last = lastBuffer else { return }
        let now = CMClockGetTime(CMClockGetHostTimeClock())
        if CMTimeSubtract(now, lastTime).seconds < 0.9 { return }
        appendCopy(of: last, at: now)
    }

    /// Ends the capture and finishes the file. Safe to call more than once;
    /// the first call wins and `done` is signalled when the file is complete.
    func stop(reason: String) {
        stopOnce.lock()
        let first = !stopRequested
        stopRequested = true
        stopOnce.unlock()
        guard first else { return }
        DispatchQueue.global().async { self.performStop(reason) }
    }

    private func performStop(_ reason: String) {
        log("stopping (\(reason))")
        keepAlive?.cancel()
        if let stream = stream {
            let semaphore = DispatchSemaphore(value: 0)
            stream.stopCapture { _ in semaphore.signal() }
            _ = semaphore.wait(timeout: .now() + 5)
        }
        let now = CMClockGetTime(CMClockGetHostTimeClock())
        queue.sync {
            finished = true
            if sessionStarted, let last = lastBuffer, CMTimeSubtract(now, lastTime).seconds > 0.05 {
                // Hold the last picture until the moment of the stop
                appendCopy(of: last, at: now)
            }
        }
        guard sessionStarted else {
            writer.cancelWriting()
            try? FileManager.default.removeItem(at: writer.outputURL)
            log("error: no frames were captured")
            exitCode = 4
            done.signal()
            return
        }
        input.markAsFinished()
        writer.endSession(atSourceTime: now)
        let semaphore = DispatchSemaphore(value: 0)
        writer.finishWriting { semaphore.signal() }
        semaphore.wait()
        if writer.status == .failed {
            log("error: finishing the file failed: \(writer.error?.localizedDescription ?? "unknown error")")
            exitCode = 3
        } else {
            log("finished: \(frames) frames")
        }
        done.signal()
    }
}

func record(_ options: Options) {
    let content = shareableContent()
    let filter: SCContentFilter
    var pixelWidth: Double
    var pixelHeight: Double
    if options.source.hasPrefix("display:") {
        let id = UInt32(options.source.dropFirst("display:".count)) ?? 0
        guard let display = content.displays.first(where: { $0.displayID == id }) ?? content.displays.first else {
            fail("no display to record", code: 2)
        }
        filter = SCContentFilter(display: display, excludingWindows: [])
        let scale = pixelScale(of: display)
        pixelWidth = Double(display.width) * scale
        pixelHeight = Double(display.height) * scale
    } else if options.source.hasPrefix("window:") {
        let id = UInt32(options.source.dropFirst("window:".count)) ?? 0
        guard let window = content.windows.first(where: { $0.windowID == id }) else {
            fail("the window to record is no longer open", code: 2)
        }
        filter = SCContentFilter(desktopIndependentWindow: window)
        let display = content.displays.first(where: { $0.frame.intersects(window.frame) }) ?? content.displays.first
        let scale = display.map(pixelScale(of:)) ?? 2
        pixelWidth = window.frame.width * scale
        pixelHeight = window.frame.height * scale
    } else {
        fail("unknown source '\(options.source)' (use display:<id> or window:<id>)")
    }
    if #available(macOS 14.0, *) {
        let rect = filter.contentRect
        let scale = Double(filter.pointPixelScale)
        if rect.width > 0, rect.height > 0, scale > 0 {
            pixelWidth = rect.width * scale
            pixelHeight = rect.height * scale
        }
    }
    let width = max(2, Int(pixelWidth * options.scale) / 2 * 2)
    let height = max(2, Int(pixelHeight * options.scale) / 2 * 2)

    let configuration = SCStreamConfiguration()
    configuration.width = width
    configuration.height = height
    configuration.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(options.fps))
    configuration.showsCursor = options.cursor
    configuration.pixelFormat = kCVPixelFormatType_32BGRA
    configuration.queueDepth = 6
    configuration.capturesAudio = false

    let codec: AVVideoCodecType = options.codec == "h264" ? .h264 : .hevc
    let output = URL(fileURLWithPath: options.output)
    try? FileManager.default.removeItem(at: output)
    let recorder: Recorder
    do {
        recorder = try Recorder(output: output, codec: codec, width: width, height: height, bitrateKbps: options.bitrateKbps, fps: options.fps)
        try recorder.start(filter: filter, configuration: configuration)
    } catch {
        fail("cannot start the capture: \(error.localizedDescription)", code: 3)
    }
    log("capturing \(options.source) at \(width)x\(height), \(options.fps) fps, \(options.codec) \(options.bitrateKbps) kbit/s → \(options.output)")

    // 'q' on stdin (or stdin closing) ends the recording
    let reader = Thread {
        while let line = readLine() {
            if line.trimmingCharacters(in: .whitespacesAndNewlines).lowercased().hasPrefix("q") {
                recorder.stop(reason: "requested")
                return
            }
        }
        recorder.stop(reason: "stdin closed")
    }
    reader.start()

    signal(SIGTERM, SIG_IGN)
    signal(SIGINT, SIG_IGN)
    let signals = [SIGTERM, SIGINT].map { number -> DispatchSourceSignal in
        let source = DispatchSource.makeSignalSource(signal: number, queue: .global())
        source.setEventHandler { recorder.stop(reason: "signal \(number)") }
        source.resume()
        return source
    }
    recorder.done.wait()
    _ = signals
    exit(recorder.exitCode)
}

// MARK: - Main

let arguments = Array(CommandLine.arguments.dropFirst())
switch arguments.first {
case "list":
    list()
case "record":
    record(parseOptions(Array(arguments.dropFirst())))
default:
    log("usage: tamlil-capture list | record --source <display:id|window:id> --output <file.mov> [--codec hevc|h264] [--scale f] [--fps n] [--bitrate kbps] [--cursor 1|0]")
    exit(64)
}
