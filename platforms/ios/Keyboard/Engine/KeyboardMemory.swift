import Foundation
import os

/// 键盘扩展当前的内存占用。
///
/// iOS 判一个键盘扩展有没有超限，看的是 **phys_footprint**，不是 `resident_size`。
/// 键盘扩展的额度不是一个写死的数字：同一进程里挂着几个 `KeyboardViewController`、
/// 有没有常驻本地模型，都会让额度浮动（真机常见 60~180MB）。超了系统直接杀掉键盘进程，
/// 用户看到的就是「键盘突然变回系统键盘」。
///
/// 三个数都来自系统，O(1)，可以每秒刷一次：
/// - 已用：`phys_footprint`，由 Rust 侧 `ime_phys_footprint()` 取 `task_info(TASK_VM_INFO)`；
/// - 剩余：`os_proc_available_memory()`，离额度还有多少；模拟器里没有额度，恒返回 0；
/// - 额度：已用 + 剩余。拿不到剩余时按 0 处理，界面只显示已用。
enum KeyboardMemory {
    static let megabyte = 1024.0 * 1024.0

    /// 已用（phys_footprint）
    static var usedBytes: UInt64 { RustEngine.memoryFootprint }

    /// 离额度还剩多少；模拟器或拿不到时返回 0
    static var availableBytes: UInt64 {
        #if targetEnvironment(simulator)
        return 0
        #else
        return UInt64(max(0, os_proc_available_memory()))
        #endif
    }

    /// 额度（已用 + 剩余）；拿不到剩余时返回 0，表示「不受限 / 未知」
    static var limitBytes: UInt64 {
        let available = availableBytes
        return available > 0 ? usedBytes + available : 0
    }

    /// 空格键右下角的紧凑读数：`86/177MB`；拿不到额度时只显示已用。
    /// 这个位置只有半个键宽，装不下整句
    static var badgeText: String {
        let used = Double(usedBytes) / megabyte
        let limit = Double(limitBytes) / megabyte
        return limit > 0
            ? String(format: "%.0f/%.0fMB", used, limit)
            : String(format: "%.0fMB", used)
    }
}
