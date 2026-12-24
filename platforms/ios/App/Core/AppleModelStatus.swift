import Foundation
import FoundationModels

/// Apple 端侧模型（FoundationModels）此刻能不能用，以及给用户看的解释。
enum AppleModelStatus: String, Equatable {
    case available
    /// 这台设备不支持 Apple 智能
    case deviceNotEligible
    /// 设备支持，但用户没在系统设置里打开 Apple 智能
    case appleIntelligenceNotEnabled
    /// 模型还在下载 / 准备
    case modelNotReady
    case unknown

    init(_ availability: SystemLanguageModel.Availability) {
        switch availability {
        case .available:
            self = .available
        case .unavailable(let reason):
            switch reason {
            case .deviceNotEligible: self = .deviceNotEligible
            case .appleIntelligenceNotEnabled: self = .appleIntelligenceNotEnabled
            case .modelNotReady: self = .modelNotReady
            @unknown default: self = .unknown
            }
        @unknown default:
            self = .unknown
        }
    }

    static func current() -> AppleModelStatus {
        AppleModelStatus(SystemLanguageModel.default.availability)
    }

    var isAvailable: Bool { self == .available }

    var title: String {
        switch self {
        case .available: return "可用"
        case .deviceNotEligible: return "这台设备用不了"
        case .appleIntelligenceNotEnabled: return "Apple 智能还没打开"
        case .modelNotReady: return "模型还没准备好"
        case .unknown: return "暂时无法判断"
        }
    }

    var explanation: String {
        switch self {
        case .available:
            return "模型已经就绪，选词在这台 iPhone 上完成，不需要下载，也不联网。"
        case .deviceNotEligible:
            return "这台设备（或所在的国家和地区）暂未向第三方应用开放 Apple 端侧模型。已经下载并选中了本地模型的话，键盘会自动改用它；否则按词频和规则选词。"
        case .appleIntelligenceNotEnabled:
            return "这台设备支持，但 Apple 智能还没有打开。到「设置」→「Apple 智能与 Siri」里打开，回到这里会自动更新。在此之前键盘改用已下载的本地模型；没有本地模型就按词频和规则选词。"
        case .modelNotReady:
            return "系统正在下载或准备模型，连着 Wi-Fi 和电源时通常几分钟就好。准备好之前键盘改用已下载的本地模型（没有就按词频和规则选词），这里会自动更新。"
        case .unknown:
            return "系统没有给出明确的状态。键盘每次出现时会再检查一次；不可用时改用已下载并选中的本地模型，没有就按词频和规则选词。"
        }
    }

    /// 选了 Apple 端侧模型、它却用不上时的提醒：首页「AI 选词路线」的标题和说明。
    /// 能用时是 nil；`unknown` 也是 nil：刚打开 App、还没查完时就是它，不能先闪一下「不可用」。
    /// `hasLocalModel`：有没有本地模型可以顶上（和键盘的回退规则一致）
    func routeNotice(hasLocalModel: Bool) -> (title: String, detail: String)? {
        let title: String
        let reason: String
        switch self {
        case .available, .unknown:
            return nil
        case .deviceNotEligible:
            title = "Apple 端侧模型不可用"
            reason = "这台设备或所在地区暂不支持。"
        case .appleIntelligenceNotEnabled:
            title = "Apple 端侧模型不可用"
            reason = "Apple 智能还没有打开，可到系统设置里打开。"
        case .modelNotReady:
            title = "Apple 端侧模型准备中"
            reason = "系统正在准备模型，就绪后自动启用。"
        }
        let fallback = hasLocalModel
            ? "键盘会改用已下载的本地模型。"
            : "键盘只按词频和规则选词，建议改用本地模型。"
        return (title, reason + fallback)
    }

    /// 语音输入页「AI 整理语音结果」开关下的状态说明（结合本地模型与离线规则回退链）。
    func voicePolishSubtitle(hasLocalModel: Bool) -> String {
        switch self {
        case .available:
            return "优先用 Apple 端侧模型去掉口头禅、按改口保留最终说法，约多等 1 秒；改动过大时自动保底"
        case .appleIntelligenceNotEnabled:
            if hasLocalModel {
                return "当前使用已下载的本地模型与离线规则整理（去口头禅、口吃、改口与补标点）；也可在「设置 › Apple 智能与 Siri」开启 Apple 智能"
            }
            return "当前使用内置离线规则整理（去口头禅、口吃和常见改口）；下载本地模型或在系统设置开启 Apple 智能后可进一步增强效果"
        case .modelNotReady:
            if hasLocalModel {
                return "Apple 端侧模型准备中，当前先用已下载的本地模型与离线规则整理，就绪后自动切换"
            }
            return "Apple 端侧模型准备中，当前先用内置离线规则整理，就绪后自动切换"
        case .deviceNotEligible:
            if hasLocalModel {
                return "当前使用已下载的本地模型与离线规则整理（去口头禅、口吃、改口与补标点），完全离线，改动过大时自动保底"
            }
            return "当前使用内置离线规则整理（去口头禅、口吃和常见改口）；在「AI 选词」下载本地模型后可进一步增强标点与整理效果"
        case .unknown:
            if hasLocalModel {
                return "支持本地模型与离线规则整理，正在检测 Apple 端侧模型可用状态"
            }
            return "支持内置离线规则整理，正在检测 Apple 端侧模型可用状态"
        }
    }

    var voicePolishSubtitle: String {
        voicePolishSubtitle(hasLocalModel: false)
    }
}

@MainActor
final class AppleModelMonitor: ObservableObject {
    @Published private(set) var status: AppleModelStatus

    private let read: (() -> AppleModelStatus)?
    private var refreshTask: Task<Void, Never>?

    init(read: @escaping () -> AppleModelStatus = AppleModelStatus.current) {
        self.read = read
        status = read()
    }

    private init(initialStatus: AppleModelStatus) {
        self.read = nil
        self.status = initialStatus
    }

    /// 正式运行用：不在主线程同步访问 `SystemLanguageModel.default.availability`（守护进程休眠时会 XPC 卡住主线程 0.5–1.5s）
    static func live() -> AppleModelMonitor {
        let monitor = AppleModelMonitor(initialStatus: .unknown)
        monitor.refresh()
        return monitor
    }

    func refresh() {
        if let read {
            let next = read()
            if next != status { status = next }
            return
        }
        refreshTask?.cancel()
        refreshTask = Task { @MainActor [weak self] in
            let next = await Task.detached(priority: .utility) {
                AppleModelStatus.current()
            }.value
            guard let self, !Task.isCancelled else { return }
            if next != self.status {
                self.status = next
            }
        }
    }
}
