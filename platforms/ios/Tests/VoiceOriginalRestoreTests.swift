import XCTest

/// 「还原原文」前的核对，以及核对通过后删掉的正好是上屏的那段
final class VoiceOriginalRestoreTests: XCTestCase {
    /// 每句内容不同，免得靠重复的文字蒙对
    private func passage(_ count: Int) -> String {
        String((0..<count).lazy.map { "第\($0)句说了😀事，" }.joined().prefix(count))
    }

    private func deletions(_ committed: String, _ context: String?) -> Int? {
        VoiceOriginalRestore.deletionCount(committed: committed, contextBefore: context)
    }

    func testFullMatch() {
        for count in [1, 27, 844, 1008] {
            XCTAssertEqual(deletions(passage(count), passage(count)), count)
            XCTAssertEqual(deletions(passage(count), "原有的一句。\n" + passage(count)), count)
        }
    }

    func testTruncatedContextStillCountsTheWholeCommittedText() {
        let committed = passage(1008)
        XCTAssertEqual(deletions(committed, String(committed.suffix(500))), 1008)
    }

    func testTextThatDiffersIsRefused() {
        let committed = passage(1008)
        let tail = String(committed.suffix(500))
        XCTAssertNil(deletions(committed, String(tail.dropLast())), "末尾删过字")
        XCTAssertNil(deletions(committed, tail + "。"), "末尾加过字")
        XCTAssertNil(deletions(committed, "改" + tail.dropFirst()), "看得见的第一个字变了")
        XCTAssertNil(deletions(committed, "改" + committed.dropFirst()), "上文够长时仍要整段吻合")
        XCTAssertNil(deletions(committed, String(repeating: "别的话", count: 200)))
    }

    func testContextBelowTheMinimumIsRefused() {
        let minimum = VoiceOriginalRestore.minimumPartialContext
        let committed = passage(1008)
        XCTAssertNil(deletions(committed, String(committed.suffix(minimum - 1))))
        XCTAssertEqual(deletions(committed, String(committed.suffix(minimum))), 1008)
        XCTAssertNil(deletions(passage(60), String(passage(60).suffix(59))), "上屏的文字本来就短：要整段吻合")
    }

    func testCutInsideAnEmoji() {
        let tail = passage(300)
        let committed = passage(700) + "👨‍👩‍👧" + tail
        let units = Array(committed.utf16)
        let familyStart = units.count - tail.utf16.count - 8
        for cut in familyStart...(familyStart + 8) {
            let slice = Array(units[cut...])
            XCTAssertEqual(deletions(committed, String(decoding: slice, as: UTF16.self)), 1001, "半个变成替换符")
            XCTAssertEqual(deletions(committed, NSString(characters: slice, length: slice.count) as String), 1001, "原样的半个")
        }
    }

    func testPartialContextIsRefusedOnceTheHostChangedSomething() {
        // 上屏以后宿主那边动过文字或光标：看不见的前半段可能被改过，只凭末尾不再算数；整段都看得见的照常
        let committed = passage(1008)
        let tail = String(committed.suffix(500))
        XCTAssertNil(VoiceOriginalRestore.deletionCount(committed: committed, contextBefore: tail, allowPartial: false))
        XCTAssertEqual(VoiceOriginalRestore.deletionCount(committed: committed, contextBefore: tail, allowPartial: true), 1008)
        XCTAssertEqual(VoiceOriginalRestore.deletionCount(committed: committed, contextBefore: "前面的话" + committed,
                                                          allowPartial: false), 1008)
    }

    func testEmptyAndMissingContext() {
        XCTAssertNil(deletions(passage(1008), nil))
        XCTAssertNil(deletions(passage(1008), ""))
        XCTAssertNil(deletions("", "你好"))
    }

    func testDeletionRemovesExactlyTheCommittedText() throws {
        for committed in [passage(27), passage(1008), passage(600) + "👨‍👩‍👧🇨🇳👍🏽" + passage(499)] {
            let output = RecordingTextOutput()
            output.contextWindow = 500
            output.hostText = "原有的话👍🏽" + committed
            let count = try XCTUnwrap(deletions(committed, output.documentContextBeforeInput))
            for _ in 0..<count { output.deleteBackward() }
            XCTAssertEqual(output.hostText, "原有的话👍🏽")
        }
    }
}
