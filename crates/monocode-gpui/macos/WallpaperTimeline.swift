import AVFoundation
import Darwin

/// One immutable anchor per desktop selection. The app is the only writer.
/// All players derive the current item time from the same Mac host clock.
/// Keep the wire format and playback code in sync with MonoCode's WallpaperTimeline.swift.
@available(macOS 14.0, *)
struct PlaybackTimeline: Codable, Equatable, Sendable {
    enum State: String, Codable, Sendable { case playing, paused, closed }

    let version: Int
    let offset: Double
    let uptime: Double
    let state: State
    let boot: String?

    static var now: Double { CMClockGetTime(CMClockGetHostTimeClock()).seconds }

    // The host clock resets at boot. Sandboxed clients may not get a boot ID.
    private static let session: String? = {
        var buffer = [CChar](repeating: 0, count: 64)
        var length = buffer.count
        guard sysctlbyname("kern.bootsessionuuid", &buffer, &length, nil, 0) == 0 else { return nil }
        return buffer.withUnsafeBufferPointer { $0.baseAddress.flatMap { String(validatingCString: $0) } }
    }()

    init(offset: Double = 0, at time: Double = Self.now, state: State = .playing) {
        version = 1
        self.offset = offset
        uptime = time
        self.state = state
        boot = Self.session
    }

    var isValid: Bool {
        version == 1 && (0...1e12).contains(offset) && (0...1e12).contains(uptime)
    }

    private func sameBoot(at time: Double) -> Bool {
        time >= uptime && (boot == nil || Self.session == nil || boot == Self.session)
    }

    func elapsed(at time: Double = Self.now) -> Double {
        guard state == .playing, sameBoot(at: time) else { return offset }
        return offset + (time - uptime)
    }

    func changing(to next: State, at time: Double = Self.now) -> Self {
        if state == next && sameBoot(at: time) { return self }
        return Self(offset: elapsed(at: time), at: time, state: next)
    }

    func target(in range: CMTimeRange, at time: Double = Self.now) -> CMTime {
        let phase = elapsed(at: time).truncatingRemainder(dividingBy: range.duration.seconds)
        return range.start + CMTime(seconds: phase, preferredTimescale: 1_000_000_000)
    }

    func distance(from position: Double, in range: CMTimeRange, at time: Double = Self.now) -> Double {
        let span = range.duration.seconds
        let delta = abs(position - target(in: range, at: time).seconds).truncatingRemainder(dividingBy: span)
        return min(delta, span - delta)
    }
}

/// Synchronize on entry, resume, or a new anchor. AVPlayerLooper owns every
/// normal wrap. There is no frame timer or periodic seek during healthy playback.
@available(macOS 14.0, *)
@MainActor
final class PlaybackSync {
    private let player: AVQueuePlayer
    private let range: CMTimeRange
    private var clock: PlaybackTimeline?
    private var moving = false
    private var readiness: NSKeyValueObservation?
    private var positioning: Task<Void, Never>?
    private var monitor: Task<Void, Never>?
    private(set) var aligned = false
    var onAligned: (() -> Void)?

    init(_ player: AVQueuePlayer, range: CMTimeRange) {
        self.player = player
        self.range = range
    }

    func apply(_ clock: PlaybackTimeline?, playing requested: Bool) {
        let play = requested && clock?.state != .paused
        let changed = self.clock != clock || moving != play
        let idle = readiness == nil && positioning == nil && (aligned || monitor == nil)
        guard changed || (idle && (!aligned || (play && player.rate == 0))) else { return }
        cancel()
        self.clock = clock
        moving = play
        if !play { player.pause() }
        guard let clock, clock.isValid, range.isValid, range.duration.isNumeric, range.duration > .zero else {
            if play { player.play() }
            reveal()
            return
        }
        guard play || clock.state == .paused else { return }
        alignWhenReady()
    }

    private func alignWhenReady() {
        guard let clock, player.status != .failed else { return }
        // An early seek can finish before AVPlayer is ready, especially on
        // long AV1 files. Calling setRate in that state raises an exception.
        let check: @Sendable () -> Void = { [weak self] in
            Task { @MainActor [weak self] in
                guard let self, readiness != nil else { return }
                readiness = nil
                alignWhenReady()
            }
        }
        if player.status != .readyToPlay {
            readiness = player.observe(\.status, options: [.initial, .new]) { @Sendable player, _ in
                if player.status != .unknown { check() }
            }
            return
        }
        guard let item = player.currentItem else {
            readiness = player.observe(\.currentItem, options: [.initial, .new]) { @Sendable player, _ in
                if player.currentItem != nil { check() }
            }
            return
        }
        guard item.status != .failed else { return }
        if item.status != .readyToPlay {
            readiness = item.observe(\.status, options: [.initial, .new]) { @Sendable item, _ in
                if item.status != .unknown { check() }
            }
            return
        }
        let play = moving
        let now = PlaybackTimeline.now
        let position = player.currentTime().seconds
        if position.isFinite,
           clock.distance(from: position, in: range, at: now) < (play ? 0.025 : 0.001) {
            if play { start(clock, at: now) } else { reveal() }
            return
        }

        // Seek before revealing a newly created layer. The short lead lets a
        // cold decoder obtain a frame even in the middle of a long GOP.
        positioning = Task { [weak self, player, range] in
            guard !Task.isCancelled else { return }
            let begin = PlaybackTimeline.now
            var deadline = begin + (play ? min(0.12, range.duration.seconds / 4) : 0)
            var arrived = await player.seek(to: clock.target(in: range, at: deadline),
                                            toleranceBefore: .zero, toleranceAfter: .zero)
            guard !Task.isCancelled else { return }
            let loaded = PlaybackTimeline.now
            // Give a cold decoder one more chance to preroll at the right phase.
            // Limit this to one retry so slow storage cannot start a seek loop.
            if play && (!arrived || loaded > deadline + 0.035) {
                let lead = min(0.4, range.duration.seconds / 4, max(0.1, loaded - begin))
                deadline = loaded + lead
                arrived = await player.seek(to: clock.target(in: range, at: deadline),
                                            toleranceBefore: .zero, toleranceAfter: .zero)
            }
            guard !Task.isCancelled, let self else { return }
            positioning = nil
            if play {
                let current = PlaybackTimeline.now
                start(clock, at: arrived && current - deadline < 0.035 ? deadline : current)
            } else if arrived { reveal() }
        }
    }

    private func start(_ clock: PlaybackTimeline, at time: Double) {
        guard player.status == .readyToPlay, player.currentItem?.status == .readyToPlay else {
            alignWhenReady()
            return
        }
        player.automaticallyWaitsToMinimizeStalling = false
        player.setRate(1, time: clock.target(in: range, at: time),
                       atHostTime: CMTime(seconds: time, preferredTimescale: 1_000_000_000))
        // A seek can already have prepared a frame scheduled in the future.
        // Keep the poster until that frame belongs on screen.
        let delay = time - PlaybackTimeline.now
        if delay <= 0 { reveal() }
        monitor = Task { [weak self] in
            if delay > 0 {
                do { try await Task.sleep(for: .seconds(delay)) } catch { return }
                guard !Task.isCancelled else { return }
                self?.reveal()
            }
            while !Task.isCancelled {
                do { try await Task.sleep(for: .seconds(10), tolerance: .seconds(1)) } catch { return }
                guard let self, moving, player.status != .failed else { return }
                let time = player.currentTime().seconds
                if time.isFinite, clock.distance(from: time, in: range) > 0.065 {
                    moving = false
                    apply(clock, playing: true)
                    return
                }
            }
        }
    }

    private func reveal() {
        guard !aligned else { return }
        aligned = true
        onAligned?()
        onAligned = nil
    }

    private func cancel() {
        readiness = nil
        monitor?.cancel()
        monitor = nil
        if let positioning {
            positioning.cancel()
            self.positioning = nil
            player.currentItem?.cancelPendingSeeks()
        }
    }

    func stop() {
        cancel()
        onAligned = nil
        player.pause()
    }

    isolated deinit { cancel() }
}

/// A muted player can still adopt its audio output's timebase at a queue
/// boundary. For movies with sound, reference just the original video samples
/// in memory. No file rewrite, transcoding or change to the user's source.
/// AVComposition is not annotated Sendable. Mutable tracks stay in the
/// loader. Only a verified immutable snapshot crosses to the playback actor.
@available(macOS 14.0, *)
struct SilentVideo: @unchecked Sendable {
    private let source: AVAsset
    @MainActor var asset: AVAsset { source }

    private init(_ value: AVAsset) { source = value }

    static func prepare(asset: AVURLAsset, video: AVAssetTrack, tracks: [AVAssetTrack],
                        range: CMTimeRange) async throws -> (SilentVideo, CMTimeRange) {
        guard tracks.contains(where: { $0.mediaType == .audio }) else { return (SilentVideo(asset), range) }
        do {
            return try await videoOnly(track: video, range: range)
        } catch {
            // Some legacy containers play but cannot be composed. Preserve
            // local muted playback and the original edit range for those.
            try Task.checkCancellation()
            return (SilentVideo(asset), range)
        }
    }

    private static func videoOnly(track video: AVAssetTrack, range: CMTimeRange) async throws
        -> (SilentVideo, CMTimeRange) {
        let transform = try await video.load(.preferredTransform)
        try Task.checkCancellation()
        let composition = AVMutableComposition()
        guard let clip = composition.addMutableTrack(withMediaType: .video,
            preferredTrackID: kCMPersistentTrackID_Invalid) else { throw CocoaError(.fileReadCorruptFile) }
        try clip.insertTimeRange(range, of: video, at: range.start)
        clip.preferredTransform = transform
        guard let immutable = composition.copy() as? AVComposition,
              !(immutable is AVMutableComposition) else { throw CocoaError(.fileReadCorruptFile) }
        let duration = try await immutable.load(.duration)
        let end = min(range.end, duration)
        guard duration.isNumeric, end > range.start else { throw CocoaError(.fileReadCorruptFile) }
        return (SilentVideo(immutable), CMTimeRange(start: range.start, end: end))
    }
}
