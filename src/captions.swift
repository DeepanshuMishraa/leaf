// leaf-captions: transcribes an audio file on the device with macOS's
// SpeechTranscriber and prints what it hears as JSON lines, one phrase at a
// time, as soon as each is known:
//
//   {"words":[{"start":1.20,"end":1.46,"text":"Hello"}, …]}
//
// Times are seconds into the file. A line {"error":"…"} says why it stopped
// early. leaf (src/captions.rs) reads these while the file plays.
//
// Usage: leaf-captions <file> [locale]

import AVFoundation
import Foundation
import Speech

@main
struct Captions {
    static func main() async {
        let args = CommandLine.arguments
        guard args.count >= 2 else {
            fail("usage: leaf-captions <file> [locale]")
        }
        let url = URL(fileURLWithPath: args[1])
        let wanted = args.count >= 3 ? Locale(identifier: args[2]) : Locale.current
        #if compiler(>=6.2)
        guard #available(macOS 26.0, *) else {
            fail("captions need macOS 26 or later, where SpeechTranscriber is")
        }
        do {
            try await transcribe(url: url, locale: wanted)
        } catch {
            fail("transcription stopped: \(error.localizedDescription)")
        }
        exit(0)
        #else
        // Built with an SDK older than macOS 26 (as the release runners are),
        // which has no SpeechTranscriber.
        _ = (url, wanted)
        fail("this leaf build has no captions; it was compiled without the macOS 26 SDK")
        #endif
    }

    #if compiler(>=6.2)
    @available(macOS 26.0, *)
    static func transcribe(url: URL, locale wanted: Locale) async throws {
        guard SpeechTranscriber.isAvailable else {
            fail("speech transcription isn't available on this Mac")
        }
        guard let locale = await SpeechTranscriber.supportedLocale(equivalentTo: wanted) else {
            fail("no on-device speech model for \(wanted.identifier)")
        }
        let transcriber = SpeechTranscriber(
            locale: locale,
            transcriptionOptions: [],
            reportingOptions: [],
            attributeOptions: [.audioTimeRange]
        )
        if let request = try await AssetInventory.assetInstallationRequest(supporting: [transcriber]) {
            emit(["status": "downloading the speech model for \(locale.identifier)"])
            try await request.downloadAndInstall()
        }
        let analyzer = SpeechAnalyzer(modules: [transcriber])
        let reader = Task {
            for try await result in transcriber.results {
                var words: [[String: Any]] = []
                for run in result.text.runs {
                    guard let range = run.audioTimeRange else { continue }
                    let text = String(result.text[run.range].characters)
                        .trimmingCharacters(in: .whitespacesAndNewlines)
                    if text.isEmpty { continue }
                    words.append([
                        "start": range.start.seconds,
                        "end": range.end.seconds,
                        "text": text,
                    ])
                }
                if !words.isEmpty {
                    emit(["words": words])
                }
            }
        }
        let file = try AVAudioFile(forReading: url)
        if let last = try await analyzer.analyzeSequence(from: file) {
            try await analyzer.finalizeAndFinish(through: last)
        } else {
            await analyzer.cancelAndFinishNow()
        }
        try await reader.value
    }
    #endif

    static func emit(_ object: [String: Any]) {
        guard let data = try? JSONSerialization.data(withJSONObject: object),
              let line = String(data: data, encoding: .utf8)
        else { return }
        print(line)
        fflush(stdout)
    }

    static func fail(_ message: String) -> Never {
        emit(["error": message])
        exit(1)
    }
}
