import Foundation
import Darwin

/// settings.json 原子替换会更换 inode，因此监听父目录，过滤无关写入。
final class SettingsWatcher {
    private let source: DispatchSourceFileSystemObject
    init?(_ change: @escaping @MainActor () -> Void) {
        guard AppGroup.hasSharedContainer, let directory = AppGroup.sharedDirectory,
              let url = AppGroup.settingsURL else { return nil }
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let fd = open(directory.path, O_EVTONLY)
        guard fd >= 0 else { return nil }
        source = DispatchSource.makeFileSystemObjectSource(fileDescriptor: fd, eventMask: .write, queue: .main)
        func stamp() -> Date? {
            (try? FileManager.default.attributesOfItem(atPath: url.path)[.modificationDate]) as? Date
        }
        var previous = stamp()
        source.setEventHandler {
            guard let date = stamp(), date != previous else { return }
            previous = date
            Task { @MainActor in change() }
        }
        source.setCancelHandler { close(fd) }
        source.resume()
    }
    deinit { source.cancel() }
}
