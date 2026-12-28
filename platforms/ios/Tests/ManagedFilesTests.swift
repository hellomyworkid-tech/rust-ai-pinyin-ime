import XCTest

final class ManagedFilesTests: XCTestCase {
    func testSandboxAndCRUD() throws {
        let fm = FileManager.default
        let base = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? fm.removeItem(at: base) }
        let files = try ManagedFiles(root: base.appendingPathComponent("group"))
        try files.mkdir("词库")
        let path = "词库/样例.json"
        try files.write(path, data: Data("{}".utf8), replace: false)
        let contents = try files.list("词库")
        XCTAssertEqual(contents.first?.name, "样例.json")
        let original = try files.read(path)
        XCTAssertEqual(original, Data("{}".utf8))
        XCTAssertThrowsError(try files.write(path, data: Data("[]".utf8), replace: false))
        XCTAssertThrowsError(try files.write(path, data: Data("broken".utf8), replace: true))
        XCTAssertThrowsError(try files.write("user_dict.json", data: Data("{}".utf8), replace: true))
        try files.write(path, data: Data("[]".utf8), replace: true)
        let edited = try files.read(path)
        XCTAssertEqual(edited, Data("[]".utf8))
        try fm.createSymbolicLink(at: files.root.appendingPathComponent("escape"), withDestinationURL: base)
        for invalid in ["../x", "/x", "词库/../x", "a\\b", "escape/x", "escape", "", "a\u{0}b"] {
            XCTAssertThrowsError(try files.resolve(invalid, creating: true))
        }
        XCTAssertThrowsError(try files.delete(""))
        try files.delete(path)
        let remaining = try files.list("词库")
        XCTAssertTrue(remaining.isEmpty)
    }

    func testRustRecordRoundTrip() throws {
        let data = Data(#"{"records":{"ci\t词":{"text":"词","code_key":"ci","dynamic_score":5.0,"last_updated_secs":1740000000,"commit_count":4,"last_seq":8,"explicit_count":1,"syllable_code":"ci","manual":true}},"custom_words":{"ci":["词"]},"user_bigrams":{"前\t词":2.0},"decay_lambda":0.0000011,"next_seq":8,"context_choices":{"前\tci":{"text":"词","seq":8}}}"#.utf8)
        let dict = try JSONDecoder().decode(UserDictionary.self, from: data)
        XCTAssertEqual(dict.manualCount, 1)
        let restored = try JSONDecoder().decode(UserDictionary.self, from: JSONEncoder().encode(dict))
        XCTAssertEqual(restored, dict)
    }
}
