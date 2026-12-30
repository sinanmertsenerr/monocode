import AppKit
import IOKit.ps
import notify

/// Owned by one expanded GPUI window, only while its Wallpaper mode is selected.
@available(macOS 14.0, *)
@MainActor
final class WindowWallpaper {
  private static let marea = "com.sinanmertsener.Marea"
  // The embedded player yields ownership while standalone Marea is open.
  // Both write to the original desktop channel and share its clock.
  static func producer(_ lookup: (String) -> URL?) -> URL? {
    lookup(marea) ?? lookup("com.dynamicisland.app")
  }

  private static var runningProducer: URL? {
    producer { id in
      NSRunningApplication.runningApplications(withBundleIdentifier: id)
        .lazy.filter { !$0.isTerminated }.compactMap(\.bundleURL).first
    }
  }

  private struct Options: Decodable {
    let manuallyPaused: Bool
    let pauseOnBattery: Bool
  }

  private weak var host: NSView?
  private let root: URL
  private let findProducer: @MainActor () -> URL?
  private let view = WallpaperView(frame: .zero)
  private var signal: ((Bool) -> Void)?
  private var observations: [(NotificationCenter, NSObjectProtocol)] = []
  private var applications: NSKeyValueObservation?
  private var producerURL: URL?
  private var registrations: [Int32] = []
  private var pending: Task<Void, Never>?
  private var lossDeadline: ContinuousClock.Instant?
  private var selected: WallpaperSource?
  private var timeline: PlaybackTimeline?
  private var fallback: URL?
  private var display: UInt32?
  private var reduceMotion = false
  private var paused = false
  private var pauseOnBattery = false
  private var asleep = false
  private var inactive = false
  private var locked = false

  init(host: NSView, root: URL = URL.applicationSupportDirectory.appending(path: "Marea"),
       findProducer: @escaping @MainActor () -> URL? = { WindowWallpaper.runningProducer },
       signal: @escaping (Bool) -> Void) {
    self.host = host
    self.root = root
    self.findProducer = findProducer
    self.signal = signal
    let workspace = NSWorkspace.shared.notificationCenter
    let app = NotificationCenter.default
    let distributed = DistributedNotificationCenter.default()
    // Menu-bar apps may exit without a workspace termination notification.
    applications = NSWorkspace.shared.observe(\.runningApplications, options: []) { [weak self] _, _ in
      Task { @MainActor [weak self] in
        guard let self, self.signal != nil, self.producerURL != self.findProducer() else { return }
        self.refresh()
      }
    }
    for name in [NSWindow.didChangeScreenNotification, NSWindow.didBecomeKeyNotification] {
      observe(app, name, object: host.window) { owner in owner.refresh() }
    }
    observe(app, NSWindow.didChangeOcclusionStateNotification, object: host.window) { owner in
      owner.applyPlayback()
    }
    for name in [Notification.Name.NSProcessInfoPowerStateDidChange, ProcessInfo.thermalStateDidChangeNotification] {
      observe(app, name) { owner in owner.applyPlayback() }
    }
    observe(workspace, NSWorkspace.accessibilityDisplayOptionsDidChangeNotification) { owner in
      owner.applyPlayback()
    }
    observe(workspace, NSWorkspace.screensDidSleepNotification) { owner in
      owner.asleep = true
      owner.applyPlayback()
    }
    observe(workspace, NSWorkspace.screensDidWakeNotification) { owner in
      owner.asleep = false
      owner.refresh()
    }
    observe(workspace, NSWorkspace.sessionDidResignActiveNotification) { owner in
      owner.inactive = true
      owner.applyPlayback()
    }
    observe(workspace, NSWorkspace.sessionDidBecomeActiveNotification) { owner in
      owner.inactive = false
      owner.refresh()
    }
    for flag in [true, false] {
      observe(distributed, .init(flag ? "com.apple.screenIsLocked" : "com.apple.screenIsUnlocked")) { owner in
        owner.locked = flag
        owner.applyPlayback()
      }
    }
    // Both Marea choices share this signal. Never look up the lock selection.
    watch(Self.marea + ".lockChanged") { $0.refresh() }
    watch(kIOPSNotifyPowerSource) { $0.applyPlayback() }
  }

  private func watch(_ name: String, _ action: @escaping @Sendable @MainActor (WindowWallpaper) -> Void) {
    var token: Int32 = NOTIFY_TOKEN_INVALID
    if notify_register_dispatch(name, &token, .main, { [weak self] _ in
      MainActor.assumeIsolated {
        if let self, self.signal != nil { action(self) }
      }
    }) == NOTIFY_STATUS_OK { registrations.append(token) }
  }

  private func observe(_ center: NotificationCenter, _ name: Notification.Name, object: Any? = nil,
                       action: @escaping @Sendable @MainActor (WindowWallpaper) -> Void) {
    let observer = center.addObserver(forName: name, object: object, queue: .main) { [weak self] _ in
      MainActor.assumeIsolated {
        guard let self, self.signal != nil else { return }
        action(self)
      }
    }
    observations.append((center, observer))
  }

  func update(path: String?, reduceMotion: Bool) {
    self.reduceMotion = reduceMotion
    let file = path.map { URL(fileURLWithPath: $0) }
    // GPUI already caches PNG, JPEG, etc. ImageIO handles the macOS HEIC fallback.
    let next = file.flatMap { ["heic", "heif"].contains($0.pathExtension.lowercased()) ? $0 : nil }
    // GPUI updates on activation and bounds changes. A system still can have
    // the same path after Marea recovers, so don't treat it as a live selection.
    let unchanged = fallback == next && display == displayNumber
    if unchanged, case .video = selected {
      applyPlayback()
    } else if !unchanged || pending == nil {
      fallback = next
      refresh()
    }
  }

  private var displayNumber: UInt32? {
    let device = host?.window?.screen?.deviceDescription
    return (device?[.init("NSScreenNumber")] as? NSNumber)?.uint32Value
  }

  private func refresh() {
    pending?.cancel()
    pending = nil
    guard signal != nil else { return }
    let number = displayNumber
    if number != display {
      display = number
      present(nil, nil)
    }
    guard let number else { return }
    let uuid = CGDisplayCreateUUIDFromDisplayID(number)?.takeRetainedValue()
    let displayID = uuid.map { CFUUIDCreateString(nil, $0) as String }
    let app = findProducer()
    producerURL = app
    let system = fallback.map(WallpaperSource.still)
    pending = Task { [weak self, root] in
      let (selection, options) = await Self.selection(root, app, displayID)
      guard !Task.isCancelled else { return }
      if selection == nil, self?.deferFallback() == true { return }
      if selection != nil { self?.lossDeadline = nil }
      let source = selection?.source
      let clock = selection?.timeline
      // Timing changes update the existing player, even when the movie is unchanged.
      self?.timeline = clock?.state == .closed ? clock?.changing(to: .paused) : clock
      self?.paused = options?.manuallyPaused ?? false
      self?.pauseOnBattery = options?.pauseOnBattery ?? false
      let next = source ?? system
      if self?.selected == next {
        self?.pending = nil
        self?.applyPlayback()
        return
      }
      var media = await next?.load()
      var chosen = next
      if media == nil, source != nil, !Task.isCancelled {
        chosen = system
        media = await system?.load()
      }
      guard !Task.isCancelled else { return }
      self?.pending = nil
      self?.present(chosen, media)
    }
  }

  /// Keep the verified player through a brief producer or file lookup failure.
  /// Recheck even without a notification. Repeated misses share one deadline.
  private func deferFallback() -> Bool {
    guard case .video = selected else { return false }
    let now = ContinuousClock.now
    let deadline = lossDeadline ?? now + .milliseconds(2500)
    guard now < deadline else { return false }
    lossDeadline = deadline
    applyPlayback()
    pending = Task { [weak self] in
      do { try await Task.sleep(until: deadline, clock: .continuous) } catch { return }
      guard !Task.isCancelled else { return }
      self?.refresh()
    }
    return true
  }

  nonisolated private static func selection(_ root: URL, _ app: URL?, _ screen: String?) async
    -> (WallpaperSource.Selection?, Options?) {
    let selection = WallpaperSource.resolve(root: root, app: app, display: screen)
    guard selection?.source != nil, selection?.timeline == nil else { return (selection, nil) }
    // Older Marea builds published the scene alone.
    let data = CFPreferencesCopyAppValue("desktop.v1" as CFString, "com.sinanmertsener.Marea" as CFString) as? Data
    return (selection, data.flatMap { try? JSONDecoder().decode(Options.self, from: $0) })
  }

  private func present(_ source: WallpaperSource?, _ media: WallpaperMedia?) {
    lossDeadline = nil
    let wasAttached = view.superview != nil
    if let media, let host, let parent = host.superview {
      selected = source
      view.frame = host.frame
      view.show(media)
      if view.superview !== parent { parent.addSubview(view, positioned: .below, relativeTo: host) }
      applyPlayback()
    } else {
      selected = nil
      view.clear()
      view.removeFromSuperview()
    }
    let attached = view.superview != nil
    if wasAttached != attached { signal?(attached) }
  }

  private func applyPlayback() {
    guard case .video = selected, let window = host?.window else { return }
    let process = ProcessInfo.processInfo
    let hot = process.thermalState == .serious || process.thermalState == .critical
    let hidden = !window.isVisible || window.isMiniaturized || !window.occlusionState.contains(.visible)
    let stationary = reduceMotion || NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
    var battery = false
    if pauseOnBattery, let info = IOPSCopyPowerSourcesInfo()?.takeRetainedValue(),
       let source = IOPSGetProvidingPowerSourceType(info)?.takeUnretainedValue() {
      battery = source as String != kIOPMACPowerKey
    }
    view.setPlaying(!hidden && !stationary && !paused && !asleep && !inactive && !locked
                      && !hot && !battery && !process.isLowPowerModeEnabled, timeline: timeline)
  }

  /// Rust owns the signal context. No pending callback can use it after close.
  func close() {
    signal = nil
    applications?.invalidate()
    applications = nil
    pending?.cancel()
    pending = nil
    for token in registrations { notify_cancel(token) }
    registrations.removeAll()
    for (center, token) in observations { center.removeObserver(token) }
    observations.removeAll()
    present(nil, nil)
  }
}

public typealias WallpaperChanged = @convention(c) (UnsafeMutableRawPointer, Bool) -> Void

@MainActor @_cdecl("mc_wallpaper_create")
public func makeWindowWallpaper(_ raw: UnsafeMutableRawPointer, _ context: UnsafeMutableRawPointer,
                                _ changed: @escaping WallpaperChanged) -> UnsafeMutableRawPointer? {
  guard #available(macOS 14.0, *) else { return nil }
  let host = Unmanaged<NSView>.fromOpaque(raw).takeUnretainedValue()
  guard host.window != nil, host.superview != nil else { return nil }
  let controller = WindowWallpaper(host: host) { changed(context, $0) }
  return Unmanaged.passRetained(controller).toOpaque()
}

@MainActor @_cdecl("mc_wallpaper_update")
public func updateWindowWallpaper(_ raw: UnsafeMutableRawPointer, _ path: UnsafePointer<CChar>?, _ reduced: Bool) {
  guard #available(macOS 14.0, *) else { return }
  let controller = Unmanaged<WindowWallpaper>.fromOpaque(raw).takeUnretainedValue()
  controller.update(path: path.flatMap { String(validatingCString: $0) }, reduceMotion: reduced)
}

@MainActor @_cdecl("mc_wallpaper_close")
public func closeWindowWallpaper(_ raw: UnsafeMutableRawPointer) {
  guard #available(macOS 14.0, *) else { return }
  Unmanaged<WindowWallpaper>.fromOpaque(raw).takeRetainedValue().close()
}
