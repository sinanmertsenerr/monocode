import AVFoundation
import Foundation
import ImageIO

/// Marea publishes a desktop selection, not an arbitrary URL. Resolve the
/// current display only. Never use its independent lock-screen selection.
@available(macOS 14.0, *)
enum WallpaperSource: Equatable, Sendable {
  case video(URL, URL)
  case still(URL)

  private struct Desktop: Decodable {
    struct Choice: Decodable { let id, fileExtension: String }
    let selection: Choice?
    let displayID: String?
    let timeline: PlaybackTimeline?

    private enum CodingKeys: CodingKey { case selection, displayID, timeline }
    init(from decoder: Decoder) throws {
      let values = try decoder.container(keyedBy: CodingKeys.self)
      selection = try values.decodeIfPresent(Choice.self, forKey: .selection)
      displayID = try values.decodeIfPresent(String.self, forKey: .displayID)
      let clock = try? values.decode(PlaybackTimeline.self, forKey: .timeline)
      timeline = clock?.isValid == true ? clock : nil
    }
  }
  private struct Record: Decodable {
    let id, ext: String
    let byteCount: Int64
  }

  /// A readable, cleared or display-restricted selection is authoritative.
  /// A missing producer or unreadable snapshot can be temporary during a handoff.
  struct Selection: Sendable {
    static let inactive = Selection(source: nil, timeline: nil)
    let source: WallpaperSource?
    let timeline: PlaybackTimeline?
  }

  static func resolve(root: URL, app: URL?, display: String?) -> Selection? {
    guard directory(root),
          let desktop = read(Desktop.self, root.appending(path: "desktop.json"), limit: 2048)
    else { return nil }
    guard desktop.displayID == nil || desktop.displayID == display,
          let choice = desktop.selection else { return .inactive }
    guard let app else { return nil }
    let id = choice.id
    let ext = choice.fileExtension
    let movie, poster: URL
    if ["tide", "silk", "alpine", "mist", "eclipse", "dunes", "ignition", "sentinel", "singularity"].contains(id) {
      guard ext == "mp4" else { return nil }
      // The application may link its gallery to its own embedded extension.
      let resources = app.appending(path: "Contents/Resources")
      let embedded = resources.appending(path: "Marea")
      let images = (directory(embedded) ? embedded : resources)
        .appending(path: "Wallpapers").resolvingSymlinksInPath()
      guard images.path.hasPrefix(app.resolvingSymlinksInPath().path + "/Contents/") else { return nil }
      movie = images.appending(path: id + ".mp4")
      poster = images.appending(path: id + ".jpg")
    } else {
      guard id.utf8.count == 64,
            id.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }),
            ["mp4", "mov", "m4v"].contains(ext) else { return nil }
      let imports = root.appending(path: "Imports")
      let folder = imports.appending(path: id)
      movie = folder.appending(path: "\(id).\(ext)")
      poster = folder.appending(path: "poster.jpg")
      guard directory(imports), directory(folder),
            let record = read(Record.self, folder.appending(path: "movie.json"), limit: 16_384),
            record.id == id, record.ext == ext, record.byteCount == size(movie) else { return nil }
    }
    guard size(movie) != nil, let bytes = size(poster), bytes <= 32 * 1024 * 1024 else { return nil }
    return Selection(source: .video(movie, poster), timeline: desktop.timeline)
  }

  private static func directory(_ url: URL) -> Bool {
    var info = stat()
    return lstat(url.path, &info) == 0 && (info.st_mode & S_IFMT) == S_IFDIR
  }

  private static func size(_ url: URL) -> Int64? {
    var info = stat()
    guard lstat(url.path, &info) == 0, (info.st_mode & S_IFMT) == S_IFREG,
          info.st_nlink == 1, info.st_size > 0 else { return nil }
    return info.st_size
  }

  private static func read<T: Decodable>(_ type: T.Type, _ url: URL, limit: Int) -> T? {
    guard let bytes = size(url), bytes <= limit,
          let handle = try? FileHandle(forReadingFrom: url) else { return nil }
    defer { try? handle.close() }
    guard let data = try? handle.read(upToCount: limit + 1), data.count <= limit else { return nil }
    return try? JSONDecoder().decode(type, from: data)
  }

  func load() async -> WallpaperMedia? {
    switch self {
    case .still(let file):
      return WallpaperMedia.image(file).map { WallpaperMedia(poster: $0) }
    case .video(let movie, let poster):
      return await WallpaperMedia.prepare(movie, poster: poster)
    }
  }
}

@available(macOS 14.0, *)
struct WallpaperMedia: Sendable {
  let poster: CGImage
  var video: SilentVideo?
  @MainActor var asset: AVAsset? { video?.asset }
  var range = CMTimeRange.invalid

  static func image(_ url: URL) -> CGImage? {
    guard url.isFileURL, let source = CGImageSourceCreateWithURL(url as CFURL, nil) else { return nil }
    return CGImageSourceCreateThumbnailAtIndex(source, 0, [
      kCGImageSourceCreateThumbnailFromImageAlways: true,
      kCGImageSourceCreateThumbnailWithTransform: true,
      kCGImageSourceThumbnailMaxPixelSize: 2048,
      kCGImageSourceShouldCacheImmediately: true
    ] as CFDictionary)
  }

  static func isBlack(_ image: CGImage) -> Bool {
    let side = 16
    guard let ctx = CGContext(data: nil, width: side, height: side, bitsPerComponent: 8,
                              bytesPerRow: side, space: CGColorSpaceCreateDeviceGray(),
                              bitmapInfo: CGImageAlphaInfo.none.rawValue), let bytes = ctx.data else { return false }
    ctx.interpolationQuality = .high
    ctx.draw(image, in: CGRect(x: 0, y: 0, width: side, height: side))
    return UnsafeBufferPointer(start: bytes.assumingMemoryBound(to: UInt8.self), count: side * side)
      .allSatisfy { $0 <= 8 }
  }

  /// Use the playable video range. A longer audio track or an empty edit must
  /// not produce a blank tail between iterations of the silent loop.
  static func prepare(_ movie: URL, poster: URL) async -> Self? {
    var still = image(poster)
    let asset = AVURLAsset(url: movie, options: [
      AVURLAssetReferenceRestrictionsKey: AVAssetReferenceRestrictions.forbidAll.rawValue,
      AVURLAssetShouldSupportAliasDataReferencesKey: false
    ])
    do {
      let (playable, duration, protected, tracks) = try await asset.load(
        .isPlayable, .duration, .hasProtectedContent, .tracks)
      guard playable, !protected, duration.isNumeric, duration > .zero else { return nil }
      for track in tracks {
        try Task.checkCancellation()
        guard try await track.load(.isSelfContained) else { return nil }
      }
      for track in tracks where track.mediaType == .video {
        let (enabled, valid, edits) = try await track.load(.isEnabled, .isPlayable, .segments)
        guard enabled, valid, let first = edits.first(where: { !$0.isEmpty }),
              let last = edits.last(where: { !$0.isEmpty }) else { continue }
        let start = max(.zero, first.timeMapping.target.start)
        let end = min(duration, last.timeMapping.target.end)
        guard start.isNumeric, end.isNumeric, start < end else { continue }
        let range = CMTimeRange(start: start, end: end)

        // An imported movie may fade in from a pitch-black first frame. Do
        // not change the movie or its loop points just to get a usable still.
        if still.map(isBlack) ?? true {
          let generator = AVAssetImageGenerator(asset: asset)
          generator.appliesPreferredTrackTransform = true
          generator.maximumSize = CGSize(width: 2048, height: 2048)
          generator.requestedTimeToleranceBefore = .zero
          for offset in [min(3, range.duration.seconds * 0.25), range.duration.seconds * 0.6] {
            try Task.checkCancellation()
            let time = start + CMTime(seconds: offset, preferredTimescale: 600)
            if let frame = try? await generator.image(at: time).image, !isBlack(frame) {
              still = frame
              break
            }
          }
        }
        guard let still else { return nil }
        let playback = try await SilentVideo.prepare(asset: asset, video: track, tracks: tracks, range: range)
        return Self(poster: still, video: playback.0, range: playback.1)
      }
    } catch {
      if Task.isCancelled { return nil }
    }
    return still.map { Self(poster: $0) }
  }
}
