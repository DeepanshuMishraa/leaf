// On a Mac with the Leaf simulator models and an iOS runtime installed:
//   build=$(mktemp -d)
//   xcrun swiftc -parse-as-library -emit-library -emit-module -enable-testing -module-name LeafSim \
//     src/{pane,rex-layout,scrcpy,simulator,simagent,pane-output,sim-surface}.swift -o "$build/libLeafSim.dylib" -emit-module-path "$build/LeafSim.swiftmodule"
//   xcrun swiftc -I "$build" -L "$build" -lLeafSim -Xlinker -rpath -Xlinker "$build" \
//     tests/simulator_shutdown/main.swift -o "$build/test"
//   "$build/test" com.apple.CoreSimulator.SimRuntime.iOS-26-3
import AppKit
@testable import LeafSim

struct TestFailure: LocalizedError {
    let message: String
    var errorDescription: String? { message }
    init(_ message: String) { self.message = message }
}

@discardableResult
func runTool(_ tool: String, _ arguments: [String]) throws -> String {
    let process = Process(), output = Pipe()
    process.executableURL = URL(fileURLWithPath: "/usr/bin/" + tool)
    process.arguments = arguments
    process.standardOutput = output
    try process.run()
    let data = output.fileHandleForReading.readDataToEndOfFile()
    process.waitUntilExit()
    guard process.terminationStatus == 0 else { throw TestFailure("\(tool) \(arguments) failed") }
    return String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
}

func wait(_ seconds: TimeInterval, for condition: () -> Bool) -> Bool {
    let deadline = Date().addingTimeInterval(seconds)
    while !condition(), Date() < deadline { RunLoop.main.run(until: Date().addingTimeInterval(0.1)) }
    return condition()
}

func run() throws {
    guard CommandLine.arguments.count == 2 else { throw TestFailure("Pass an installed iOS runtime identifier.") }
    let runtime = CommandLine.arguments[1]
    let developer = try runTool("xcode-select", ["-p"])
    let id = try runTool("xcrun", ["simctl", "create", "Leaf shutdown test", "com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro-Max", runtime])
    defer { _ = try? runTool("xcrun", ["simctl", "delete", id]) }
    let folder = URL(fileURLWithPath: "/tmp").appendingPathComponent(UUID().uuidString)
    try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: folder) }
    let socket = folder.appendingPathComponent("control").path
    let model = FileManager.default.homeDirectoryForCurrentUser
        .appendingPathComponent("Library/Application Support/leaf/simulator/iphone-17-pro-max.usdz")
    setenv("LEAF_SIM_SOCKET", socket, 1)
    setenv("LEAF_SIM_MODEL", model.path, 1)
    setenv("LEAF_REX", "/usr/bin/false", 1)
    _ = NSApplication.shared
    let pane = Simulator(session: "test", block: "test", udid: id, name: "Test iPhone", runtime: runtime, developerDir: developer)
    pane.start()
    guard wait(180, for: { pane.booted && pane.surface != nil && pane.hid != nil && pane.status.isHidden }),
          pane.phone != nil, FileManager.default.fileExists(atPath: socket + ".owner") else {
        throw TestFailure("The simulator pane did not finish starting: \(pane.statusLabel.stringValue)")
    }

    try runTool("xcrun", ["simctl", "shutdown", id])
    guard wait(8, for: { pane.surface == nil && pane.hid == nil && !pane.status.isHidden }),
          pane.phone?.material.diffuse.contents as? NSColor == .black,
          !pane.home.isEnabled, !pane.lock.isEnabled,
          pane.statusLabel.stringValue.contains("shut down") else {
        throw TestFailure("The pane kept the last frame or controls after shutdown")
    }
    var failure: String?
    DispatchQueue.global().async {
        let reply = pane.handle(["tap": ["at": [1, 1]]])
        let message = (reply["failed"] as? [String: String])?["message"]
        DispatchQueue.main.async { failure = message ?? "" }
    }
    guard wait(5, for: { failure != nil }), failure == pane.statusLabel.stringValue else {
        throw TestFailure("A tap on the stopped device did not report the shutdown")
    }
    guard wait(5, for: { !FileManager.default.fileExists(atPath: socket + ".owner") }) else {
        throw TestFailure("The old pane still owns the next boot")
    }
}

do { try run(); print("External shutdown cleared the frame, rejected input and released the device.") }
catch { fputs("\(error.localizedDescription)\n", stderr); exit(1) }
