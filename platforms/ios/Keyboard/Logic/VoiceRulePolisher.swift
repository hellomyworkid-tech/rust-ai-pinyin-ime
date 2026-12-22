import Foundation

/// 确定性中文口语语音整理器（零模型、零额外内存、< 1 ms、零幻觉）：
/// - 去除安全边界上的句首/句中无意义口头禅与语气词（保护实词「那个苹果」「也就是说」等）；
/// - 折叠口吃与无意义重复（保护「看看」「研究研究」「谢谢」「可以可以」等正常叠词）；
/// - 按高置信模式处理显式改口（「明天，不对，后天」「发给张三，哦不是，发给李四」「三箱，错了，是五箱」等），
///   绝不误伤正常否定句（「不是明天去，是后天再去」）与谓语「不对」（「这个方案不对，需要再改一下」）。
///
/// 既可作为无本地模型时的即时离线兜底，也可作为小参数本地模型的前置清洗与超时回退。
enum VoiceRulePolisher {
    private static let leadingInterjections = ["嗯", "呃", "额", "啊", "哎", "诶"]
    private static let leadingDiscourseFillers = ["怎么说呢", "就是说", "然后呢", "其实呢"]
    private static let preservedAiFollowers: Set<Character> = ["呀", "哟", "呦"]
    private static let preservedAhFollowers: Set<Character> = ["哈", "呀", "哟", "呦"]
    private static let ePauseChars: Set<Character> = ["，", ",", "、", "。", ".", "…", " "]
    private static let eFollowFillers = ["那个", "就是说", "嗯", "呃"]
    private static let affirmativeEnEnFollowers = ["好的", "好", "行", "对", "知道", "明白", "收到", "谢谢"]

    /// 句首「那个」紧跟停顿标点后，仅在后接明显完整主语/时间/连词起句时才视为口头禅
    /// （绝不误删「那个就行」「那个让人很头疼」「那个给你留着」「那个先放着」「那个，放这里」等指示代词主语/话题）
    private static let safeNaGePauseClauseStarters = [
        "我们", "你们", "他们", "咱们", "今天", "明天", "后天", "昨天", "上午", "下午", "晚上",
        "一共", "大家", "其实", "另外", "如果", "因为", "所以", "但是",
    ]
    /// 句中「就是说」后面紧接以下语素时属于真实词语（「说明书」「说服」「说话」「说说」「说法」等），严禁拆词误删
    private static let blockedShuoCompoundFollowers: Set<Character> = [
        "明", "服", "话", "法", "说", "书", "唱", "笑", "谎", "媒", "情", "辞", "词",
        "教", "穿", "破", "漏", "透", "通", "清", "准", "完", "白", "得", "不", "着", "过", "了", "出", "起", "道", "来",
    ]
    /// 句中「就是说」前面若紧邻以下字符，通常属于正常谓语/解释表达（「也就是说」「不就是说」「意思就是说」「讲的就是说」）
    private static let blockedJiuShiShuoPreceders: Set<Character> = [
        "也", "这", "那", "不", "的", "思",
    ]
    /// 「然后呢」前面紧邻转述动词（「他问我然后呢我说没了」）时为引述词，不可误删
    private static let reportingRanHouNePreceders = ["问我", "问你", "问他", "问她", "问", "说", "讲", "听", "答", "回"]

    private static let punctuationChars: Set<Character> = ["，", ",", "、", "。", "？", "?", "！", "!", "；", ";", "：", ":"]
    private static let clauseBreakChars: Set<Character> = ["，", ",", "、", "。", "？", "?", "！", "!", "；", ";", "：", ":"]

    private static let stutterTwoCharRegex = try! NSRegularExpression(
        pattern: "(这个|那个|就是|然后|因为|所以|我们|你们|他们|如果|但是|其实)(?:[，,、\\s]*\\1)+"
    )
    private static let stutterOneCharRegex = try! NSRegularExpression(
        pattern: "([我你他她它这那呃额])\\1+|(嗯)\\2{2,}"
    )
    private static let leadingIsolatedErRegex = try! NSRegularExpression(
        pattern: "^呃+\\s*[，,、。\\.…]+\\s*"
    )
    private static let postPunctIsolatedErRegex = try! NSRegularExpression(
        pattern: "([。？！?!；;，,、：:\\.])\\s*呃+\\s*[，,、。\\.…]+\\s*"
    )
    /// 仅清理双侧逗号夹住的纯语气词（嗯/呃/额/啊/就是说）或「语气词+那个」，不再误删「这个，那个，都要」「我要的是红色，那个，不是蓝色」中的指示代词「那个」
    private static let midPauseInterjectionRegex = try! NSRegularExpression(
        pattern: "([，,、])\\s*(?:(?:嗯|呃|额|啊)(?:[，,、\\s]*那个)?|就是说)\\s*(?=[，,、])"
    )
    private static let midNeJiuShiShuoRegex = try! NSRegularExpression(
        pattern: "呢[，,、\\s]*就是说[，,、\\s]*"
    )
    private static let midJiuShiShuoRegex = try! NSRegularExpression(
        pattern: "就是说[，,、\\s]*"
    )
    private static let midRanHouNeRegex = try! NSRegularExpression(
        pattern: "[，,、\\s]*然后呢[，,、\\s]*"
    )
    /// 显式改口标记：
    /// - 单独的「错了」「不对」后方必须紧跟停顿标点 `[，,、]`，防止把正常谓语「我做了五次，错了三次」「买了三箱，错了一箱」「周二，不对外开放」误当改口删掉
    /// - 明确的口语改口短语（不对不对 / 哦不是 / 啊不是 / 哦不对 / 说错了 / 讲错了 / 不是不是）保留较宽松的尾部停顿匹配
    private static let repairMarkerRegex = try! NSRegularExpression(
        pattern: "(?:[，,、]\\s*(?:不对不对|哦不是|啊不是|哦不对|说错了|讲错了|不是不是)\\s*[，,、]?|[，,、]\\s*(?:不对|错了)\\s*[，,、]|(?:不对不对|哦不是|啊不是|哦不对|说错了|讲错了|不是不是)[，,、])"
    )
    private static let repeatedPauseRegex = try! NSRegularExpression(
        pattern: "[，,、]{2,}"
    )

    // 显式改口的同类别槽位正则（分别匹配 before 末尾 / after 开头）
    private static let relativeDayPattern = "(?:大前天|大后天|前天|昨天|今天|明天|后天)"
    private static let weekdayPattern = "(?:(?:这|本|下|上)?(?:周|星期|礼拜)[一二三四五六日天])"
    private static let clockTimeWithPeriodPattern = "(?:上午|中午|下午|晚上|凌晨|早上)[零一二两三四五六七八九十\\d]{1,3}点(?:半|[零一二三四五六七八九十\\d]{1,3}分?)?"
    private static let clockTimeBarePattern = "[零一二两三四五六七八九十\\d]{1,3}点(?:半|[零一二三四五六七八九十\\d]{1,3}分?)?"
    private static let numClassifierPattern = "([零一二两三四五六七八九十百千万\\d]+)(小时|分钟|公斤|厘米|公里|号楼|[个只箱件份次天周月年块元角分斤两克米秒台张本条瓶杯碗套组页行遍趟人位家栋层号楼])"
    private static let bareNumberEndRegex = try! NSRegularExpression(pattern: "(?:是|大概|大约|约|共|为)([零一二两三四五六七八九十百千万亿\\d]+)$")
    private static let bareNumberStartRegex = try! NSRegularExpression(pattern: "^([零一二两三四五六七八九十百千万亿\\d]+)(?:$|[，,、。？！?!左右上下块元])")

    private static let slotPairs: [(end: NSRegularExpression, start: NSRegularExpression)] = [
        (
            try! NSRegularExpression(pattern: relativeDayPattern + "$"),
            try! NSRegularExpression(pattern: "^" + relativeDayPattern)
        ),
        (
            try! NSRegularExpression(pattern: weekdayPattern + "$"),
            try! NSRegularExpression(pattern: "^" + weekdayPattern)
        ),
        (
            try! NSRegularExpression(pattern: clockTimeWithPeriodPattern + "$"),
            try! NSRegularExpression(pattern: "^" + clockTimeWithPeriodPattern)
        ),
        (
            try! NSRegularExpression(pattern: clockTimeBarePattern + "$"),
            try! NSRegularExpression(pattern: "^" + clockTimeBarePattern)
        ),
    ]

    private static let numClassifierEndRegex = try! NSRegularExpression(pattern: numClassifierPattern + "$")
    private static let numClassifierStartRegex = try! NSRegularExpression(pattern: "^" + numClassifierPattern)

    static func polish(_ raw: String) -> String {
        let base = VoiceTextNormalizer.normalize(raw)
        guard !base.isEmpty else { return "" }

        var text = stripIsolatedEr(base)
        let strippedLeadingEr = text != base && base.hasPrefix("呃") && !text.hasPrefix("呃")
        text = stripLeadingFillers(text, initialStripped: strippedLeadingEr)
        text = collapseStutters(text)
        text = removeMidSentenceFillers(text)
        text = applyExplicitSelfRepairs(text)
        text = stripLeadingFillers(text)
        text = stripIsolatedEr(text)
        text = cleanupPunctuation(text)

        let final = VoiceTextNormalizer.normalize(text)
        return final.isEmpty ? base : final
    }

    /// 窄范围、幂等的孤立「呃」清理：
    /// 仅删除非引用语境下、位于句首或标点之后、后接停顿/句界标点、且后方仍有 ≥ 2 个有效内容字符的孤立「呃」。
    /// 保护「呃逆」「呃，9」「额度不足」「额外费用」「嗯嗯」「那个，放这里」及引号内引述内容。
    static func stripIsolatedEr(_ raw: String) -> String {
        let base = VoiceTextNormalizer.normalize(raw)
        guard !base.isEmpty else { return "" }

        var text = base
        for _ in 0..<6 {
            var changed = false

            // 1) 句首独立「呃，/呃、/呃。」（后方需有 ≥ 2 个有效内容字符）
            if let match = firstMatch(leadingIsolatedErRegex, in: text),
               let swiftRange = Range(match.range, in: text) {
                let after = dropLeadingPauses(String(text[swiftRange.upperBound...]))
                if hasSubstantialContent(after) {
                    text = after
                    changed = true
                    continue
                }
            }

            // 2) 中英文标点后的独立「呃，/呃、/呃。」（跳过引号内引述；保留前标点；后方需有 ≥ 2 个有效内容字符）
            let quotes = quotedRanges(in: text)
            let ns = text as NSString
            let matches = postPunctIsolatedErRegex.matches(in: text, range: NSRange(location: 0, length: ns.length))
            for match in matches {
                guard let fullRange = Range(match.range, in: text),
                      let punctRange = Range(match.range(at: 1), in: text) else {
                    continue
                }
                if overlapsQuotedRange(fullRange, in: quotes) {
                    continue
                }
                let after = String(text[fullRange.upperBound...])
                guard hasSubstantialContent(after) else {
                    continue
                }
                let punct = String(text[punctRange])
                let before = String(text[..<fullRange.lowerBound])
                let needsSpace = isASCIIPunct(punct) && (after.first.map(isASCIIAlnumChar) == true)
                text = before + punct + (needsSpace ? " " : "") + after
                changed = true
                break
            }

            if !changed { break }
        }

        let final = VoiceTextNormalizer.normalize(text)
        return final.isEmpty ? base : final
    }

    // MARK: - 1. 句首安全口头禅

    private static func stripLeadingFillers(_ input: String, initialStripped: Bool = false) -> String {
        var current = input
        var strippedAnyFiller = initialStripped

        while true {
            var changed = false

            // 去掉前导孤立逗号/顿号（仅在已经删过前缀时）
            if strippedAnyFiller {
                let trimmed = dropLeadingPauses(current)
                if trimmed != current, hasSubstantialContent(trimmed) {
                    current = trimmed
                    changed = true
                }
            }

            // 1) 句首多字口头禅（就是说 / 怎么说呢 / 然后呢 / 其实呢）
            for filler in leadingDiscourseFillers {
                if current.hasPrefix(filler) {
                    let rest = dropLeadingPauses(String(current.dropFirst(filler.count)))
                    if hasSubstantialContent(rest) {
                        current = rest
                        strippedAnyFiller = true
                        changed = true
                        break
                    }
                }
            }
            if changed { continue }

            // 2) 句首单字语气词（嗯 / 呃 / 额 / 啊 / 哎 / 诶），保护实词前缀与独立应答
            for filler in leadingInterjections {
                if current.hasPrefix(filler) {
                    let afterFiller = String(current.dropFirst(filler.count))
                    if filler == "哎", let first = afterFiller.first, preservedAiFollowers.contains(first) {
                        continue
                    }
                    if filler == "啊", let first = afterFiller.first, preservedAhFollowers.contains(first) {
                        continue
                    }
                    if filler == "呃", afterFiller.first == "逆" {
                        continue
                    }
                    if filler == "额" || filler == "啊" || filler == "诶" {
                        // 保护「额度」「额外」「额头」「啊里(阿里)」「诶你到哪了」等实词/称呼起句：仅后接停顿标点或明确口头禅时才视作语气词
                        let hasPauseAfter = afterFiller.first.map { ePauseChars.contains($0) } ?? false
                        let hasFillerAfter = eFollowFillers.contains { afterFiller.hasPrefix($0) }
                        guard hasPauseAfter || hasFillerAfter else {
                            continue
                        }
                    }
                    if filler == "嗯", afterFiller.first == "嗯" {
                        // 保护独立应答「嗯嗯」「嗯嗯。」及礼貌肯定起手「嗯嗯好的」
                        let afterDouble = dropLeadingPauses(String(afterFiller.dropFirst()))
                        if !hasSubstantialContent(afterDouble)
                            || affirmativeEnEnFollowers.contains(where: { afterDouble.hasPrefix($0) }) {
                            continue
                        }
                    }
                    let rest = dropLeadingPauses(afterFiller)
                    if hasSubstantialContent(rest) {
                        current = rest
                        strippedAnyFiller = true
                        changed = true
                        break
                    }
                }
            }
            if changed { continue }

            // 3) 句首「那个」：仅在前面已去过语气词（如「嗯那个…」），或后跟停顿且接明确整句起手词时删除；
            // 保护「那个就行」「那个让人很头疼」「那个给你留着」「那个先放着」「那个，放这里」等指示代词
            if current.hasPrefix("那个") {
                let after = String(current.dropFirst(2))
                let afterTrimmed = dropLeadingPauses(after)
                let followedByPause = after.first.map { $0 == "，" || $0 == "," || $0 == "、" || $0 == " " } ?? false
                let followedByPauseClauseStarter = followedByPause
                    && safeNaGePauseClauseStarters.contains { afterTrimmed.hasPrefix($0) }
                    && contentCount(afterTrimmed) >= 5
                if (strippedAnyFiller || followedByPauseClauseStarter),
                   hasSubstantialContent(afterTrimmed) {
                    current = afterTrimmed
                    strippedAnyFiller = true
                    changed = true
                }
            }

            if !changed { break }
        }
        return current
    }

    // MARK: - 2. 口吃与无意义重复折叠

    private static func collapseStutters(_ input: String) -> String {
        var text = replaceStutterTwoCharOutsideQuotes(in: input)
        text = replaceStutterOneCharOutsideQuotes(in: text)
        return text
    }

    /// 折叠双字口吃，但保护独立赞同叠语「就是就是，……」（句首/标点后紧接停顿标点）
    private static func replaceStutterTwoCharOutsideQuotes(in text: String) -> String {
        let quotes = quotedRanges(in: text)
        let ns = text as NSString
        let matches = stutterTwoCharRegex.matches(in: text, range: NSRange(location: 0, length: ns.length))
        guard !matches.isEmpty else { return text }
        var out = text
        for match in matches.reversed() {
            guard let fullRange = Range(match.range, in: out),
                  let grpRange = Range(match.range(at: 1), in: out),
                  !overlapsQuotedRange(fullRange, in: quotes) else {
                continue
            }
            let unit = String(out[grpRange])
            if unit == "就是" {
                let before = out[..<fullRange.lowerBound]
                let after = out[fullRange.upperBound...]
                let atClauseStart = before.isEmpty || before.last.map({ clauseBreakChars.contains($0) }) == true
                let followedByBreak = after.isEmpty || after.first.map({ clauseBreakChars.contains($0) }) == true
                if atClauseStart && followedByBreak {
                    continue
                }
            }
            out.replaceSubrange(fullRange, with: unit)
        }
        return out
    }

    // MARK: - 3. 句中明确口头禅

    private static func removeMidSentenceFillers(_ input: String) -> String {
        var text = stripIsolatedEr(input)

        // 标点夹住的纯停顿口头禅：，嗯， / ，那个， / ，就是说， -> ，（跳过引号内引述）
        for _ in 0..<4 {
            let next = replaceAllOutsideQuotes(midPauseInterjectionRegex, in: text, groupIndex: 1)
            if next == text { break }
            text = next
        }

        // 「呢就是说」直接去除（跳过引号内引述）
        text = replaceAllOutsideQuotes(midNeJiuShiShuoRegex, in: text, literalReplacement: "")

        // 句中独立「就是说」（不碰「也就是说」「这就是说」「那就是说」及引号内引述）
        text = replaceMidJiuShiShuo(text)

        // 句中「然后呢」（前后均有实质内容时转为逗号；句末「然后呢？」及引号内引述保留）
        text = replaceMidRanHouNe(text)

        return text
    }

    private static func replaceMidJiuShiShuo(_ input: String) -> String {
        var text = input
        for _ in 0..<4 {
            let quotes = quotedRanges(in: text)
            let ns = text as NSString
            let matches = midJiuShiShuoRegex.matches(in: text, range: NSRange(location: 0, length: ns.length))
            var replaced = false
            for match in matches {
                guard let swiftRange = Range(match.range, in: text) else { continue }
                if overlapsQuotedRange(swiftRange, in: quotes) { continue }
                let before = String(text[..<swiftRange.lowerBound])
                let after = String(text[swiftRange.upperBound...])
                guard hasSubstantialContent(after) else { continue }

                // 保护「也就是说」「不就是说」「意思就是说」「讲的就是说」等正常谓语/解释句
                if let prevChar = before.last, blockedJiuShiShuoPreceders.contains(prevChar) {
                    continue
                }
                // 保护「说明书」「说服」「说话」「说说」等被「就是说」跨词截断的真实复合词
                let matchedStr = String(text[swiftRange])
                let matchedEndsWithPause = matchedStr.last.map({ $0 == "，" || $0 == "," || $0 == "、" || $0.isWhitespace }) == true
                if !matchedEndsWithPause,
                   let nextChar = after.first,
                   blockedShuoCompoundFollowers.contains(nextChar) {
                    continue
                }
                // 仅当位于分句标点之后（如「今天的情况，就是说上午…」）或简短问候语之后（如「大家好就是说我们…」）时才清理
                let afterClauseBreak = before.isEmpty || before.last.map({ clauseBreakChars.contains($0) }) == true
                let afterGreeting = isShortGreeting(before)
                guard afterClauseBreak || afterGreeting else {
                    continue
                }

                let needsComma = !before.isEmpty && !afterClauseBreak && afterGreeting
                let sep = needsComma ? "，" : ""
                text = before + sep + after
                replaced = true
                break
            }
            if !replaced { break }
        }
        return text
    }

    private static func replaceMidRanHouNe(_ input: String) -> String {
        var text = input
        for _ in 0..<4 {
            let quotes = quotedRanges(in: text)
            let ns = text as NSString
            let matches = midRanHouNeRegex.matches(in: text, range: NSRange(location: 0, length: ns.length))
            var replaced = false
            for match in matches {
                guard let swiftRange = Range(match.range, in: text) else { continue }
                if overlapsQuotedRange(swiftRange, in: quotes) { continue }
                let before = String(text[..<swiftRange.lowerBound])
                let after = String(text[swiftRange.upperBound...])
                guard contentCount(before) >= 2, contentCount(after) >= 2 else { continue }
                // 保护转述引语中的「他问我然后呢我说没了」
                if reportingRanHouNePreceders.contains(where: { before.hasSuffix($0) }) {
                    continue
                }
                let sep = before.last.map({ clauseBreakChars.contains($0) }) == true ? "" : "，"
                text = before + sep + after
                replaced = true
                break
            }
            if !replaced { break }
        }
        return text
    }

    // MARK: - 4. 显式改口

    private static func applyExplicitSelfRepairs(_ input: String) -> String {
        var text = input
        var searchStartOffset = 0

        for _ in 0..<4 {
            let quotes = quotedRanges(in: text)
            let ns = text as NSString
            guard searchStartOffset < ns.length else { break }
            let searchRange = NSRange(location: searchStartOffset, length: ns.length - searchStartOffset)
            guard let match = repairMarkerRegex.firstMatch(in: text, range: searchRange),
                  let swiftRange = Range(match.range, in: text) else {
                break
            }
            if overlapsQuotedRange(swiftRange, in: quotes) {
                searchStartOffset = match.range.location + match.range.length
                continue
            }

            let before = String(text[..<swiftRange.lowerBound])
            let after = dropLeadingPauses(String(text[swiftRange.upperBound...]))
            if let repaired = tryRepair(before: before, after: after) {
                text = repaired
                searchStartOffset = 0
            } else {
                // 无法高置信定位改口范围：保持原样，跳过此标记继续向后找
                searchStartOffset = match.range.location + match.range.length
            }
        }
        return text
    }

    private static func tryRepair(before: String, after: String) -> String? {
        guard !before.isEmpty, !after.isEmpty else { return nil }

        // 1) 共享锚点前缀（例：「把这个文件发给张三」+「发给李四」；「原本是定在下周二」+「定在下周四上线」）
        let afterChars = Array(after)
        let maxAnchorLen = min(4, afterChars.count - 1)
        if maxAnchorLen >= 2 {
            for anchorLen in stride(from: maxAnchorLen, through: 2, by: -1) {
                let anchor = String(afterChars[0..<anchorLen])
                guard !anchor.contains(where: { punctuationChars.contains($0) }) else { continue }
                if let idx = findAnchorInClauseTail(anchor, in: before) {
                    let replacedSpan = String(before[before.index(idx, offsetBy: anchor.count)...])
                    let replacedLen = contentCount(replacedSpan)
                    if replacedLen >= 1 && replacedLen <= 10 {
                        return String(before[..<idx]) + after
                    }
                }
            }
        }

        // 2) 同类别边界槽位（相对日期 / 星期 / 时刻 / 同量词数词）
        let afterCore = stripRepairCopula(after)
        for pair in slotPairs {
            if let endMatch = firstMatch(pair.end, in: before),
               firstMatch(pair.start, in: afterCore) != nil,
               let endRange = Range(endMatch.range, in: before) {
                return String(before[..<endRange.lowerBound]) + afterCore
            }
        }

        if let endMatch = firstMatch(numClassifierEndRegex, in: before),
           let startMatch = firstMatch(numClassifierStartRegex, in: afterCore),
           let beforeUnitRange = Range(endMatch.range(at: 2), in: before),
           let afterUnitRange = Range(startMatch.range(at: 2), in: afterCore),
           before[beforeUnitRange] == afterCore[afterUnitRange],
           let endRange = Range(endMatch.range, in: before) {
            return String(before[..<endRange.lowerBound]) + afterCore
        }

        // 2b) 纯数词槽位改口（例：「价格是三百，不对，是五百」→「价格是五百」）
        if let endMatch = firstMatch(bareNumberEndRegex, in: before),
           let numRange = Range(endMatch.range(at: 1), in: before),
           firstMatch(bareNumberStartRegex, in: afterCore) != nil {
            return String(before[..<numRange.lowerBound]) + afterCore
        }

        // 3) 短前句被「改成 / 换成 / 还是」整体推翻（例：「明天下午，不对不对，改成周五开会」）
        if after.hasPrefix("改成") || after.hasPrefix("换成") || after.hasPrefix("还是") {
            let clauseStart = lastClauseStartIndex(in: before)
            let abandoned = String(before[clauseStart...])
            let count = contentCount(abandoned)
            if count >= 2 && count <= 10 {
                return String(before[..<clauseStart]) + after
            }
        }

        return nil
    }

    private static func findAnchorInClauseTail(_ anchor: String, in before: String) -> String.Index? {
        let clauseStart = lastClauseStartIndex(in: before)
        let clause = before[clauseStart...]
        guard let found = clause.range(of: anchor, options: .backwards) else {
            return nil
        }
        let distanceFromEnd = before.distance(from: found.lowerBound, to: before.endIndex)
        guard distanceFromEnd <= 14 else { return nil }
        return found.lowerBound
    }

    private static func stripRepairCopula(_ text: String) -> String {
        for prefix in ["应该是", "应该", "是"] {
            if text.hasPrefix(prefix), text.count > prefix.count {
                return String(text.dropFirst(prefix.count))
            }
        }
        return text
    }

    private static func lastClauseStartIndex(in text: String) -> String.Index {
        if let idx = text.lastIndex(where: { clauseBreakChars.contains($0) }) {
            return text.index(after: idx)
        }
        return text.startIndex
    }

    // MARK: - 辅助

    private static func cleanupPunctuation(_ input: String) -> String {
        var text = replaceAll(repeatedPauseRegex, in: input, template: "，")
        text = dropLeadingPauses(text)
        return text
    }

    private static func dropLeadingPauses(_ text: String) -> String {
        var idx = text.startIndex
        while idx < text.endIndex {
            let ch = text[idx]
            if ch == "，" || ch == "," || ch == "、" || ch.isWhitespace {
                idx = text.index(after: idx)
            } else {
                break
            }
        }
        return String(text[idx...])
    }

    private static func isASCIIPunct(_ str: String) -> Bool {
        guard str.count == 1, let ch = str.first else { return false }
        return ch == "." || ch == "," || ch == "?" || ch == "!" || ch == ";" || ch == ":"
    }

    private static func isASCIIAlnumChar(_ ch: Character) -> Bool {
        guard ch.unicodeScalars.count == 1, let scalar = ch.unicodeScalars.first else { return false }
        let v = scalar.value
        return (0x30...0x39).contains(v) || (0x41...0x5A).contains(v) || (0x61...0x7A).contains(v)
    }

    private static func isShortGreeting(_ text: String) -> Bool {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return ["大家好", "你好", "您好", "哈喽", "各位好", "喂"].contains(trimmed)
    }

    private static func hasSubstantialContent(_ text: String) -> Bool {
        contentCount(text) >= 2
    }

    private static func contentCount(_ text: String) -> Int {
        VoicePolishGuard.contentCount(text)
    }

    private static func quotedRanges(in text: String) -> [Range<String.Index>] {
        let pairs: [(open: Character, close: Character)] = [
            ("“", "”"),
            ("「", "」"),
            ("『", "』"),
            ("\"", "\""),
        ]
        var ranges: [Range<String.Index>] = []
        var idx = text.startIndex
        while idx < text.endIndex {
            let ch = text[idx]
            if let pair = pairs.first(where: { $0.open == ch }) {
                let searchStart = text.index(after: idx)
                if searchStart < text.endIndex,
                   let closeIdx = text[searchStart...].firstIndex(of: pair.close) {
                    let afterClose = text.index(after: closeIdx)
                    ranges.append(idx..<afterClose)
                    idx = afterClose
                    continue
                }
            }
            idx = text.index(after: idx)
        }
        return ranges
    }

    private static func overlapsQuotedRange(_ range: Range<String.Index>, in quotes: [Range<String.Index>]) -> Bool {
        quotes.contains { $0.overlaps(range) }
    }

    private static func replaceAllOutsideQuotes(
        _ regex: NSRegularExpression,
        in text: String,
        groupIndex: Int
    ) -> String {
        let quotes = quotedRanges(in: text)
        let ns = text as NSString
        let matches = regex.matches(in: text, range: NSRange(location: 0, length: ns.length))
        guard !matches.isEmpty else { return text }
        var out = text
        for match in matches.reversed() {
            guard let fullRange = Range(match.range, in: out),
                  let grpRange = Range(match.range(at: groupIndex), in: out),
                  !overlapsQuotedRange(fullRange, in: quotes) else {
                continue
            }
            let replacement = String(out[grpRange])
            out.replaceSubrange(fullRange, with: replacement)
        }
        return out
    }

    private static func replaceAllOutsideQuotes(
        _ regex: NSRegularExpression,
        in text: String,
        literalReplacement: String
    ) -> String {
        let quotes = quotedRanges(in: text)
        let ns = text as NSString
        let matches = regex.matches(in: text, range: NSRange(location: 0, length: ns.length))
        guard !matches.isEmpty else { return text }
        var out = text
        for match in matches.reversed() {
            guard let fullRange = Range(match.range, in: out),
                  !overlapsQuotedRange(fullRange, in: quotes) else {
                continue
            }
            out.replaceSubrange(fullRange, with: literalReplacement)
        }
        return out
    }

    private static func replaceStutterOneCharOutsideQuotes(in text: String) -> String {
        let quotes = quotedRanges(in: text)
        let ns = text as NSString
        let matches = stutterOneCharRegex.matches(in: text, range: NSRange(location: 0, length: ns.length))
        guard !matches.isEmpty else { return text }
        var out = text
        for match in matches.reversed() {
            guard let fullRange = Range(match.range, in: out),
                  !overlapsQuotedRange(fullRange, in: quotes) else {
                continue
            }
            let captured: String
            if match.range(at: 1).location != NSNotFound, let r = Range(match.range(at: 1), in: out) {
                captured = String(out[r])
            } else if match.range(at: 2).location != NSNotFound, let r = Range(match.range(at: 2), in: out) {
                captured = String(out[r])
            } else {
                continue
            }
            out.replaceSubrange(fullRange, with: captured)
        }
        return out
    }

    private static func firstMatch(_ regex: NSRegularExpression, in text: String) -> NSTextCheckingResult? {
        let range = NSRange(location: 0, length: (text as NSString).length)
        return regex.firstMatch(in: text, range: range)
    }

    private static func replaceAll(_ regex: NSRegularExpression, in text: String, template: String) -> String {
        let range = NSRange(location: 0, length: (text as NSString).length)
        return regex.stringByReplacingMatches(in: text, range: range, withTemplate: template)
    }
}
