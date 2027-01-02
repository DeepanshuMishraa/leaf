// SceneKit renders the phone straight into a Metal render target. The terminal
// owns focus and placement, and the simulator window is never ordered onscreen.
import AppKit
import Metal
import SceneKit

final class SimSurface {
    let output = LeafOutput()
    unowned let simulator: Simulator
    let renderer: SCNRenderer
    private let device: MTLDevice
    private let queue: MTLCommandQueue
    private let packing = DispatchQueue(label: "leaf.sim.packing", qos: .userInteractive)
    private let space = CGColorSpace(name: CGColorSpace.sRGB)!
    private var timer: Timer?
    private var closing = false
    private var nextCapture: TimeInterval = 0
    private var lastChange: TimeInterval = 0
    private var target: Target?
    private var chrome: [(CGImage, CGRect)] = []
    private var chromeDirty = true
    private var width = 0
    private var height = 0
    private var scale: CGFloat = 1
    private var rendering = false
    private var sending = 0
    private var resizeGeneration: UInt64 = 0
    private var lastFrame: (generation: UInt64, bytes: Data)?  // Only on packing.
    private var pressed: ToolButton?
    private weak var hovered: ToolButton?
    private var lastClick: (CGPoint, TimeInterval)?
    private var clickCount = 1

    init?(simulator: Simulator) {
        guard let device = simulator.phoneView.device ?? MTLCreateSystemDefaultDevice(),
              let queue = device.makeCommandQueue() else { return nil }
        self.simulator = simulator
        self.device = device
        self.queue = queue
        renderer = SCNRenderer(device: device, options: nil)
        renderer.autoenablesDefaultLighting = true
    }

    func start() {
        let timer = Timer(timeInterval: 1.0 / 120.0, repeats: true) { [weak self] _ in
            self?.capture()
        }
        RunLoop.main.add(timer, forMode: .common)
        self.timer = timer
    }

    func chromeChanged() {
        chromeDirty = true
        nextCapture = 0
    }

    private final class Target {
        let width: Int
        let height: Int
        let stride: Int
        let buffer: MTLBuffer
        let color: MTLTexture
        let pass = MTLRenderPassDescriptor()

        init?(device: MTLDevice, renderer: SCNRenderer, width: Int, height: Int) {
            self.width = width
            self.height = height
            stride = (width * 4 + 255) & ~255
            let descriptor = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .bgra8Unorm_srgb,
                width: width, height: height, mipmapped: false)
            descriptor.usage = .renderTarget
            descriptor.storageMode = .private
            guard let color = device.makeTexture(descriptor: descriptor),
                  let buffer = device.makeBuffer(length: stride * height, options: .storageModeShared) else { return nil }
            self.color = color
            self.buffer = buffer
            pass.colorAttachments[0].texture = color
            pass.colorAttachments[0].loadAction = .clear
            pass.colorAttachments[0].storeAction = .store

            if device.supportsTextureSampleCount(2) {
                descriptor.textureType = .type2DMultisample
                descriptor.sampleCount = 2
                guard let samples = device.makeTexture(descriptor: descriptor) else { return nil }
                pass.colorAttachments[0].texture = samples
                pass.colorAttachments[0].resolveTexture = color
                pass.colorAttachments[0].storeAction = .multisampleResolve
            }
            descriptor.pixelFormat = renderer.depthPixelFormat
            guard let depth = device.makeTexture(descriptor: descriptor) else { return nil }
            pass.depthAttachment.texture = depth
            pass.depthAttachment.loadAction = .clear
            pass.depthAttachment.storeAction = .dontCare
            pass.depthAttachment.clearDepth = 1
        }
    }

    private func capture() {
        let now = CACurrentMediaTime()
        guard !closing, !rendering, sending < 2, width > 0, height > 0, now >= nextCapture else { return }
        // Poll a settled screen at 30 Hz. Paint at the full cadence as soon
        // as its pixels change, including animation started inside the app.
        nextCapture = now - lastChange > 0.25 ? now + 1.0 / 30.0 : 0
        let sceneHeight = max(1, Int((simulator.phoneView.bounds.height * scale).rounded()))
        if target?.width != width || target?.height != sceneHeight {
            target = Target(device: device, renderer: renderer, width: width, height: sceneHeight)
        }
        guard let target, let commands = queue.makeCommandBuffer() else { return }

        let phone = simulator.phoneView
        if renderer.scene !== phone.scene {
            renderer.scene = phone.scene
            renderer.pointOfView = phone.pointOfView
        }
        let background = simulator.root.layer?.backgroundColor?.converted(to: space, intent: .defaultIntent, options: nil)
            ?? NSColor.darkGray.cgColor
        let rgb = NSColor(cgColor: background)?.usingColorSpace(.sRGB) ?? .darkGray
        // SceneKit expects a linear clear color for an sRGB render target.
        let linear = [rgb.redComponent, rgb.greenComponent, rgb.blueComponent].map { $0 <= 0.04045 ? $0 / 12.92 : pow(($0 + 0.055) / 1.055, 2.4) }
        target.pass.colorAttachments[0].clearColor = MTLClearColorMake(linear[0], linear[1], linear[2], 1)
        if renderer.scene != nil {
            renderer.render(atTime: CACurrentMediaTime(),
                            viewport: CGRect(x: 0, y: 0, width: width, height: sceneHeight),
                            commandBuffer: commands, passDescriptor: target.pass)
        } else {
            commands.makeRenderCommandEncoder(descriptor: target.pass)?.endEncoding()
        }
        guard let blit = commands.makeBlitCommandEncoder() else { return }
        blit.copy(from: target.color, sourceSlice: 0, sourceLevel: 0, sourceOrigin: MTLOrigin(),
                  sourceSize: MTLSize(width: width, height: sceneHeight, depth: 1),
                  to: target.buffer, destinationOffset: 0, destinationBytesPerRow: target.stride,
                  destinationBytesPerImage: target.stride * sceneHeight)
        blit.endEncoding()
        if chromeDirty { cacheChrome() }
        let layers = chrome
        let width = self.width, height = self.height, scale = self.scale
        let generation = resizeGeneration
        rendering = true
        sending += 1
        commands.addCompletedHandler { [weak self] commands in
            guard let self else { return }
            let rendered = commands.status == .completed
            self.packing.async {
                let frame = rendered ? self.pack(target, width: width, height: height, scale: scale,
                                                 background: background, layers: layers) : nil
                // The GPU buffer is now free for the next render. The packed
                // frame can be written while Metal draws it.
                DispatchQueue.main.async { self.rendering = false }
                guard let frame else { return self.sent() }
                if let lastFrame = self.lastFrame, lastFrame.generation == generation, lastFrame.bytes == frame {
                    return self.sent()
                }
                self.lastFrame = (generation, frame)
                DispatchQueue.main.async {
                    self.lastChange = CACurrentMediaTime()
                    self.nextCapture = 0
                }
                self.output.send(kind: UInt8(ascii: "F"), frame) { self.sent() }
            }
        }
        commands.commit()
    }

    private func sent() { DispatchQueue.main.async { self.sending -= 1 } }

    private func cacheChrome() {
        chromeDirty = false
        simulator.root.layoutSubtreeIfNeeded()
        chrome = [simulator.bar, simulator.marquee, simulator.status, simulator.askCard].compactMap { view in
            guard let view, !view.isHidden, !view.bounds.isEmpty,
                  let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) else { return nil }
            view.cacheDisplay(in: view.bounds, to: rep)
            guard let image = rep.cgImage else { return nil }
            return (image, view.frame)
        }
    }

    private func pack(_ target: Target, width: Int, height: Int, scale: CGFloat,
                      background: CGColor, layers: [(CGImage, CGRect)]) -> Data? {
        let rowBytes = width * 4
        var frame = Data(count: 8 + rowBytes * height)
        return frame.withUnsafeMutableBytes { raw -> Bool in
            guard let base = raw.baseAddress else { return false }
            base.storeBytes(of: UInt32(width).littleEndian, as: UInt32.self)
            base.storeBytes(of: UInt32(height).littleEndian, toByteOffset: 4, as: UInt32.self)
            let pixels = base + 8
            let info = CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.noneSkipFirst.rawValue
            guard let context = CGContext(data: pixels, width: width, height: height,
                                          bitsPerComponent: 8, bytesPerRow: rowBytes, space: space,
                                          bitmapInfo: info) else { return false }
            let header = height - target.height
            context.setFillColor(background)
            context.fill(CGRect(x: 0, y: target.height, width: width, height: header))
            let source = target.buffer.contents()
            for row in 0..<target.height {
                memcpy(pixels + (row + header) * rowBytes, source + row * target.stride, rowBytes)
            }
            context.scaleBy(x: scale, y: scale)
            for (image, rect) in layers { context.draw(image, in: rect) }
            return true
        } ? frame : nil
    }

    func hitTest(_ point: CGPoint, options: [SCNHitTestOption: Any]) -> [SCNHitTestResult] {
        renderer.hitTest(CGPoint(x: point.x * scale, y: point.y * scale), options: options)
    }

    func handle(_ request: [String: Any], op: String) {
        func number(_ key: String) -> CGFloat { (request[key] as? NSNumber).map { CGFloat(truncating: $0) } ?? 0 }
        let mods = request["mods"] as? [String] ?? []
        if op != "mouse" || request["action"] as? String != "move" { nextCapture = 0 }
        switch op {
        case "resize":
            let w = number("width"), h = number("height"), s = number("scale")
            guard w >= 1, h >= 1, w <= 8192, h <= 8192,
                  w * h <= 6144 * 3456, s > 0 else { return }
            // Leaf can have cleared the terminal even if two resizes bring
            // us back to the last frame before another capture completes.
            resizeGeneration &+= 1
            simulator.cancelDrag()
            width = Int(w)
            height = Int(h)
            scale = s
            simulator.window.setContentSize(NSSize(width: w / s, height: h / s))
            simulator.layout()
            chromeChanged()
        case "mouse":
            let point = CGPoint(x: number("x") / scale, y: simulator.root.bounds.height - number("y") / scale)
            mouse(request, at: point)
        case "scroll":
            simulator.scroll(dx: -number("dx") / 24, dy: -number("dy") / 24,
                             precise: false, turn: mods.contains("alt"))
        case "key":
            key(request["key"] as? String ?? "", text: request["text"] as? String ?? "", mods: mods)
        case "text":
            simulator.pasteText(request["text"] as? String ?? "")
            chromeChanged()
        case "focus_lost":
            pressed = nil
            hovered?.hovering = false
            hovered = nil
            simulator.cancelDrag()
            chromeChanged()
        default:
            break
        }
    }

    private func mouse(_ request: [String: Any], at point: CGPoint) {
        let buttons = [simulator.home, simulator.lock, simulator.turn, simulator.fold,
                       simulator.rotate, simulator.ask, simulator.close, simulator.askCard.send]
        let button = buttons.first { button in
            !button.isHidden && button.superview?.isHidden == false && button.isEnabled
                && button.bounds.contains(button.convert(point, from: nil))
        }
        if hovered !== button {
            hovered?.hovering = false
            button?.hovering = true
            hovered = button
            chromeChanged()
        }
        guard request["button"] as? String == "left", let action = request["action"] as? String,
              action != "move" else { return }
        let now = ProcessInfo.processInfo.systemUptime
        if action == "down" {
            pressed = button
            if button != nil { return }
            if simulator.askShown && simulator.askCard.frame.contains(point) { return }
            guard simulator.phoneView.frame.contains(point) else { return }
            clickCount = lastClick.map { hypot($0.0.x - point.x, $0.0.y - point.y) < 4 && now - $0.1 < NSEvent.doubleClickInterval } == true
                ? 2 : 1
            lastClick = (point, now)
        }
        if action == "up", let pressed {
            self.pressed = nil
            if pressed === button { pressed.performClick(nil) }
            chromeChanged()
            return
        }
        guard pressed == nil else { return }
        let type: NSEvent.EventType = action == "down" ? .leftMouseDown : action == "up" ? .leftMouseUp : .leftMouseDragged
        guard let event = NSEvent.mouseEvent(with: type, location: point, modifierFlags: [], timestamp: now,
                                             windowNumber: simulator.window.windowNumber, context: nil,
                                             eventNumber: 0, clickCount: clickCount, pressure: 1) else { return }
        switch type {
        case .leftMouseDown: simulator.mouseDown(event)
        case .leftMouseDragged: simulator.mouseDragged(event)
        case .leftMouseUp: simulator.mouseUp(event)
        default: break
        }
        if simulator.askShown { chromeChanged() }
    }

    private func key(_ name: String, text: String, mods: [String]) {
        let command = mods.contains("cmd")
        let shift = mods.contains("shift")
        let control = mods.contains("ctrl")
        let alt = mods.contains("alt")
        let shortcut = command && !control && !alt
        if shortcut {
            switch (text.lowercased(), shift) {
            case ("w", false), ("q", false): simulator.closePane(); return
            case ("h", true): simulator.pressHome(); return
            case ("l", false): simulator.pressLock(); return
            case ("0", false): simulator.toggleFront(); return
            case ("f", false): simulator.toggleFold(); return
            case ("a", true): simulator.toggleAsk(); return
            case ("=", false), ("+", _): simulator.zoomIn(); return
            case ("-", false): simulator.zoomOut(); return
            default: break
            }
            if name == "left", !shift, simulator.isTablet, !simulator.askShown { simulator.rotateLeft(); return }
        }
        if control && !command && !alt && !shift && (text.lowercased() == "q" || text.lowercased() == "c") {
            simulator.closePane()
            return
        }
        if simulator.askShown {
            let field = simulator.askCard.field
            let editor = field.currentEditor() as? NSTextView
            switch name {
            case "enter":
                simulator.sendAsk()
            case "esc": simulator.closeAsk()
            case "left": editor?.moveLeft(nil)
            case "right": editor?.moveRight(nil)
            case "home": editor?.moveToBeginningOfLine(nil)
            case "end": editor?.moveToEndOfLine(nil)
            case "backspace": editor?.deleteBackward(nil)
            case "delete": editor?.deleteForward(nil)
            default:
                if shortcut && text.lowercased() == "a" { editor?.selectAll(nil) }
                else if !command && !mods.contains("ctrl") { simulator.pasteText(text) }
            }
            chromeChanged()
            return
        }

        let key = name == "delete" ? "forwarddelete" : name == "esc" ? "escape" : name
        simulator.terminalKey(key, text: text, mods: mods)
    }

    func close() {
        guard !closing else { return }
        closing = true
        timer?.invalidate()
        simulator.willShutDown()
        output.close()
    }
}
