import Foundation

/// 端侧语音整理（LoRA 分支）的确定性编辑安全护栏：
/// 按任务规格只放行四类合法编辑——删口头禅、删口吃重复（排除数字串与礼貌叠词）、删改口前片段、
/// 以及等长的同音/模糊音纠错；严禁新增内容、跨音替换专名/实词或无根据删除实词。
/// 仅依赖 Foundation，可被键盘扩展、单元测试与离线评测 CLI 直接复用。
enum VoicePolishEditGuard {
    private static let repairMarkers: [String] = [
        "不对", "不是", "错了", "说错", "讲错",
    ]

    /// 按最长优先排列的口头禅词表
    private static let fillersLongestFirst: [String] = [
        "怎么说呢",
        "就是说", "然后呢", "嗯那个", "呃那个", "啊那个",
        "那个", "这个", "就是", "然后",
        "嗯", "呃", "啊", "额", "哦", "诶", "唉", "呢",
    ]

    private static let digitScalars: Set<UnicodeScalar> = Set("零〇一二两三四五六七八九十百千万0123456789".unicodeScalars)

    private static let politeReduplications: Set<String> = [
        "谢谢", "好的", "对", "行", "好", "是", "没问题", "可以",
    ]

    private enum EditRun {
        case equal
        case delete(scalars: [UnicodeScalar], srcStart: Int, srcEnd: Int)
        case insert(scalars: [UnicodeScalar])
        case replace(deleted: [UnicodeScalar], inserted: [UnicodeScalar])
    }

    /// 校验 `polished` 相对实际送入模型的 `source` 是否仅包含任务规格允许的编辑。
    static func accept(source: String, polished: String) -> Bool {
        let src = contentScalars(source)
        let pol = contentScalars(polished)
        guard !src.isEmpty, !pol.isEmpty else {
            return false
        }
        if src == pol {
            return true
        }

        let runs = alignToRuns(src: src, pol: pol)
        for run in runs {
            switch run {
            case .equal:
                continue
            case .insert:
                return false
            case .replace(let deleted, let inserted):
                guard isAllowedReplace(deleted: deleted, inserted: inserted) else {
                    return false
                }
            case .delete(let scalars, let srcStart, let srcEnd):
                guard isAllowedDelete(scalars: scalars, src: src, srcStart: srcStart, srcEnd: srcEnd) else {
                    return false
                }
            }
        }
        return true
    }

    // MARK: - Normalization

    private static func contentScalars(_ text: String) -> [UnicodeScalar] {
        let excluded = CharacterSet.whitespacesAndNewlines
            .union(.punctuationCharacters)
            .union(.symbols)
        var out: [UnicodeScalar] = []
        out.reserveCapacity(text.unicodeScalars.count)
        for scalar in text.unicodeScalars {
            let v = scalar.value
            if (0x3000...0x303F).contains(v) || (0xFF00...0xFFEF).contains(v) {
                continue
            }
            if excluded.contains(scalar) {
                continue
            }
            if v >= 0x41 && v <= 0x5A, let lower = UnicodeScalar(v + 32) {
                out.append(lower)
            } else {
                out.append(scalar)
            }
        }
        return out
    }

    // MARK: - LCS Alignment

    private static func alignToRuns(src: [UnicodeScalar], pol: [UnicodeScalar]) -> [EditRun] {
        let m = src.count
        let n = pol.count
        let cols = n + 1
        var dp = [Int](repeating: 0, count: (m + 1) * cols)

        for i in stride(from: m - 1, through: 0, by: -1) {
            let si = src[i]
            let rowOffset = i * cols
            let nextRowOffset = (i + 1) * cols
            for j in stride(from: n - 1, through: 0, by: -1) {
                if si == pol[j] {
                    dp[rowOffset + j] = dp[nextRowOffset + j + 1] + 1
                } else {
                    let delScore = dp[nextRowOffset + j]
                    let insScore = dp[rowOffset + j + 1]
                    dp[rowOffset + j] = delScore >= insScore ? delScore : insScore
                }
            }
        }

        // 回溯并把相邻非 equal 段合并为 delete / insert / replace run（平局优先 delete）
        var runs: [EditRun] = []
        var pendingDel: [UnicodeScalar] = []
        var pendingDelStart = 0
        var pendingDelEnd = 0
        var pendingIns: [UnicodeScalar] = []

        func flushPending() {
            if pendingDel.isEmpty && pendingIns.isEmpty {
                return
            }
            if !pendingDel.isEmpty && !pendingIns.isEmpty {
                runs.append(.replace(deleted: pendingDel, inserted: pendingIns))
            } else if !pendingDel.isEmpty {
                runs.append(.delete(scalars: pendingDel, srcStart: pendingDelStart, srcEnd: pendingDelEnd))
            } else {
                runs.append(.insert(scalars: pendingIns))
            }
            pendingDel.removeAll(keepingCapacity: true)
            pendingIns.removeAll(keepingCapacity: true)
        }

        var i = 0
        var j = 0
        while i < m || j < n {
            if i < m && j < n && src[i] == pol[j] {
                flushPending()
                runs.append(.equal)
                i += 1
                j += 1
            } else if i < m && (j == n || dp[(i + 1) * cols + j] >= dp[i * cols + j + 1]) {
                if pendingDel.isEmpty {
                    pendingDelStart = i
                }
                pendingDel.append(src[i])
                pendingDelEnd = i + 1
                i += 1
            } else {
                pendingIns.append(pol[j])
                j += 1
            }
        }
        flushPending()
        return runs
    }

    // MARK: - Replace Rule

    private static func isAllowedReplace(deleted: [UnicodeScalar], inserted: [UnicodeScalar]) -> Bool {
        guard deleted.count == inserted.count else {
            return false
        }
        for idx in 0..<deleted.count {
            guard isPhoneticallyEquivalent(deleted[idx], inserted[idx]) else {
                return false
            }
        }
        return true
    }

    private static func isPhoneticallyEquivalent(_ a: UnicodeScalar, _ b: UnicodeScalar) -> Bool {
        if a == b {
            return true
        }
        guard isHan(a), isHan(b) else {
            return false
        }
        guard let pyA = tonelessPinyin(a), let pyB = tonelessPinyin(b) else {
            return false
        }
        if pyA == pyB {
            return true
        }
        return normalizeFuzzyPinyin(pyA) == normalizeFuzzyPinyin(pyB)
    }

    private static func isHan(_ scalar: UnicodeScalar) -> Bool {
        let v = scalar.value
        return (0x4E00...0x9FFF).contains(v) || (0x3400...0x4DBF).contains(v)
    }

    private static func tonelessPinyin(_ scalar: UnicodeScalar) -> String? {
        let str = String(scalar)
        guard let latin = str.applyingTransform(.mandarinToLatin, reverse: false),
              let stripped = latin.applyingTransform(.stripDiacritics, reverse: false) else {
            return nil
        }
        let cleaned = stripped
            .lowercased()
            .filter { !$0.isWhitespace }
        guard !cleaned.isEmpty, cleaned != str else {
            return nil
        }
        return cleaned
    }

    private static func normalizeFuzzyPinyin(_ raw: String) -> String {
        var py = raw
        if py.hasPrefix("zh") {
            py = "z" + py.dropFirst(2)
        } else if py.hasPrefix("ch") {
            py = "c" + py.dropFirst(2)
        } else if py.hasPrefix("sh") {
            py = "s" + py.dropFirst(2)
        } else if py.hasPrefix("n") {
            py = "l" + py.dropFirst(1)
        } else if py.hasPrefix("h") {
            py = "f" + py.dropFirst(1)
        }

        if py.hasSuffix("ang") || py.hasSuffix("eng") || py.hasSuffix("ing") {
            py = String(py.dropLast(1))
        }
        return py
    }

    // MARK: - Delete Rule

    private static func isAllowedDelete(
        scalars: [UnicodeScalar],
        src: [UnicodeScalar],
        srcStart: Int,
        srcEnd: Int
    ) -> Bool {
        let r = String(String.UnicodeScalarView(scalars))

        // (a) 含改口标记 -> 放行
        for marker in repairMarkers {
            if r.contains(marker) {
                return true
            }
        }

        // (b) 最长优先反复剥离口头禅 -> 剥完为空则放行
        var remaining = r
        while !remaining.isEmpty {
            var matched = false
            for filler in fillersLongestFirst {
                if let range = remaining.range(of: filler) {
                    remaining.removeSubrange(range)
                    matched = true
                    break
                }
            }
            if !matched {
                break
            }
        }
        if remaining.isEmpty {
            return true
        }

        // (c) 剩余段 s 是否为相邻 1-4 字单元 u 重复 k>=1 次的口吃（排除数字串与礼貌叠词）
        let s = Array(remaining.unicodeScalars)
        let preceding = src[0..<srcStart]
        let following = src[srcEnd..<src.count]
        let maxUnit = min(4, s.count)

        for unitLen in stride(from: maxUnit, through: 1, by: -1) {
            guard s.count % unitLen == 0 else { continue }
            let unit = Array(s[0..<unitLen])
            var isRepeat = true
            var offset = unitLen
            while offset < s.count {
                if Array(s[offset..<(offset + unitLen)]) != unit {
                    isRepeat = false
                    break
                }
                offset += unitLen
            }
            guard isRepeat else { continue }

            let matchesPreceding = preceding.count >= unitLen && Array(preceding.suffix(unitLen)) == unit
            let matchesFollowing = following.count >= unitLen && Array(following.prefix(unitLen)) == unit
            guard matchesPreceding || matchesFollowing else { continue }

            if unit.allSatisfy({ digitScalars.contains($0) }) {
                return false
            }
            let unitStr = String(String.UnicodeScalarView(unit))
            if politeReduplications.contains(unitStr) {
                return false
            }
            return true
        }

        // (d) 其余无理由删除 -> 拒收
        return false
    }
}
