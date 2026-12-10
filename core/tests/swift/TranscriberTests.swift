@testable import UgliCore
import Foundation
import XCTest

private actor Calls {
    var requests: [TranscribeRequest] = []
    var mainThreadCalls = 0
    var cancelled = false
    func record(_ request: TranscribeRequest, onMain: Bool) { requests.append(request); if onMain { mainThreadCalls += 1 } }
    func didCancel() { cancelled = true }
}
private final class SpeechMock: Transcriber, Sendable {
    let calls = Calls()
    let longRunning: Bool
    let invalid: Bool
    init(longRunning: Bool = false, invalid: Bool = false) { self.longRunning = longRunning; self.invalid = invalid }
    func engineId() -> String { "swift-functional-mock" }
    func transcribe(request: TranscribeRequest) async throws -> [WordTiming] {
        await calls.record(request, onMain: observeMainThread())
        do { try await Task.sleep(for: longRunning ? .seconds(30) : .milliseconds(40)) }
        catch { await calls.didCancel(); throw TranscribeError.Cancelled }
        return [WordTiming(text: "hello", startFlicks: invalid ? 0 : request.startFlicks, endFlicks: request.endFlicks)]
    }
    private func observeMainThread() -> Bool { Thread.isMainThread }
}
private struct UnexpectedHostError: Error {}
private final class ThrowingSpeechMock: Transcriber, Sendable {
    func engineId() -> String { "throwing-mock" }
    func transcribe(request: TranscribeRequest) async throws -> [WordTiming] { throw UnexpectedHostError() }
}
private final class SilentListener: EngineListener, Sendable { func onEvent(batch: EngineEventBatch) {} }

@MainActor final class TranscriberTests: XCTestCase {
    private func request() -> TranscribeRequest {
        TranscribeRequest(audioPath: "/cache/generated.wav", startFlicks: 100, endFlicks: 500, locale: "en-US")
    }

    func testUnknownHostErrorsAreMappedWithoutPanickingRust() async throws {
        let engine = Engine(resourcesDirectory: "/unused", listener: SilentListener())
        try engine.registerTranscriber(transcriber: ThrowingSpeechMock())
        do {
            _ = try await engine.transcribeRange(request: request(), cancellation: TranscriptionCancellation())
            XCTFail("Expected a safe mapped error")
        } catch { guard case TranscribeError.Other = error else { return XCTFail("Unexpected error: \(error)") } }
    }

    func testRealRustCallsAsyncSwiftHostAndValidatesSourceTimes() async throws {
        let engine = Engine(resourcesDirectory: "/unused", listener: SilentListener())
        let host = SpeechMock()
        try engine.registerTranscriber(transcriber: host)
        XCTAssertEqual(engine.transcriberEngineId(), "swift-functional-mock")
        XCTAssertThrowsError(try engine.registerTranscriber(transcriber: host))
        let pending = Task { try await engine.transcribeRange(request: request(), cancellation: TranscriptionCancellation()) }
        let before = try engine.snapshot()
        let result = try await pending.value
        XCTAssertEqual(result, [WordTiming(text: "hello", startFlicks: 100, endFlicks: 500)])
        XCTAssertEqual(try engine.snapshot(), before)
        let requests = await host.calls.requests
        let onMain = await host.calls.mainThreadCalls
        XCTAssertEqual(requests, [request()]); XCTAssertEqual(onMain, 0)
        let bad = Engine(resourcesDirectory: "/unused", listener: SilentListener())
        try bad.registerTranscriber(transcriber: SpeechMock(invalid: true))
        do { _ = try await bad.transcribeRange(request: request(), cancellation: TranscriptionCancellation()); XCTFail("Expected source-time validation failure") }
        catch { guard case TranscribeError.InvalidResult = error else { return XCTFail("Unexpected error: \(error)") } }
    }

    func testExplicitCancellationCancelsTheForeignSwiftTask() async throws {
        let engine = Engine(resourcesDirectory: "/unused", listener: SilentListener())
        let host = SpeechMock(longRunning: true)
        try engine.registerTranscriber(transcriber: host)
        let cancellation = TranscriptionCancellation()
        let pending = Task {
            try await withTaskCancellationHandler {
                try await engine.transcribeRange(request: request(), cancellation: cancellation)
            } onCancel: { cancellation.cancel() }
        }
        let deadline = ContinuousClock.now + .seconds(5)
        while await host.calls.requests.isEmpty, ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(10)) }
        let requests = await host.calls.requests
        XCTAssertEqual(requests.count, 1)
        pending.cancel()
        do { _ = try await pending.value; XCTFail("Expected cancellation") }
        catch { guard case TranscribeError.Cancelled = error else { return XCTFail("Unexpected error: \(error)") } }
        while !(await host.calls.cancelled), ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(10)) }
        let cancelled = await host.calls.cancelled
        XCTAssertTrue(cancelled, "Cancelling Rust must release/cancel its Swift callback task")
    }
}
