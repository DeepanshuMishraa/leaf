// Leaf Links: the default app for Markdown while `leaf rex links on` is set
// (src/links.rs writes its Info.plist). A file cmd-clicked in Rex goes to
// `leaf rex links open`, which opens it in a Leaf pane beside the focused
// pane. Any other file goes to the app that was the default before. It's a
// background-only app, so it never takes focus from Rex, and it quits once
// the files are handed on.
//
// `leaf-links handler` prints the default app for Markdown and
// `leaf-links set-handler ID` changes it, and `restore-handler` undoes it
// if Leaf Links is still the default.

import AppKit
import UniformTypeIdentifiers

let markdown = UTType("net.daringfireball.markdown")
  ?? UTType(importedAs: "net.daringfireball.markdown", conformingTo: .plainText)
let workspace = NSWorkspace.shared
let rexBundleID = "com.superlogical.rex"
let textEditBundleID = "com.apple.TextEdit"

@main
enum LeafLinks {
  static func main() {
    let args = Array(CommandLine.arguments.dropFirst())
    switch args.first {
    case "handler":
      print(defaultHandler() ?? "")
    case "set-handler" where args.count == 2:
      exit(setHandler(args[1]) ? 0 : 1)
    case "restore-handler" where args.count == 3:
      if let current = defaultHandler(), current.caseInsensitiveCompare(args[1]) != .orderedSame {
        return
      }
      let saved = args[2]
      let replacement = workspace.urlForApplication(withBundleIdentifier: saved) == nil
        ? textEditBundleID : saved
      guard setHandler(replacement) else { exit(1) }
      guard defaultHandler()?.caseInsensitiveCompare(replacement) == .orderedSame else {
        report("macOS did not switch the Markdown default to \(replacement)")
        exit(1)
      }
      print(replacement)
    default:
      let delegate = Delegate()
      NSApplication.shared.delegate = delegate
      NSApplication.shared.run()
    }
  }

  static func defaultHandler() -> String? {
    workspace.urlForApplication(toOpen: markdown).flatMap { Bundle(url: $0)?.bundleIdentifier }
  }

  static func report(_ message: String) {
    FileHandle.standardError.write(Data((message + "\n").utf8))
  }

  /// Makes the app `bundleID` the default for Markdown. macOS may ask the
  /// person to confirm first.
  static func setHandler(_ bundleID: String) -> Bool {
    guard let app = workspace.urlForApplication(withBundleIdentifier: bundleID) else {
      report("no app has the identifier \(bundleID)")
      return false
    }
    var finished = false
    var failure: Error?
    workspace.setDefaultApplication(at: app, toOpen: markdown) { error in
      DispatchQueue.main.async {
        failure = error
        finished = true
      }
    }
    let deadline = Date().addingTimeInterval(120)
    while !finished && Date() < deadline {
      RunLoop.current.run(until: Date().addingTimeInterval(0.05))
    }
    if let failure {
      report(failure.localizedDescription)
    } else if !finished {
      report("timed out waiting for macOS to change the Markdown default")
    }
    return finished && failure == nil
  }
}

final class Delegate: NSObject, NSApplicationDelegate {
  let info = Bundle.main.infoDictionary ?? [:]
  /// Files are handed on one at a time, off the main thread, since leaf
  /// waits on Rex.
  let work = DispatchQueue(label: "leaf-links")
  /// Files not handed on yet. Read and written on the main thread only.
  var pending = 0
  var quit: DispatchWorkItem?

  func application(_ application: NSApplication, open urls: [URL]) {
    let front = workspace.frontmostApplication
    pending += urls.count
    quit?.cancel()
    DispatchQueue.main.async {
      let session = front.flatMap(self.currentRexSession)
      for file in urls {
        self.work.async {
          if !self.openInLeaf(file, session: session) { self.handOn(file) }
          DispatchQueue.main.async {
            self.pending -= 1
            self.quitWhenIdle()
          }
        }
      }
    }
  }

  func applicationDidFinishLaunching(_ notification: Notification) {
    quitWhenIdle()
  }

  /// Quits a moment after the last file is handed on, so a file macOS sends
  /// in the meantime is still taken.
  func quitWhenIdle() {
    quit?.cancel()
    guard pending == 0 else { return }
    let item = DispatchWorkItem { NSApp.terminate(nil) }
    quit = item
    DispatchQueue.main.asyncAfter(deadline: .now() + 1, execute: item)
  }

  func currentRexSession(_ front: NSRunningApplication) -> String? {
    guard front.bundleIdentifier == rexBundleID,
      workspace.frontmostApplication?.processIdentifier == front.processIdentifier
    else {
      return nil
    }
    let script = NSAppleScript(source: """
      with timeout of 3 seconds
        tell application id "\(rexBundleID)"
          set activeSession to current session
          if activeSession is missing value then return ""
          if remote of activeSession then return ""
          return id of activeSession
        end tell
      end timeout
      """)
    let session = script?.executeAndReturnError(nil).stringValue
    guard workspace.frontmostApplication?.processIdentifier == front.processIdentifier,
      let session, !session.isEmpty
    else { return nil }
    return session
  }

  func openInLeaf(_ file: URL, session: String?) -> Bool {
    guard let session, let leaf = info["LeafBinary"] as? String else { return false }
    return run(leaf, ["rex", "links", "open", session, file.path], report: notice)
  }

  /// Opens `file` in the app that was the default for Markdown before.
  func handOn(_ file: URL) {
    let fallback = info["LeafLinksFallback"] as? String ?? textEditBundleID
    if run("/usr/bin/open", ["-b", fallback, file.path]) { return }
    if fallback != textEditBundleID && run("/usr/bin/open", ["-b", textEditBundleID, file.path]) {
      return
    }
    NSLog("Leaf Links could not open %@", file.path)
    notice("No Markdown editor could open \(file.lastPathComponent).")
  }

  func notice(_ message: String) {
    _ = CFUserNotificationDisplayNotice(
      8, CFOptionFlags(kCFUserNotificationCautionAlertLevel),
      nil, nil, nil, "Leaf Links" as CFString, message as CFString, nil
    )
  }

  func run(_ program: String, _ args: [String], report: ((String) -> Void)? = nil) -> Bool {
    let process = Process()
    process.executableURL = URL(fileURLWithPath: program)
    process.arguments = args
    let pipe = report.map { _ in Pipe() }
    if let pipe {
      process.standardOutput = pipe
    } else {
      process.standardOutput = FileHandle.nullDevice
    }
    process.standardError = FileHandle.nullDevice
    guard (try? process.run()) != nil else { return false }
    let message = pipe.map {
      String(decoding: $0.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
        .trimmingCharacters(in: .whitespacesAndNewlines)
    }
    process.waitUntilExit()
    guard process.terminationReason == .exit, process.terminationStatus == 0 else { return false }
    if let message, !message.isEmpty { report?(message) }
    return true
  }
}
