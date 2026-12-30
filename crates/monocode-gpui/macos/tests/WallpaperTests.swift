import AppKit
import AVFoundation

@available(macOS 14.0, *)
@main @MainActor
enum WallpaperTests {
  static func main() async throws {
    let fm = FileManager.default
    let root = fm.temporaryDirectory.appending(path: UUID().uuidString)
    let app = root.appending(path: "Test.app")
    let dir = app.appending(path: "Contents/Resources/Wallpapers")
    try fm.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? fm.removeItem(at: root) }
    let movie = dir.appending(path: "tide.mp4")
    try await makeMovie(at: movie)
    let poster = dir.appending(path: "tide.jpg")
    let context = CGContext(data: nil, width: 64, height: 40, bitsPerComponent: 8,
                            bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                            bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
    context.setFillColor(CGColor(gray: 0, alpha: 1))
    context.fill(CGRect(x: 0, y: 0, width: 64, height: 40))
    try NSBitmapImageRep(cgImage: context.makeImage()!).representation(using: .jpeg, properties: [:])!.write(to: poster)
    func source(_ display: String? = "main") -> WallpaperSource? {
      WallpaperSource.resolve(root: root, app: app, display: display)?.source
    }
    func select(_ id: String, screen: String? = nil, ext: String = "mp4", file: String = "desktop.json") throws {
      var value: [String: Any] = ["selection": ["id": id, "fileExtension": ext]]
      value["displayID"] = screen
      try JSONSerialization.data(withJSONObject: value).write(to: root.appending(path: file), options: .atomic)
    }
    try select("tide", file: "lock.json")
    precondition(source() == nil, "Never display the lock-only selection")
    try select("tide", screen: "main")
    precondition(source(nil) == nil && source("second") == nil)
    precondition(WallpaperSource.resolve(root: root, app: app, display: "second") != nil,
                 "Another display's selection must take effect immediately")
    precondition(source() == .video(movie, poster))
    precondition(WallpaperSource.resolve(root: root, app: nil, display: "main") == nil)
    let island = root.appending(path: "DynamicIsland.app")
    var active = ["com.dynamicisland.app": island]
    precondition(WindowWallpaper.producer { active[$0] } == island)
    active["com.sinanmertsener.Marea"] = app
    precondition(WindowWallpaper.producer { active[$0] } == app)
    precondition(WindowWallpaper.producer { _ in nil } == nil)
    let resources = island.appending(path: "Contents/Resources/Marea")
    let gallery = island.appending(path: "Contents/Extensions/MareaWallpaper.appex/Contents/Resources/Wallpapers")
    try fm.createDirectory(at: resources, withIntermediateDirectories: true)
    try fm.createDirectory(at: gallery, withIntermediateDirectories: true)
    let link = resources.appending(path: "Wallpapers")
    try fm.createSymbolicLink(atPath: link.path,
      withDestinationPath: "../../Extensions/MareaWallpaper.appex/Contents/Resources/Wallpapers")
    let islandMovie = gallery.appending(path: "tide.mp4")
    let islandPoster = gallery.appending(path: "tide.jpg")
    try fm.copyItem(at: movie, to: islandMovie)
    try fm.copyItem(at: poster, to: islandPoster)
    func islandSource(_ display: String? = "main") -> WallpaperSource? {
      WallpaperSource.resolve(root: root, app: island, display: display)?.source
    }
    guard islandSource() == .video(islandMovie, islandPoster) else {
      print("FAIL Dynamic Island's embedded Marea gallery")
      exit(1)
    }
    precondition(islandSource(nil) == nil && islandSource("other") == nil)
    try fm.removeItem(at: link)
    try fm.createSymbolicLink(at: link, withDestinationURL: dir)
    precondition(islandSource() == nil, "A gallery cannot link outside the producer app")
    try fm.removeItem(at: link)
    try fm.createDirectory(at: link, withIntermediateDirectories: true)
    try fm.copyItem(at: movie, to: link.appending(path: "tide.mp4"))
    try fm.copyItem(at: poster, to: link.appending(path: "tide.jpg"))
    precondition(islandSource() != nil, "Desktop-only Dynamic Island also bundles Marea")
    try select("../tide")
    precondition(source() == nil)
    try select("tide", ext: "m4v")
    precondition(source() == nil)
    for name in ["ignition", "sentinel", "singularity", "unlisted"] {
      let clip = dir.appending(path: name + ".mp4")
      let cover = dir.appending(path: name + ".jpg")
      try fm.copyItem(at: movie, to: clip)
      try fm.copyItem(at: poster, to: cover)
      try select(name)
      let expected: WallpaperSource? = name == "unlisted" ? nil : .video(clip, cover)
      guard source() == expected else {
        print("FAIL bundled Marea scene selection: \(name)")
        exit(1)
      }
    }
    let id = String(repeating: "a", count: 64)
    let owned = root.appending(path: "Imports/\(id)")
    try fm.createDirectory(at: owned, withIntermediateDirectories: true)
    let localMovie = owned.appending(path: "\(id).mp4")
    let localPoster = owned.appending(path: "poster.jpg")
    try fm.copyItem(at: movie, to: localMovie)
    try fm.copyItem(at: poster, to: localPoster)
    try select(id)
    precondition(source() == nil)
    let bytes = try Data(contentsOf: movie).count
    for length in [bytes + 1, bytes] {
      let record: [String: Any] = ["id": id, "ext": "mp4", "byteCount": length]
      try JSONSerialization.data(withJSONObject: record).write(to: owned.appending(path: "movie.json"))
      precondition((source() != nil) == (length == bytes))
    }
    precondition(source("second") == .video(localMovie, localPoster))
    precondition(islandSource() == source(), "Downloaded and personal videos use the same library")
    let anchor = PlaybackTimeline(offset: 0.85, state: .paused)
    let record = try JSONSerialization.jsonObject(with: JSONEncoder().encode(anchor))
    let snapshot: [String: Any] = ["selection": ["id": id, "fileExtension": "mp4"], "timeline": record]
    try JSONSerialization.data(withJSONObject: snapshot).write(to: root.appending(path: "desktop.json"))
    precondition(WallpaperSource.resolve(root: root, app: app, display: nil)?.timeline == anchor)
    precondition(WallpaperSource.resolve(root: root, app: island, display: nil)?.timeline == anchor)
    let chosen = source()!
    let media = await chosen.load()
    guard let media else { fatalError("Expected a local, playable movie") }
    precondition(media.asset != nil)
    precondition(!WallpaperMedia.isBlack(media.poster), "Black intro must not hide the picture")
    let view = WallpaperView(frame: NSRect(x: 0, y: 0, width: 480, height: 300))
    view.show(media)
    precondition(view.hitTest(.zero) == nil && view.isOpaque)
    precondition(view.layer?.contents != nil)
    view.setPlaying(true, timeline: anchor)
    let player = view.video.player!
    let limit = ContinuousClock.now + .seconds(5)
    while (view.video.opacity == 0 || player.currentItem?.status != .readyToPlay) && ContinuousClock.now < limit {
      try await Task.sleep(for: .milliseconds(15))
    }
    precondition(player.rate == 0 && abs(player.currentTime().seconds - 0.85) < 0.04)
    let running = anchor.changing(to: .playing)
    view.setPlaying(true, timeline: running)
    let first = player.currentItem
    precondition(player.isMuted && !player.allowsExternalPlayback)
    precondition(!player.preventsDisplaySleepDuringVideoPlayback)
    let end = ContinuousClock.now + .seconds(8)
    while (player.currentItem === first || player.currentTime().seconds < 0.05 || !view.video.isReadyForDisplay)
            && ContinuousClock.now < end {
      try await Task.sleep(for: .milliseconds(30))
    }
    precondition(player.currentItem !== first && player.currentItem != nil && player.rate > 0)
    precondition(view.video.opacity == 1 && view.video.videoGravity == .resizeAspectFill)
    precondition(running.distance(from: player.currentTime().seconds, in: media.range) < 0.05)
    view.setPlaying(false, timeline: running)
    let time = player.currentTime().seconds
    try await Task.sleep(for: .milliseconds(200))
    precondition(player.rate == 0 && abs(player.currentTime().seconds - time) < 0.04)
    view.setPlaying(true, timeline: running)
    try await Task.sleep(for: .milliseconds(450))
    precondition(view.video.player === player && player.rate == 1)
    precondition(running.distance(from: player.currentTime().seconds, in: media.range) < 0.05)
    view.clear()
    precondition(view.video.player == nil && view.layer?.contents == nil && player.currentItem == nil)
    try await checkSourceInterruptions(root: root, app: app, poster: poster)
    try fm.removeItem(at: localMovie)
    try fm.createSymbolicLink(at: localMovie, withDestinationURL: movie)
    precondition(source() == nil, "An external link is not an imported video")
    print("PASS display matching, import validation, lock isolation, source recovery, muted loop, pause, resume and cleanup")
  }

  private static func checkSourceInterruptions(root: URL, app: URL, poster: URL) async throws {
    _ = NSApplication.shared
    let rect = NSRect(x: 0, y: 0, width: 480, height: 300)
    let window = NSWindow(contentRect: rect, styleMask: [], backing: .buffered, defer: false)
    let host = NSView(frame: rect)
    window.contentView!.addSubview(host)
    let system = root.appending(path: "desktop.heic")
    // ImageIO detects the black fixture by its bytes. The video has a nonblack poster.
    try FileManager.default.copyItem(at: poster, to: system)
    var producer: URL? = app
    let owner = WindowWallpaper(host: host, root: root, findProducer: { producer }) { _ in }
    defer { owner.close() }
    func refresh() {
      NotificationCenter.default.post(name: NSWindow.didBecomeKeyNotification, object: window)
    }
    func wait(timeout: Duration = .seconds(5), _ condition: () -> Bool) async throws {
      let limit = ContinuousClock.now + timeout
      while !condition(), ContinuousClock.now < limit { try await Task.sleep(for: .milliseconds(20)) }
      precondition(condition(), "Expected wallpaper transition")
    }
    func picture() -> WallpaperView? {
      window.contentView?.subviews.compactMap { $0 as? WallpaperView }.first
    }
    owner.update(path: system.path, reduceMotion: false)
    try await wait { picture() != nil }
    let view = picture()!
    // The test window stays offscreen. Start its player without changing system preferences.
    view.setPlaying(true)
    let player = view.video.player!
    producer = nil
    refresh()
    try await Task.sleep(for: .milliseconds(350))
    guard view.video.player === player else {
      print("FAIL a transient producer lookup replaced the video with the system still")
      exit(1)
    }
    // No recovery notification. The controller must re-read before committing the still.
    producer = app
    try await Task.sleep(for: .seconds(2.7))
    precondition(view.video.player === player, "Do not commit a stale fallback after recovery")

    let desktop = root.appending(path: "desktop.json")
    let original = try Data(contentsOf: desktop)
    try Data("{".utf8).write(to: desktop, options: .atomic)
    refresh()
    try await Task.sleep(for: .milliseconds(300))
    precondition(view.video.player === player, "An unreadable desktop record is not a removal")

    // An explicit removal supersedes the pending retry immediately.
    try Data("{}".utf8).write(to: desktop, options: .atomic)
    refresh()
    try await wait(timeout: .seconds(1)) { view.video.player == nil }
    precondition(player.currentItem == nil)
    try original.write(to: desktop, options: .atomic)
    refresh()
    try await wait {
      view.setPlaying(true)
      return view.video.player != nil
    }
    let restored = view.video.player!
    try Data("{".utf8).write(to: desktop, options: .atomic)
    refresh()
    try await wait { view.video.player == nil }
    precondition(view.layer?.contents != nil && restored.currentItem == nil)
    // A late recovery can arrive without a focus or producer notification.
    try original.write(to: desktop, options: .atomic)
    owner.update(path: system.path, reduceMotion: false)
    try await wait(timeout: .seconds(2)) {
      view.setPlaying(true)
      return view.video.player != nil
    }
  }

  private static func makeMovie(at file: URL) async throws {
    let writer = try AVAssetWriter(outputURL: file, fileType: .mp4)
    let input = AVAssetWriterInput(mediaType: .video, outputSettings: [
      AVVideoCodecKey: AVVideoCodecType.h264, AVVideoWidthKey: 128, AVVideoHeightKey: 80,
    ])
    let frames = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: input, sourcePixelBufferAttributes: [
      kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA,
      kCVPixelBufferWidthKey as String: 128, kCVPixelBufferHeightKey as String: 80,
    ])
    writer.add(input)
    precondition(writer.startWriting())
    writer.startSession(atSourceTime: .zero)
    for n in 0..<48 {
      while !input.isReadyForMoreMediaData {
        try await Task.sleep(for: .milliseconds(10))
        precondition(writer.status == .writing)
      }
      var buffer: CVPixelBuffer?
      CVPixelBufferPoolCreatePixelBuffer(nil, frames.pixelBufferPool!, &buffer)
      let frame = buffer!
      CVPixelBufferLockBaseAddress(frame, [])
      memset(CVPixelBufferGetBaseAddress(frame)!, n < 5 ? 0 : Int32(100 + n),
             CVPixelBufferGetBytesPerRow(frame) * 80)
      CVPixelBufferUnlockBaseAddress(frame, [])
      precondition(frames.append(frame, withPresentationTime: CMTime(value: Int64(n), timescale: 24)))
    }
    input.markAsFinished()
    await writer.finishWriting()
    precondition(writer.status == .completed)
  }
}
