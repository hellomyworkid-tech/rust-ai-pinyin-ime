import Foundation

/// 选词模型：给出上文、拼音和候选，答出其中一个候选。
/// Apple 端侧模型（AppleChoiceModel）实现它；测试里换成假模型。
@MainActor
protocol ChoiceModel: AnyObject {
    /// 模型此刻能不能用（设备不支持、Apple 智能没开、模型没下载完都算不能用）
    var isAvailable: Bool { get }
    /// 非阻塞读取已知的可用性缓存；返回 nil 表示尚未在后台探测完成（避免冷启动在主线程同步阻塞等待系统守护进程唤醒）
    var knownAvailability: Bool? { get }
    /// 在后台刷新并返回最新可用性（默认实现直接读 `isAvailable`，假模型测试零延迟完成）
    func refreshAvailability() async -> Bool
    /// 预热：提前把模型载入，首个请求就不用等一秒
    func prewarm()
    /// 答案应当是 request.candidates 里的一项；答不出返回 nil 或抛错
    func choose(_ request: IMEChoiceRequest) async throws -> String?
}

extension ChoiceModel {
    var knownAvailability: Bool? { isAvailable }
    func refreshAvailability() async -> Bool { isAvailable }
}

@MainActor
final class CloudChoiceModel: ChoiceModel {
    let chat: CloudChat
    init(chat: CloudChat) { self.chat = chat }
    var isAvailable: Bool { true }
    func prewarm() {}

    func choose(_ request: IMEChoiceRequest) async throws -> String? {
        let top = request.candidates.prefix(10)
        let answer = try await chat.complete("拼音：\(request.pinyin)；候选：\(top.joined(separator: "|"))。只原样输出最准确的一句中文候选，不解释。")
        if top.contains(answer) { return answer }
        let trim = CharacterSet.whitespacesAndNewlines.union(.punctuationCharacters)
        let normalized = answer.trimmingCharacters(in: trim)
        guard !normalized.isEmpty else { return nil }
        if top.contains(normalized) { return normalized }
        let matches = top.filter { $0.trimmingCharacters(in: trim) == normalized }
        return matches.count == 1 ? matches.first : nil
    }
}
