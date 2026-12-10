@testable import UgliCore
import Foundation
import XCTest

@MainActor final class EngineEventTests: XCTestCase {
    private func batch(_ sequence: UInt64, revision: UInt64? = nil, session: String = "session") -> EngineEventBatch {
        EngineEventBatch(projectId: "project", sessionId: session, sequence: sequence,
                         revision: revision ?? sequence, kind: .notification, events: [],
                         history: HistoryInfo(canUndo: false, canRedo: false, undoLabel: nil, redoLabel: nil,
                                              undoDisabledReason: nil, initialProcessingActive: false, latestTransactionId: nil))
    }

    func testRealRustBackgroundCallbacksArriveOnMainActorInOrder() async {
        let done = expectation(description: "100 callbacks")
        let listener = OrderedEngineListener()
        var sequences: [UInt64] = []
        let consumer = EngineEventConsumer(listener: listener, projectID: "test-project", sessionID: "test-session", apply: { event in
            MainActor.assertIsolated()
            XCTAssertTrue(Thread.isMainThread)
            XCTAssertEqual(event.kind, .initialBaseAmendment)
            XCTAssertTrue(event.history.canRedo)
            XCTAssertEqual(event.history.redoLabel, "Restore footage")
            sequences.append(event.sequence)
            if sequences.count == 100 { done.fulfill() }
        }, requestSnapshot: { XCTFail("Unexpected gap") })
        await Task.detached { exerciseEventCallback(listener: listener, count: 100) }.value
        await fulfillment(of: [done], timeout: 5)
        XCTAssertEqual(sequences, Array(1...100))
        XCTAssertEqual(consumer.revision, 100)
        consumer.stop(); listener.finish()
    }

    func testBoundedOverflowRequestsSnapshotOnceWithoutApplyingPartialHistory() async {
        let done = expectation(description: "resync")
        let listener = OrderedEngineListener(capacity: 2)
        // Deliberately overflow before starting the MainActor consumer.
        for sequence in 1...8 { listener.onEvent(batch: batch(UInt64(sequence))) }
        var requests = 0
        let consumer = EngineEventConsumer(listener: listener, projectID: "project", sessionID: "session",
                                           apply: { _ in XCTFail("Cannot apply a gapped projection") },
                                           requestSnapshot: { requests += 1; done.fulfill() })
        await fulfillment(of: [done], timeout: 5)
        XCTAssertTrue(consumer.needsSnapshot)
        XCTAssertEqual(requests, 1)
        XCTAssertEqual(consumer.sequence, 0)
        consumer.stop(); listener.finish()
    }

    func testSnapshotResumeRejectsStaleSessionAndDuplicateDelivery() async {
        let done = expectation(description: "new revision")
        let listener = OrderedEngineListener()
        var sequences: [UInt64] = []
        let consumer = EngineEventConsumer(listener: listener, projectID: "project", sessionID: "session", apply: { event in
            sequences.append(event.sequence); done.fulfill()
        }, requestSnapshot: { XCTFail("Unexpected gap") })
        consumer.resumeAfterSnapshot(sequence: 8, revision: 5)
        listener.onEvent(batch: batch(9, revision: 6, session: "closed-session"))
        listener.onEvent(batch: batch(8, revision: 5))
        listener.onEvent(batch: batch(9, revision: 6))
        await fulfillment(of: [done], timeout: 5)
        XCTAssertEqual(sequences, [9])
        XCTAssertEqual(consumer.revision, 6)
        consumer.stop(); listener.finish()
    }

    func testRegressingRevisionRequiresSnapshot() async {
        let done = expectation(description: "stale revision")
        let listener = OrderedEngineListener()
        let consumer = EngineEventConsumer(listener: listener, projectID: "project", sessionID: "session", sequence: 3, revision: 4,
                                           apply: { _ in XCTFail("Stale state must not replace current state") },
                                           requestSnapshot: { done.fulfill() })
        listener.onEvent(batch: batch(4, revision: 3))
        await fulfillment(of: [done], timeout: 5)
        XCTAssertTrue(consumer.needsSnapshot)
        consumer.stop(); listener.finish()
    }
}
