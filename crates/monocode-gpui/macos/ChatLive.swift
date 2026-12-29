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
  case interactionEnded = 10
  case blank = 11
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

private struct OfflinePage {
  let wrapper: String
  let frame: String
  struct Source {
    let header: String
    let markup: String
    let nonce: String
  }
  let interactiveSource: Source?

  // Deny all loads by default. Only in-memory documents and inline assets
  // survive this rule list, even if the document tries to supply another CSP.
  static let rules = """
    [
      {"trigger":{"url-filter":".*"},"action":{"type":"block"}},
      {"trigger":{"url-filter":"^about:"},"action":{"type":"ignore-previous-rules"}},
      {"trigger":{"url-filter":"^data:"},"action":{"type":"ignore-previous-rules"}}
    ]
    """

  static func wrap(_ html: String, interactive: Bool = false) -> OfflinePage {
    // Grant script execution to the document's own inline elements only.
    // A blanket 'unsafe-inline' also permits navigation to a new document.
    let nonce = UUID().uuidString.replacingOccurrences(of: "-", with: "")
    let script = interactive ? "'nonce-\(nonce)'; script-src-attr 'unsafe-inline'" : "'none'"
    let policy = """
      default-src 'none'; base-uri 'none'; form-action 'none'; connect-src 'none'; \
      script-src \(script); style-src 'unsafe-inline'; img-src data:; font-src data:; \
      media-src 'none'; object-src 'none'; worker-src 'none'
      """
    let header = """
      <!doctype html><meta charset="utf-8"><meta http-equiv="x-dns-prefetch-control" content="off">
      <meta http-equiv="Content-Security-Policy" content="\(policy); frame-src 'none'">
      """
    // With active content, first load an empty, opaque document. The HTML
    // never enters a URL or a script and is parsed only after the runtime check.
    let document = interactive ? header : header + "\n" + html
    let sandbox = interactive ? "allow-scripts" : ""
    let deny = """
      camera 'none'; microphone 'none'; display-capture 'none'; geolocation 'none'; \
      clipboard-read 'none'; clipboard-write 'none'; fullscreen 'none'; web-share 'none'; \
      autoplay 'none'; payment 'none'; usb 'none'; midi 'none'; encrypted-media 'none'
      """
    // WebKit replaces srcdoc with a blank frame when page JS is off.
    // Base64 also prevents the document from ending the sandbox attribute.
    let frame = "data:text/html;charset=utf-8;base64," + Data(document.utf8).base64EncodedString()
    let wrapper = """
      <!doctype html><meta http-equiv="Content-Security-Policy" content="\(policy); frame-src data:">
      <style>html,body,iframe{border:0;margin:0;width:100%;height:100%;overflow:hidden}</style>
      <iframe sandbox="\(sandbox)" allow="\(deny)" referrerpolicy="no-referrer" src="\(frame)"></iframe>
      """
    return OfflinePage(
      wrapper: wrapper, frame: frame,
      interactiveSource: interactive ? Source(header: header, markup: html, nonce: nonce) : nil)
  }

  // Only the fresh child frame receives this call. Lockdown disables peer
  // connections at the engine level. Never rely on connect-src or patching a
  // JavaScript constructor to stop WebRTC.
  static let start = """
    if (window === top || window.origin !== 'null' || window.frameElement !== null ||
        isSecureContext || opener || window.webkit?.messageHandlers ||
        'RTCPeerConnection' in window || 'webkitRTCPeerConnection' in window ||
        'WebTransport' in window) return false;
    // Parse in a detached document. Mark only self-contained script elements,
    // preserving their source order and native execution timing on insertion.
    const input = new DOMParser().parseFromString(markup, 'text/html');
    for (const script of input.querySelectorAll('script:not([src]):not([href])')) {
      script.setAttribute('nonce', ticket);
    }
    const body = input.documentElement.outerHTML;
    document.open();
    // Additional restrictions for capabilities not covered by resource CSP.
    // Install them before the first authored node; a failure aborts the load.
    const disable = (target, names) => {
      for (const name of names) {
        if (name in target) Object.defineProperty(target, name,
          { value: undefined, configurable: false, writable: false });
      }
    };
    disable(window, ['BroadcastChannel', 'Notification', 'AudioContext',
      'webkitAudioContext', 'speechSynthesis', 'SpeechRecognition', 'webkitSpeechRecognition',
      'showOpenFilePicker', 'showSaveFilePicker', 'showDirectoryPicker']);
    disable(Navigator.prototype, ['clipboard', 'geolocation', 'permissions', 'credentials',
      'mediaDevices', 'getUserMedia', 'webkitGetUserMedia', 'getGamepads', 'share',
      'canShare', 'storage', 'serviceWorker', 'locks', 'requestMIDIAccess', 'sendBeacon']);
    // Reopening a document (including implicit open by write/writeln) removes
    // all capture listeners on the Window. Only the loader may open this stream.
    const write = document.write.bind(document);
    const close = document.close.bind(document);
    disable(Document.prototype, ['open', 'write', 'writeln', 'close',
      'execCommand', 'requestStorageAccess']);
    const prevent = Function.prototype.call.bind(Event.prototype.preventDefault);
    const stop = Function.prototype.call.bind(Event.prototype.stopImmediatePropagation);
    for (const type of ['copy', 'cut', 'paste', 'dragstart', 'dragover', 'drop', 'contextmenu']) {
      addEventListener(type, event => { prevent(event); stop(event); }, true);
    }
    write(header + body);
    close();
    return true;
    """

  static func permits(_ url: URL?, main: Bool, initial: Bool, frame: String? = nil) -> Bool {
    guard initial, let url else { return false }
    return main ? url.absoluteString == "about:blank" : url.absoluteString == frame
  }

  @MainActor func configuration(_ rules: WKContentRuleList) -> WKWebViewConfiguration? {
    let config = WKWebViewConfiguration()
    config.websiteDataStore = .nonPersistent()
    config.userContentController.add(rules)
    config.defaultWebpagePreferences.allowsContentJavaScript = interactiveSource != nil
    if interactiveSource != nil {
      guard #available(macOS 13.0, *) else { return nil }
      config.defaultWebpagePreferences.isLockdownModeEnabled = true
      config.preferences.isElementFullscreenEnabled = false
      config.preferences.isTextInteractionEnabled = false
    }
    config.preferences.javaScriptCanOpenWindowsAutomatically = false
    config.allowsAirPlayForMediaPlayback = false
    config.mediaTypesRequiringUserActionForPlayback = .all
    return config
  }
}

// Code 1 reports load completion. A one-time PNG follows for a static page
// (7) or for an interactive page BEFORE it can receive any user input (12).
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
  private var pendingResponse: URL?
  private var interactive = false
  private var interactiveSource: OfflinePage.Source?
  private(set) var interactiveFrame: WKFrameInfo?
  private(set) var interactionDeadline: Timer?
  private var capture = false
  private var snapshots = 0
  private var verifying = false

  func prepare(path: String, kind: UInt8, initial: Bool, changed: @escaping LiveChange) {
    wantsLayer = true
    layer?.masksToBounds = true
    layer?.cornerRadius = 8
    self.changed = changed
    interactive = kind == 4
    playOnReady = initial && kind < 2
    capture = initial && (kind == 2 || kind == 4)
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
        } else if kind == 2 || kind == 4 {
          let html = OfflinePage.wrap(try file.html(), interactive: kind == 4)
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

  private func load(_ html: OfflinePage) {
    guard changed != nil else { return }
    pendingFrame = html.frame
    interactiveSource = html.interactiveSource
    WKContentRuleListStore.default().compileContentRuleList(
      forIdentifier: "monocode-chat-offline-v1", encodedContentRuleList: OfflinePage.rules
    ) { [weak self] rules, _ in
      guard let self, self.changed != nil else { return }
      guard let rules, let configuration = html.configuration(rules) else {
        self.fail(.design)
        return
      }
      let web = WKWebView(frame: self.bounds, configuration: configuration)
      web.navigationDelegate = self
      web.uiDelegate = self
      web.allowsBackForwardNavigationGestures = false
      web.allowsLinkPreview = false
      if html.interactiveSource != nil { web.unregisterDraggedTypes() }
      self.page = web
      self.attach(web)
      if web.loadHTMLString(html.wrapper, baseURL: nil) == nil { self.fail(.design) }
    }
  }

  func webView(
    _ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
    decisionHandler: @escaping @MainActor @Sendable (WKNavigationActionPolicy) -> Void
  ) {
    if #available(macOS 11.3, *), action.shouldPerformDownload {
      return decisionHandler(.cancel)
    }
    guard webView === page, let frame = action.targetFrame, action.navigationType == .other,
      OfflinePage.permits(
        action.request.url, main: frame.isMainFrame,
        initial: !ready && (frame.isMainFrame ? initialDocument : !initialDocument),
        frame: pendingFrame)
    else {
      decisionHandler(.cancel)
      return
    }
    if interactive { pendingResponse = action.request.url }
    if frame.isMainFrame {
      initialDocument = false
    } else {
      pendingFrame = nil
      if interactiveSource != nil { interactiveFrame = frame }
    }
    decisionHandler(.allow)
  }

  func webView(
    _ webView: WKWebView, decidePolicyFor response: WKNavigationResponse,
    decisionHandler: @escaping @MainActor @Sendable (WKNavigationResponsePolicy) -> Void
  ) {
    guard interactive else { return decisionHandler(.allow) }
    let permitted =
      webView === page && pendingResponse != nil
      && response.response.url == pendingResponse && response.canShowMIMEType
      && response.response.mimeType == "text/html"
    pendingResponse = nil
    decisionHandler(permitted ? .allow : .cancel)
  }

  @available(macOS 11.3, *)
  func webView(
    _ webView: WKWebView, navigationAction: WKNavigationAction, didBecome download: WKDownload
  ) {
    download.cancel(nil)
  }

  @available(macOS 11.3, *)
  func webView(
    _ webView: WKWebView, navigationResponse: WKNavigationResponse, didBecome download: WKDownload
  ) {
    download.cancel(nil)
  }

  func webView(
    _ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration,
    for navigationAction: WKNavigationAction, windowFeatures: WKWindowFeatures
  ) -> WKWebView? { nil }

  @available(macOS 12.0, *)
  func webView(
    _ webView: WKWebView, requestMediaCapturePermissionFor origin: WKSecurityOrigin,
    initiatedByFrame frame: WKFrameInfo, type: WKMediaCaptureType,
    decisionHandler: @escaping @MainActor @Sendable (WKPermissionDecision) -> Void
  ) {
    decisionHandler(.deny)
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
    if interactive {
      guard let source = interactiveSource else { return }
      guard !isHiddenOrHasHiddenAncestor else { return fail(.interactionEnded) }
      guard let frame = interactiveFrame else { return fail(.design) }
      interactiveSource = nil
      webView.callAsyncJavaScript(
        OfflinePage.start,
        arguments: ["markup": source.markup, "header": source.header, "ticket": source.nonce],
        in: frame, in: .page
      ) { [weak self, weak webView] result in
        guard let self, let webView, self.page === webView else { return }
        guard case .success(let value) = result, value as? Bool == true else {
          return self.fail(.design)
        }
        self.loaded()
        self.snapshotIfReady()
      }
    } else {
      loaded()
      snapshotIfReady()
    }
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
    if interactive {
      // Bound even a responsive preview. The host timer is independent of
      // WebContent's event loop, including after a click starts a busy script.
      let deadline = Timer(timeInterval: 5 * 60, repeats: false) { [weak self] _ in
        MainActor.assumeIsolated { self?.fail(.timeout) }
      }
      interactionDeadline = deadline
      RunLoop.main.add(deadline, forMode: .common)
    }
    orbit?.isHidden = false
    // Keep application input out of the snapshot. A scripted view is
    // revealed only once, after the first verified image is sealed.
    page?.isHidden = interactive && capture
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
    snapshots += 1
    verifying = true
    if snapshots == 1 {
      DispatchQueue.main.asyncAfter(deadline: .now() + 8) { [weak self] in
        if let self, self.verifying { self.fail(.timeout) }
      }
    }
    let scale = window?.backingScaleFactor ?? 2
    let factor = min(1, 1280 / (max(size.width, size.height) * scale))
    let config = WKSnapshotConfiguration()
    config.afterScreenUpdates = true
    config.snapshotWidth = NSNumber(value: Double(max(1, floor(size.width * factor))))
    web.takeSnapshot(with: config) { [weak self] image, _ in
      guard let self, self.changed != nil else { return }
      guard let cg = image?.cgImage(forProposedRect: nil, context: nil, hints: nil)
      else { return self.retrySnapshot() }
      DispatchQueue.global(qos: .utility).async { [weak self] in
        let data = archivePNG(cg, requireContent: true)
        DispatchQueue.main.async { [weak self] in
          guard let self, self.verifying, let changed = self.changed else { return }
          guard let data else { return self.retrySnapshot() }
          self.verifying = false
          if self.interactive, self.page?.isHidden != true { return self.fail(.design) }
          data.withUnsafeBytes { changed(self.interactive ? 12 : 7, $0.baseAddress, $0.count) }
          self.page?.isHidden = false
        }
      }
    }
  }

  // A ready navigation can still be a blank frame while a design hydrates.
  // Retry only the raster capture, never reload or execute the document twice.
  private func retrySnapshot() {
    guard snapshots < 5 else { return fail(.blank) }
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.15 * Double(snapshots)) { [weak self] in
      guard let self, self.verifying, self.changed != nil else { return }
      self.capture = true
      self.snapshotIfReady()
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

  // Hiding an active document is terminal. Re-showing the row cannot re-arm
  // scripts; the host needs a fresh user gesture and a new kind-4 surface.
  private func hideContent() {
    if interactive { fail(.interactionEnded) } else { pause() }
  }

  @objc private func occlusionChanged(_ note: Notification) {
    if note.object as? NSWindow === window, !visible { hideContent() }
  }

  @objc private func windowClosing(_ note: Notification) {
    if note.object as? NSWindow === window { close() }
  }

  @objc nonisolated private func playbackFailed(_ note: Notification) {
    DispatchQueue.main.async { [weak self] in self?.fail(.media) }
  }

  override func viewDidHide() {
    super.viewDidHide()
    hideContent()
  }

  override func viewDidUnhide() {
    super.viewDidUnhide()
    snapshotIfReady()
  }

  override func viewWillMove(toWindow newWindow: NSWindow?) {
    if window != nil, newWindow == nil { hideContent() }
    super.viewWillMove(toWindow: newWindow)
  }

  private func fail(_ problem: ChatError) {
    guard let changed else { return }
    close()
    changed(problem.rawValue, nil, 0)
  }

  func close() {
    changed = nil
    verifying = false
    interactionDeadline?.invalidate()
    interactionDeadline = nil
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
    pendingResponse = nil
    interactiveSource = nil
    interactiveFrame = nil
    page?.navigationDelegate = nil
    page?.uiDelegate = nil
    page?.stopLoading()
    // stopLoading() alone does not discard timers in an already loaded page.
    if interactive { page?.loadHTMLString("", baseURL: nil) }
    page?.removeFromSuperview()
    page = nil
  }
}

private func archivePNG(_ image: CGImage, requireContent: Bool = false) -> Data? {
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
  if requireContent {
    // The standard opaque black/white page canvas and a transparent image
    // alone do not prove that the requested content reached the screen.
    guard let data = context.data, context.bytesPerRow >= width * 4 else { return nil }
    var hasLight = false
    var hasDark = false
    for y in 0..<height {
      let row = data.advanced(by: y * context.bytesPerRow).assumingMemoryBound(to: UInt8.self)
      for x in stride(from: 0, to: width * 4, by: 4) where row[x + 3] > 0 {
        hasLight = hasLight || max(row[x], row[x + 1], row[x + 2]) > 0
        hasDark = hasDark || min(row[x], row[x + 1], row[x + 2]) < 255
        if hasLight && hasDark { break }
      }
      if hasLight && hasDark { break }
    }
    guard hasLight && hasDark else { return nil }
  }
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
  guard Thread.isMainThread, kind <= 4, let path = String(validatingCString: file),
    path.hasPrefix("/"), !path.hasPrefix("//"),
    kind != 4
      || (["html", "htm"].contains((path as NSString).pathExtension.lowercased())
        && !path.contains("://") && !(path as NSString).pathComponents.contains("..")),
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
      let inert = """
        <style>html,body{background:#12ab34}</style>
        <body onload="document.body.style.background='red'">
        <script>document.body.style.background='red'</script>
        """
      try Data(inert.utf8).write(to: file)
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
      assertGreen(snapshot(web))
      precondition(events == [1, 7])
      view.close()
      precondition(view.subviews.isEmpty && web.navigationDelegate == nil && web.uiDelegate == nil)
    }

    private static func evaluate(_ body: String, in view: ChatSurface) -> String {
      let web = view.subviews.first as! WKWebView
      let frame = view.interactiveFrame!
      var response: Result<Any, Error>?
      web.callAsyncJavaScript(body, arguments: [:], in: frame, in: .page) { response = $0 }
      waitFor { response != nil }
      guard case .success(let value) = response, let text = value as? String else {
        preconditionFailure("Unexpected frame result \(String(describing: response))")
      }
      return text
    }

    private static func snapshot(_ web: WKWebView) -> Data {
      var png: Data?
      web.takeSnapshot(with: nil) { image, _ in
        if let cg = image?.cgImage(forProposedRect: nil, context: nil, hints: nil) {
          png = archivePNG(cg)
        }
      }
      waitFor { png != nil }
      return png!
    }

    private static func painting(_ file: URL) throws {
      for delayed in [false, true] {
        let code =
          delayed
          ? "<script>setTimeout(() => {document.body.style.background='#12ab34'}, 270)</script>"
          : ""
        try Data(("<body>" + code + "</body>").utf8).write(to: file, options: .atomic)
        let view = ChatSurface(frame: CGRect(x: 0, y: 0, width: 260, height: 140))
        var events = [Int32]()
        var png: Data?
        view.prepare(path: file.path, kind: delayed ? 4 : 2, initial: true) {
          event, pixels, count in
          events.append(event)
          if let pixels { png = Data(bytes: pixels, count: count) }
        }
        waitFor { events.count > 1 }
        if delayed {
          precondition(events == [1, 12])
          assertGreen(png!)
        } else {
          precondition(events == [1, 11] && png == nil, "A blank page is not a verified visual")
        }
        view.close()
      }
    }

    private static func interactivePreview(_ file: URL) throws {
      let counter = """
        <!doctype html><html><head><style>
          html,body { height:100%; margin:0; background:#12ab34 }
          body.active { background:#d13232 }
        </style></head><body>
        <button id="add">Artır</button><output>0</output>
        <script>
          const count = document.querySelector('output');
          document.getElementById('add').addEventListener('click', () => {
            count.textContent = String(Number(count.textContent) + 1);
            document.body.classList.toggle('active');
          });
        </script></body></html>
        """
      try Data(counter.utf8).write(to: file)
      var events: [Int32] = []
      var png: Data?
      let raw = file.path.withCString { path in
        chatLive(path, 4, true) { code, pointer, count in
          events.append(code)
          if let pointer { png = Data(bytes: pointer, count: count) }
        }
      }
      guard let raw else { preconditionFailure("Explicit HTML mode rejected a local .html") }
      let view = Unmanaged<ChatSurface>.fromOpaque(raw).takeRetainedValue()
      view.frame = CGRect(x: 0, y: 0, width: 320, height: 180)
      waitFor { png != nil || events.contains(where: { $0 != 1 }) }
      precondition(events == [1, 12], "Interactive page failed \(events)")
      let web = view.subviews.first as! WKWebView
      precondition(!web.isHidden, "The interactive frame must be usable after its first capture")
      precondition(web.configuration.defaultWebpagePreferences.allowsContentJavaScript)
      precondition(!web.configuration.websiteDataStore.isPersistent)
      assertGreen(png!)
      let read = "return document.querySelector('output').textContent"
      precondition(evaluate(read, in: view) == "0")
      let click = "document.getElementById('add').click(); "
      precondition(evaluate(click + read, in: view) == "1", "Inline event listener didn't run")
      let after = snapshot(web)
      let pixels = NSBitmapImageRep(data: after)!
      let center = pixels.colorAt(x: pixels.pixelsWide / 2, y: pixels.pixelsHigh / 2)!
      let color = center.usingColorSpace(.sRGB)!
      precondition(
        after != png && color.redComponent > 0.6 && color.greenComponent < 0.4
          && color.blueComponent < 0.4, "The click did not change rendered pixels")
      precondition(evaluate(click + read, in: view) == "2")
      assertGreen(snapshot(web))
      precondition(events == [1, 12])
      let capabilities = evaluate(
        """
        const exposed = [];
        if (self === top || origin !== 'null' || frameElement || opener ||
            window.webkit?.messageHandlers) exposed.push('bridge');
        try { if (parent.document) exposed.push('parent') } catch {}
        for (const key of ['localStorage','sessionStorage','indexedDB','caches',
            'RTCPeerConnection','webkitRTCPeerConnection','WebTransport','Notification',
            'BroadcastChannel','AudioContext','speechSynthesis']) {
          try { if (window[key] != null) exposed.push(key) } catch {}
        }
        for (const key of ['mediaDevices','geolocation','clipboard','storage','credentials',
            'permissions','share','serviceWorker','getGamepads','locks','requestMIDIAccess']) {
          if (navigator[key] || Navigator.prototype[key]) exposed.push(key);
        }
        if (document.execCommand) exposed.push('execCommand');
        return exposed.join(',');
        """, in: view)
      precondition(capabilities.isEmpty, "Unexpected device or storage API: \(capabilities)")
      chatLiveClose(raw)
      precondition(view.subviews.isEmpty && web.navigationDelegate == nil && web.uiDelegate == nil)
    }

    private static func isolation(_ file: URL) throws {
      // These attempts run as authored content, not privileged WebKit evaluations.
      // No listener, external host or real system file is needed.
      let sibling = file.deletingLastPathComponent().appendingPathComponent("outside.js")
      try Data("window.leaks.push('file')".utf8).write(to: sibling)
      let attempts = """
        <body><button onclick="this.textContent='ok'">Test</button>
        <script>
          window.leaks = [];
          window.violations = [];
          addEventListener('securitypolicyviolation', e => {
            violations.push(e.effectiveDirective.split('-')[0]);
          });
          try { parent.document.title = 'escaped'; leaks.push('parent') } catch {}
          try { top.location.href = 'about:blank#escape' } catch {}
          const child = document.createElement('iframe');
          document.body.append(child);
          try { if (child.contentWindow.document) leaks.push('fresh realm') } catch {}
          child.remove();
          if (window.open('about:blank')) leaks.push('popup');
          if (confirm('test') || prompt('test') !== null) leaks.push('dialog');
          try { document.cookie = 'test=1'; if (document.cookie) leaks.push('cookie') } catch {}
          try { localStorage.setItem('a','b'); leaks.push('storage') } catch {}
          try { eval("leaks.push('eval')") } catch {}
          window.request = fetch('data:text/plain,blocked').then(
            () => leaks.push('fetch'), () => {});
          for (const type of ['paste', 'drop', 'dragstart', 'contextmenu']) {
            document.addEventListener(type, () => leaks.push(type));
            document.dispatchEvent(new Event(type, {bubbles:true, cancelable:true}));
          }
        </script>
        <script src="data:text/javascript,leaks.push('external')"></script>
        <script src="./outside.js"></script><script src="\(sibling.absoluteString)"></script>
        <link rel="stylesheet" href="data:text/css,body{display:none}">
        <img src="https://127.0.0.1:1/blocked">
        <iframe src="data:text/html,blocked"></iframe>
        <form action="about:blank"><input type="submit"></form>
        <a download="blocked" href="data:text/plain,blocked">Test</a>
        <script>
          document.forms[0].submit();
          document.querySelector('a').click();
          document.querySelector('button').click();
          location.href = 'data:text/html,blocked';
        </script>
        """
      try Data(attempts.utf8).write(to: file)
      var events: [Int32] = []
      let raw = file.path.withCString { path in
        chatLive(path, 4, false) { code, _, _ in events.append(code) }
      }!
      let view = Unmanaged<ChatSurface>.fromOpaque(raw).takeRetainedValue()
      view.frame = CGRect(x: 0, y: 0, width: 320, height: 180)
      let clip = NSView(frame: view.frame)
      clip.addSubview(view)
      waitFor { !events.isEmpty }
      precondition(events == [1], "Blocked attempts broke the page \(events)")
      let web = view.subviews.first as! WKWebView
      let outcome = evaluate(
        """
        await window.request;
        await new Promise(resolve => setTimeout(resolve, 50));
        if (document.querySelector('button').textContent !== 'ok') leaks.push('onclick');
        if (getComputedStyle(document.body).display === 'none') leaks.push('stylesheet');
        const missing = ['script', 'connect', 'style', 'img', 'frame']
          .filter(key => !violations.includes(key));
        return leaks.concat(missing).join(',');
        """, in: view)
      precondition(
        outcome.isEmpty, "Isolation failed or expected CSP violation missing: \(outcome)")
      precondition(web.url?.absoluteString == "about:blank")
      precondition(web.registeredDraggedTypes.isEmpty, "File drops must not reach the page")
      let rewrite = evaluate(
        """
        const canPaste = () =>
          document.dispatchEvent(new Event('paste', {bubbles:true, cancelable:true}));
        const before = canPaste();
        try {
          document.open();
          document.write('<body>replaced</body>');
          document.close();
        } catch {}
        return [before, canPaste()].join(',');
        """, in: view)
      precondition(rewrite == "false,false", "Paste before/after document.open: \(rewrite)")
      let implicit = evaluate(
        """
        try { document.writeln('<body>replaced</body>'); document.close() } catch {}
        return String(document.dispatchEvent(new Event('paste', {bubbles:true, cancelable:true})));
        """, in: view)
      precondition(implicit == "false", "Implicit document.open cleared clipboard safeguards")
      _ = evaluate(
        """
        location.href = "javascript:'<body>replaced</body>'";
        return 'attempted';
        """, in: view)
      let navigation = evaluate(
        """
        return document.body.textContent.trim() === 'replaced' ? 'escaped' : 'ok'
        """, in: view)
      precondition(navigation == "ok", "A javascript URL replaced the guarded document")
      clip.isHidden = true
      precondition(events == [1, 10], "Hiding the row must end the interactive session")
      precondition(view.subviews.isEmpty && web.navigationDelegate == nil && web.uiDelegate == nil)
      clip.isHidden = false
      precondition(view.subviews.isEmpty, "Unhiding must not restart scripts")
      waitFor { !web.isLoading }
      var unloaded = false
      web.evaluateJavaScript("window.frames.length") { count, _ in
        unloaded = count as? Int == 0
      }
      waitFor { unloaded }
      chatLiveClose(raw)
      precondition(events == [1, 10])
    }

    private static func interactionDeadline(_ file: URL) {
      let pending = ChatSurface(frame: CGRect(x: 0, y: 0, width: 200, height: 110))
      pending.prepare(path: file.path, kind: 4, initial: true) { _, _, _ in
        preconditionFailure("A closed preview must drop pending callbacks")
      }
      pending.close()
      var events: [Int32] = []
      let view = ChatSurface(frame: pending.frame)
      view.prepare(path: file.path, kind: 4, initial: false) { code, _, _ in events.append(code) }
      waitFor { !events.isEmpty }
      precondition(events == [1])
      // A WebKit build exposing an RTC constructor must never receive the markup.
      let blocked = evaluate(
        """
        Object.defineProperty(window, 'RTCPeerConnection', {value: class {}});
        const start = async markup => { \(OfflinePage.start) };
        return String(await start('<body>unexpected</body>'));
        """, in: view)
      precondition(blocked == "false")
      guard let timer = view.interactionDeadline, timer.isValid else {
        preconditionFailure("No deadline for scripts after readiness")
      }
      timer.fire()
      waitFor { events.count == 2 }
      precondition(events == [1, 6] && view.subviews.isEmpty && !timer.isValid)
      precondition(pending.subviews.isEmpty)
      view.close()
      precondition(events == [1, 6])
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
      for rejected in [
        "relative.html", "//server/share/file.htm", "/dir/../file.html", "/a.js",
        "/a.html.txt", "/dir/file://outside.html",
      ] {
        precondition(rejected.withCString { chatLive($0, 4, true) { _, _, _ in } } == nil)
      }
      precondition("/dir/page.html".withCString { chatLive($0, 5, true) { _, _, _ in } } == nil)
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
      if #available(macOS 13.0, *) {
        try painting(folder.appendingPathComponent("paint.htm"))
        try interactivePreview(folder.appendingPathComponent("example.html"))
        try isolation(folder.appendingPathComponent("isolation.HTM"))
        interactionDeadline(folder.appendingPathComponent("example.html"))
      }
      precondition(!NSApplication.shared.windows.contains(where: \.isVisible))
      print("ChatLive file scope, media, teardown, navigation, sandbox, pixels and PNG passed")
    }
  }
#endif
