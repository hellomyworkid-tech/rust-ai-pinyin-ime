import Foundation

/// 「正在下载」的标记。键盘和 App 是两个进程，键盘看不到下载进行到哪一步：
/// App 开始下载词库或模型时，在文件要装进的目录里放一个空文件，下完、暂停、取消、失败时删掉。
/// 键盘看到它就知道用户已经在更新了，不再提示。
enum DownloadMarker {
    /// 用户在多任务界面划掉 App 时，系统会中止下载，App 来不及删标记。所以放了一天以上的不算
    static let lifetime: TimeInterval = 24 * 3600

    static func url(for fileName: String, in directory: URL) -> URL {
        directory.appendingPathComponent(fileName + ".downloading")
    }

    static func exists(for fileName: String, in directory: URL, now: Date = Date()) -> Bool {
        let path = url(for: fileName, in: directory).path
        guard let created = try? FileManager.default.attributesOfItem(atPath: path)[.modificationDate] as? Date else {
            return false
        }
        return now.timeIntervalSince(created) < lifetime
    }

    static func set(_ downloading: Bool, for fileName: String, in directory: URL) {
        let marker = url(for: fileName, in: directory)
        if downloading {
            try? Data().write(to: marker)
        } else {
            try? FileManager.default.removeItem(at: marker)
        }
    }
}
