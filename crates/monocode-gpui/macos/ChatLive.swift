// The only inputs are a scope-checked local path and a user gesture. WebKit
// receives a string, never a file grant, an app bridge or the project's URL.

import AVKit
import AppKit
import ImageIO
import SceneKit
import UniformTypeIdentifiers
import WebKit

private enum ChatError: Int32, Error {
  case unreadable = 2
  case media, design, tooLarge, timeout
  case model = 8
  case modelLimit
}

private struct ChatFile {
  let handle: FileHandle
  let length: Int64

  init(_ path: String) throws {
    // Scope::resolve has already canonicalized every component. Reject links
    // installed since then (including in a parent) and never block on a FIFO.
    let fd = Darwin.open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW_ANY | O_NONBLOCK)
    guard fd >= 0 else { throw ChatError.unreadable }
    let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
    var info = stat()
    var volume = statfs()
    guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_size > 0,
      fstatfs(fd, &volume) == 0, volume.f_flags & UInt32(MNT_LOCAL) != 0
    else { throw ChatError.unreadable }
    self.handle = handle
    length = info.st_size
  }

  func html() throws -> String {
    let limit = 2 * 1024 * 1024
    guard length <= limit else { throw ChatError.tooLarge }
    guard let bytes = try handle.read(upToCount: limit + 1), bytes.count == length,
      !bytes.contains(0), let source = String(data: bytes, encoding: .utf8)
    else { throw ChatError.unreadable }
    return source
  }
}

// Stream requested ranges on a serial worker, without reopening a path after
// validation. The asset has no base directory and cannot resolve other media.
private final class ChatMedia: NSObject, AVAssetResourceLoaderDelegate {
  let asset: AVURLAsset
  private let file: ChatFile
  private let type: String

  init(_ file: ChatFile, ext: String) throws {
    guard let url = URL(string: "monocode-media://local/clip.\(ext)"),
      let type = UTType(filenameExtension: ext)
    else { throw ChatError.media }
    self.file = file
    self.type = type.identifier
    asset = AVURLAsset(
      url: url,
      options: [
        AVURLAssetReferenceRestrictionsKey: AVAssetReferenceRestrictions.forbidAll.rawValue,
        AVURLAssetShouldSupportAliasDataReferencesKey: false,
      ])
    super.init()
    asset.resourceLoader.setDelegate(self, queue: DispatchQueue(label: "monocode.chat.media"))
  }

  func resourceLoader(
    _ resourceLoader: AVAssetResourceLoader,
    shouldWaitForLoadingOfRequestedResource request: AVAssetResourceLoadingRequest
  ) -> Bool {
    guard request.request.url == asset.url else { return false }
    if let info = request.contentInformationRequest {
      info.contentType = type
      info.contentLength = file.length
      info.isByteRangeAccessSupported = true
    }
    do {
      if let data = request.dataRequest {
        let start = data.requestedOffset
        guard start >= 0, start <= file.length, data.requestedLength >= 0 else {
          throw ChatError.media
        }
        let end =
          data.requestsAllDataToEndOfResource
          ? file.length : start + min(file.length - start, Int64(data.requestedLength))
        var offset = max(start, data.currentOffset)
        try file.handle.seek(toOffset: UInt64(offset))
        while offset < end {
          if request.isCancelled { return true }
          let count = Int(min(end - offset, 128 * 1024))
          guard let bytes = try file.handle.read(upToCount: count), !bytes.isEmpty else {
            throw ChatError.unreadable
          }
          data.respond(with: bytes)
          offset += Int64(bytes.count)
        }
      }
      request.finishLoading()
    } catch {
      request.finishLoading(with: error)
    }
    return true
  }
}

private enum OfflinePage {
  // Deny all loads by default. Only in-memory documents and inline assets
  // survive this rule list, even if the document tries to supply another CSP.
  static let rules = """
    [
      {"trigger":{"url-filter":".*"},"action":{"type":"block"}},
      {"trigger":{"url-filter":"^about:"},"action":{"type":"ignore-previous-rules"}},
      {"trigger":{"url-filter":"^data:"},"action":{"type":"ignore-previous-rules"}}
    ]
    """

  static func wrap(_ html: String) -> (wrapper: String, frame: String) {
    let policy = """
      default-src 'none'; base-uri 'none'; form-action 'none'; connect-src 'none'; \
      script-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:; \
      media-src 'none'; object-src 'none'; worker-src 'none'
      """
    let document = """
      <!doctype html><meta charset="utf-8"><meta http-equiv="x-dns-prefetch-control" content="off">
      <meta http-equiv="Content-Security-Policy" content="\(policy); frame-src 'none'">
      \(html)
      """
    // WebKit replaces srcdoc with a blank frame when page JS is off.
    // Base64 also prevents the document from ending the sandbox attribute.
    let frame = "data:text/html;charset=utf-8;base64," + Data(document.utf8).base64EncodedString()
    let wrapper = """
      <!doctype html><meta http-equiv="Content-Security-Policy" content="\(policy); frame-src data:">
      <style>html,body,iframe{border:0;margin:0;width:100%;height:100%;overflow:hidden}</style>
      <iframe sandbox="" referrerpolicy="no-referrer" src="\(frame)"></iframe>
      """
    return (wrapper, frame)
  }

  static func permits(_ url: URL?, main: Bool, initial: Bool, frame: String? = nil) -> Bool {
    guard initial, let url else { return false }
    return main ? url.absoluteString == "about:blank" : url.absoluteString == frame
  }

  @MainActor static func configuration(_ rules: WKContentRuleList) -> WKWebViewConfiguration {
    let config = WKWebViewConfiguration()
    config.websiteDataStore = .nonPersistent()
    config.userContentController.add(rules)
    // CSP alone cannot confine arbitrary active content (e.g. WebRTC).
    config.defaultWebpagePreferences.allowsContentJavaScript = false
    config.preferences.javaScriptCanOpenWindowsAutomatically = false
    config.allowsAirPlayForMediaPlayback = false
    config.mediaTypesRequiringUserActionForPlayback = .all
    return config
  }
}

// Codes 1 and 7 report load completion and a single archive PNG respectively.
// Swift borrows the byte buffer only for the duration of the callback.
private typealias LiveChange = @convention(block) (Int32, UnsafeRawPointer?, Int) -> Void

@MainActor
private final class ChatSurface: NSView, WKNavigationDelegate, WKUIDelegate {
  private var changed: LiveChange?
  private var observation: NSKeyValueObservation?
  private var videoFrame: NSKeyValueObservation?
  private var media: ChatMedia?
  private var playerView: AVPlayerView?
  private var page: WKWebView?
  private var orbit: SCNView?
  private var ready = false
  private var playOnReady = false
  private var initialDocument = true
  private var pendingFrame: String?
  private var capture = false

  func prepare(path: String, kind: UInt8, initial: Bool, changed: @escaping LiveChange) {
    wantsLayer = true
    layer?.masksToBounds = true
    layer?.cornerRadius = 8
    self.changed = changed
    playOnReady = initial && kind < 2
    capture = initial && kind == 2
    let center = NotificationCenter.default
    center.addObserver(
      self, selector: #selector(occlusionChanged),
      name: NSWindow.didChangeOcclusionStateNotification, object: nil)
    center.addObserver(
      self, selector: #selector(occlusionChanged), name: NSWindow.didMiniaturizeNotification,
      object: nil)
    center.addObserver(
      self, selector: #selector(windowClosing), name: NSWindow.willCloseNotification, object: nil)
    DispatchQueue.main.asyncAfter(deadline: .now() + 15) { [weak self] in
      if let self, !self.ready { self.fail(.timeout) }
    }
    DispatchQueue.global(qos: .userInitiated).async { [weak self] in
      do {
        let file = try ChatFile(path)
        if kind == 3 {
          // Use the already opened descriptor. SceneKit never receives the path or GLB bytes.
          let limit = 32 * 1024 * 1024
          guard file.length <= limit else { throw ChatError.modelLimit }
          guard let bytes = try file.handle.read(upToCount: limit + 1), bytes.count == file.length,
            let (node, _) = try? StaticGLB(bytes).node()
          else { throw ChatError.model }
          DispatchQueue.main.async { self?.load(node) }
        } else if kind == 2 {
          let html = OfflinePage.wrap(try file.html())
          DispatchQueue.main.async { self?.load(html) }
        } else {
          let media = try ChatMedia(file, ext: (path as NSString).pathExtension.lowercased())
          DispatchQueue.main.async { self?.load(media, audio: kind == 1) }
        }
      } catch {
        let problem = error as? ChatError ?? .unreadable
        DispatchQueue.main.async { self?.fail(problem) }
      }
    }
  }

  private func attach(_ child: NSView) {
    child.frame = bounds
    child.autoresizingMask = [.width, .height]
    child.isHidden = true
    addSubview(child)
  }

  private func load(_ model: SCNNode) {
    guard changed != nil else { return }
    let (a, b) = model.boundingBox
    let span = max(b.x - a.x, b.y - a.y, b.z - a.z)
    guard span > 0.000001, span < 10_000_000,
      [a.x, a.y, a.z, b.x, b.y, b.z].allSatisfy({ $0.isFinite && abs($0) < 1e8 })
    else {
      fail(.model)
      return
    }

    // Keep the poster angle, node hierarchy and materials. Orbit the camera
    // around the normalized model without playing or importing a scene.
    let scene = SCNScene()
    let pivot = SCNNode()
    model.position = SCNVector3(-(a.x + b.x) / 2, -(a.y + b.y) / 2, -(a.z + b.z) / 2)
    pivot.addChildNode(model)
    pivot.scale = SCNVector3(1 / span, 1 / span, 1 / span)
    pivot.eulerAngles = SCNVector3(0.25, 0.46, 0)
    scene.rootNode.addChildNode(pivot)
    let camera = SCNNode()
    camera.camera = SCNCamera()
    camera.camera?.usesOrthographicProjection = true
    camera.camera?.orthographicScale = 0.95
    camera.position = SCNVector3(0, 0, 4)
    scene.rootNode.addChildNode(camera)
    let view = SCNView(frame: bounds, options: nil)
    view.backgroundColor = .clear
    view.autoenablesDefaultLighting = true
    view.antialiasingMode = .multisampling2X
    view.scene = scene
    view.pointOfView = camera
    view.allowsCameraControl = true
    view.cameraControlConfiguration.allowsTranslation = false
    view.cameraControlConfiguration.autoSwitchToFreeCamera = false
    view.defaultCameraController.interactionMode = .orbitTurntable
    view.defaultCameraController.inertiaEnabled = false
    view.setAccessibilityLabel("3B model. Döndürmek için sürükle.")
    orbit = view
    attach(view)
    needsLayout = true
    loaded()
  }

  override func layout() {
    super.layout()
    orbit?.pointOfView?.camera?.projectionDirection =
      bounds.width < bounds.height ? .horizontal : .vertical
  }

  private func load(_ source: ChatMedia, audio: Bool) {
    guard changed != nil else { return }
    media = source
    let item = AVPlayerItem(asset: source.asset)
    let player = AVPlayer(playerItem: item)
    player.allowsExternalPlayback = false
    let view = AVPlayerView()
    view.controlsStyle = .inline
    view.videoGravity = .resizeAspect
    view.showsFullScreenToggleButton = false
    view.showsSharingServiceButton = false
    view.allowsPictureInPicturePlayback = false
    view.setAccessibilityLabel(audio ? "Ses oynatıcı" : "Video oynatıcı")
    view.player = player
    playerView = view
    attach(view)
    NotificationCenter.default.addObserver(
      self, selector: #selector(playbackFailed),
      name: AVPlayerItem.failedToPlayToEndTimeNotification,
      object: item)
    // A playable asset can still have no decoded video. Report video
    // readiness only after AVKit can actually present its first frame.
    if !audio {
      videoFrame = view.observe(\.isReadyForDisplay, options: [.initial, .new]) {
        [weak self] _, _ in
        DispatchQueue.main.async {
          guard let self, let view = self.playerView, view.isReadyForDisplay,
            view.player?.currentItem?.status == .readyToPlay
          else { return }
          self.loaded()
        }
      }
    }
    observation = item.observe(\.status, options: [.initial, .new]) { [weak self] item, _ in
      DispatchQueue.main.async {
        guard let self, self.playerView?.player?.currentItem === item else { return }
        switch item.status {
        case .readyToPlay:
          if audio || self.playerView?.isReadyForDisplay == true {
            self.loaded()
          } else {
            self.playerView?.isHidden = false
          }
        case .failed: self.fail(.media)
        default: break
        }
      }
    }
  }

  private func load(_ html: (wrapper: String, frame: String)) {
    guard changed != nil else { return }
    pendingFrame = html.frame
    WKContentRuleListStore.default().compileContentRuleList(
      forIdentifier: "monocode-chat-offline-v1", encodedContentRuleList: OfflinePage.rules
    ) { [weak self] rules, _ in
      guard let self, self.changed != nil else { return }
      guard let rules else {
        self.fail(.design)
        return
      }
      let web = WKWebView(frame: self.bounds, configuration: OfflinePage.configuration(rules))
      web.navigationDelegate = self
      web.uiDelegate = self
      web.allowsBackForwardNavigationGestures = false
      web.allowsLinkPreview = false
      self.page = web
      self.attach(web)
      if web.loadHTMLString(html.wrapper, baseURL: nil) == nil { self.fail(.design) }
    }
  }

  func webView(
    _ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
    decisionHandler: @escaping @MainActor @Sendable (WKNavigationActionPolicy) -> Void
  ) {
    guard webView === page, let frame = action.targetFrame, action.navigationType == .other,
      OfflinePage.permits(
        action.request.url, main: frame.isMainFrame,
        initial: !ready && (frame.isMainFrame ? initialDocument : !initialDocument),
        frame: pendingFrame)
    else {
      decisionHandler(.cancel)
      return
    }
    if frame.isMainFrame { initialDocument = false } else { pendingFrame = nil }
    decisionHandler(.allow)
  }

  func webView(
    _ webView: WKWebView, runOpenPanelWith parameters: WKOpenPanelParameters,
    initiatedByFrame frame: WKFrameInfo,
    completionHandler: @escaping @MainActor @Sendable ([URL]?) -> Void
  ) {
    completionHandler(nil)
  }

  func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
    guard webView === page, !ready else { return }
    guard !initialDocument, pendingFrame == nil else {
      fail(.design)
      return
    }
    loaded()
    snapshotIfReady()
  }

  func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
    if !ready { fail(.design) }
  }

  func webView(
    _ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!,
    withError error: Error
  ) {
    if !ready { fail(.design) }
  }

  func webViewWebContentProcessDidTerminate(_ webView: WKWebView) { fail(.design) }

  private func loaded() {
    guard !ready, let changed else { return }
    ready = true
    orbit?.isHidden = false
    page?.isHidden = false
    playerView?.isHidden = false
    if playOnReady && visible { playerView?.player?.play() }
    playOnReady = false
    changed(1, nil, 0)
  }

  private func snapshotIfReady() {
    guard capture, ready, let web = page, !isHiddenOrHasHiddenAncestor else { return }
    let size = web.bounds.size
    guard size.width > 0, size.height > 0 else { return }
    capture = false
    let scale = window?.backingScaleFactor ?? 2
    let factor = min(1, 1280 / (max(size.width, size.height) * scale))
    let config = WKSnapshotConfiguration()
    config.afterScreenUpdates = true
    config.snapshotWidth = NSNumber(value: Double(max(1, floor(size.width * factor))))
    web.takeSnapshot(with: config) { [weak self] image, _ in
      guard let self, self.changed != nil,
        let cg = image?.cgImage(forProposedRect: nil, context: nil, hints: nil)
      else { return }
      DispatchQueue.global(qos: .utility).async { [weak self] in
        guard let data = archivePNG(cg) else { return }
        DispatchQueue.main.async { [weak self] in
          data.withUnsafeBytes { self?.changed?(7, $0.baseAddress, $0.count) }
        }
      }
    }
  }

  private var visible: Bool {
    guard let window, !window.isMiniaturized, !isHiddenOrHasHiddenAncestor else { return false }
    return window.occlusionState.contains(.visible)
  }

  private func pause() {
    playOnReady = false
    playerView?.player?.pause()
  }

  @objc private func occlusionChanged(_ note: Notification) {
    if note.object as? NSWindow === window, !visible { pause() }
  }

  @objc private func windowClosing(_ note: Notification) {
    if note.object as? NSWindow === window { close() }
  }

  @objc nonisolated private func playbackFailed(_ note: Notification) {
    DispatchQueue.main.async { [weak self] in self?.fail(.media) }
  }

  override func viewDidHide() {
    super.viewDidHide()
    pause()
  }

  override func viewDidUnhide() {
    super.viewDidUnhide()
    snapshotIfReady()
  }

  override func viewWillMove(toWindow newWindow: NSWindow?) {
    if window != nil, newWindow == nil { pause() }
    super.viewWillMove(toWindow: newWindow)
  }

  private func fail(_ problem: ChatError) {
    guard let changed else { return }
    close()
    changed(problem.rawValue, nil, 0)
  }

  func close() {
    changed = nil
    NotificationCenter.default.removeObserver(self)
    videoFrame?.invalidate()
    videoFrame = nil
    observation?.invalidate()
    observation = nil
    pause()
    playerView?.player?.replaceCurrentItem(with: nil)
    playerView?.player = nil
    playerView?.removeFromSuperview()
    playerView = nil
    media?.asset.cancelLoading()
    media = nil
    orbit?.scene = nil
    orbit?.removeFromSuperview()
    orbit = nil
    pendingFrame = nil
    page?.navigationDelegate = nil
    page?.uiDelegate = nil
    page?.stopLoading()
    page?.removeFromSuperview()
    page = nil
  }
}

private func archivePNG(_ image: CGImage) -> Data? {
  let edge = max(image.width, image.height)
  guard edge > 0 else { return nil }
  let factor = min(1, 1280.0 / Double(edge))
  let width = max(1, Int(Double(image.width) * factor))
  let height = max(1, Int(Double(image.height) * factor))
  guard
    let context = CGContext(
      data: nil, width: width, height: height, bitsPerComponent: 8,
      bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
  else { return nil }
  context.interpolationQuality = .high
  context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
  let data = NSMutableData()
  guard let pixels = context.makeImage(),
    let writer = CGImageDestinationCreateWithData(data, "public.png" as CFString, 1, nil)
  else { return nil }
  CGImageDestinationAddImage(writer, pixels, nil)
  guard CGImageDestinationFinalize(writer), data.length <= 8 * 1024 * 1024 else { return nil }
  return data as Data
}

@_cdecl("mc_chat_live")
@MainActor
public func chatLive(
  _ file: UnsafePointer<CChar>, _ kind: UInt8, _ initial: Bool,
  _ changed: @escaping @convention(block) (Int32, UnsafeRawPointer?, Int) -> Void
) -> UnsafeMutableRawPointer? {
  guard Thread.isMainThread, kind <= 3, let path = String(validatingCString: file),
    path.hasPrefix("/"), !path.hasPrefix("//"),
    kind != 3 || (path as NSString).pathExtension.lowercased() == "glb"
  else { return nil }
  let surface = ChatSurface(frame: .zero)
  surface.prepare(path: path, kind: kind, initial: initial, changed: changed)
  return Unmanaged.passRetained(surface).toOpaque()
}

@_cdecl("mc_chat_live_close")
@MainActor
public func chatLiveClose(_ pointer: UnsafeRawPointer) {
  Unmanaged<ChatSurface>.fromOpaque(pointer).takeUnretainedValue().close()
}

#if CHAT_LIVE_TESTS
  @main @MainActor
  private enum ChatLiveTests {
    private static func waitFor(_ ready: () -> Bool) {
      let until = Date().addingTimeInterval(8)
      while !ready() && Date() < until {
        RunLoop.main.run(until: Date().addingTimeInterval(0.02))
      }
      precondition(ready(), "Timed out waiting for a native callback")
    }

    private static func webPreview(_ file: URL) throws {
      // No visible windows or file URLs. A blank iframe also emits didFinish,
      // so check a rendered pixel from inside the sandbox.
      try Data("<style>html,body{background:#12ab34}</style>".utf8).write(to: file)
      let view = ChatSurface(frame: CGRect(x: 0, y: 0, width: 320, height: 180))
      var events = [Int32]()
      var png: Data?
      view.prepare(path: file.path, kind: 2, initial: true) { code, pointer, count in
        events.append(code)
        if let pointer { png = Data(bytes: pointer, count: count) }
      }
      waitFor { png != nil || events.contains(where: { $0 != 1 }) }
      precondition(events == [1, 7])
      let web = view.subviews.first as! WKWebView
      precondition(!web.configuration.defaultWebpagePreferences.allowsContentJavaScript)
      precondition(!web.configuration.websiteDataStore.isPersistent)
      assertGreen(png!)
      // On cancellation WKWebView.url may still name the provisional URL.
      // Verify the document actually on-screen, not that property.
      let other = OfflinePage.wrap("<style>html,body{background:red}</style>").frame
      web.load(URLRequest(url: URL(string: other)!))
      waitFor { !web.isLoading }
      var after: Data?
      web.takeSnapshot(with: nil) { image, _ in
        if let cg = image?.cgImage(forProposedRect: nil, context: nil, hints: nil) {
          after = archivePNG(cg)
        }
      }
      waitFor { after != nil }
      assertGreen(after!)
      precondition(events == [1, 7])
      view.close()
      precondition(view.subviews.isEmpty && web.navigationDelegate == nil && web.uiDelegate == nil)
    }

    private static func assertGreen(_ png: Data) {
      let source = CGImageSourceCreateWithData(png as CFData, nil)!
      let pixels = CGImageSourceCreateImageAtIndex(source, 0, nil)!
      precondition(max(pixels.width, pixels.height) <= 1280)
      let bytes = pixels.dataProvider!.data!
      let center = pixels.bytesPerRow * (pixels.height / 2) + pixels.width / 2 * 4
      let value = CFDataGetBytePtr(bytes)! + center
      precondition(value[1] > 120 && value[0] < 100 && value[2] < 100, "Blank design preview")
    }

    private static func mediaPreview(_ file: URL, kind: UInt8, expect: Int32) {
      var events: [Int32] = []
      let raw = file.path.withCString { path in
        chatLive(path, kind, true) { code, _, _ in events.append(code) }
      }!
      let surface = Unmanaged<ChatSurface>.fromOpaque(raw).takeRetainedValue()
      let clip = NSView(frame: NSRect(x: 0, y: 0, width: 320, height: 150))
      let window = NSWindow(
        contentRect: clip.frame, styleMask: .borderless, backing: .buffered, defer: false)
      window.isReleasedWhenClosed = false
      window.contentView = clip
      defer { window.close() }
      surface.frame = clip.bounds
      clip.addSubview(surface)
      window.displayIfNeeded()
      waitFor { !events.isEmpty }
      precondition(events == [expect], "Incorrect media readiness")
      let player = (surface.subviews.first as? AVPlayerView)?.player
      if kind == 3 && expect == 1 {
        let view = surface.subviews.first as! SCNView
        let camera = view.pointOfView!
        let start = camera.simdWorldPosition
        view.defaultCameraController.rotateBy(x: 38, y: 17)
        precondition(
          view.allowsCameraControl && !view.isPlaying && start != camera.simdWorldPosition)
      } else if expect == 1 {
        precondition(player?.currentItem?.status == .readyToPlay && player?.rate == 0)
        if kind == 0 {
          precondition((surface.subviews.first as? AVPlayerView)?.isReadyForDisplay == true)
        }
      }
      if kind == 1, let player {
        player.isMuted = true
        player.play()
        precondition(player.rate > 0)
        clip.isHidden = true
        precondition(player.rate == 0, "A hidden ancestor must pause playback")
        clip.isHidden = false
        precondition(player.rate == 0, "Showing a clipped row must not resume sound")
      }
      chatLiveClose(raw)
      precondition(surface.subviews.isEmpty && player?.currentItem == nil)
    }

    private static func writeSilence(to file: URL) throws {
      let format = AVAudioFormat(standardFormatWithSampleRate: 44100, channels: 1)!
      let writer = try AVAudioFile(forWriting: file, settings: format.settings)
      let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 44100)!
      buffer.frameLength = 44100
      try writer.write(from: buffer)
    }

    private static func largeSnapshot() {
      for (w, h) in [(640, 2560), (2560, 640)] {
        let context = CGContext(
          data: nil, width: w, height: h, bitsPerComponent: 8,
          bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
          bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
        let data = archivePNG(context.makeImage()!)!
        let source = CGImageSourceCreateWithData(data as CFData, nil)!
        let pixels = CGImageSourceCreateImageAtIndex(source, 0, nil)!
        precondition(pixels.width == w / 2 && pixels.height == h / 2)
      }
    }

    static func main() throws {
      // Foundation preserves the /var alias. Mirror Rust's canonical path.
      let temp = realpath(FileManager.default.temporaryDirectory.path, nil)!
      defer { free(temp) }
      let folder = URL(fileURLWithPath: String(cString: temp), isDirectory: true)
        .appendingPathComponent(UUID().uuidString)
      try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false)
      defer { try? FileManager.default.removeItem(at: folder) }
      let file = folder.appendingPathComponent("payload")
      let link = folder.appendingPathComponent("alias")
      let text = "Ürün & fiyat"
      try Data(text.utf8).write(to: file)
      let opened = try ChatFile(file.path)
      try Data("replacement".utf8).write(to: file, options: .atomic)
      let actual = try opened.html()
      precondition(actual == text, "Use only the file that was opened")
      try FileManager.default.createSymbolicLink(at: link, withDestinationURL: file)
      precondition((try? ChatFile(link.path)) == nil)
      precondition((try? ChatFile(folder.path)) == nil)
      try Data(repeating: 65, count: 2 * 1024 * 1024 + 1).write(to: file)
      precondition((try? ChatFile(file.path).html()) == nil)
      try Data([0xFF, 0x00]).write(to: file)
      precondition((try? ChatFile(file.path).html()) == nil)

      let tricky = #"\" ></iframe><img src='file:///outside'><script>alert(1)</script>&quot;"#
      let page = OfflinePage.wrap(tricky)
      precondition(!page.wrapper.contains("</iframe><img") && !page.wrapper.contains("<script>"))
      precondition(
        OfflinePage.permits(URL(string: page.frame), main: false, initial: true, frame: page.frame))
      precondition(
        !OfflinePage.permits(
          URL(string: page.frame), main: false, initial: false, frame: page.frame))
      let blank = URL(string: "about:blank")
      precondition(OfflinePage.permits(blank, main: true, initial: true))
      precondition(!OfflinePage.permits(blank, main: true, initial: false))
      for target in [
        "about:blank#x", "file:///outside", "https://example.org",
        "data:text/html,test", "javascript:alert(1)", "monocode://open",
      ] {
        let url = URL(string: target)
        precondition(!OfflinePage.permits(url, main: true, initial: true))
        precondition(!OfflinePage.permits(url, main: false, initial: true))
      }
      _ = NSApplication.shared.setActivationPolicy(.prohibited)
      let wav = folder.appendingPathComponent("sound.wav")
      try writeSilence(to: wav)
      mediaPreview(wav, kind: 1, expect: 1)
      try Data("bad media".utf8).write(to: wav, options: .atomic)
      mediaPreview(wav, kind: 1, expect: 3)
      if let fixture = CommandLine.arguments.dropFirst().first {
        mediaPreview(URL(fileURLWithPath: fixture), kind: 0, expect: 1)
      }
      let invalidModel = folder.appendingPathComponent("invalid.glb")
      try Data("bad model".utf8).write(to: invalidModel)
      mediaPreview(invalidModel, kind: 3, expect: 8)
      if let fixture = CommandLine.arguments.dropFirst(2).first {
        mediaPreview(URL(fileURLWithPath: fixture), kind: 3, expect: 1)
      }
      largeSnapshot()
      try webPreview(file)
      precondition(!NSApplication.shared.windows.contains(where: \.isVisible))
      print("ChatLive file scope, media, teardown, navigation, sandbox, pixels and PNG passed")
    }
  }
#endif
