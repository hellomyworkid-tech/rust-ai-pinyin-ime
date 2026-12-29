import XCTest

final class SyncLegacyKeyTests: XCTestCase {
    /// 与 Windows 端 `sync.rs::legacy_uuid` 的基准值一致：两端迁移同一个旧 key 必须得到同一个 UUID
    func testLegacyKeyUUIDMatchesWindows() {
        XCTAssertEqual(SyncEngine.legacyKeyUUID("phrase-1797833408515-2").uuidString,
                       "63876945-27BF-54E5-83EF-EE44BA4CE158")
        XCTAssertEqual(SyncEngine.legacyKeyUUID("clip-1797834666556-4").uuidString,
                       "E6EBA210-1307-57DA-977B-B8F99D9B8F3F")
        XCTAssertTrue(SyncEngine.isUUIDKey("63876945-27BF-54E5-83EF-EE44BA4CE158"))
        XCTAssertFalse(SyncEngine.isUUIDKey("phrase-1797833408515-2"))
    }

    /// 回归：Windows 旧版用非 UUID key 上传的常用语，iOS 同步不能把它当成本机删除写成墓碑。
    func testLegacyRemotePhraseIsNotTombstoned() {
        let legacy = SyncItem(key: "phrase-1797833408515-2", updatedAt: 100, text: "你好", alias: nil)
        // 旧版 iOS 的基线可能把这条记成「本机存在」，但本机实际从未落盘
        let base = SyncEngine.uuidOnlyBaseline([legacy])
        let normalized = SyncEngine.normalizeLegacyKeys([legacy])
        XCTAssertTrue(normalized.changed)
        let merged = SyncJSON.mergeCollection(base: base, local: [], remote: normalized.items,
                                              now: 200, maxItems: 200, remoteMissing: false)
        let live = merged.items.filter { !$0.deleted }
        XCTAssertEqual(live.count, 1)
        XCTAssertEqual(live.first?.key, SyncEngine.legacyKeyUUID("phrase-1797833408515-2").uuidString)
        XCTAssertEqual(live.first?.text, "你好")
        XCTAssertTrue(merged.items.allSatisfy { !$0.deleted })
        XCTAssertTrue(merged.localChanged)
    }

    /// 旧 key 的墓碑与迁移后的新 UUID 同时存在时，保留未删除的新条目
    func testLegacyTombstoneDoesNotShadowMigratedLiveItem() {
        let uuidKey = SyncEngine.legacyKeyUUID("phrase-1797833408515-2").uuidString
        let live = SyncItem(key: uuidKey, updatedAt: 300, text: "你好", alias: nil)
        let tombstone = SyncItem(key: "phrase-1797833408515-2", updatedAt: 400, deleted: true)
        let normalized = SyncEngine.normalizeLegacyKeys([tombstone, live])
        XCTAssertEqual(normalized.items.count, 1)
        XCTAssertFalse(normalized.items[0].deleted)
        XCTAssertEqual(normalized.items[0].key, uuidKey)
    }
}
