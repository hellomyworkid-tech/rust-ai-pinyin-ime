import SwiftUI

/// 下载前要先问的网络（蜂窝网络、个人热点、低数据模式）怎么说。首页的词库、AI 选词、语音输入用同一套文字
extension MeteredNetwork {
    /// 两样都占时按流量说：用户在意的是流量
    private var costsData: Bool { contains(.expensive) }

    /// 列表里的提示；不用问的网络没有
    var notice: String? {
        if isEmpty { return nil }
        return costsData ? "现在用的是蜂窝网络或个人热点，下载会消耗流量。" : "已打开低数据模式，下载前会先询问。"
    }

    var promptTitle: String { costsData ? "现在用的是蜂窝网络或个人热点" : "已打开低数据模式" }

    func promptMessage(name: String, bytes: Int64) -> String {
        "下载「\(name)」大约要用 \(ByteFormat.string(bytes)) 流量。" + (costsData ? "建议连上 Wi‑Fi 再下。" : "")
    }

    /// 下到一半换成了没问过的网络，停着等时的说明
    var waitingCaption: String { costsData ? "等待 Wi‑Fi" : "低数据模式下已停止" }

    /// 不等了、接着下的按钮
    var proceedTitle: String { costsData ? "用流量继续" : "继续下载" }
}
