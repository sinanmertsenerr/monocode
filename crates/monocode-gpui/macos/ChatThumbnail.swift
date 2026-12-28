// The desktop renderer calls these functions on its background executor.
// Only a bounded raster or audio amplitudes cross back into the conversation.
import AVFoundation
import AppKit
import ImageIO
import QuickLookThumbnailing
import SceneKit

private final class ThumbnailResult: @unchecked Sendable {
  // The single completion writes before signalling. A timed-out caller never
  // touches the image again, including when Quick Look finishes late.
  let ready = DispatchSemaphore(value: 0)
  var image: CGImage?
}

private func systemThumbnail(_ url: URL) -> CGImage? {
  let request = QLThumbnailGenerator.Request(
    fileAt: url, size: CGSize(width: 1024, height: 1024), scale: 1,
    representationTypes: .thumbnail)
  let result = ThumbnailResult()
  let generator = QLThumbnailGenerator.shared
  generator.generateBestRepresentation(for: request) { response, _ in
    if response?.type == .thumbnail { result.image = response?.cgImage }
    result.ready.signal()
  }
  if result.ready.wait(timeout: .now() + 4) != .success {
    generator.cancel(request)
    return nil
  }
  return result.image
}

private func pdfThumbnail(_ url: URL, _ index: Int, _ count: inout Int32) -> CGImage? {
  guard let pdf = CGPDFDocument(url as CFURL), pdf.isUnlocked,
    pdf.numberOfPages > index, let page = pdf.page(at: index + 1)
  else { return nil }
  count = Int32(clamping: pdf.numberOfPages)
  let box = page.getBoxRect(.cropBox)
  let rotated = page.rotationAngle % 180 != 0
  let w = rotated ? box.height : box.width
  let h = rotated ? box.width : box.height
  guard w.isFinite, h.isFinite, w > 0, h > 0 else { return nil }
  let width = max(1, Int((w / max(w, h) * 1280).rounded()))
  let height = max(1, Int((h / max(w, h) * 1280).rounded()))
  guard
    let ctx = CGContext(
      data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: 0,
      space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
  else { return nil }
  let target = CGRect(x: 0, y: 0, width: width, height: height)
  ctx.setFillColor(gray: 1, alpha: 1)
  ctx.fill(target)
  ctx.concatenate(
    page.getDrawingTransform(.cropBox, rect: target, rotate: 0, preserveAspectRatio: true))
  ctx.drawPDFPage(page)
  return ctx.makeImage()
}

private func videoThumbnail(_ url: URL) -> CGImage? {
  let limits: AVAssetReferenceRestrictions = [
    .forbidLocalReferenceToRemote, .forbidLocalReferenceToLocal,
  ]
  let asset = AVURLAsset(url: url, options: [AVURLAssetReferenceRestrictionsKey: limits.rawValue])
  let generator = AVAssetImageGenerator(asset: asset)
  generator.appliesPreferredTrackTransform = true
  generator.maximumSize = CGSize(width: 1280, height: 1280)
  let result = ThumbnailResult()
  generator.generateCGImagesAsynchronously(forTimes: [NSValue(time: .zero)]) { _, image, _, _, _ in
    result.image = image
    result.ready.signal()
  }
  guard result.ready.wait(timeout: .now() + 5) == .success else {
    generator.cancelAllCGImageGeneration()
    return nil
  }
  return result.image
}

// The editor's GLB decoder rejects external URIs and unbounded buffer views.
// Use the saved scene, including node transforms and the actual materials.
private func modelThumbnail(_ url: URL) -> CGImage? {
  guard let bytes = try? localData(url), let (model, _) = try? StaticGLB(bytes).node()
  else { return nil }
  let (low, high) = model.boundingBox
  let span = max(high.x - low.x, high.y - low.y, high.z - low.z)
  guard span.isFinite, span > 0.000001, span < 10_000_000,
    [low.x, low.y, low.z, high.x, high.y, high.z].allSatisfy({ $0.isFinite && abs($0) < 1e8 })
  else { return nil }
  let scene = SCNScene()
  scene.background.contents = NSColor.clear
  let pivot = SCNNode()
  pivot.addChildNode(model)
  model.position = SCNVector3(-(low.x + high.x) / 2, -(low.y + high.y) / 2, -(low.z + high.z) / 2)
  pivot.scale = SCNVector3(1 / span, 1 / span, 1 / span)
  pivot.eulerAngles = SCNVector3(0.25, 0.46, 0)
  scene.rootNode.addChildNode(pivot)
  let camera = SCNNode()
  camera.camera = SCNCamera()
  camera.camera?.usesOrthographicProjection = true
  camera.camera?.orthographicScale = 1.65
  camera.position = SCNVector3(0, 0, 4)
  scene.rootNode.addChildNode(camera)
  let renderer = SCNRenderer(device: nil, options: nil)
  renderer.scene = scene
  renderer.autoenablesDefaultLighting = true
  renderer.pointOfView = camera
  let image = renderer.snapshot(
    atTime: 0, with: CGSize(width: 1024, height: 768), antialiasingMode: .multisampling2X)
  return image.cgImage(forProposedRect: nil, context: nil, hints: nil)
}

@_cdecl("mc_chat_thumbnail")
public func chatThumbnail(
  _ path: UnsafePointer<CChar>, _ index: Int32, _ pages: UnsafeMutablePointer<Int32>
) -> UnsafeMutableRawPointer? {
  autoreleasepool {
    guard !Thread.isMainThread, index >= 0 else { return nil }
    let url = URL(fileURLWithPath: String(cString: path))
    let image: CGImage?
    pages.pointee = 1
    switch url.pathExtension.lowercased() {
    case "pdf": image = pdfThumbnail(url, Int(index), &pages.pointee)
    case "glb": image = modelThumbnail(url)
    case "mov", "mp4", "m4v", "webm", "mkv", "avi", "mpeg", "mpg": image = videoThumbnail(url)
    default: image = systemThumbnail(url)
    }
    guard let image, image.width <= 2048, image.height <= 2048 else { return nil }
    let data = NSMutableData()
    guard let dest = CGImageDestinationCreateWithData(data, "public.png" as CFString, 1, nil)
    else { return nil }
    CGImageDestinationAddImage(dest, image, nil)
    guard CGImageDestinationFinalize(dest) else { return nil }
    return Unmanaged.passRetained(data as NSData).toOpaque()
  }
}

// Sample across the entire timeline in bounded slices, without starting a player.
@_cdecl("mc_chat_waveform")
public func chatWaveform(
  _ path: UnsafePointer<CChar>, _ output: UnsafeMutablePointer<Float>, _ count: Int32
) -> Double {
  autoreleasepool {
    let url = URL(fileURLWithPath: String(cString: path))
    guard count > 0, count <= 512, let audio = try? AVAudioFile(forReading: url),
      audio.length > 0, audio.processingFormat.channelCount <= 16,
      audio.processingFormat.sampleRate > 0,
      let buffer = AVAudioPCMBuffer(pcmFormat: audio.processingFormat, frameCapacity: 2048)
    else { return 0 }
    let duration = Double(audio.length) / audio.processingFormat.sampleRate
    guard duration.isFinite, duration <= 86400 else { return 0 }
    let step = Double(audio.length) / Double(count)
    var peak: Float = 0
    for i in 0..<Int(count) {
      let at = AVAudioFramePosition(step * Double(i))
      audio.framePosition = at
      let length = AVAudioFrameCount(max(1, min(2048, step)))
      do { try audio.read(into: buffer, frameCount: length) } catch { return 0 }
      guard let channels = buffer.floatChannelData else { return 0 }
      var value: Float = 0
      for channel in 0..<Int(audio.processingFormat.channelCount) {
        for j in 0..<Int(buffer.frameLength) {
          let sample = channels[channel][j]
          if sample.isFinite { value = max(value, abs(sample)) }
        }
      }
      output[i] = value
      peak = max(peak, value)
    }
    if peak > 0 {
      for i in 0..<Int(count) { output[i] /= peak }
    }
    return duration
  }
}
