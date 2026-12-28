import AppKit
import SceneKit

enum PreviewProblem: LocalizedError {
  case invalid, limit, unsupported
  var errorDescription: String? {
    switch self {
    case .invalid: return "Önizleme verisi eksik veya bozuk."
    case .limit: return "Dosya, önizleme sınırını aşıyor."
    case .unsupported: return "Bu modelde desteklenmeyen sıkıştırma veya dış kaynak var."
    }
  }
}

func localData(_ url: URL, limit: Int = 32 * 1024 * 1024) throws -> Data {
  let info = try url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
  guard info.isRegularFile == true, let count = info.fileSize, count <= limit else {
    throw PreviewProblem.limit
  }
  let file = try FileHandle(forReadingFrom: url)
  defer { try? file.close() }
  let data = try file.read(upToCount: limit + 1) ?? Data()
  guard data.count == count else { throw PreviewProblem.invalid }
  return data
}

// The glTF reader is deliberately static. It never resolves URIs, executes scripts,
// loads extensions or follows file references. Values are bounded before conversion.
struct StaticGLB {
  struct File: Decodable {
    struct Buffer: Decodable {
      let byteLength: Int
      let uri: String?
    }
    struct View: Decodable {
      let buffer, byteLength: Int
      let byteOffset, byteStride: Int?
    }
    struct Accessor: Decodable {
      let bufferView: Int?, byteOffset: Int?, count, componentType: Int
      let type: String
    }
    struct PBR: Decodable {
      let baseColorFactor: [Float]?
      let metallicFactor, roughnessFactor: Float?
    }
    struct Paint: Decodable {
      let pbrMetallicRoughness: PBR?
      let name: String?
      let emissiveFactor: [Float]?
    }
    struct Part: Decodable {
      let attributes: [String: Int]
      let material, indices, mode: Int?
    }
    struct Mesh: Decodable {
      let name: String?
      let primitives: [Part]
    }
    struct Node: Decodable {
      let name: String?
      let mesh: Int?
      let children: [Int]?
      let matrix, translation, rotation, scale: [Float]?
    }
    struct Scene: Decodable { let nodes: [Int]? }
    let buffers: [Buffer], bufferViews: [View], accessors: [Accessor], meshes: [Mesh]
    let nodes: [Node], scenes: [Scene]?, scene: Int?, materials: [Paint]?
    let extensionsRequired: [String]?
  }
  let doc: File
  let data: Data
  let start: Int
  let end: Int
  init(_ bytes: Data) throws {
    func u32(_ i: Int) -> Int {
      Int(bytes[i]) | Int(bytes[i + 1]) << 8 | Int(bytes[i + 2]) << 16 | Int(bytes[i + 3]) << 24
    }
    guard bytes.count >= 28, u32(0) == 0x4654_6c67, u32(4) == 2, u32(8) == bytes.count,
      u32(12) <= min(bytes.count - 28, 4 * 1024 * 1024), u32(16) == 0x4e4f_534a
    else { throw PreviewProblem.invalid }
    let header = 20 + u32(12)
    let count = u32(header)
    guard u32(header + 4) == 0x004e_4942, header + 8 + count <= bytes.count else {
      throw PreviewProblem.invalid
    }
    let json = try JSONDecoder().decode(File.self, from: bytes.subdata(in: 20..<header))
    guard json.buffers.count == 1, json.buffers[0].uri == nil,
      (0...count).contains(json.buffers[0].byteLength),
      json.nodes.count <= 2048, json.meshes.count <= 2048, json.extensionsRequired?.isEmpty != false
    else { throw PreviewProblem.unsupported }
    doc = json
    data = bytes
    start = header + 8
    end = start + json.buffers[0].byteLength
  }

  private func slice(_ id: Int, vector: Bool) throws -> (Data, Int, Int, Int) {
    guard doc.accessors.indices.contains(id) else { throw PreviewProblem.invalid }
    let a = doc.accessors[id]
    guard let i = a.bufferView, doc.bufferViews.indices.contains(i), a.count > 0,
      a.count <= 900_000,
      vector
        ? (a.type == "VEC3" && a.componentType == 5126)
        : (a.type == "SCALAR" && [5121, 5123, 5125].contains(a.componentType))
    else { throw PreviewProblem.unsupported }
    let v = doc.bufferViews[i]
    let width = vector ? 12 : (a.componentType == 5121 ? 1 : a.componentType == 5123 ? 2 : 4)
    let stride = v.byteStride ?? width
    let base = v.byteOffset ?? 0
    let offset = a.byteOffset ?? 0
    guard v.buffer == 0, (width...252).contains(stride),
      (0...(end - start)).contains(base), (0...(end - start - base)).contains(v.byteLength),
      (0...v.byteLength).contains(offset), (a.count - 1) * stride + width <= v.byteLength - offset
    else { throw PreviewProblem.invalid }
    let p = start + base + offset
    let region = data.subdata(in: p..<(p + (a.count - 1) * stride + width))
    return (region, a.count, stride, width)
  }

  private func source(_ id: Int, _ semantic: SCNGeometrySource.Semantic) throws -> SCNGeometrySource
  {
    let (bytes, count, stride, _) = try slice(id, vector: true)
    try bytes.withUnsafeBytes { (ptr: UnsafeRawBufferPointer) in
      for j in 0..<count {
        for k in 0...2 {
          let v = Float(
            bitPattern: ptr.loadUnaligned(fromByteOffset: j * stride + k * 4, as: UInt32.self))
          guard v.isFinite && abs(v) < 1_000_000 else { throw PreviewProblem.invalid }
        }
      }
    }
    return SCNGeometrySource(
      data: bytes, semantic: semantic, vectorCount: count, usesFloatComponents: true,
      componentsPerVector: 3, bytesPerComponent: 4, dataOffset: 0, dataStride: stride)
  }

  private func paintColor(_ c: [Float]) -> NSColor {
    func srgb(_ v: Float) -> CGFloat {
      let x = min(max(v, 0), 1)
      return CGFloat(x < 0.0031308 ? 12.92 * x : 1.055 * pow(x, 1 / 2.4) - 0.055)
    }
    return NSColor(srgbRed: srgb(c[0]), green: srgb(c[1]), blue: srgb(c[2]), alpha: 1)
  }

  func node() throws -> (SCNNode, Int) {
    var triangles = 0
    var points = 0
    var parts = 0
    let root = SCNNode()
    var visited = Set<Int>()
    func make(_ index: Int, _ depth: Int) throws -> SCNNode {
      guard doc.nodes.indices.contains(index), visited.insert(index).inserted, depth <= 60 else {
        throw PreviewProblem.invalid
      }
      let item = doc.nodes[index]
      let parent = SCNNode()
      parent.name = item.name
      if let m = item.matrix, m.count == 16 {
        func col(_ i: Int) -> SIMD4<Float> { SIMD4(m[i], m[i + 1], m[i + 2], m[i + 3]) }
        parent.simdTransform = simd_float4x4(columns: (col(0), col(4), col(8), col(12)))
      } else {
        if let p = item.translation, p.count == 3 { parent.simdPosition = SIMD3(p[0], p[1], p[2]) }
        if let r = item.rotation, r.count == 4 {
          parent.simdOrientation = simd_quatf(ix: r[0], iy: r[1], iz: r[2], r: r[3])
        }
        if let s = item.scale, s.count == 3 { parent.simdScale = SIMD3(s[0], s[1], s[2]) }
      }
      if let mi = item.mesh {
        guard doc.meshes.indices.contains(mi) else { throw PreviewProblem.invalid }
        for p in doc.meshes[mi].primitives {
          guard let pos = p.attributes["POSITION"], (p.mode ?? 4) == 4 else {
            throw PreviewProblem.unsupported
          }
          parts += 1
          guard parts <= 4096 else { throw PreviewProblem.limit }
          var sources = [try source(pos, .vertex)]
          let count = sources[0].vectorCount
          points += count
          guard points <= 600_000 else { throw PreviewProblem.limit }
          if let normal = p.attributes["NORMAL"] {
            let normals = try source(normal, .normal)
            guard normals.vectorCount == count else { throw PreviewProblem.invalid }
            sources.append(normals)
          }
          let indices: [UInt32]
          if let idx = p.indices {
            let (bytes, n, stride, w) = try slice(idx, vector: false)
            guard n % 3 == 0, triangles + n / 3 <= 300_000 else { throw PreviewProblem.limit }
            indices = try bytes.withUnsafeBytes { (ptr: UnsafeRawBufferPointer) -> [UInt32] in
              try (0..<n).map { j in
                var a: UInt32 = 0
                for k in 0..<w { a |= UInt32(ptr[j * stride + k]) << (8 * k) }
                guard a < count else { throw PreviewProblem.invalid }
                return a
              }
            }
          } else {
            guard count % 3 == 0 && triangles + count / 3 <= 300_000 else {
              throw PreviewProblem.limit
            }
            indices = (0..<count).map(UInt32.init)
          }
          triangles += indices.count / 3
          let geometry = SCNGeometry(
            sources: sources,
            elements: [SCNGeometryElement(indices: indices, primitiveType: .triangles)])
          let mat = SCNMaterial()
          mat.lightingModel = .blinn
          mat.isDoubleSided = true
          mat.diffuse.contents = NSColor(white: 0.79, alpha: 1)
          if let id = p.material, let paints = doc.materials, paints.indices.contains(id) {
            let paint = paints[id]
            let surface = paint.pbrMetallicRoughness
            mat.name = paint.name
            if let c = surface?.baseColorFactor, c.count >= 3 {
              mat.diffuse.contents = paintColor(c)
              if c.count == 4, c[3] < 1 {
                mat.transparency = CGFloat(min(1, max(0, c[3])))
                mat.writesToDepthBuffer = false
                mat.transparencyMode = .aOne
              }
            }
            let shine = Double(1 - min(1, max(0, surface?.roughnessFactor ?? 0.6)))
            mat.specular.contents = NSColor(white: CGFloat(shine * 0.31), alpha: 1)
            mat.shininess = 0.30
            if let c = paint.emissiveFactor, c.count == 3 {
              mat.emission.contents = paintColor(c)
            }
          }
          geometry.materials = [mat]
          parent.addChildNode(SCNNode(geometry: geometry))
        }
      }
      for child in item.children ?? [] { parent.addChildNode(try make(child, depth + 1)) }
      return parent
    }
    let scene = doc.scene ?? 0
    let roots: [Int]
    if let scenes = doc.scenes, scenes.indices.contains(scene), let ids = scenes[scene].nodes {
      roots = ids
    } else {
      let children = Set(doc.nodes.flatMap { $0.children ?? [] })
      roots = doc.nodes.indices.filter { !children.contains($0) }
    }
    for index in roots { root.addChildNode(try make(index, 0)) }
    guard triangles > 0 else { throw PreviewProblem.invalid }
    return (root, triangles)
  }
}
