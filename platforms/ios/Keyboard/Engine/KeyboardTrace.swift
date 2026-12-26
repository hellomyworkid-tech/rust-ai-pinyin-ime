import Darwin
import Foundation
import os

@_silgen_name("aipinyin_dyld_init_epoch_us")
private func aipinyin_dyld_init_epoch_us() -> Int64

/// 键盘生命周期与本地模型的诊断记录：
/// 1. 写进系统统一日志（subsystem `com.zengji.aipinyin.keyboard`，category `lifecycle`）；
/// 2. 异步追加到键盘容器内的滚动诊断文件 `Library/Application Support/AIPinyin/trace.log`（超过 64KB 自动轮转为 `trace.prev.log`），
///    无需 Mac root 权限即可用 `devicectl` 秒级拉回真机呼出各阶段毫秒级耗时：
///
/// ```text
/// xcrun devicectl device copy from --device <UDID> \
///     --domain-type appDataContainer --domain-identifier com.zengji.aipinyin.keyboard \
///     --source "Library/Application Support/AIPinyin/trace.log" --destination trace.log
/// ```
///
/// 只记录事件名、阶段耗时、内存与状态，**从不记录用户输入的任何字符、拼音、候选词或上文**。
enum KeyboardTrace {
    static let logger = Logger(subsystem: "com.zengji.aipinyin.keyboard", category: "lifecycle")
    static let defaultMaxLogBytes = 64 * 1024

    /// 进程内第一次碰到 `KeyboardTrace` 的单调时钟时刻
    private static let firstTouchUptime = now
    /// 内核 `p_starttime` 记录的进程真实诞生时刻（含 amfid / dyld / `_NSExtensionMain` 耗时）
    private static let kernelBirthDate: Date? = queryKernelProcessBirthDate()
    /// C `__attribute__((constructor))` 在 `dyld` 完成镜像加载时记录的时刻（用来精准切分 pre-main 与 XPC 握手耗时）
    private static let dyldInitDate: Date? = {
        let us = aipinyin_dyld_init_epoch_us()
        guard us > 0 else { return nil }
        return Date(timeIntervalSince1970: Double(us) / 1_000_000.0)
    }()
    private static let pid = ProcessInfo.processInfo.processIdentifier
    private static var controllersCreated = 0

    private static let fileQueue = DispatchQueue(label: "com.zengji.aipinyin.trace", qos: .background)

    /// 单调时钟（秒），只用来算阶段耗时
    static var now: TimeInterval { ProcessInfo.processInfo.systemUptime }

    /// 距离内核创建本扩展进程过去了多少毫秒（冷启动时反映 pre-main / dyld / XPC 握手总耗时）
    static var sinceProcessSpawnMs: Int {
        if let birth = kernelBirthDate {
            return max(0, Int((Date().timeIntervalSince(birth) * 1000).rounded()))
        }
        return ms(since: firstTouchUptime)
    }

    /// 内核 `p_starttime` 到 C constructor（`dyld` 完成加载）的耗时（毫秒）
    static var preMainMs: Int? {
        guard let birth = kernelBirthDate, let dyld = dyldInitDate else { return nil }
        return max(0, Int((dyld.timeIntervalSince(birth) * 1000).rounded()))
    }

    static func event(_ name: String, _ detail: @autoclosure () -> String = "") {
        let detailText = detail()
        let memory = memorySummary
        let wallNow = Date()
        let processID = pid
        logger.notice("\(name, privacy: .public) \(detailText, privacy: .public) \(memory, privacy: .public)")

        fileQueue.async {
            guard let url = EngineFactory.traceLogURL else { return }
            let stamp = formatTimestamp(wallNow)
            let body = detailText.isEmpty ? "\(name) \(memory)" : "\(name) \(detailText) \(memory)"
            let line = "\(stamp) [p\(processID)] \(body)\n"
            appendRecord(line, maxBytes: defaultMaxLogBytes, to: url)
        }
    }

    /// 新建了一个键盘控制器。进程里的第一个说明这次是冷启动（扩展进程刚被拉起）
    static func controllerCreated(phase: String = "loadView") {
        _ = firstTouchUptime
        controllersCreated += 1
        let spawnMs = sinceProcessSpawnMs
        let breakdown: String
        if let pre = preMainMs, let dyld = dyldInitDate {
            let extMs = max(0, Int((Date().timeIntervalSince(dyld) * 1000).rounded()))
            breakdown = "sinceSpawn=\(spawnMs)ms preMain=\(pre)ms extMain=\(extMs)ms"
        } else {
            breakdown = "sinceSpawn=\(spawnMs)ms"
        }
        event("controller.created",
              "n=\(controllersCreated) phase=\(phase) \(breakdown) swiftAge=\(ms(since: firstTouchUptime))ms")
    }

    /// 毫秒级耗时
    static func ms(since start: TimeInterval) -> Int {
        Int(((now - start) * 1000).rounded())
    }

    /// 异步写入本机匿名诊断快照（只有词库、AI 路由和纯数字的耗时、命中率、内存统计，不含任何输入内容）
    static func saveDiagnostics(_ snapshot: DiagnosticsSnapshot) {
        fileQueue.async {
            DiagnosticsSnapshot.save(snapshot)
        }
    }

    /// 单次键盘呼出会话内的匿名按键解码耗时与异步 AI 等待耗时统计（环形定长样本，绝不记录任何输入文本、拼音或候选词）
    struct KeystrokeLatencyStats {
        static let maxSamples = 512

        enum SpaceAIOutcome: Equatable {
            /// 当前展示的首选已应用 AI 选词结果（含缓存命中或与规则一致）
            case applied
            /// 按空格时 AI 请求仍在途尚未返回
            case pending
            /// AI 已返回但因用户正在触摸/浏览候选而暂未展示
            case held
            /// 曾发起 AI 请求且不再等待，但最终未应用（失败、取消或超时）
            case notApplied
            /// 本次输入未向 AI 发起请求（AI 关闭、模型未加载或候选池无需重排）
            case notRequested
        }

        private(set) var totalKeystrokes = 0
        private(set) var totalAIWaits = 0
        private(set) var spaceCommits = 0
        private(set) var spaceHitRefreshed = 0
        private(set) var spaceAIPending = 0
        private(set) var spaceAIHeld = 0
        private(set) var spaceAINotApplied = 0
        private(set) var spaceAINotRequested = 0
        private var decodeSamplesMs: [Double] = []
        private var aiWaitSamplesMs: [Double] = []

        var hasActivity: Bool {
            totalKeystrokes > 0 || totalAIWaits > 0 || spaceCommits > 0
        }

        mutating func recordDecode(ms: Double) {
            guard ms.isFinite else { return }
            let clamped = max(0, ms)
            totalKeystrokes += 1
            if decodeSamplesMs.count < Self.maxSamples {
                decodeSamplesMs.append(clamped)
            } else {
                decodeSamplesMs[(totalKeystrokes - 1) % Self.maxSamples] = clamped
            }
        }

        mutating func recordAIWait(ms: Double) {
            guard ms.isFinite else { return }
            let clamped = max(0, ms)
            totalAIWaits += 1
            if aiWaitSamplesMs.count < Self.maxSamples {
                aiWaitSamplesMs.append(clamped)
            } else {
                aiWaitSamplesMs[(totalAIWaits - 1) % Self.maxSamples] = clamped
            }
        }

        /// 记录一次中文组合态空格上屏时的实际 AI 状态（空格本身始终零阻塞）
        mutating func recordSpaceCommit(_ outcome: SpaceAIOutcome) {
            spaceCommits += 1
            switch outcome {
            case .applied:
                spaceHitRefreshed += 1
            case .pending:
                spaceAIPending += 1
            case .held:
                spaceAIHeld += 1
            case .notApplied:
                spaceAINotApplied += 1
            case .notRequested:
                spaceAINotRequested += 1
            }
        }

        /// 生成聚合耗时摘要（如 `keys=12 decode=p50:0.9/p95:2.1/max:3.4ms aiWait=n:5,p50:38/p95:82/max:105ms`）；
        /// 本次会话无中文解码按键且无 AI 等待时返回 nil
        func summary() -> String? {
            guard hasActivity else { return nil }
            var parts: [String] = []
            if let d = Self.percentiles(decodeSamplesMs) {
                parts.append(String(format: "keys=%d decode=p50:%.1f/p95:%.1f/max:%.1fms", totalKeystrokes, d.p50, d.p95, d.max))
            }
            if let a = Self.percentiles(aiWaitSamplesMs) {
                parts.append(String(format: "aiWait=n:%d,p50:%.0f/p95:%.0f/max:%.0fms", totalAIWaits, a.p50, a.p95, a.max))
            }
            if spaceCommits > 0 {
                let eligible = max(0, spaceCommits - spaceAINotRequested)
                parts.append(
                    "spaceAI=\(spaceHitRefreshed)/\(eligible)(total=\(spaceCommits),unreq=\(spaceAINotRequested),pend=\(spaceAIPending),held=\(spaceAIHeld),miss=\(spaceAINotApplied))"
                )
            }
            return parts.isEmpty ? nil : parts.joined(separator: " ")
        }

        func makeSnapshot(
            lexiconKind: String, aiRoute: String, memory: (used: Double, available: Double?)? = nil, at date: Date = Date()
        ) -> DiagnosticsSnapshot {
            let d = Self.percentiles(decodeSamplesMs)
            let a = Self.percentiles(aiWaitSamplesMs)
            return DiagnosticsSnapshot(
                updatedAt: date,
                lexiconKind: lexiconKind,
                aiRoute: aiRoute,
                totalKeystrokes: totalKeystrokes,
                decodeP50Ms: d?.p50,
                decodeP95Ms: d?.p95,
                totalAIWaits: totalAIWaits,
                aiWaitP50Ms: a?.p50,
                aiWaitP95Ms: a?.p95,
                spaceCommits: spaceCommits,
                spaceHitRefreshed: spaceHitRefreshed,
                spaceAIPending: spaceAIPending,
                spaceAIHeld: spaceAIHeld,
                spaceAINotApplied: spaceAINotApplied,
                spaceAINotRequested: spaceAINotRequested,
                memoryUsedMB: memory.map { Int($0.used.rounded()) },
                memoryAvailableMB: memory?.available.map { Int($0.rounded()) }
            )
        }

        mutating func reset() {
            totalKeystrokes = 0
            totalAIWaits = 0
            spaceCommits = 0
            spaceHitRefreshed = 0
            spaceAIPending = 0
            spaceAIHeld = 0
            spaceAINotApplied = 0
            spaceAINotRequested = 0
            decodeSamplesMs.removeAll(keepingCapacity: true)
            aiWaitSamplesMs.removeAll(keepingCapacity: true)
        }

        private static func percentiles(_ samples: [Double]) -> (p50: Double, p95: Double, max: Double)? {
            guard !samples.isEmpty else { return nil }
            let sorted = samples.sorted()
            let last = sorted.count - 1
            let p50Idx = max(0, min(last, Int(ceil(Double(sorted.count) * 0.50)) - 1))
            let p95Idx = max(0, min(last, Int(ceil(Double(sorted.count) * 0.95)) - 1))
            return (sorted[p50Idx], sorted[p95Idx], sorted[last])
        }
    }

    /// 键盘进程用了多少内存、离系统的上限还有多少（MB）。模拟器没有上限，后一项是 nil
    static var memory: (used: Double, available: Double?) {
        let megabyte = 1024.0 * 1024.0
        let used = Double(RustEngine.memoryFootprint) / megabyte
        #if targetEnvironment(simulator)
        return (used, nil)
        #else
        return (used, Double(max(0, os_proc_available_memory())) / megabyte)
        #endif
    }

    static var memorySummary: String {
        let memory = memory
        return String(format: "fp=%.1f", memory.used) + (memory.available.map { String(format: " avail=%.1f", $0) } ?? "")
    }

    // MARK: - 滚动日志文件（上限 maxBytes，超出时轮转为 .prev.log）

    static func appendRecord(_ line: String, maxBytes: Int = defaultMaxLogBytes, to url: URL) {
        guard let data = line.data(using: .utf8), !data.isEmpty else { return }
        let fm = FileManager.default
        let dir = url.deletingLastPathComponent()
        if !fm.fileExists(atPath: dir.path) {
            try? fm.createDirectory(at: dir, withIntermediateDirectories: true)
        }

        if let size = (try? fm.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.intValue,
           size + data.count > max(256, maxBytes) {
            let base = url.deletingPathExtension().lastPathComponent
            let prevURL = dir.appendingPathComponent("\(base).prev.log")
            try? fm.removeItem(at: prevURL)
            try? fm.moveItem(at: url, to: prevURL)
        }

        if fm.fileExists(atPath: url.path), let handle = try? FileHandle(forWritingTo: url) {
            defer { try? handle.close() }
            _ = try? handle.seekToEnd()
            try? handle.write(contentsOf: data)
        } else {
            var target = url
            try? data.write(to: target, options: .atomic)
            var values = URLResourceValues()
            values.isExcludedFromBackup = true
            try? target.setResourceValues(values)
        }
    }

    private static func formatTimestamp(_ date: Date) -> String {
        var tv = timeval()
        let seconds = date.timeIntervalSince1970
        let whole = floor(seconds)
        tv.tv_sec = Int(whole)
        tv.tv_usec = Int32(((seconds - whole) * 1000).rounded())
        if tv.tv_usec >= 1000 {
            tv.tv_sec += 1
            tv.tv_usec -= 1000
        }
        var tmVal = tm()
        localtime_r(&tv.tv_sec, &tmVal)
        return String(
            format: "%04d-%02d-%02d %02d:%02d:%02d.%03d",
            Int(tmVal.tm_year) + 1900,
            Int(tmVal.tm_mon) + 1,
            Int(tmVal.tm_mday),
            Int(tmVal.tm_hour),
            Int(tmVal.tm_min),
            Int(tmVal.tm_sec),
            Int(tv.tv_usec)
        )
    }

    private static func queryKernelProcessBirthDate() -> Date? {
        var mib: [Int32] = [CTL_KERN, KERN_PROC, KERN_PROC_PID, getpid()]
        var info = kinfo_proc()
        var size = MemoryLayout<kinfo_proc>.stride
        let rc = sysctl(&mib, UInt32(mib.count), &info, &size, nil, 0)
        guard rc == 0, size > 0 else { return nil }
        let st = info.kp_proc.p_starttime
        guard st.tv_sec > 0 else { return nil }
        let epoch = TimeInterval(st.tv_sec) + TimeInterval(st.tv_usec) / 1_000_000.0
        return Date(timeIntervalSince1970: epoch)
    }
}
