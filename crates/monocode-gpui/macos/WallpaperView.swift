import AppKit
import AVFoundation

/// An input-transparent AppKit view below the Metal view. Core Animation can
/// advance the movie without rebuilding or repainting the transcript.
@available(macOS 14.0, *)
@MainActor
final class WallpaperView: NSView {
  private(set) var video = AVPlayerLayer()
  private var media: WallpaperMedia?
  private var looper: AVPlayerLooper?
  private var sync: PlaybackSync?
  private var ready, loopStatus: NSKeyValueObservation?

  override var isOpaque: Bool { true }
  override func hitTest(_ point: NSPoint) -> NSView? { nil }

  override init(frame: NSRect) {
    super.init(frame: frame)
    autoresizingMask = [.width, .height]
    setAccessibilityElement(false)
    let surface = CALayer()
    surface.backgroundColor = CGColor(gray: 0, alpha: 1)
    surface.contentsGravity = .resizeAspectFill
    surface.masksToBounds = true
    layer = surface
    wantsLayer = true
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) { nil }

  func show(_ picture: WallpaperMedia) {
    clear()
    media = picture
    withoutAnimation { layer?.contents = picture.poster }
  }

  func setPlaying(_ playing: Bool, timeline: PlaybackTimeline? = nil) {
    if let sync {
      sync.apply(timeline, playing: playing)
      return
    }
    guard playing else { return }
    guard let media, let asset = media.asset, media.range.isValid, !media.range.isEmpty else { return }
    let player = AVQueuePlayer()
    player.isMuted = true
    player.allowsExternalPlayback = false
    player.preventsDisplaySleepDuringVideoPlayback = false
    let loop = AVPlayerLooper(player: player, templateItem: AVPlayerItem(asset: asset), timeRange: media.range)
    looper = loop
    let sync = PlaybackSync(player, range: media.range)
    self.sync = sync
    let next = AVPlayerLayer(player: player)
    next.videoGravity = .resizeAspectFill
    next.autoresizingMask = [.layerWidthSizable, .layerHeightSizable]
    next.frame = bounds
    next.opacity = 0
    video = next
    withoutAnimation { layer?.addSublayer(next) }
    ready = next.observe(\.isReadyForDisplay, options: [.initial, .new]) { [weak self] surface, _ in
      let identity = ObjectIdentifier(surface)
      Task { @MainActor [weak self] in
        guard let self, ObjectIdentifier(video) == identity else { return }
        reveal()
      }
    }
    loopStatus = loop.observe(\.status, options: [.initial, .new]) { [weak self] loop, _ in
      Task { @MainActor [weak self] in
        guard let self, looper === loop, loop.status == .failed else { return }
        stop()
      }
    }
    sync.onAligned = { [weak self] in self?.reveal() }
    sync.apply(timeline, playing: true)
  }

  private func reveal() {
    guard sync?.aligned == true, video.isReadyForDisplay else { return }
    ready = nil
    withoutAnimation { video.opacity = 1 }
  }

  func clear() {
    stop()
    media = nil
    withoutAnimation { layer?.contents = nil }
  }

  private func stop() {
    ready = nil
    loopStatus = nil
    let player = video.player as? AVQueuePlayer
    sync?.stop()
    sync = nil
    looper?.disableLooping()
    looper = nil
    player?.removeAllItems()
    withoutAnimation {
      video.player = nil
      video.removeFromSuperlayer()
    }
  }

  private func withoutAnimation(_ body: () -> Void) {
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    body()
    CATransaction.commit()
  }
}
