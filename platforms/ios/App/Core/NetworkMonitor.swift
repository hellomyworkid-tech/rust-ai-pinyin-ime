import Foundation
import Network
import Combine

/// 当前网络是否可用、是否按流量计费（蜂窝网络、个人热点）、是否开了低数据模式，下载大文件前要提醒用户，
/// 并在从断网或蜂窝切回 Wi‑Fi 时触发完整词库自动下载。
@MainActor
final class NetworkMonitor: ObservableObject, NetworkConditions {
    @Published private(set) var isExpensive = false
    @Published private(set) var isConstrained = false
    /// 第一次读到真实状态之前当作没连上：状态要过一会儿才到，先当成 Wi‑Fi 会在蜂窝网络上自动开始下载。
    /// 读到以后照样发 pathChanged，该自动下的那时再开始
    @Published private(set) var isConnected = false
    /// 路径状态原子更新完成后发布（避免 @Published willSet 时机读到旧属性或几个字段更新到一半）
    let pathChanged = PassthroughSubject<Void, Never>()

    private let monitor = NWPathMonitor()

    /// 调试、单测用的固定状态，不启动真实路径监听：forceExpensive 蜂窝网络，forceConstrained 低数据模式，
    /// forceWiFi 不限流量的 Wi‑Fi，forceOffline 断网。
    init(forceExpensive: Bool = false, forceOffline: Bool = false, forceConstrained: Bool = false,
         forceWiFi: Bool = false) {
        if forceExpensive || forceOffline || forceConstrained || forceWiFi {
            isExpensive = forceExpensive
            isConstrained = forceConstrained
            isConnected = !forceOffline
            return
        }
        monitor.pathUpdateHandler = { [weak self] path in
            let expensive = path.isExpensive
            let constrained = path.isConstrained
            let connected = path.status == .satisfied
            Task { @MainActor in
                self?.applyPath(isExpensive: expensive, isConstrained: constrained, isConnected: connected)
            }
        }
        monitor.start(queue: DispatchQueue(label: "com.zengji.aipinyin.network-path"))
    }

    private func applyPath(isExpensive expensive: Bool, isConstrained constrained: Bool, isConnected connected: Bool) {
        guard isExpensive != expensive || isConstrained != constrained || isConnected != connected else { return }
        self.isExpensive = expensive
        self.isConstrained = constrained
        self.isConnected = connected
        pathChanged.send()
    }

    /// 供调试和单元测试模拟断网 / 蜂窝 / 低数据模式 / Wi‑Fi 切换
    func simulatePathChange(isExpensive: Bool, isConnected: Bool, isConstrained: Bool = false) {
        applyPath(isExpensive: isExpensive, isConstrained: isConstrained, isConnected: isConnected)
    }

    deinit { monitor.cancel() }
}
