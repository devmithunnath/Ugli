import UgliCore
import Foundation
import XCTest

final class UgliCoreTests: XCTestCase {
    func testCallsRustAndReturnsCargoPackageVersion() throws {
        let expected = try XCTUnwrap(ProcessInfo.processInfo.environment["UGLI_EXPECTED_CORE_VERSION"])
        XCTAssertFalse(expected.isEmpty)
        // This invokes generated UniFFI code, including its ABI checksum, and
        // lifts the actual Rust-owned string. No Swift stub supplies this value.
        XCTAssertEqual(coreVersion(), expected)
    }

    func testRepeatedCallsLiftAndFreeRustStrings() {
        let expected = coreVersion()
        for _ in 0..<1000 {
            XCTAssertEqual(coreVersion(), expected)
        }
    }

    func testEditingDnaUniFfiRoundTrip() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("ugli-dna-swift-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let initialJson = try editingDnaLoadJson(directory: dir.path)
        XCTAssertTrue(initialJson.contains("\"schemaVersion\":2"))
        XCTAssertTrue(initialJson.contains("\"reels_9x16\""))

        let updatedJson = try editingDnaUpdateBrandKitJson(
            directory: dir.path,
            patchJson: "{\"displayName\":\"Mithun\",\"primaryAccentHex\":\"#ff5500\"}"
        )
        XCTAssertTrue(updatedJson.contains("\"displayName\":\"Mithun\""))
        XCTAssertTrue(updatedJson.contains("\"primaryAccentHex\":\"#FF5500\""))

        _ = try editingDnaPinRuleJson(
            directory: dir.path,
            requestJson: "{\"scopePlaybookId\":\"reels_9x16\",\"preferenceKey\":\"default_music_gain_db\",\"summary\":\"Keep Reels music soft\",\"preferences\":{\"defaultMusicGainDb\":-21.0}}"
        )

        let resolvedJson = try editingDnaResolveEffectiveStyleJson(
            directory: dir.path,
            projectContextJson: "{\"canvas\":\"Vertical9x16\",\"isPortrait\":true}",
            projectOverrideJson: nil
        )
        XCTAssertTrue(resolvedJson.contains("\"matchedPlaybookId\":\"reels_9x16\""))
        XCTAssertTrue(resolvedJson.contains("-21.0"))

        let exported = try editingDnaExportUglistyle(
            directory: dir.path,
            playbookId: "reels_9x16",
            includeBrandKit: false
        )
        XCTAssertTrue(exported.contains("\"format\": \"uglistyle\""))
        XCTAssertFalse(exported.contains("Mithun"))

        let resetJson = try editingDnaReset(directory: dir.path)
        XCTAssertFalse(resetJson.contains("Mithun"))
    }
}

final class ModelRecordTests: XCTestCase {
    private let sourceID = "018f1111-2222-7333-8444-555555555555"
    private let date = "2026-11-18T12:00:00+00:00"
    private let exactTick: Int64 = 9_007_199_254_740_993

    func testConstructAndReadProject() {
        let value = ProjectRecord(id: "project", name: "Demo", createdAt: date, formatVersion: 1,
                                  rulebookId: "balanced", canvas: .legacy, recordingLayouts: [], sourceIds: [sourceID],
                                  timedTexts: [], aiCostTotalUsd: 0)
        XCTAssertEqual(value.name, "Demo")
        XCTAssertEqual(value.sourceIds, [sourceID])
        XCTAssertEqual(value.formatVersion, 1)
    }

    func testConstructAndReadSource() {
        let value = SourceRecord(id: sourceID, order: 0, path: "/tmp/clip.mov",
                                 fingerprintSizeBytes: 512, fingerprintModifiedAt: date,
                                 fingerprintDurationFlicks: exactTick, durationFlicks: exactTick,
                                 frameRateNum: 30000, frameRateDen: 1001, width: 1920, height: 1080,
                                 displayWidth: 1920, displayHeight: 1080, rotationDegrees: 0,
                                 mirrored: false, pixelAspectNum: 1, pixelAspectDen: 1, isHdr: false,
                                 orientationWarning: nil, framing: SourceFraming(mode: .fit, offsetX: 0, offsetY: 0, rotationOverride: 0),
                                 hasAudio: true, creationTime: nil, variableFrameRate: false)
        XCTAssertEqual(value.durationFlicks, exactTick)
        XCTAssertEqual(value.frameRateDen, 1001)
        XCTAssertTrue(value.hasAudio)
        XCTAssertNil(value.creationTime)
    }

    func testConstructAndReadPieceIncludingFailure() {
        let value = PieceRecord(sourceId: sourceID, sourceOrder: 0, pieceIndex: 1,
                                ownedStartFlicks: 10, ownedEndFlicks: 20,
                                paddedStartFlicks: 0, paddedEndFlicks: 30,
                                status: .failed(reason: "Retry later"), attempts: 2)
        XCTAssertEqual(value.pieceIndex, 1)
        XCTAssertEqual(value.status, .failed(reason: "Retry later"))
        XCTAssertEqual(value.attempts, 2)
    }

    func testConstructAndReadWordWithExactFlicks() {
        let value = WordRecord(text: "Hello!", norm: "hello", startFlicks: exactTick,
                               endFlicks: exactTick + 2, sourceId: sourceID,
                               pieceSourceOrder: 0, pieceIndex: 1)
        XCTAssertEqual(value.norm, "hello")
        XCTAssertEqual(value.startFlicks, exactTick)
        XCTAssertEqual(value.endFlicks - value.startFlicks, 2)
    }

    func testConstructAndReadSentence() {
        let value = SentenceRecord(number: 1, sourceId: sourceID, wordStart: 0, wordEnd: 3,
                                   startFlicks: 10, endFlicks: 30)
        XCTAssertEqual(value.sourceId, sourceID)
        XCTAssertEqual(value.wordEnd, 3)
        XCTAssertEqual(value.number, 1)
    }

    func testConstructAndReadEveryCutDecisionField() {
        let value = CutRecord(id: "cut", sourceId: sourceID, startFlicks: 10, endFlicks: 20,
                              reason: .possibleFiller, origin: .ai, confidence: .unsure,
                              status: .undone, locked: true, userEdited: true,
                              note: "Keep this", promptVersion: "v1",
                              retainedContext: KeptRecord(sourceId: sourceID, startFlicks: 30, endFlicks: 40))
        XCTAssertEqual(value.reason, .possibleFiller)
        XCTAssertEqual(value.status, .undone)
        XCTAssertTrue(value.locked && value.userEdited)
        XCTAssertEqual(value.note, "Keep this")
        XCTAssertEqual(value.promptVersion, "v1")
        XCTAssertEqual(value.retainedContext?.sourceId, sourceID)
        XCTAssertEqual(value.retainedContext?.startFlicks, 30)
        XCTAssertEqual(value.retainedContext?.endFlicks, 40)
    }
}
