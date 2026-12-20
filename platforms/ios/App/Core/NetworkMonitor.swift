import Foundation
import Network
import Combine

/// 当前网络是否可用及是否按流量计费（蜂窝网络、个人热点），下载大文件前要提醒用户，
/// 并在从断网或蜂窝切回 Wi‑Fi 时触发完整词库自动下载。
@MainActor
final class NetworkMonitor: ObservableObject, NetworkConditions {
    @Published private(set) var isExpensive = false
    @Published private(set) var isConnected = true
    /// 路径状态原子更新完成后发布（避免 @Published willSet 时机读到旧属性或双字段更新中间态）
    let pathChanged = PassthroughSubject<(isExpensive: Bool, isConnected: Bool), Never>()

    private let monitor = NWPathMonitor()

    /// forceExpensive：调试/单测用，固定为蜂窝状态且不启动真实路径监听；
    /// forceOffline：单测用，固定为断网状态且不启动真实路径监听。
    init(forceExpensive: Bool = false, forceOffline: Bool = false) {
        if forceExpensive || forceOffline {
            isExpensive = forceExpensive
            isConnected = !forceOffline
            return
        }
        monitor.pathUpdateHandler = { [weak self] path in
            let expensive = path.isExpensive
            let connected = path.status == .satisfied
            Task { @MainActor in
                self?.applyPath(isExpensive: expensive, isConnected: connected)
            }
        }
        monitor.start(queue: DispatchQueue(label: "com.zengji.aipinyin.network-path"))
    }

    private func applyPath(isExpensive expensive: Bool, isConnected connected: Bool) {
        guard self.isExpensive != expensive || self.isConnected != connected else { return }
        self.isExpensive = expensive
        self.isConnected = connected
        pathChanged.send((isExpensive: expensive, isConnected: connected))
    }

    /// 供单元测试模拟断网 / 蜂窝 / Wi‑Fi 切换
    func simulatePathChange(isExpensive: Bool, isConnected: Bool) {
        applyPath(isExpensive: isExpensive, isConnected: isConnected)
    }

    deinit { monitor.cancel() }
}
