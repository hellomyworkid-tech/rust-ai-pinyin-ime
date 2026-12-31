import Foundation

/// 端侧语音整理（LoRA 分支）的确定性编辑安全护栏：
/// 按任务规格只放行四类合法编辑——删口头禅、删口吃重复（排除数字串与礼貌叠词）、删改口前片段、
/// 以及等长的同音/模糊音纠错；严禁新增内容、跨音替换专名/实词或无根据删除实词。
/// 仅依赖 Foundation，可被键盘扩展、单元测试与离线评测 CLI 直接复用。
enum VoicePolishEditGuard {
    /// 改口标记。断句时也用它：前后两句隔着改口标记，就要放在一起整理。
    /// 这些词平常也用，是不是真的在改口由 `repairMarkerMask` 判断
    static let repairMarkers: [String] = [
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

    /// 能直接跟在动词「说」后面的字：助词和补语（说了、说得、说不清、说到、说好、说错、说给）、宾语（说什么、说谁），以及和「说」成词的字（说明、说服、说话）
    private static let shuoFollowers = Set("了着过的得不到给好错完清准明白透破漏穿通出起道来太什啥谁哪说服话法书唱笑谎媒情辞词教")

    /// 「就是说」有两种：口头禅，或者「就是」加动词「说」（「就是说不清楚」「就是说到做到」「就是说给你听」），后一种删了意思就变了。
    /// 后面有停顿的一定是口头禅；没有停顿时用这个函数看 `rest` 是不是「说」的补语或宾语。规则整理和模型护栏用同一个判断
    static func isVerbShuo(followedBy rest: some StringProtocol) -> Bool {
        guard let first = rest.first else { return false }
        if shuoFollowers.contains(first) { return true }
        guard let second = rest.dropFirst().first else { return false }
        // 说多了、说快点、说对了；说一声、说两句
        return ("多少快慢早晚大小高低轻重细对中开成反".contains(first) && "了点些".contains(second))
            || ("一两三几半".contains(first) && "声句遍下嘴番通".contains(second))
    }

    static let numerals = Set("0123456789零〇一二两三四五六七八九十百千万亿半")
    private static let numeralJoiners = Set("点度块毛米分年月.:：")
    /// 「一」后面是这些字才算数量（「一张」「一小时」），「一起」「一直」「一下」里的不算
    private static let classifiers = Set("个只箱件份次天周月年块元角分斤两克米秒台张本条瓶杯碗套组页行遍趟人位家栋层号楼点小公厘")

    /// 从 start 开始的完整数值，中间可以带单位（「三十七度五」「十一点半」「138」）；不是数值返回空。
    /// 改口前后数值没变就是在补充说明，不是改口：规则整理和模型护栏用同一个判断
    static func numericValue(in chars: [Character], at start: Int) -> [Character] {
        var end = start
        while end < chars.count {
            if numerals.contains(chars[end]) {
                end += 1
            } else if end > start, end + 1 < chars.count,
                      numeralJoiners.contains(chars[end]), numerals.contains(chars[end + 1]) {
                end += 2
            } else {
                break
            }
        }
        let value = Array(chars[start..<end])
        if value == ["一"], end == chars.count || !classifiers.contains(chars[end]) { return [] }
        return value
    }

    private enum EditRun {
        case equal
        case delete(scalars: [UnicodeScalar], srcStart: Int, srcEnd: Int)
        case insert(scalars: [UnicodeScalar])
        case replace(deleted: [UnicodeScalar], inserted: [UnicodeScalar])
    }

    /// 校验 `polished` 相对实际送入模型的 `source` 是否仅包含任务规格允许的编辑。
    static func accept(source: String, polished: String) -> Bool {
        let (src, pauseAfter) = contentScalarsAndPauses(source)
        let pol = contentScalarsAndPauses(polished).scalars
        let markers = repairMarkerMask(src: src, pauseAfter: pauseAfter)
        guard !src.isEmpty, !pol.isEmpty else {
            return false
        }
        // 先校验阿拉伯数值、正负号、小数点、百分号、范围符及量纲单位保真，防止仅因标点/符号被忽略而放行 9.5→95、-3.20%→320、3。20→320
        guard preservesNumericExpressions(source: source, polished: polished, corrected: markers.contains(true)) else {
            return false
        }
        // 保护原文引号内的引述文本不被删改（如「他说“呃，我再想想”。」）
        guard preservesQuotedSpans(source: source, polished: polished) else {
            return false
        }
        if src == pol {
            return true
        }

        // 同一个结果常有几种对齐法，有一种能全部解释成允许的修改就行：
        // 「就是那个人，那个人」→「那个人」是删口头禅、删重复两处；
        // 「投诉45个，说错了是54个」→「投诉54个」是删掉一整段，先配上前面的「5」就拆散了，认不出是改口
        return [false, true].contains { fewestRuns in
            isExplained(alignToRuns(src: src, pol: pol, fewestRuns: fewestRuns), src: src, pol: pol, pauseAfter: pauseAfter, isMarker: markers)
        }
    }

    /// 每一段改动都是允许的修改
    private static func isExplained(
        _ runs: [EditRun], src: [UnicodeScalar], pol: [UnicodeScalar], pauseAfter: [Bool], isMarker: [Bool]
    ) -> Bool {
        var equalBefore = 0
        var (i, j) = (0, 0)
        var replaced: [(src: Int, new: UnicodeScalar)] = []
        for run in runs {
            defer { if case .equal = run { equalBefore += 1 } else { equalBefore = 0 } }
            switch run {
            case .equal:
                i += 1
                j += 1
            case .insert:
                return false
            case .replace(let deleted, let inserted):
                guard isAllowedReplace(deleted: deleted, inserted: inserted),
                      !deleted.indices.contains(where: { changesMeaning(src: src, at: i + $0, pol: pol, at: j + $0) }) else {
                    return false
                }
                replaced += inserted.enumerated().map { (i + $0.offset, $0.element) }
                i += deleted.count
                j += inserted.count
            case .delete(let scalars, let srcStart, let srcEnd):
                i = srcEnd
                guard isAllowedRepair(src: src, pauseAfter: pauseAfter, isMarker: isMarker, srcStart: srcStart, srcEnd: srcEnd, equalBefore: equalBefore)
                    || isAllowedDelete(scalars: scalars, src: src, pauseAfter: pauseAfter, srcStart: srcStart, srcEnd: srcEnd) else {
                    return false
                }
            }
        }
        return !confusesContrast(replaced, src: src, isMarker: isMarker)
    }

    // MARK: - Numeric Expression Fidelity (Self-Contained for Standalone CLI)

    private static let numericMultiCharCJKUnits = [
        "摄氏度",
        "公分", "厘米", "毫米", "微米", "纳米", "千米", "公里",
        "千克", "公斤", "毫升", "分钟", "小时",
    ]
    private static let numericSingleCharCJKUnits: Set<Character> = [
        "米", "寸", "尺", "克", "斤", "两", "吨", "升", "度",
        "元", "块", "角", "分", "万", "亿", "秒", "点",
        "天", "周", "月", "年", "个", "只", "箱", "件", "份",
        "次", "台", "张", "本", "条", "套", "层", "楼", "号",
    ]
    private static let numericASCIIUnits = [
        "ghz", "mhz", "khz", "mm", "cm", "km", "kg", "mg", "ml", "ms", "px", "gb", "mb", "kb", "db", "hz",
    ]
    private static let numericTrailingSymbols: Set<Character> = ["%", "‰", "℃", "℉", "°"]

    private static func preservesNumericExpressions(source: String, polished: String, corrected: Bool) -> Bool {
        let srcTokens = extractNumericTokens(source)
        let polTokens = extractNumericTokens(polished)
        if srcTokens == polTokens {
            return true
        }
        guard !srcTokens.isEmpty, !polTokens.isEmpty else {
            return false
        }
        guard corrected else {
            return false
        }
        var idx = 0
        for item in srcTokens {
            if idx < polTokens.count && item == polTokens[idx] {
                idx += 1
            }
        }
        return idx == polTokens.count
    }

    private static func extractNumericTokens(_ text: String) -> [String] {
        let rawChars = Array(text)
        let n = rawChars.count
        guard n > 0 else { return [] }

        func normalizedDigit(_ ch: Character) -> Character? {
            guard let scalar = ch.unicodeScalars.first, ch.unicodeScalars.count == 1 else { return nil }
            let v = scalar.value
            if (0x30...0x39).contains(v) { return ch }
            if (0xFF10...0xFF19).contains(v), let ascii = UnicodeScalar(v - 0xFF10 + 0x30) {
                return Character(ascii)
            }
            return nil
        }

        func normalizedConnector(_ ch: Character) -> Character? {
            switch ch {
            case ".", "．": return "."
            case "-", "−", "–": return "-"
            case "~", "～": return "~"
            case ":", "：": return ":"
            case "/", "／": return "/"
            default: return nil
            }
        }

        func normalizedSign(_ ch: Character) -> Character? {
            switch ch {
            case "+", "＋": return "+"
            case "-", "−", "–": return "-"
            default: return nil
            }
        }

        func normalizedTrailingSymbol(_ ch: Character) -> Character? {
            if ch == "％" { return "%" }
            return numericTrailingSymbols.contains(ch) ? ch : nil
        }

        func isASCIILetter(_ ch: Character) -> Bool {
            guard let scalar = ch.unicodeScalars.first, ch.unicodeScalars.count == 1 else { return false }
            let v = scalar.value
            return (0x41...0x5A).contains(v) || (0x61...0x7A).contains(v)
        }

        var tokens: [String] = []
        var i = 0
        while i < n {
            var token = ""
            var startIdx = i

            if let sign = normalizedSign(rawChars[i]),
               i + 1 < n,
               normalizedDigit(rawChars[i + 1]) != nil {
                let prevIsAlnum = i > 0 && (normalizedDigit(rawChars[i - 1]) != nil || isASCIILetter(rawChars[i - 1]))
                if !prevIsAlnum {
                    token.append(sign)
                    startIdx = i + 1
                }
            }

            guard startIdx < n, normalizedDigit(rawChars[startIdx]) != nil else {
                i += 1
                continue
            }

            var j = startIdx
            while j < n {
                if let d = normalizedDigit(rawChars[j]) {
                    token.append(d)
                    j += 1
                } else if let conn = normalizedConnector(rawChars[j]),
                          j + 1 < n,
                          normalizedDigit(rawChars[j + 1]) != nil {
                    token.append(conn)
                    j += 1
                } else {
                    break
                }
            }

            if j < n, let sym = normalizedTrailingSymbol(rawChars[j]) {
                token.append(sym)
                j += 1
            } else {
                let unitStart = (j < n && rawChars[j] == " ") ? j + 1 : j
                if unitStart < n {
                    var matchedUnit: String?
                    for u in numericMultiCharCJKUnits {
                        let uChars = Array(u)
                        if unitStart + uChars.count <= n && Array(rawChars[unitStart..<(unitStart + uChars.count)]) == uChars {
                            matchedUnit = u
                            j = unitStart + uChars.count
                            break
                        }
                    }
                    if matchedUnit == nil && numericSingleCharCJKUnits.contains(rawChars[unitStart]) {
                        matchedUnit = String(rawChars[unitStart])
                        j = unitStart + 1
                    }
                    if matchedUnit == nil {
                        for u in numericASCIIUnits {
                            let uLen = u.count
                            if unitStart + uLen <= n {
                                let slice = String(rawChars[unitStart..<(unitStart + uLen)]).lowercased()
                                let nextIsLetter = (unitStart + uLen < n) && isASCIILetter(rawChars[unitStart + uLen])
                                if slice == u && !nextIsLetter {
                                    matchedUnit = u
                                    j = unitStart + uLen
                                    break
                                }
                            }
                        }
                    }
                    if let matchedUnit {
                        token.append(matchedUnit)
                    }
                }
            }

            tokens.append(token)
            i = j
        }
        return tokens
    }

    private static let preservedEFollowers: Set<UnicodeScalar> = Set("度外头定满角手济尔骨娘".unicodeScalars)
    private static let preservedEPreceders: Set<UnicodeScalar> = Set("金余配定超总名全差份限高巨数税满足缺大小净票面银发".unicodeScalars)

    private static func preservesQuotedSpans(source: String, polished: String) -> Bool {
        let pairs: [(open: Character, close: Character)] = [
            ("“", "”"),
            ("「", "」"),
            ("『", "』"),
            ("\"", "\""),
        ]
        var idx = source.startIndex
        while idx < source.endIndex {
            let ch = source[idx]
            if let pair = pairs.first(where: { $0.open == ch }) {
                let innerStart = source.index(after: idx)
                if innerStart < source.endIndex,
                   let closeIdx = source[innerStart...].firstIndex(of: pair.close) {
                    let afterClose = source.index(after: closeIdx)
                    let coversWholeSource = (idx == source.startIndex && afterClose == source.endIndex)
                    if !coversWholeSource {
                        let inner = String(source[innerStart..<closeIdx])
                        if !inner.isEmpty && !polished.contains(inner) {
                            return false
                        }
                    }
                    idx = afterClose
                    continue
                }
            }
            idx = source.index(after: idx)
        }
        return true
    }

    // MARK: - Normalization

    private static let pauseMarks = Set("，。！？；：、…—,.!?;:\n".unicodeScalars)

    /// 去掉标点和空白后的内容字；pauseAfter 记着每个字后面在原文里有没有停顿
    private static func contentScalarsAndPauses(_ text: String) -> (scalars: [UnicodeScalar], pauseAfter: [Bool]) {
        let excluded = CharacterSet.whitespacesAndNewlines
            .union(.punctuationCharacters)
            .union(.symbols)
        var out: [UnicodeScalar] = []
        var pauseAfter: [Bool] = []
        var gap: [UnicodeScalar] = []
        out.reserveCapacity(text.unicodeScalars.count)
        pauseAfter.reserveCapacity(text.unicodeScalars.count)
        for scalar in text.unicodeScalars {
            let v = scalar.value
            if (0x3000...0x303F).contains(v) || (0xFF00...0xFFEF).contains(v) || excluded.contains(scalar) {
                gap.append(scalar)
                continue
            }
            if let previous = out.last, !gap.isEmpty {
                // 「3.5」「10:30」里的点和冒号、「这个 bug」里的空格不是停顿
                pauseAfter[pauseAfter.count - 1] = gap.contains(where: pauseMarks.contains)
                    ? !(gap.count == 1 && previous.isASCII && scalar.isASCII)
                    : gap.contains(where: \.properties.isWhitespace) && !previous.isASCII && !scalar.isASCII
            }
            gap.removeAll(keepingCapacity: true)
            pauseAfter.append(false)
            if v >= 0x41 && v <= 0x5A, let lower = UnicodeScalar(v + 32) {
                out.append(lower)
            } else {
                out.append(scalar)
            }
        }
        if !pauseAfter.isEmpty { pauseAfter[pauseAfter.count - 1] = true }
        return (out, pauseAfter)
    }

    // MARK: - Alignment

    /// 保留的字最多的对齐。一样多时：`fewestRuns` 让改动连成的段数最少，否则越靠前的字越先配上
    private static func alignToRuns(src: [UnicodeScalar], pol: [UnicodeScalar], fewestRuns: Bool) -> [EditRun] {
        let m = src.count
        let n = pol.count
        let cols = n + 1
        // 从 (i, j) 到结尾的最好得分：保留一个字得 keep 分，每开始一段改动扣 runCost 分。
        // inEdit 是「上一步就在改动里」，接着改不算新的一段
        let keep = Int32(m + n + 1)
        let runCost: Int32 = fewestRuns ? 1 : 0
        let impossible = Int32.min / 2
        var afterEqual = [Int32](repeating: 0, count: (m + 1) * cols)
        var inEdit = afterEqual

        func equalScore(_ i: Int, _ j: Int) -> Int32 {
            i < m && j < n && src[i] == pol[j] ? afterEqual[(i + 1) * cols + j + 1] + keep : impossible
        }

        for i in stride(from: m, through: 0, by: -1) {
            for j in stride(from: n, through: 0, by: -1) where i < m || j < n {
                let edit = max(i < m ? inEdit[(i + 1) * cols + j] : impossible, j < n ? inEdit[i * cols + j + 1] : impossible)
                let equal = equalScore(i, j)
                afterEqual[i * cols + j] = max(equal, edit - runCost)
                inEdit[i * cols + j] = max(equal, edit)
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
            let editing = !pendingDel.isEmpty || !pendingIns.isEmpty
            if equalScore(i, j) == (editing ? inEdit : afterEqual)[i * cols + j] {
                flushPending()
                runs.append(.equal)
                i += 1
                j += 1
            } else if i < m && (j == n || inEdit[(i + 1) * cols + j] >= inEdit[i * cols + j + 1]) {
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

    /// 读音相同或相近，但互换以后句子照样通顺、意思相反的字：听写不会替人改主意，这种换字不算纠错
    private static let oppositePairs: [Set<UnicodeScalar>] = [["买", "卖"], ["那", "哪"], ["收", "售"], ["受", "授"], ["没", "每"]]

    /// 换掉这个字，意思或者数量就变了。数量只能照抄：数字之间不能互换，数量里的字也不能靠同音字变出来、变没（「四十四」→「是十四」）
    private static func changesMeaning(src: [UnicodeScalar], at i: Int, pol: [UnicodeScalar], at j: Int) -> Bool {
        let (old, new) = (src[i], pol[j])
        if old == new { return false }
        return numerals.contains(Character(old)) && numerals.contains(Character(new))
            || oppositePairs.contains([old, new])
            || isInQuantity(src, i) || isInQuantity(pol, j)
    }

    /// 和别的数字连在一起，或者后面跟着量词的数字；「一般」「统一」这类词里的「一」不算
    private static func isInQuantity(_ text: [UnicodeScalar], _ i: Int) -> Bool {
        guard digitScalars.contains(text[i]) else { return false }
        return i > 0 && digitScalars.contains(text[i - 1])
            || i + 1 < text.count && (digitScalars.contains(text[i + 1]) || classifiers.contains(Character(text[i + 1])))
    }

    /// 把要分清的两个同音字弄混了：「陈老师不是程老师」换成「程老师不是陈老师」或「程老师不是程老师」。
    /// 换上去的字在「不是」另一边也有，前后还挨着同样的字，说明两个字是特意区分的，不是听错；两个字互相对调也一样
    private static func confusesContrast(_ replaced: [(src: Int, new: UnicodeScalar)], src: [UnicodeScalar], isMarker: [Bool]) -> Bool {
        guard !replaced.isEmpty else { return false }
        let contrasts = src.indices.dropLast().filter { src[$0] == "不" && src[$0 + 1] == "是" && !isMarker[$0] }
        return replaced.contains { at, new in
            if replaced.contains(where: { $0.new == src[at] && src[$0.src] == new }) { return true }
            return src.indices.contains { k in
                guard src[k] == new, contrasts.contains(where: { min(at, k) < $0 && $0 < max(at, k) }) else { return false }
                return [-1, 1].contains { src.indices.contains(at + $0) && src.indices.contains(k + $0) && src[at + $0] == src[k + $0] }
            }
        }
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

    // MARK: - Repair Marker

    /// 原文里真的在改口吗。两道护栏用同一个判断：只有改口才可以丢掉一部分数值
    static func hasRepairMarker(_ text: String) -> Bool {
        let (scalars, pauseAfter) = contentScalarsAndPauses(text)
        return repairMarkerMask(src: scalars, pauseAfter: pauseAfter).contains(true)
    }

    /// 哪些字属于改口标记
    private static func repairMarkerMask(src: [UnicodeScalar], pauseAfter: [Bool]) -> [Bool] {
        var isMarker = [Bool](repeating: false, count: src.count)
        for marker in repairMarkers.map({ Array($0.unicodeScalars) }) {
            for i in stride(from: 0, through: src.count - marker.count, by: 1)
            where src[i..<(i + marker.count)].elementsEqual(marker)
                && isRepairMarker(from: i, to: i + marker.count, src: src, pauseAfter: pauseAfter) {
                for k in i..<(i + marker.count) { isMarker[k] = true }
            }
        }
        return isMarker
    }

    /// 前面紧挨着这些字时，「不对／不是／错了」是谓语或连词：「也不对」「都错了」「而不是」「要不是」
    private static let predicateAdverbs = Set("也都又还就并可而要岂倒才".unicodeScalars)
    /// 只在犹豫时说的语气词。「啊哦噢」还常挂在句尾（「三点哦不是四点」），「额」还是「金额」的后半，这几个前面有停顿才算
    private static let hesitations = Set("嗯呃哎诶唉".unicodeScalars)

    /// 「不是」最常见的用法是对比：「发给小王不是小李」说的是小王，当成改口只留后半句，意思就反了。
    /// 真的在改口时，「不是」单独成一顿（「三点，不是，四点」），或者带着语气词、说了两遍、后面又起一个「是」。
    /// 看不出来就不算：原话照上，只是没整理；弄错了，上屏的是相反的意思
    private static func isRepairMarker(from start: Int, to end: Int, src: [UnicodeScalar], pauseAfter: [Bool]) -> Bool {
        // 停在标记上，后面还没有新说法：算标记，免得只删一半
        guard end < src.count else { return true }
        let previous = start > 0 ? src[start - 1] : nil
        let attached = start > 0 && !pauseAfter[start - 1]
        let inSaid = src[start] == "错" && attached && (previous == "说" || previous == "讲")
        if attached, !inSaid, let previous, predicateAdverbs.contains(previous) { return false }
        if src[start] != "不" {
            // 「做了八道，错了三道」：「错了」后面直接跟数量，说的是错了几个
            let next = src[end - 1] == "了" || src[end] != "了" ? end : end + 1
            guard next < src.count, !pauseAfter[next - 1], numerals.contains(Character(src[next])) else { return true }
            guard src[start] != "错" || inSaid else { return false }
            // 「说错了」可以是「说错了，四点」漏了停顿，也可以是「写了五个，说错了两个」：另起一句、后面数的又是话，才是后一种
            let clauseStart = inSaid ? start - 1 : start
            let unit = src[next...].first { !numerals.contains(Character($0)) }
            return clauseStart > 0 && !pauseAfter[clauseStart - 1] || unit.map { !"个句字道题处遍次条页".unicodeScalars.contains($0) } ?? true
        }
        let isNot = Array("不是".unicodeScalars)
        guard src[start..<end].elementsEqual(isNot) else { return true }

        if let previous {
            if hesitations.contains(previous) { return true }
            if interjections.contains(Character(previous)), start == 1 || pauseAfter[start - 2] { return true }
            // 转述或回答问题：「她说，不是，她没去过」「是三号楼吗，不是，是四号楼」
            if "说讲问答吗".unicodeScalars.contains(previous) { return false }
        }
        if src[end...].starts(with: isNot) || src[..<start].suffix(2).elementsEqual(isNot) { return true }
        // 「是不是」是在问；「这不是」「那不是」是一句话的主语加谓语
        if attached, let previous, "是这那".unicodeScalars.contains(previous) { return false }
        guard pauseAfter[end - 1] else { return src[end] == "是" }
        guard attached else { return true }
        // 「三号不是，四号才是」：后半句自己带「是」，和「不是」对着说
        let clause = src[(pauseAfter[..<(start - 1)].lastIndex(of: true).map { $0 + 1 } ?? 0)..<start]
        let next = src[end...(pauseAfter[end...].firstIndex(of: true) ?? src.count - 1)]
        return clause.contains("是") || !next.dropFirst().contains("是")
    }

    // MARK: - Repair Rule

    static let interjections = Set<Character>("嗯呃啊额哦噢哎诶唉")
    /// 改口标记后面、新说法前面的连接语
    private static let repairLeadIns = ["应该是", "我是说", "应该", "还是", "是"].map { Array($0.unicodeScalars) }

    /// 「X，不对，Y」只留 Y。删掉的一段里有「不对」还不够，要看是不是真的在改口：
    /// 「妈妈说不是，爸爸说是」「密码不对，你再核对一下」是正常的话；「在十二楼，不对，十二楼在装修」是补充说明，删成「在十二楼，装修」意思就反了
    private static func isAllowedRepair(
        src: [UnicodeScalar], pauseAfter: [Bool], isMarker: [Bool], srcStart: Int, srcEnd: Int, equalBefore: Int
    ) -> Bool {
        // 同一处删除有几种等价的对齐，统一往左移，让它从被换掉的内容开始：「五点[到，不对，五点]是」就是「[五点到，不对]，五点是」。
        // 移到以改口标记结尾为止：「价格是[三百，不是]，五百」再移就把「不是」拆开了
        var start = srcStart
        var end = srcEnd
        while srcStart - start < equalBefore, src[start - 1] == src[end - 1], !isMarker[end - 1] {
            start -= 1
            end -= 1
        }

        // 标记：最后一处「不对／不是／错了／说错了」，连同重复的标记和前面的语气词（哦不对、不是不是）。
        // 标记要删就整个删掉，不能把「说错」删了留个「了」
        guard end < src.count, !isMarker[end], let last = isMarker[start..<end].lastIndex(of: true) else { return false }
        let markerEnd = last + 1
        var markerStart = last
        while markerStart > start, isMarker[markerStart - 1] || interjections.contains(Character(src[markerStart - 1])) { markerStart -= 1 }

        // 只能换掉标记前的这一小句，而且要有内容被换掉
        guard src[start..<markerStart].contains(where: { !interjections.contains(Character($0)) }),
              !pauseAfter[start..<(markerStart - 1)].contains(true) else { return false }
        let old = src[start..<markerStart].map(Character.init)

        // 新说法要原样留下，最多去掉「是／应该是／还是」
        let newStart = skippingLeadIns(src[...], from: markerEnd)
        guard end <= newStart, newStart < src.count else { return false }
        let new = src[newStart...].prefix(16).map(Character.init)

        // 只换后半句的，接起来还得是说话人的意思
        let clauseStart = pauseAfter[..<start].lastIndex(of: true).map { $0 + 1 } ?? 0
        let clauseEnd = pauseAfter[newStart...].firstIndex(of: true) ?? src.count - 1
        guard keepsSense(head: src[clauseStart..<start].map(Character.init), old: old,
                         new: src[newStart...clauseEnd].map(Character.init),
                         changesMind: src[markerEnd...].starts(with: "还是".unicodeScalars)) else { return false }

        let attached = !pauseAfter[markerStart - 1]
        let wholeClause = start == 0 || pauseAfter[start - 1]
        // 「他说不对」「妈妈说不是」：转述的内容
        if attached, src[markerStart] == "不", ["说", "讲"].contains(src[markerStart - 1]) { return false }
        // 只在标记前面找连接语：「我是说错了」里的「说」属于标记，不是「我是说」
        if losesHead(old: src[skippingLeadIns(src[..<markerStart], from: start)..<markerStart].map(Character.init), new: new) { return false }
        // 标记紧跟在内容后面，或整个小句都被换掉时，前后要是同一类内容，否则「不对」就是这句话的谓语
        if attached || wholeClause {
            let bothNumeric = old.contains(where: numerals.contains) && new.prefix(2).contains(where: numerals.contains)
            if src[markerEnd...].starts(with: "还是".unicodeScalars) {
                // 「我觉得他是对的，不对，还是错的」：「还是」后面常常从半截说起，前面的主语还要用。接着说的是前面有的词，或者前面也是「还是」，才是整个换掉
                guard new.count >= 2, [String(new.prefix(2)), "还是"].contains(where: String(old).contains) else { return false }
            } else {
                guard bothNumeric || new.prefix(2).contains(where: old.contains) else { return false }
            }
            // 「他不是，他弟弟去」：整个小句就是「谁＋不是」，这个「不是」是谓语。前后都是数量或日期时才是改口（「三点不是，四点」「周四不是，周五」）
            if attached, wholeClause, src[markerStart..<markerEnd].elementsEqual("不是".unicodeScalars),
               !(old.contains(where: numerals.contains) && new.prefix(3).contains(where: numerals.contains)) { return false }
        }
        // 整个小句换掉，留下的就是最后的说法；只换半句时，后半句可能是在补充说明，接上去就不通了
        return wholeClause || !(isRemark(old: old, new: src[markerEnd...].prefix(16).map(Character.init)) || isRemark(old: old, new: new)
            || leavesOldHead(old: old, new: new, before: src[..<start].suffix(4).map(Character.init)))
    }

    /// 改口只换一小句的后半截：「今天[加班，不对，还是]开会吧」留下 head「今天」，old「加班」换成 new「开会吧」（只到这一小句末尾）。
    /// 接起来还是不是说话人的意思。这几种不是，照原话：
    /// - head 是否定的：「今天不[加班了，不对，还是]加班吧」接上去正好说反，要否定的还是不是这个也说不准（「不是[三百，不对，是]五百」）。
    ///   「还是」和句尾的「吧」是改了主意，head 里说过不做的也算
    /// - new 说的还是 old 那件事，那么要改的就是 head：「明天的会取消[开了，不对，还是]开吧」「我懒得[去超市了，不对，还是]去超市吧」
    /// - new 把 head 又说了一遍，它自己就是完整的一句：「小王送[小李回家，不对，还是]小李送小王回家」。
    ///   重说的是「放在、送到、发给」的不算，head 就是要放、要送的那个东西：「快递放在[门口，不对，放在]快递柜」
    /// - new 拿 old 里的东西当话题，另说一件事（见 isRemark）。「把、给、让」和后面的宾语不能拆开：「把[窗户打开，不对，]窗户坏了」
    static func keepsSense(head: [Character], old: [Character], new: [Character], changesMind: Bool) -> Bool {
        guard !head.isEmpty else { return true }
        let headText = String(head)
        if isNegative(headText) { return false }
        // 「会议推迟到[周三，不对，]周四吧」换的是日子，还是要推迟
        if changesMind || new.last == "吧", head.last == "少" || head.last != "到" && declining.contains(where: headText.contains) { return false }
        // 数往后多说了一截的，是另一个数：「三点，不对，三点半」。「暂停[续费，不对，还是]续费一年」不是
        let said = squeezed(old), saying = squeezed(new)
        let goesOnCounting = said.contains(where: numerals.contains) && saying.dropFirst(said.count).first.map(numerals.contains) ?? false
        if saying.starts(with: said) && !goesOnCounting || isRemark(old: old, new: new) { return false }
        if let last = head.last, "把将被给让叫跟和".contains(last), zip(old, new).prefix(while: ==).count >= 2 { return false }
        if repeatsPlacing(old, new) { return true }
        // 「约在十二月[九号，不对，]十二号」：两边都是数，碰巧有一样的数字，不算又说了一遍
        let areNumbers = [old, new].allSatisfy { $0.first.map(numerals.contains) ?? false }
        let added = Set(new).subtracting(old).subtracting(weakCharacters).subtracting(areNumbers ? numerals : [])
        return head.filter(added.contains).count < 2
    }

    /// 本身就是「不做、不要、不愿意」的意思
    private static let declining = ["取消", "拒绝", "放弃", "懒得", "后悔", "停止", "反对", "忘了", "忘记", "暂停", "暂缓", "推迟", "停掉", "推掉", "戒掉",
                                    "避免", "防止", "阻止", "禁止", "免得", "省得", "我怕", "害怕", "讨厌", "谢绝"]
    private static let weakCharacters = Set<Character>("的了着过吧呢啊吗呀嘛哦啦个")

    /// 去掉语气词和量词「个」，叠着说的算一个（「看看」就是「看」）；数字不能动
    private static func squeezed(_ text: [Character]) -> [Character] {
        text.reduce(into: []) { result, char in
            if !weakCharacters.contains(char), char != result.last || numerals.contains(char) { result.append(char) }
        }
    }

    /// 里面有「不没别」，但不表示否定：在问（是不是、有没有），或者只是词里的一个字。
    /// 「个别、区别、告别」不算在内：和「这个＋别发」「小区＋别去」「广告＋别发」分不开
    private static let harmlessNegations = try! NSRegularExpression(
        pattern: "([^不没别])[不没]\\1|^(?:不过|要不)(?=.)|不好意思|对不起|差不多|说不定|特别|(?<!部)分别|别[人的]")

    /// 小句的前半截（要留下的部分）带不带否定
    static func isNegative(_ head: some StringProtocol) -> Bool {
        let head = String(head)
        guard head.contains(where: "不没别甭".contains) else { return false }
        let rest = harmlessNegations.stringByReplacingMatches(in: head, range: NSRange(head.startIndex..., in: head), withTemplate: "")
        return rest.contains(where: "不没别甭".contains)
    }

    private static func skippingLeadIns(_ src: ArraySlice<UnicodeScalar>, from start: Int) -> Int {
        var i = start
        while let leadIn = repairLeadIns.first(where: { src[i...].starts(with: $0) }) { i += leadIn.count }
        return i
    }

    /// 新说法是在说明同一个东西，不是把它换掉：数值没变（「五点到，不对，五点是飞机起飞」），或者拿它当主语
    /// （「给你了，不对，给你的是门卡」「五次，错了，三次是手滑」「通知家长开会，不对，家长已经知道了」）
    private static func isRemark(old: [Character], new: [Character]) -> Bool {
        let shared = zip(old, new).prefix { $0 == $1 }.count
        if let k = new[..<shared].firstIndex(where: numerals.contains) {
            let value = numericValue(in: new, at: k)
            if !value.isEmpty, value == numericValue(in: old, at: k) { return true }
        }
        if shared >= 2, let next = new[shared...].first, commenting.contains(next), !startsWithNoun(new[shared...]) { return true }
        let value = numericValue(in: new, at: 0)
        return !value.isEmpty && old.contains(where: numerals.contains)
            && new.dropFirst(value.count).prefix(3).dropFirst().contains("是") && !old.contains("是")
    }

    /// 主语后面、谓语前面的字。重说过的几个字后面紧跟着它们，那几个字就是主语
    private static let commenting = Set<Character>("是的太很更已都也就才又还刚正没不在有会要能可应肯得")
    /// 这些字开头的名词：「想喝[雪碧，不对，想喝]可乐」。列不全，漏掉的照原话
    private static let nouns = try! NSRegularExpression(pattern: "^(?:会议(?!论)|会计(?![较划算])|会[员场务]|会所(?![有以])|会客(?!气)|会展(?![开示现])"
        + "|会长(?![大高出胖期])|可乐(?!意)|可可(?![爱怜怕惜靠])|可[口颂]|肯德基|太[太湖阳]|太原(?![始生])|太仓(?!促)|太古[里汇]|太极(?!端)"
        + "|正门|正对面|正中[间央]|正[前后上下]方|正[东南西北]|正式(?=合同|员工|版)|有线(?!索)|有机(?!会)|有关(?!系|联)"
        + "|都市|都江堰|不锈钢|能量|应用|应届|更衣)")
    private static func startsWithNoun(_ text: ArraySlice<Character>) -> Bool {
        let text = String(text)
        return nouns.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) != nil
    }

    /// 重说的几个字是一个动作，连着去向：「放在、送到、发给」，不是主语。前面留下的是做这件事的人或者东西。
    /// 「住在四楼的是小王」是在说谁住四楼
    private static func repeatsPlacing(_ old: [Character], _ new: [Character]) -> Bool {
        let shared = zip(old, new).prefix(while: ==).count
        return shared >= 2 && "在到给往".contains(new[shared - 1]) && !String(new).contains("的是")
    }

    /// 新说法从旧说法的哪里开始重说，就只能从哪里开始删，再往前的没有被改掉：
    /// 「二十六号三单元，错了，是二单元」重说的是「三单元」，把「二十六号」也删了就丢了门牌
    private static func losesHead(old: [Character], new: [Character]) -> Bool {
        // 数值不同也算同一类内容，都当成一个 0 来比
        func shape(_ chars: [Character]) -> [Character] {
            chars.reduce(into: []) { shape, char in
                guard numerals.contains(char) else { return shape.append(char) }
                if shape.last != "0" { shape.append("0") }
            }
        }
        let (old, new) = (shape(old), shape(new))
        var longest = 0
        var head = 0
        for i in old.indices {
            for j in new.indices {
                let shared = zip(old[i...], new[j...]).prefix { $0 == $1 }.count
                if shared > longest || shared == longest && i - j < head { (longest, head) = (shared, i - j) }
            }
        }
        // 只有一个字一样，可能是碰巧
        return longest >= 2 && head > 0 && !strippingFillers(String(old[..<head])).isEmpty
    }

    /// 前面还留着没换掉的旧说法：「明天上午，不对，后天上午」删成「明天后天上午」
    private static func leavesOldHead(old: [Character], new: [Character], before: [Character]) -> Bool {
        guard old.count >= 2 else { return false }
        for k in 1...4 where new.dropFirst(k).starts(with: old) {
            return before.suffix(k).contains(where: new.prefix(k).contains)
        }
        return false
    }

    // MARK: - Delete Rule

    private static func strippingFillers(_ text: String) -> String {
        var remaining = text
        while let range = fillersLongestFirst.lazy.compactMap({ remaining.range(of: $0) }).first { remaining.removeSubrange(range) }
        return remaining
    }

    private static func isAllowedDelete(
        scalars: [UnicodeScalar],
        src: [UnicodeScalar],
        pauseAfter: [Bool],
        srcStart: Int,
        srcEnd: Int
    ) -> Bool {
        let r = String(String.UnicodeScalarView(scalars))

        // 「就是说」后面直接跟着「说」的补语或宾语：这个「说」是动词，不是口头禅
        if r.hasSuffix("就是说"), !pauseAfter[srcEnd - 1],
           isVerbShuo(followedBy: String(String.UnicodeScalarView(src[srcEnd...].prefix(2)))) {
            return false
        }

        // 「那个就是我说的店」「这个是给你的」：「那个／这个」后面直接是「是／就是」时是主语，不是口头禅
        for i in srcStart..<(srcEnd - 1) where src[i + 1] == "个" && (src[i] == "那" || src[i] == "这") && !pauseAfter[i + 1] {
            let next = src[(i + 2)...]
            if next.first == "是" || next.starts(with: "就是".unicodeScalars) && !next.starts(with: "就是说".unicodeScalars) {
                return false
            }
            // 「这个月的账单」「那个时候，」：这几个词前面一定要有「这个／那个」，删了句子就不通
            if let noun = ["月", "星期", "礼拜", "时候"].first(where: { next.starts(with: $0.unicodeScalars) }) {
                let rest = next.dropFirst(noun.unicodeScalars.count)
                if rest.isEmpty || pauseAfter[rest.startIndex - 1] || rest.first == "的" { return false }
            }
        }

        // (a) 最长优先反复剥离口头禅 -> 剥完为空则放行（先保护「呃逆」「呢子」「嗯哼」「额度」「额外」「金额」等实词语素）
        let prevScalar = srcStart > 0 ? src[srcStart - 1] : nil
        let nextScalar = srcEnd < src.count ? src[srcEnd] : nil
        if let last = scalars.last, let next = nextScalar, !pauseAfter[srcEnd - 1],
           last == "呃" && next == "逆" || last == "呢" && "子绒喃".unicodeScalars.contains(next) || last == "嗯" && next == "哼" {
            return false
        }
        if r.hasSuffix("额"), let next = nextScalar, preservedEFollowers.contains(next) {
            return false
        }
        if r.hasPrefix("额"), let prev = prevScalar, preservedEPreceders.contains(prev) {
            return false
        }

        let remaining = strippingFillers(r)
        if remaining.isEmpty {
            return true
        }

        // (b) 剩余段 s 是否为相邻 1-4 字单元 u 重复 k>=1 次的口吃（排除数字串与礼貌叠词）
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

        // (c) 其余无理由删除 -> 拒收
        return false
    }
}
