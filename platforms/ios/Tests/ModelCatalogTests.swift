import XCTest

final class ModelCatalogTests: XCTestCase {
    func testFindByID() {
        XCTAssertEqual(ModelCatalog.find("qwen2.5-0.5b-2026.12.26")?.fileName, "qwen2.5-0.5b-instruct-ime-2026.12.26.gguf")
        XCTAssertEqual(ModelCatalog.find("qwen3-0.6b-q4km")?.fileName, "Qwen3-0.6B-Q4_K_M.gguf")
    }

    /// 以前下载的文件归在现在的模型名下
    func testEarlierFilesBelongToTheCurrentModel() {
        let current = ModelCatalog.find("qwen2.5-0.5b-2026.12.26")
        XCTAssertNotNil(current)
        XCTAssertEqual(current?.earlierFiles, [
            .init(id: "qwen2.5-0.5b-2026.12.23", fileName: "qwen2.5-0.5b-instruct-ime-2026.12.23.gguf", bytes: 374_176_224,
                  residentMiB: 55, voicePolishMiB: 32),
            .init(id: "qwen2.5-0.5b-q4km", fileName: "qwen2.5-0.5b-instruct-q4_k_m.gguf", bytes: 491_400_032,
                  residentMiB: 55, voicePolishMiB: 32),
        ])
        for file in current?.earlierFiles ?? [] {
            XCTAssertEqual(ModelCatalog.find(file.id), current)
            XCTAssertEqual(ModelCatalog.currentID(file.id), "qwen2.5-0.5b-2026.12.26")
            XCTAssertEqual(ModelCatalog.model(forFile: file.fileName), current)
        }
        XCTAssertEqual(ModelCatalog.model(forFile: "qwen2.5-0.5b-instruct-ime-2026.12.26.gguf"), current)
        XCTAssertNil(ModelCatalog.model(forFile: "别的文件.gguf"))
        XCTAssertEqual(ModelCatalog.currentID("qwen3-0.6b-q4km"), "qwen3-0.6b-q4km")
        XCTAssertEqual(ModelCatalog.currentID("没有这个模型"), "没有这个模型")
        XCTAssertNil(ModelCatalog.currentID(nil))
    }

    /// 键盘用哪个文件：这一版优先，没装好用旧版，大小不对的都不算
    func testInstalledFilePrefersTheCurrentVersion() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("models-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let model = LocalModel(id: "new", title: "", fileName: "new.gguf", downloadURL: URL(string: "https://example.com/new.gguf")!,
                               bytes: 10, residentMiB: 10, note: "",
                               earlierFiles: [.init(id: "old", fileName: "old.gguf", bytes: 20)])
        func write(_ name: String, _ size: Int) throws { try Data(count: size).write(to: directory.appendingPathComponent(name)) }

        XCTAssertNil(model.installedURL(in: nil))
        XCTAssertNil(model.installedURL(in: directory))
        try write("old.gguf", 19)
        XCTAssertNil(model.installedURL(in: directory))
        try write("old.gguf", 20)
        XCTAssertEqual(model.installedURL(in: directory)?.lastPathComponent, "old.gguf")
        try write("new.gguf", 9)
        XCTAssertEqual(model.installedURL(in: directory)?.lastPathComponent, "old.gguf")
        try write("new.gguf", 10)
        XCTAssertEqual(model.installedURL(in: directory)?.lastPathComponent, "new.gguf")
    }

    func testFindUnknownOrNil() {
        XCTAssertNil(ModelCatalog.find(nil))
        XCTAssertNil(ModelCatalog.find("没有这个模型"))
        XCTAssertNil(ModelCatalog.find(""))
    }

    func testCatalogEntriesAreConsistent() {
        let all = ModelCatalog.all
        XCTAssertFalse(all.isEmpty)
        let ids = all.map(\.id) + all.flatMap(\.earlierFiles).map(\.id)
        let names = all.map(\.fileName) + all.flatMap(\.earlierFiles).map(\.fileName)
        XCTAssertEqual(Set(ids).count, ids.count, "id 重复")
        XCTAssertEqual(Set(names).count, names.count, "文件名重复，两个模型会互相覆盖")
        for model in all {
            XCTAssertGreaterThan(model.bytes, 0)
            XCTAssertGreaterThan(model.residentMiB, 0)
            XCTAssertEqual(model.downloadURL.scheme, "https", "\(model.id) 必须走 https")
            XCTAssertTrue(model.fileName.hasSuffix(".gguf"))
            XCTAssertFalse(model.fileName.contains("/"))
            XCTAssertFalse(model.fileName.hasSuffix(".part"), "键盘只认正式文件名")
        }
    }

    /// 打包脚本生成过发布包时（build/local-model-release/<版本>/manifest.json），目录里的数要和它一致
    func testCatalogMatchesThePackagedManifestWhenPresent() throws {
        let model = ModelCatalog.all[0]
        let version = model.id.replacingOccurrences(of: "qwen2.5-0.5b-", with: "")
        let manifest = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("build/local-model-release/\(version)/manifest.json")
        guard let data = try? Data(contentsOf: manifest) else {
            throw XCTSkip("没有 \(manifest.path)，先运行 scripts/package-local-model.sh \(version)")
        }
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(json["file"] as? String, model.fileName)
        XCTAssertEqual(json["bytes"] as? Int64, model.bytes)
        XCTAssertEqual(json["sha256"] as? String, model.sha256)
    }

    func testSelectionPolicy() {
        // 下完第一个自动选上，已经选了别的就不动
        XCTAssertEqual(ModelSelectionPolicy.afterDownload(current: nil, completed: "a"), "a")
        XCTAssertEqual(ModelSelectionPolicy.afterDownload(current: "b", completed: "a"), "b")
        // 删掉选中的：换一个已下载的，没有了就清空；删别的不动
        XCTAssertEqual(ModelSelectionPolicy.afterRemoval(current: "a", removed: "a", downloaded: ["a", "b"]), "b")
        XCTAssertNil(ModelSelectionPolicy.afterRemoval(current: "a", removed: "a", downloaded: ["a"]))
        XCTAssertEqual(ModelSelectionPolicy.afterRemoval(current: "b", removed: "a", downloaded: ["b"]), "b")
        XCTAssertNil(ModelSelectionPolicy.afterRemoval(current: nil, removed: "a", downloaded: ["b"]))
    }
}
