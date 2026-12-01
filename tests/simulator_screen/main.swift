// From the repository root on a Mac with the Leaf simulator models installed:
//   build=$(mktemp -d)
//   xcrun swiftc -parse-as-library -emit-library -emit-module -enable-testing -module-name LeafSim \
//     src/{pane,simulator,simagent}.swift -o "$build/libLeafSim.dylib" -emit-module-path "$build/LeafSim.swiftmodule"
//   xcrun swiftc -I "$build" -L "$build" -lLeafSim -Xlinker -rpath -Xlinker "$build" \
//     tests/simulator_screen/main.swift -o "$build/test" && "$build/test"
import AppKit
import CoreVideo
import IOSurface
import Metal
import SceneKit
@testable import LeafSim

let models = FileManager.default.homeDirectoryForCurrentUser
    .appendingPathComponent("Library/Application Support/leaf/simulator")
let phone = try Phone.load(models.appendingPathComponent("iphone-17-pro-max.usdz"), foldable: false).get()
guard let device = MTLCreateSystemDefaultDevice() else { fatalError("This test needs Metal.") }
let renderer = SCNRenderer(device: device, options: nil)
renderer.scene = phone.scene
renderer.autoenablesDefaultLighting = true
let camera = SCNNode()
camera.camera = SCNCamera()
camera.camera?.fieldOfView = 26
camera.camera?.zNear = 0.01
camera.simdPosition.z = 2.6
phone.scene.rootNode.addChildNode(camera)
renderer.pointOfView = camera

// Repaint the same BGRA surface, as a running simulator does.
let side = 64
let properties: [IOSurfacePropertyKey: Any] = [
    .width: side, .height: side, .bytesPerElement: 4, .pixelFormat: kCVPixelFormatType_32BGRA
]
guard let surface = IOSurface(properties: properties) else { fatalError("Could not create the framebuffer.") }
let descriptor = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .bgra8Unorm_srgb,
                                                          width: side, height: side, mipmapped: false)
descriptor.usage = .shaderRead
descriptor.storageMode = device.hasUnifiedMemory ? .shared : .managed
guard let texture = device.makeTexture(descriptor: descriptor, iosurface: surface, plane: 0) else {
    fatalError("Could not bind the framebuffer to Metal.")
}
phone.material.diffuse.contents = texture

func centerColor(pixel: UInt32, yaw: Float) -> NSColor {
    IOSurfaceLock(surface, [], nil)
    for row in 0..<side {
        let address = IOSurfaceGetBaseAddress(surface).advanced(by: row * IOSurfaceGetBytesPerRow(surface))
        address.assumingMemoryBound(to: UInt32.self).update(repeating: pixel, count: side)
    }
    IOSurfaceUnlock(surface, [], nil)
    phone.pivot.simdEulerAngles.y = yaw
    SCNTransaction.flush()
    let image = renderer.snapshot(atTime: 0, with: CGSize(width: 120, height: 200), antialiasingMode: .none)
    let bitmap = NSBitmapImageRep(data: image.tiffRepresentation!)!
    return bitmap.colorAt(x: bitmap.pixelsWide / 2, y: bitmap.pixelsHigh / 2)!.usingColorSpace(.sRGB)!
}

for yaw: Float in [0, -0.7, 1.1, .pi] {
    let red = centerColor(pixel: 0xffff0000, yaw: yaw)
    let blue = centerColor(pixel: 0xff0000ff, yaw: yaw)
    let redChange = red.redComponent - blue.redComponent
    let blueChange = blue.blueComponent - red.blueComponent
    if yaw == .pi {
        precondition(abs(redChange) < 0.1 && abs(blueChange) < 0.1, "Screen visible through the back")
    } else {
        precondition(redChange > 0.5 && blueChange > 0.5, "Framebuffer changes hidden at yaw \(yaw)")
    }
}
print("Live screen visible from the front and both sides, hidden from the back.")
