import Foundation

/// macOS 输入法的数据目录布局（默认位于 ~/Library/Application Support/AIPinyin/）。
struct AppPaths: Equatable {
    let rootDirectory: URL

    static let shared: AppPaths = {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support")
        return AppPaths(rootDirectory: base.appendingPathComponent("AIPinyin", isDirectory: true))
    }()

    var lexiconDirectory: URL { rootDirectory.appendingPathComponent("Lexicon", isDirectory: true) }
    var modelsDirectory: URL { rootDirectory.appendingPathComponent("Models", isDirectory: true) }
    var stagingDirectory: URL { rootDirectory.appendingPathComponent("Staging", isDirectory: true) }
    var settingsURL: URL { rootDirectory.appendingPathComponent("settings.json") }
    var userDictURL: URL { rootDirectory.appendingPathComponent("user_dict.json") }

    func ensureDirectoriesExist() {
        let fm = FileManager.default
        for dir in [rootDirectory, lexiconDirectory, modelsDirectory, stagingDirectory] {
            try? fm.createDirectory(at: dir, withIntermediateDirectories: true)
        }
    }
}
