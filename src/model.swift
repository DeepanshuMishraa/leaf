// SceneKit model viewer in the same Rex pane overlay as the simulator.
import AppKit
import ModelIO
import SceneKit
import SceneKit.ModelIO
import simd

struct ModelBounds {
    let center: SIMD3<Float>
    let radius: Float

    init?(scene: SCNScene) {
        var low = SIMD3<Float>(repeating: .infinity)
        var high = SIMD3<Float>(repeating: -.infinity)
        scene.rootNode.enumerateHierarchy { node, _ in
            guard let geometry = node.geometry, geometry.elementCount > 0 else { return }
            let (min, max) = geometry.boundingBox
            // Transform all eight corners. A rotated mesh's world extremes
            // can come from any of its corners.
            for x in [min.x, max.x] {
                for y in [min.y, max.y] {
                    for z in [min.z, max.z] {
                        let corner = node.simdConvertPosition(SIMD3(Float(x), Float(y), Float(z)), to: nil)
                        guard corner.x.isFinite, corner.y.isFinite, corner.z.isFinite else { continue }
                        low = simd_min(low, corner)
                        high = simd_max(high, corner)
                    }
                }
            }
        }
        center = low * 0.5 + high * 0.5
        let extent = simd_length(high * 0.5 - low * 0.5)
        guard extent.isFinite, center.x.isFinite, center.y.isFinite, center.z.isFinite else { return nil }
        radius = max(extent, 1e-8)
    }
}

enum ModelScene {
    static func read(_ url: URL, original: URL) -> (SCNScene, ModelBounds)? {
        let options: [SCNSceneSource.LoadingOption: Any] = [
            .assetDirectoryURLs: [url.deletingLastPathComponent(), original.deletingLastPathComponent()],
            .convertToYUp: true,
        ]
        let scene: SCNScene?
        if url.pathExtension.lowercased() == "dae" {
            // SceneKit's URL-based Collada loader uses an XPC service. The
            // data initializer also works for files in Rex and temp folders.
            let data = try? Data(contentsOf: url, options: .mappedIfSafe)
            scene = data.flatMap { SCNSceneSource(data: $0, options: options)?.scene(options: options) }
        } else {
            scene = try? SCNScene(url: url, options: options)
        }
        if let scene, let bounds = ModelBounds(scene: scene) {
            if url != original && ["gltf", "glb"].contains(original.pathExtension.lowercased()) {
                fixTextureURLs(in: scene)
            }
            return (scene, bounds)
        }
        guard MDLAsset.canImportFileExtension(url.pathExtension.lowercased()) else { return nil }
        let asset = MDLAsset(url: url)
        guard asset.count > 0 else { return nil }
        asset.loadTextures()
        let modelIOScene = SCNScene(mdlAsset: asset)
        return ModelBounds(scene: modelIOScene).map { (modelIOScene, $0) }
    }

    private static func fixTextureURLs(in scene: SCNScene) {
        // Assimp's Collada exporter escapes glTF's already-escaped URIs.
        // Only repair a missing file when the decoded path exists.
        let files = FileManager.default
        scene.rootNode.enumerateHierarchy { node, _ in
            for material in node.geometry?.materials ?? [] {
                for property in [material.diffuse, material.ambient, material.emission, material.specular,
                                 material.normal, material.transparent, material.reflective] {
                    guard let url = property.contents as? URL, url.isFileURL,
                          let decoded = url.path.removingPercentEncoding, decoded != url.path,
                          !files.fileExists(atPath: url.path), files.fileExists(atPath: decoded) else { continue }
                    property.contents = URL(fileURLWithPath: decoded)
                }
            }
        }
    }
}

final class ModelView: SCNView {
    weak var owner: ModelPane?

    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func mouseDown(with event: NSEvent) {
        owner?.lastInputAt = Date()
        window?.makeFirstResponder(self)
    }

    override func mouseDragged(with event: NSEvent) {
        if event.modifierFlags.contains(.shift) {
            owner?.pan(x: Float(event.deltaX), y: Float(event.deltaY))
        } else {
            owner?.orbit(x: -Float(event.deltaX) * 0.009, y: Float(event.deltaY) * 0.009)
        }
    }

    override func rightMouseDragged(with event: NSEvent) {
        owner?.pan(x: Float(event.deltaX), y: Float(event.deltaY))
    }

    override func scrollWheel(with event: NSEvent) {
        let sensitivity = event.hasPreciseScrollingDeltas ? 0.006 : 0.085
        owner?.zoom(by: exp(-Float(event.scrollingDeltaY) * Float(sensitivity)))
    }

    override func magnify(with event: NSEvent) {
        owner?.zoom(by: exp(-Float(event.magnification)))
    }
}

final class ModelPane: PaneController, NSApplicationDelegate, NSWindowDelegate {
    private let viewport = ModelView()
    private let bar = Bar()
    private let titleLabel = NSTextField(labelWithString: "")
    private let controls = NSTextField(labelWithString: "Drag to orbit   ·   Shift-drag to pan   ·   Scroll to zoom")
    private lazy var fitButton = ToolButton(symbol: "arrow.up.left.and.down.right.magnifyingglass",
                                          label: "Fit Model (0)", target: self, action: #selector(fit))
    private lazy var wireButton = ToolButton(symbol: "cube.transparent", label: "Show Wireframe (W)",
                                           target: self, action: #selector(toggleWireframe))
    private lazy var closeButton = ToolButton(symbol: "xmark", label: "Close Model (Esc)",
                                            target: self, action: #selector(closeModel))
    private let camera = SCNNode()
    private let modelBounds: ModelBounds
    private var yaw: Float = 0.45
    private var pitch: Float = 0.26
    private var scale: Float = 1
    private var target: SIMD3<Float>
    private var distance: Float = 1

    init(session: String, block: String, scene: SCNScene, bounds: ModelBounds, title: String) {
        modelBounds = bounds
        target = bounds.center
        super.init(session: session, block: block)
        window.level = .normal
        window.collectionBehavior = [.transient, .fullScreenAuxiliary, .ignoresCycle]
        window.title = title
        window.animationBehavior = .none
        window.contentView = root
        window.initialFirstResponder = viewport

        root.wantsLayer = true
        root.layer?.masksToBounds = true
        root.layer?.cornerCurve = .continuous
        viewport.owner = self
        viewport.scene = scene
        viewport.antialiasingMode = .multisampling4X
        camera.camera = SCNCamera()
        camera.camera?.fieldOfView = 38
        scene.rootNode.addChildNode(camera)
        viewport.pointOfView = camera
        addLighting(to: scene)

        titleLabel.stringValue = title
        titleLabel.toolTip = title
        titleLabel.font = .systemFont(ofSize: 12.5, weight: .medium)
        titleLabel.lineBreakMode = .byTruncatingMiddle
        controls.font = .systemFont(ofSize: 11)
        controls.textColor = .secondaryLabelColor
        controls.alignment = .center
        controls.lineBreakMode = .byTruncatingTail

        root.addSubview(viewport)
        root.addSubview(bar)
        root.addSubview(controls)
        for view in [titleLabel, fitButton, wireButton, closeButton] as [NSView] {
            bar.addSubview(view)
        }
        root.postsFrameChangedNotifications = true
        NotificationCenter.default.addObserver(forName: NSView.frameDidChangeNotification,
                                               object: root, queue: .main) { [weak self] _ in self?.layout() }
        applyAppearance()
        layout()
    }

    override var focusTarget: NSView? { viewport }

    override func applyAppearance() {
        root.effectiveAppearance.performAsCurrentDrawingAppearance {
            root.layer?.backgroundColor = NSColor.windowBackgroundColor.cgColor
            viewport.scene?.background.contents = NSColor.controlBackgroundColor
                .blended(withFraction: 0.16, of: .windowBackgroundColor)
        }
        bar.needsDisplay = true
    }

    private func layout() {
        let width = root.bounds.width, height = root.bounds.height
        let top = min(36, height)
        let bottom: CGFloat = height >= 132 ? 25 : 0
        viewport.frame = NSRect(x: 0, y: bottom, width: width, height: max(0, height - top - bottom))
        bar.frame = NSRect(x: 0, y: height - top, width: width, height: top)
        for (index, button) in [closeButton, wireButton, fitButton].enumerated() {
            let x = width - 32 - CGFloat(index) * 29
            button.isHidden = x < 0
            button.frame = NSRect(x: x, y: (top - 26) / 2, width: 26, height: 26)
        }
        titleLabel.frame = NSRect(x: 12, y: (top - 17) / 2, width: max(0, width - 108), height: 17)
        controls.isHidden = bottom == 0
        controls.frame = NSRect(x: 8, y: 5, width: max(0, width - 16), height: 15)
        updateCamera()
    }

    private func addLighting(to scene: SCNScene) {
        var hasLights = false
        scene.rootNode.enumerateHierarchy { node, stop in
            if node.light != nil {
                hasLights = true
                stop.pointee = true
            }
        }
        guard !hasLights else { return }

        func light(_ type: SCNLight.LightType, intensity: CGFloat, angles: SIMD3<Float>) {
            let node = SCNNode()
            node.light = SCNLight()
            node.light?.type = type
            node.light?.intensity = intensity
            node.simdEulerAngles = angles
            camera.addChildNode(node)
        }
        light(.ambient, intensity: 350, angles: .zero)
        light(.directional, intensity: 1050, angles: SIMD3(-0.55, 0.45, 0))
        light(.directional, intensity: 350, angles: SIMD3(0.55, -0.9, 0))
    }

    private func updateCamera() {
        guard let optics = camera.camera, viewport.bounds.height > 0, viewport.bounds.width > 0 else { return }
        let aspect = Float(viewport.bounds.width / viewport.bounds.height)
        let verticalHalfAngle = Float(optics.fieldOfView) * .pi / 360
        let fittedAngle = min(verticalHalfAngle, atan(tan(verticalHalfAngle) * aspect))
        distance = modelBounds.radius * 1.12 / sin(fittedAngle) * scale
        let direction = SIMD3(sin(yaw) * cos(pitch), sin(pitch), cos(yaw) * cos(pitch))
        camera.simdPosition = target + direction * distance
        camera.simdLook(at: target)
        optics.zNear = Double(max(modelBounds.radius * 0.001, distance - modelBounds.radius * 1.5))
        optics.zFar = Double(distance + modelBounds.radius * 4 + simd_distance(target, modelBounds.center))
    }

    func orbit(x: Float, y: Float) {
        yaw = (yaw + x).truncatingRemainder(dividingBy: 2 * .pi)
        pitch = min(1.55, max(-1.55, pitch + y))
        updateCamera()
    }

    func zoom(by factor: Float) {
        scale = min(25, max(0.18, scale * factor))
        updateCamera()
    }

    func pan(x: Float, y: Float) {
        guard let optics = camera.camera, viewport.bounds.height > 0 else { return }
        let rotation = camera.simdOrientation
        let halfAngle = Float(optics.fieldOfView) * .pi / 360
        let points = 2 * tan(halfAngle) * distance / Float(viewport.bounds.height)
        target += rotation.act(SIMD3(-x, y, 0)) * points
        updateCamera()
    }

    @objc private func fit() {
        target = modelBounds.center
        yaw = 0.45
        pitch = 0.26
        scale = 1
        updateCamera()
    }

    @objc private func toggleWireframe() {
        viewport.debugOptions.formSymmetricDifference(.showWireframe)
        let on = viewport.debugOptions.contains(.showWireframe)
        wireButton.setSymbol(on ? "cube.fill" : "cube.transparent",
                             label: on ? "Hide Wireframe (W)" : "Show Wireframe (W)")
    }

    @objc private func closeModel() {
        activateRex()
        shutDown()
    }

    private func modelKey(_ event: NSEvent) -> Bool {
        let flags = event.modifierFlags.intersection(Chord.relevant)
        if flags == .command && event.charactersIgnoringModifiers == "w" {
            closePane()
            return true
        }
        guard flags.isDisjoint(with: [.command, .control, .option]) else { return false }
        switch event.keyCode {
        case 53: closeModel()
        case 123, 124, 125, 126:
            let x: Float = event.keyCode == 123 ? -1 : (event.keyCode == 124 ? 1 : 0)
            let y: Float = event.keyCode == 125 ? -1 : (event.keyCode == 126 ? 1 : 0)
            if flags.contains(.shift) {
                pan(x: x * 24, y: -y * 24)
            } else {
                orbit(x: x * 0.09, y: y * 0.09)
            }
        default:
            switch event.characters?.lowercased() {
            case "0": fit()
            case "w": toggleWireframe()
            case "q": closeModel()
            case "=", "+": zoom(by: 0.85)
            case "-": zoom(by: 1.18)
            default: return false
            }
        }
        return true
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        window.delegate = self
        NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard let self, event.window === self.window else { return event }
            self.lastInputAt = Date()
            return self.modelKey(event) || self.handleRexKey(event) ? nil : event
        }
        start()
    }

    func windowDidBecomeKey(_ notification: Notification) { windowBecameKey() }
}

@main
enum ModelMain {
    static func main() {
        let arguments = CommandLine.arguments
        let checking = arguments.count == 4 && arguments[3] == "--check"
        guard arguments.count == 3 || checking else { exit(64) }
        let input = URL(fileURLWithPath: arguments[1])
        let original = URL(fileURLWithPath: arguments[2])
        guard let (scene, bounds) = ModelScene.read(input, original: original) else { exit(65) }
        if checking { return }
        let (session, block) = PaneApp.rexBlock(for: "the 3D model viewer")
        PaneApp.run(ModelPane(session: session, block: block, scene: scene, bounds: bounds,
                             title: original.lastPathComponent))
    }
}
