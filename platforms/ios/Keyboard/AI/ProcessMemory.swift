import Foundation
import os

/// 键盘进程的内存（字节）。已经用的加上还能用的，就是系统给这个键盘的上限：
/// iPhone 16 Pro Max 是 177 MB，其他机型苹果没有公布
struct ProcessMemory: Equatable, Sendable {
    /// phys_footprint，系统判断有没有超限看的就是它
    var used: UInt64
    /// 没有上限时是 `.max`（模拟器）
    var available: UInt64

    /// 键盘自己连着打很久时用的内存，不算模型（关掉 AI 选词实测）。刚启动时约 10 MB，打字越多缓存越多，到这里就不再涨
    static let keyboardBytes: UInt64 = 27 * 1024 * 1024
    /// 边说边整理时，除去整理那部分（`LocalModel.voicePolishMiB`），键盘自己用的内存：三个模型文件实测 30–33 MB。
    /// Apple 的识别在系统进程里，不算在键盘头上
    static let speakingBytes: UInt64 = 33 * 1024 * 1024

    static func current() -> ProcessMemory {
        #if targetEnvironment(simulator)
        // 模拟器里键盘扩展没有内存上限，os_proc_available_memory() 恒为 0；当作不受限，好在模拟器里试本地模型
        ProcessMemory(used: RustEngine.memoryFootprint, available: .max)
        #else
        ProcessMemory(used: RustEngine.memoryFootprint, available: UInt64(max(0, os_proc_available_memory())))
        #endif
    }

    /// 总用量到 `total` 时，还在不在上限的 80% 以内。
    /// 用到 80%，系统会发一次 critical 警告（iPhone 16 Pro Max，iOS 27.3.1 实测：141.6 / 177 MB），模型只能卸掉；到了上限键盘就会被关掉
    func allows(_ total: UInt64) -> Bool {
        available == .max || total <= (used + available) / 5 * 4
    }

    /// 能不能加载模型打字。`resident` 是键盘带着它打字时的总内存，里面已经有键盘自己的 `keyboardBytes`；
    /// 键盘现在用得比平时多（比如刚说完话），多出来的也算上
    func hasRoom(forModelUsing resident: UInt64, spare: UInt64 = 0) -> Bool {
        allows(resident + spare + excess(over: Self.keyboardBytes))
    }

    /// 带着模型打字时开始说话，能不能留着它边说边整理。`polish` 是从没加载到整理完一段多用的内存
    func hasRoom(forSpeakingWith polish: UInt64, modelUsing resident: UInt64) -> Bool {
        allows(Self.speakingBytes + polish + excess(over: resident))
    }

    private func excess(over expected: UInt64) -> UInt64 {
        used > expected ? used - expected : 0
    }
}
