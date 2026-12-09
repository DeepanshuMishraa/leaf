// Hardware-accelerated Android screen streaming via scrcpy-server and VideoToolbox.
// Used for physical/TCP ADB devices (and emulators started without gRPC), falling
// back cleanly to `adb exec-out screencap` when scrcpy-server isn't available.

import CoreMedia
import CoreVideo
import Foundation
import Metal
import VideoToolbox

final class ScrcpyFrameStream {
    struct ServerInfo {
        let path: String
        let version: String
    }

    private let adb: String
    private let serial: String
    private let metal: MTLDevice
    private var textureCache: CVMetalTextureCache?

    private let lock = NSLock()
    private var latestTexture: MTLTexture?
    private var connected = false
    private var receivedFrame = false
    private var ended = false
    private var stopped = false
    private let deadline = ProcessInfo.processInfo.systemUptime + 6

    private var serverProcess: Process?
    private var forwardedPort: UInt16?
    private var socketFD: Int32 = -1
    private var controlFD: Int32 = -1
    private let controlLock = NSLock()

    private var sps: Data?
    private var pps: Data?
    private var formatDescription: CMVideoFormatDescription?
    private var session: VTDecompressionSession?

    init?(adb: String, serial: String, metal: MTLDevice) {
        guard let info = Self.findServer() else { return nil }
        var cache: CVMetalTextureCache?
        guard CVMetalTextureCacheCreate(kCFAllocatorDefault, nil, metal, nil, &cache) == kCVReturnSuccess,
              let cache else { return nil }
        self.adb = adb
        self.serial = serial
        self.metal = metal
        self.textureCache = cache

        DispatchQueue.global(qos: .userInteractive).async {
            self.runLoop(server: info)
        }
    }

    func take() -> (texture: MTLTexture?, active: Bool, alive: Bool) {
        lock.lock()
        defer { lock.unlock() }
        let tex = latestTexture
        latestTexture = nil
        let alive = !ended && (connected || ProcessInfo.processInfo.systemUptime < deadline)
        return (tex, receivedFrame, alive)
    }

    func stop() {
        lock.lock()
        stopped = true
        let fd = socketFD
        socketFD = -1
        let proc = serverProcess
        serverProcess = nil
        let port = forwardedPort
        forwardedPort = nil
        lock.unlock()

        controlLock.lock()
        let ctl = controlFD
        controlFD = -1
        controlLock.unlock()

        if fd >= 0 {
            Darwin.shutdown(fd, SHUT_RDWR)
            Darwin.close(fd)
        }
        if ctl >= 0 {
            Darwin.shutdown(ctl, SHUT_RDWR)
            Darwin.close(ctl)
        }
        if let proc, proc.isRunning {
            proc.terminate()
        }
        if let port {
            _ = Self.runCommand(adb, ["-s", serial, "forward", "--remove", "tcp:\(port)"])
        }
    }

    /// Sends a 32-byte `SC_CONTROL_MSG_TYPE_INJECT_TOUCH_EVENT` over scrcpy's
    /// control socket. Returns false if the control socket isn't ready so the
    /// caller can fall back to `adb shell input motionevent`.
    func sendTouch(_ phase: String, x: Int, y: Int, width: Int, height: Int) -> Bool {
        let action: UInt8
        let pressure: UInt16
        switch phase {
        case "DOWN":
            action = 0
            pressure = 0xffff
        case "UP":
            action = 1
            pressure = 0
        case "MOVE":
            action = 2
            pressure = 0xffff
        default:
            return false
        }
        guard width > 0, width <= Int(UInt16.max),
              height > 0, height <= Int(UInt16.max) else { return false }

        var packet = Data(capacity: 32)
        packet.append(2) // SC_CONTROL_MSG_TYPE_INJECT_TOUCH_EVENT
        packet.append(action)
        // POINTER_ID_GENERIC_FINGER (-2)
        var pointerId = Int64(-2).bigEndian
        withUnsafeBytes(of: &pointerId) { packet.append(contentsOf: $0) }
        var px = Int32(x).bigEndian
        withUnsafeBytes(of: &px) { packet.append(contentsOf: $0) }
        var py = Int32(y).bigEndian
        withUnsafeBytes(of: &py) { packet.append(contentsOf: $0) }
        var sw = UInt16(width).bigEndian
        withUnsafeBytes(of: &sw) { packet.append(contentsOf: $0) }
        var sh = UInt16(height).bigEndian
        withUnsafeBytes(of: &sh) { packet.append(contentsOf: $0) }
        var pr = pressure.bigEndian
        withUnsafeBytes(of: &pr) { packet.append(contentsOf: $0) }
        var actionButton = Int32(0).bigEndian
        withUnsafeBytes(of: &actionButton) { packet.append(contentsOf: $0) }
        var buttons = UInt32(0).bigEndian
        withUnsafeBytes(of: &buttons) { packet.append(contentsOf: $0) }

        return writeControlPacket(packet)
    }

    /// Sends a 2-byte `SC_CONTROL_MSG_TYPE_SET_DISPLAY_POWER` packet (type 10).
    @discardableResult
    func setDisplayPower(on: Bool) -> Bool {
        writeControlPacket(Data([10, on ? 1 : 0]))
    }

    private func writeControlPacket(_ packet: Data) -> Bool {
        controlLock.lock()
        defer { controlLock.unlock() }
        let fd = controlFD
        guard fd >= 0 else { return false }

        let ok = packet.withUnsafeBytes { buf -> Bool in
            guard let base = buf.baseAddress else { return false }
            var offset = 0
            while offset < buf.count {
                let n = Darwin.write(fd, base.advanced(by: offset), buf.count - offset)
                if n < 0 && errno == EINTR { continue }
                guard n > 0 else { return false }
                offset += n
            }
            return true
        }
        if !ok {
            Darwin.close(fd)
            controlFD = -1
        }
        return ok
    }

    // MARK: - Server discovery

    static func findServer() -> ServerInfo? {
        let env = ProcessInfo.processInfo.environment
        if let path = env["SCRCPY_SERVER_PATH"], !path.isEmpty,
           FileManager.default.isReadableFile(atPath: path) {
            let version = env["SCRCPY_SERVER_VERSION"].flatMap { $0.isEmpty ? nil : $0 }
                ?? detectVersion(scrcpyBinary: findScrcpyBinary())
                ?? "3.1"
            return ServerInfo(path: path, version: version)
        }
        guard let bin = findScrcpyBinary(),
              let version = detectVersion(scrcpyBinary: bin) else { return nil }
        let resolved = URL(fileURLWithPath: bin).resolvingSymlinksInPath()
        let shareServer = resolved
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appendingPathComponent("share/scrcpy/scrcpy-server")
            .resolvingSymlinksInPath()
        guard FileManager.default.isReadableFile(atPath: shareServer.path) else { return nil }
        return ServerInfo(path: shareServer.path, version: version)
    }

    private static func findScrcpyBinary() -> String? {
        let fm = FileManager.default
        var candidates: [String] = []
        if let pathEnv = ProcessInfo.processInfo.environment["PATH"] {
            for dir in pathEnv.split(separator: ":") {
                candidates.append("\(dir)/scrcpy")
            }
        }
        if let user = ProcessInfo.processInfo.environment["USER"], !user.isEmpty {
            candidates.append("/etc/profiles/per-user/\(user)/bin/scrcpy")
        }
        candidates.append(contentsOf: [
            "/opt/homebrew/bin/scrcpy",
            "/usr/local/bin/scrcpy",
            "/run/current-system/sw/bin/scrcpy",
        ])
        return candidates.first { fm.isExecutableFile(atPath: $0) }
    }

    private static func detectVersion(scrcpyBinary: String?) -> String? {
        guard let bin = scrcpyBinary,
              let data = runCommand(bin, ["--version"]) else { return nil }
        let firstLine = String(decoding: data, as: UTF8.self)
            .split(separator: "\n", maxSplits: 1)
            .first
            .map(String.init) ?? ""
        // Format: "scrcpy 5.0.1 <https://github.com/Genymobile/scrcpy>"
        let parts = firstLine.split(separator: " ")
        guard parts.count >= 2, parts[0] == "scrcpy" else { return nil }
        return String(parts[1])
    }

    private static func runCommand(_ executable: String, _ arguments: [String]) -> Data? {
        let process = Process()
        let output = Pipe()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = arguments
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
        } catch {
            return nil
        }
        let data = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        return process.terminationStatus == 0 ? data : nil
    }

    // MARK: - Streaming loop

    private func runLoop(server: ServerInfo) {
        defer {
            cleanupDecoder()
            lock.lock()
            ended = true
            lock.unlock()
            stop()
        }

        let remoteJar = "/data/local/tmp/leaf-scrcpy-server.jar"
        guard Self.runCommand(adb, ["-s", serial, "push", server.path, remoteJar]) != nil,
              let port = Self.allocateFreePort() else { return }

        let scid = String(format: "%08x", UInt32.random(in: 1...0x7fff_ffff))
        let socketName = "localabstract:scrcpy_\(scid)"
        guard Self.runCommand(adb, ["-s", serial, "forward", "tcp:\(port)", socketName]) != nil else {
            return
        }

        lock.lock()
        if stopped {
            lock.unlock()
            _ = Self.runCommand(adb, ["-s", serial, "forward", "--remove", "tcp:\(port)"])
            return
        }
        forwardedPort = port
        lock.unlock()

        let env = ProcessInfo.processInfo.environment
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: adb)
        var serverArgs = [
            "CLASSPATH=\(remoteJar)",
            "app_process", "/", "com.genymobile.scrcpy.Server", server.version,
            "scid=\(scid)",
            "log_level=error",
            "tunnel_forward=true",
            "audio=false",
            "control=true",
            "clipboard_autosync=false",
            "send_device_meta=false",
            "send_frame_meta=true",
            "video_codec=h264",
            "max_fps=60",
        ]
        if env["LEAF_SIM_SCRCPY_STAY_AWAKE"] == "1" {
            serverArgs.append("stay_awake=true")
        }
        if let rawTimeout = env["LEAF_SIM_SCRCPY_SCREEN_OFF_TIMEOUT"],
           let secs = UInt64(rawTimeout) {
            serverArgs.append("screen_off_timeout=\(secs * 1000)")
        }
        if env["LEAF_SIM_SCRCPY_POWER_OFF_ON_CLOSE"] == "1" {
            serverArgs.append("power_off_on_close=true")
        }
        if let extra = env["LEAF_SIM_SCRCPY_ARGS"] {
            for line in extra.split(separator: "\n") {
                let arg = String(line)
                if !arg.isEmpty, arg.contains("="),
                   arg.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber || "_.:,-=".contains($0)) }) {
                    serverArgs.append(arg)
                }
            }
        }
        let shellCmd = serverArgs.joined(separator: " ")
        proc.arguments = ["-s", serial, "shell", shellCmd]
        proc.standardInput = FileHandle.nullDevice
        proc.standardOutput = FileHandle.nullDevice
        proc.standardError = FileHandle.nullDevice
        do {
            try proc.run()
        } catch {
            return
        }

        lock.lock()
        if stopped {
            lock.unlock()
            proc.terminate()
            return
        }
        serverProcess = proc
        lock.unlock()

        guard let fd = connectWithHandshake(port: port, process: proc) else { return }

        lock.lock()
        if stopped {
            lock.unlock()
            Darwin.close(fd)
            return
        }
        socketFD = fd
        lock.unlock()

        // Second socket on the same forwarded port is the control channel.
        if let ctl = connectControlSocket(port: port) {
            _ = fcntl(ctl, F_SETNOSIGPIPE, 1)
            controlLock.lock()
            if stopped {
                controlLock.unlock()
                Darwin.close(ctl)
                return
            }
            controlFD = ctl
            controlLock.unlock()
            if env["LEAF_SIM_SCRCPY_TURN_SCREEN_OFF"] == "1" {
                setDisplayPower(on: false)
            }
        }

        // Codec metadata header:
        // - scrcpy 2.x/3.x: [4B codec_id][4B width][4B height] (12 bytes)
        // - scrcpy 5.x:     [4B codec_id][4B flags (bit 31 set)][4B width][4B height] (16 bytes)
        guard let codecHeader = readExactly(fd: fd, count: 12) else { return }
        let codecId = loadUInt32BE(codecHeader, offset: 0)
        // "h264" = 0x68323634
        guard codecId == 0x68323634 else { return }
        let word1 = loadUInt32BE(codecHeader, offset: 4)
        if (word1 & 0x8000_0000) != 0 {
            guard readExactly(fd: fd, count: 4) != nil else { return }
        }

        lock.lock()
        connected = true
        lock.unlock()

        while true {
            guard let header = readExactly(fd: fd, count: 12) else { return }
            let ptsAndFlags = loadUInt64BE(header, offset: 0)
            let packetSize = Int(loadUInt32BE(header, offset: 8))
            guard packetSize > 0, packetSize <= 16 * 1024 * 1024,
                  let payload = readExactly(fd: fd, count: packetSize) else { return }
            let pts = ptsAndFlags & 0x3fff_ffff_ffff_ffff
            handlePacket(payload, ptsUs: pts)
        }
    }

    private func connectWithHandshake(port: UInt16, process: Process) -> Int32? {
        let limit = ProcessInfo.processInfo.systemUptime + 4.0
        while ProcessInfo.processInfo.systemUptime < limit {
            lock.lock()
            let isStopped = stopped
            lock.unlock()
            if isStopped || !process.isRunning { return nil }

            let fd = Darwin.socket(AF_INET, SOCK_STREAM, 0)
            guard fd >= 0 else { return nil }
            var addr = sockaddr_in()
            addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
            addr.sin_family = sa_family_t(AF_INET)
            addr.sin_port = port.bigEndian
            addr.sin_addr = in_addr(s_addr: inet_addr("127.0.0.1"))
            let connected = withUnsafePointer(to: &addr) {
                $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                    Darwin.connect(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) == 0
                }
            }
            if connected, let dummy = readExactly(fd: fd, count: 1), dummy.count == 1 {
                return fd
            }
            Darwin.close(fd)
            Thread.sleep(forTimeInterval: 0.05)
        }
        return nil
    }

    private func connectControlSocket(port: UInt16) -> Int32? {
        let fd = Darwin.socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { return nil }
        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = port.bigEndian
        addr.sin_addr = in_addr(s_addr: inet_addr("127.0.0.1"))
        let connected = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.connect(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) == 0
            }
        }
        guard connected else {
            Darwin.close(fd)
            return nil
        }
        return fd
    }

    private func readExactly(fd: Int32, count: Int) -> Data? {
        var data = Data(count: count)
        let ok = data.withUnsafeMutableBytes { buf -> Bool in
            guard let base = buf.baseAddress else { return false }
            var offset = 0
            while offset < count {
                let n = Darwin.read(fd, base.advanced(by: offset), count - offset)
                if n < 0 && errno == EINTR { continue }
                guard n > 0 else { return false }
                offset += n
            }
            return true
        }
        return ok ? data : nil
    }

    private static func allocateFreePort() -> UInt16? {
        let fd = Darwin.socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { return nil }
        defer { Darwin.close(fd) }
        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = 0
        addr.sin_addr = in_addr(s_addr: inet_addr("127.0.0.1"))
        let bound = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) == 0
            }
        }
        guard bound else { return nil }
        var len = socklen_t(MemoryLayout<sockaddr_in>.size)
        let named = withUnsafeMutablePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.getsockname(fd, $0, &len) == 0
            }
        }
        guard named else { return nil }
        return UInt16(bigEndian: addr.sin_port)
    }

    private func loadUInt32BE(_ data: Data, offset: Int) -> UInt32 {
        data.withUnsafeBytes {
            UInt32(bigEndian: $0.loadUnaligned(fromByteOffset: offset, as: UInt32.self))
        }
    }

    private func loadUInt64BE(_ data: Data, offset: Int) -> UInt64 {
        data.withUnsafeBytes {
            UInt64(bigEndian: $0.loadUnaligned(fromByteOffset: offset, as: UInt64.self))
        }
    }

    // MARK: - H.264 Annex-B -> VideoToolbox -> MTLTexture

    private func handlePacket(_ payload: Data, ptsUs: UInt64) {
        let nals = Self.splitAnnexB(payload)
        var sliceNals: [Data] = []
        var paramsChanged = false

        for nal in nals {
            guard let first = nal.first else { continue }
            let nalType = first & 0x1f
            if nalType == 7 {
                if sps != nal {
                    sps = nal
                    paramsChanged = true
                }
            } else if nalType == 8 {
                if pps != nal {
                    pps = nal
                    paramsChanged = true
                }
            } else if nalType != 6 && nalType != 9 {
                sliceNals.append(nal)
            }
        }

        if paramsChanged, let sps, let pps {
            configureDecoder(sps: sps, pps: pps)
        }
        guard !sliceNals.isEmpty, let session, let formatDescription else { return }

        var avcc = Data()
        for nal in sliceNals {
            var len = UInt32(nal.count).bigEndian
            withUnsafeBytes(of: &len) { avcc.append(contentsOf: $0) }
            avcc.append(nal)
        }

        let avccCount = avcc.count
        var blockBuffer: CMBlockBuffer?
        guard CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: avccCount,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: avccCount,
            flags: 0,
            blockBufferOut: &blockBuffer
        ) == kCMBlockBufferNoErr, let blockBuffer else { return }

        let copied = avcc.withUnsafeBytes { bytes -> OSStatus in
            guard let base = bytes.baseAddress else { return -1 }
            return CMBlockBufferReplaceDataBytes(
                with: base,
                blockBuffer: blockBuffer,
                offsetIntoDestination: 0,
                dataLength: avccCount
            )
        }
        guard copied == kCMBlockBufferNoErr else { return }

        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: CMTime(value: CMTimeValue(ptsUs), timescale: 1_000_000),
            decodeTimeStamp: .invalid
        )
        var sampleSize = avccCount
        var sampleBuffer: CMSampleBuffer?
        guard CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: blockBuffer,
            formatDescription: formatDescription,
            sampleCount: 1,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize,
            sampleBufferOut: &sampleBuffer
        ) == noErr, let sampleBuffer else { return }

        // Synchronous decode so the pixel buffer is ready immediately.
        VTDecompressionSessionDecodeFrame(
            session,
            sampleBuffer: sampleBuffer,
            flags: [],
            infoFlagsOut: nil
        ) { [weak self] status, _, imageBuffer, _, _ in
            guard status == noErr, let imageBuffer, let self else { return }
            self.publish(pixelBuffer: imageBuffer)
        }
    }

    private func configureDecoder(sps: Data, pps: Data) {
        cleanupDecoder()
        var desc: CMVideoFormatDescription?
        let status: OSStatus = sps.withUnsafeBytes { spsBuf in
            pps.withUnsafeBytes { ppsBuf in
                guard let spsPtr = spsBuf.baseAddress?.assumingMemoryBound(to: UInt8.self),
                      let ppsPtr = ppsBuf.baseAddress?.assumingMemoryBound(to: UInt8.self) else {
                    return -1
                }
                let pointers: [UnsafePointer<UInt8>] = [spsPtr, ppsPtr]
                let sizes: [Int] = [sps.count, pps.count]
                return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    allocator: kCFAllocatorDefault,
                    parameterSetCount: 2,
                    parameterSetPointers: pointers,
                    parameterSetSizes: sizes,
                    nalUnitHeaderLength: 4,
                    formatDescriptionOut: &desc
                )
            }
        }
        guard status == noErr, let desc else { return }

        let attrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_32BGRA,
            kCVPixelBufferMetalCompatibilityKey: true,
        ]
        var newSession: VTDecompressionSession?
        guard VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            formatDescription: desc,
            decoderSpecification: nil,
            imageBufferAttributes: attrs as CFDictionary,
            outputCallback: nil,
            decompressionSessionOut: &newSession
        ) == noErr, let newSession else { return }

        formatDescription = desc
        session = newSession
    }

    private func publish(pixelBuffer: CVPixelBuffer) {
        guard let cache = textureCache else { return }
        let width = CVPixelBufferGetWidth(pixelBuffer)
        let height = CVPixelBufferGetHeight(pixelBuffer)
        guard width > 0, height > 0 else { return }

        var cvTexture: CVMetalTexture?
        guard CVMetalTextureCacheCreateTextureFromImage(
            kCFAllocatorDefault,
            cache,
            pixelBuffer,
            nil,
            .bgra8Unorm_srgb,
            width,
            height,
            0,
            &cvTexture
        ) == kCVReturnSuccess,
              let cvTexture,
              let mtlTexture = CVMetalTextureGetTexture(cvTexture) else { return }

        lock.lock()
        latestTexture = mtlTexture
        receivedFrame = true
        lock.unlock()
    }

    private func cleanupDecoder() {
        if let session {
            VTDecompressionSessionInvalidate(session)
        }
        session = nil
        formatDescription = nil
    }

    /// Splits an Annex-B H.264 byte stream (3-byte `00 00 01` or 4-byte `00 00 00 01`
    /// start codes) into raw NAL units without start-code prefixes.
    static func splitAnnexB(_ data: Data) -> [Data] {
        let bytes = [UInt8](data)
        let n = bytes.count
        var ranges: [(start: Int, end: Int)] = []
        var i = 0
        var nalStart: Int?

        while i < n {
            let is4 = i + 3 < n && bytes[i] == 0 && bytes[i + 1] == 0 && bytes[i + 2] == 0 && bytes[i + 3] == 1
            let is3 = !is4 && i + 2 < n && bytes[i] == 0 && bytes[i + 1] == 0 && bytes[i + 2] == 1
            if is4 || is3 {
                if let start = nalStart, start < i {
                    ranges.append((start, i))
                }
                i += is4 ? 4 : 3
                nalStart = i
            } else {
                i += 1
            }
        }
        if let start = nalStart, start < n {
            ranges.append((start, n))
        }
        return ranges.map { Data(bytes[$0.start..<$0.end]) }
    }
}
