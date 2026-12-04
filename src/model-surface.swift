// Offscreen SceneKit frames for Kitty graphics terminals.
import AppKit
import Metal
import SceneKit

enum ModelSurface {
    private struct Request: Decodable {
        let width: Int
        let height: Int
        let orbit: [Float]
        let pan: [Float]
        let zoom: Float
        let fit: Bool
        let wireframe: Bool
    }

    static func run(scene: SCNScene, bounds: ModelBounds) {
        guard let device = MTLCreateSystemDefaultDevice() else { exit(69) }
        let camera = ModelCamera(scene: scene, bounds: bounds)
        let renderer = SCNRenderer(device: device, options: nil)
        renderer.scene = scene
        renderer.pointOfView = camera.node
        let materials = materials(in: scene)
        var wireframe = false
        let light = ProcessInfo.processInfo.environment["LEAF_MODEL_LIGHT"] == "1"
        scene.background.contents = NSColor(white: light ? 0.95 : 0.11, alpha: 1)

        do {
            let output = FileHandle.standardOutput
            try output.write(contentsOf: Data([1]))
            let decoder = JSONDecoder()
            while let line = readLine() {
                guard let request = try? decoder.decode(Request.self, from: Data(line.utf8)),
                      (1...1280).contains(request.width), (1...1280).contains(request.height),
                      request.orbit.count == 2, request.pan.count == 2 else { exit(64) }
                try autoreleasepool {
                    let size = CGSize(width: request.width, height: request.height)
                    camera.resize(size)
                    if request.fit { camera.fit() }
                    camera.orbit(x: request.orbit[0], y: request.orbit[1])
                    camera.pan(x: request.pan[0], y: request.pan[1])
                    camera.zoom(by: request.zoom)
                    if request.wireframe != wireframe {
                        wireframe = request.wireframe
                        for (material, mode) in materials {
                            material.fillMode = wireframe ? .lines : mode
                        }
                    }
                    let frame = renderer.snapshot(atTime: 0, with: size, antialiasingMode: .multisampling2X)
                    guard let image = frame.cgImage(forProposedRect: nil, context: nil, hints: nil),
                          let context = CGContext(data: nil, width: request.width, height: request.height,
                                                  bitsPerComponent: 8, bytesPerRow: request.width * 4,
                                                  space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                                  bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue),
                          let pixels = context.data else { exit(69) }
                    context.draw(image, in: CGRect(origin: .zero, size: size))
                    try output.write(contentsOf: Data(bytes: pixels, count: request.width * request.height * 4))
                }
            }
        } catch {
            exit(74)
        }
    }

    private static func materials(in scene: SCNScene) -> [(SCNMaterial, SCNFillMode)] {
        var seen = Set<ObjectIdentifier>()
        var materials: [(SCNMaterial, SCNFillMode)] = []
        scene.rootNode.enumerateHierarchy { node, _ in
            for material in node.geometry?.materials ?? [] where seen.insert(ObjectIdentifier(material)).inserted {
                materials.append((material, material.fillMode))
            }
        }
        return materials
    }

}
