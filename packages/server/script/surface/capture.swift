import CoreGraphics
import Foundation
import ImageIO
import ScreenCaptureKit
import UniformTypeIdentifiers

@main
struct Capture {
  struct Target {
    let window: CGWindowID?
    let display: CGDirectDisplayID?
    let owner: pid_t?
  }
  enum Failure: Error { case lost, locked, capture }

  static func content() async throws -> SCShareableContent {
    try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
  }

  static func locked() -> Bool {
    let session = CGSessionCopyCurrentDictionary() as? [String: Any]
    guard let session, session["kCGSSessionOnConsoleKey"] as? Bool == true else { return true }
    return session["CGSSessionScreenIsLocked"] as? Bool ?? false
  }

  static func resolve(_ t: Target) async throws -> (SCContentFilter, CGFloat, CGFloat) {
    guard !locked() else { throw Failure.locked }
    let c = try await content()
    if let wid = t.window {
      guard let w = c.windows.first(where: { $0.windowID == wid }),
        w.owningApplication?.processID == t.owner
      else { throw Failure.lost }
      let f = SCContentFilter(desktopIndependentWindow: w)
      let s = CGFloat(f.pointPixelScale)
      return (f, CGFloat(w.frame.width) * s, CGFloat(w.frame.height) * s)
    }
    guard let did = t.display, let d = c.displays.first(where: { $0.displayID == did }) else {
      throw Failure.lost
    }
    return (SCContentFilter(display: d, excludingWindows: []), CGFloat(d.width), CGFloat(d.height))
  }

  static func capture(_ t: Target) async throws -> Data {
    let (filter, w, h) = try await resolve(t)
    guard w > 0, h > 0 else { throw Failure.capture }
    let k = min(1, 1440 / max(w, h))
    let cfg = SCStreamConfiguration()
    cfg.width = max(1, Int((w * k).rounded()))
    cfg.height = max(1, Int((h * k).rounded()))
    cfg.showsCursor = false
    let image = try await SCScreenshotManager.captureImage(
      contentFilter: filter, configuration: cfg)
    guard !locked(), CGPreflightScreenCaptureAccess() else { throw Failure.locked }
    let out = NSMutableData()
    guard
      let dest = CGImageDestinationCreateWithData(out, UTType.jpeg.identifier as CFString, 1, nil)
    else { throw Failure.capture }
    CGImageDestinationAddImage(
      dest, image, [kCGImageDestinationLossyCompressionQuality: 0.8] as CFDictionary)
    guard CGImageDestinationFinalize(dest) else { throw Failure.capture }
    var len = UInt32(out.length).bigEndian
    var framed = Data(bytes: &len, count: 4)
    framed.append(out as Data)
    return framed
  }

  static func watch(_ t: Target) async throws {
    var buf = Data()
    while true {
      if locked() { throw Failure.locked }
      var p = pollfd(fd: 0, events: Int16(POLLIN), revents: 0)
      let r = poll(&p, 1, 250)
      if r < 0 {
        if errno == EINTR { continue }
        throw Failure.lost
      }
      if r == 0 {
        _ = try await resolve(t)
        continue
      }
      var chunk = [UInt8](repeating: 0, count: 4096)
      let n = chunk.withUnsafeMutableBytes { read(0, $0.baseAddress, $0.count) }
      if n < 0 {
        if errno == EINTR { continue }
        throw Failure.lost
      }
      if n == 0 { return }
      buf.append(contentsOf: chunk[0..<n])
      while let i = buf.firstIndex(of: 0x0A) {
        let line = String(decoding: buf.prefix(upTo: i), as: UTF8.self).trimmingCharacters(
          in: .whitespaces)
        buf.removeSubrange(buf.startIndex...i)
        if line == "frame" {
          let bytes = try await capture(t)
          guard !locked(), CGPreflightScreenCaptureAccess() else { throw Failure.locked }
          try FileHandle.standardOutput.write(contentsOf: bytes)
        }
      }
    }
  }

  static func main() async {
    guard CGPreflightScreenCaptureAccess() else {
      FileHandle.standardError.write(
        Data("Screen Recording permission required. No target shared.\n".utf8))
      exit(1)
    }
    let args = Array(CommandLine.arguments.dropFirst())
    do {
      if args == ["--list"] {
        let c = try await content()
        for w in c.windows {
          if let app = w.owningApplication { print("window \(w.windowID) \(app.applicationName)") }
        }
        for d in c.displays { print("display \(d.displayID)") }
        exit(0)
      }
      guard args.count == 2, let id = UInt32(args[1]), args[0] == "window" || args[0] == "display"
      else { exit(1) }
      let c = try await content()
      if args[0] == "window" {
        guard let w = c.windows.first(where: { $0.windowID == id }), let app = w.owningApplication
        else { exit(2) }
        try await watch(Target(window: id, display: nil, owner: app.processID))
      } else {
        guard c.displays.contains(where: { $0.displayID == id }) else { exit(2) }
        try await watch(Target(window: nil, display: id, owner: nil))
      }
    } catch { exit(2) }
  }
}
