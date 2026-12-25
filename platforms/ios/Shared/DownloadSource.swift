import Foundation

/// 下载源：词库、语言模型和本地模型从哪里下（iPhone 和 Mac 共用这份定义）。
/// 两边是同一份文件，下完都要核对大小和 SHA-256，对不上就丢弃，所以选哪个都不影响装进来的内容。
enum DownloadSource: String, Codable, CaseIterable, Identifiable {
    /// 原站：GitHub、Hugging Face
    case original
    /// 镜像站：给访问原站很慢或连不上的网络用，具体地址见 DownloadMirror
    case mirror

    var id: String { rawValue }

    var title: String {
        switch self {
        case .original: return "原站"
        case .mirror: return "镜像站"
        }
    }

    /// 放在下载源选项下面的一句说明；已经在用镜像站时不用再提
    var hint: String? {
        switch self {
        case .original: return "下载较慢或连不上时，可将下载源改为镜像站。"
        case .mirror: return nil
        }
    }
}
