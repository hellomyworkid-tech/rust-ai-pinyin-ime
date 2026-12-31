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
    /// 句首口头禅。不含「其实呢」：「其实」有转折意思，严格护栏不允许删，列在这里会让整句的整理都作废
    private static let leadingDiscourseFillers = ["怎么说呢", "就是说", "然后呢"]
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
    /// 紧跟无停顿前导语气词后的「嗯那个…」仅在后接非名词整句起手词时视为口头禅
    /// （保护「嗯那个人是谁啊」「嗯那个苹果是我的」「嗯，那个方案我看过了」「呃，那个男的是谁」等指示代词）
    private static let safeNaGeAfterFillerStarters = [
        "我们", "你们", "他们", "咱们", "我", "把", "这个", "今天", "明天", "后天", "昨天",
        "上午", "下午", "晚上", "大家", "其实", "另外", "如果", "因为", "所以", "但是",
    ]
    /// 句中「就是说」前面若紧邻以下字符，通常属于正常谓语/解释表达（「也就是说」「不就是说」「意思就是说」「讲的就是说」）
    private static let blockedJiuShiShuoPreceders: Set<Character> = [
        "也", "这", "那", "不", "的", "思",
    ]
    /// 「然后呢」前面紧邻转述动词（「他问我然后呢我说没了」「老师说，然后呢…」「我想问一下然后呢怎么办」）时为引述词，不可误删
    private static let reportingRanHouNePreceders = [
        "问一下", "问一问", "问问", "问我", "问你", "问他", "问她", "问", "说", "讲", "听", "答", "回",
    ]
    /// 显式改口共享锚点中禁止用作替换锚点的时间/条件/代词前缀
    /// （防止「他说周五交，不对，周五我不在」「他今天来，不对，今天是周日」「如果答错了，不对，如果没答…」被误删前半句）
    private static let blockedRepairAnchorPrefixes = [
        "今天", "明天", "后天", "昨天", "前天",
        "周一", "周二", "周三", "周四", "周五", "周六", "周日", "周天",
        "星期", "礼拜", "上午", "下午", "晚上", "早上", "中午",
        "如果", "要是", "假如", "因为", "所以", "但是", "不过", "虽然",
        "我们", "你们", "他们", "她们", "咱们", "大家", "这个", "那个",
    ]
    private static let repairAspectParticles: Set<String> = [
        "了", "过", "着", "的", "吗", "呢", "吧", "啊", "呀",
    ]

    private static let punctuationChars: Set<Character> = ["，", ",", "、", "。", "？", "?", "！", "!", "；", ";", "：", ":"]
    private static let clauseBreakChars: Set<Character> = ["，", ",", "、", "。", "？", "?", "！", "!", "；", ";", "：", ":"]

    private static let stutterTwoCharRegex = try! NSRegularExpression(
        pattern: "(这个|那个|就是|然后|因为|所以|我们|你们|他们|如果|但是|其实)(?:[，,、\\s]*\\1)+"
    )
    /// 单字口吃折叠：仅对「呃/额」2 次及以上折叠；代词与「嗯」必须 3 次及以上才折叠，
    /// 绝不误删「你告诉我我就去」「你给他他会要吗」「我把书给你你看完还我」「那那个怎么办」中的相邻双字
    private static let stutterOneCharRegex = try! NSRegularExpression(
        pattern: "([呃额])\\1+|([我你他她它这那嗯])\\2{2,}"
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
        var hadPauseAfterLastFiller = initialStripped

        while true {
            var changed = false

            // 去掉前导孤立逗号/顿号（仅在已经删过前缀时）
            if strippedAnyFiller {
                let trimmed = dropLeadingPauses(current)
                if trimmed != current, hasSubstantialContent(trimmed) {
                    current = trimmed
                    hadPauseAfterLastFiller = true
                    changed = true
                }
            }

            // 1) 句首多字口头禅（就是说 / 怎么说呢 / 然后呢）
            for filler in leadingDiscourseFillers {
                if current.hasPrefix(filler) {
                    let afterFiller = String(current.dropFirst(filler.count))
                    let rest = dropLeadingPauses(afterFiller)
                    let hasPause = rest != afterFiller
                    if filler == "就是说", !hasPause, VoicePolishEditGuard.isVerbShuo(followedBy: rest) { continue }
                    if hasSubstantialContent(rest) {
                        current = rest
                        strippedAnyFiller = true
                        hadPauseAfterLastFiller = hasPause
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
                    if filler == "呃" && afterFiller.first == "逆" || filler == "嗯" && afterFiller.first == "哼" {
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
                        hadPauseAfterLastFiller = rest != afterFiller
                        changed = true
                        break
                    }
                }
            }
            if changed { continue }

            // 3) 句首「那个」：保守收紧，避免误删指示代词（「嗯，那个方案我看过了」「呃，那个男的是谁」「嗯那个苹果是我的」等）：
            // - 若「那个」后有停顿标点：要求后接明确起句词（如「那个，今天的会…」「呃，那个，把这个…」）；
            // - 若「那个」后无停顿标点：仅在前导语气词与「那个」直接连说（如「嗯那个我明天…」「嗯那个把这个…」）且后接非名词起句词时删除。
            if current.hasPrefix("那个") {
                let after = String(current.dropFirst(2))
                let afterTrimmed = dropLeadingPauses(after)
                let followedByPause = after.first.map { $0 == "，" || $0 == "," || $0 == "、" || $0 == " " } ?? false
                let startsWithSafeAfterFiller = safeNaGeAfterFillerStarters.contains { afterTrimmed.hasPrefix($0) }
                    && !afterTrimmed.hasPrefix("我的")
                let allowWithPause = followedByPause
                    && contentCount(afterTrimmed) >= 5
                    && (safeNaGePauseClauseStarters.contains { afterTrimmed.hasPrefix($0) }
                        || (strippedAnyFiller && startsWithSafeAfterFiller))
                let allowFusedAfterFiller = strippedAnyFiller
                    && !hadPauseAfterLastFiller
                    && !followedByPause
                    && startsWithSafeAfterFiller
                    && contentCount(afterTrimmed) >= 4
                if (allowWithPause || allowFusedAfterFiller),
                   hasSubstantialContent(afterTrimmed) {
                    current = afterTrimmed
                    strippedAnyFiller = true
                    hadPauseAfterLastFiller = followedByPause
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
            let before = out[..<fullRange.lowerBound]
            let after = out[fullRange.upperBound...]
            // 句尾无后续内容的提及/引述（如「我说的是然后然后」）不折叠
            guard contentCount(String(after)) >= 1 else {
                continue
            }
            // 「这个这个都给我来一份」表示枚举多件，不折叠
            if (unit == "这个" || unit == "那个"), after.hasPrefix("都") {
                continue
            }
            // 「这个、这个和那个」「这个，这个，还有那个」：一样一样在数，不是口吃
            let next = dropLeadingPauses(String(after))
            if unit == "这个" || unit == "那个",
               ["还有", "以及"].contains(where: next.hasPrefix) || out[fullRange].contains("、") && ["和", "跟", "与"].contains(where: next.hasPrefix) {
                continue
            }
            if unit == "就是" {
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
                // 「说」是动词时不能删（「说明书」「说服」「说不清」「说到做到」）
                let matchedStr = String(text[swiftRange])
                let matchedEndsWithPause = matchedStr.last.map({ $0 == "，" || $0 == "," || $0 == "、" || $0.isWhitespace }) == true
                if !matchedEndsWithPause, VoicePolishEditGuard.isVerbShuo(followedBy: after) { continue }
                // 仅当紧跟简短问候语之后（如「大家好就是说我们…」）才清理无右侧停顿的「就是说」；
                // 双侧逗号夹住的「，就是说，」与「呢就是说」由上方规则处理，避免误删「他没来，就是说他生病了」「你说你不去，就是说我们也不用去了」等推理连词。
                let afterClauseBreak = before.isEmpty || before.last.map({ clauseBreakChars.contains($0) }) == true
                let afterGreeting = isShortGreeting(before)
                guard afterGreeting else {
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
                // 保护转述引语中的「他问我然后呢我说没了」「老师说，然后呢要写一篇作文」「我想问一下然后呢怎么办」
                let trimmedBefore = trimTrailingClauseBreaks(before)
                if reportingRanHouNePreceders.contains(where: { trimmedBefore.hasSuffix($0) }) {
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
        let clauseStart = lastClauseStartIndex(in: before)
        /// 前一小句留到 cut，后面换成新说法。接起来变了意思就不换：「今天不加班了，不对，还是加班吧」换完正好说反
        func replacing(from cut: String.Index, with rest: String) -> String? {
            VoicePolishEditGuard.keepsSense(
                head: Array(before[clauseStart..<cut]), old: Array(before[cut...]),
                new: Array(rest.prefix { !clauseBreakChars.contains($0) }), changesMind: after.hasPrefix("还是")) ? before[..<cut] + rest : nil
        }

        // 1) 共享锚点前缀（例：「把这个文件发给张三」+「发给李四」；「原本是定在下周二」+「定在下周四上线」）
        let afterChars = Array(after)
        let maxAnchorLen = min(4, afterChars.count - 1)
        if maxAnchorLen >= 2 {
            for anchorLen in stride(from: maxAnchorLen, through: 2, by: -1) {
                let anchor = String(afterChars[0..<anchorLen])
                guard !anchor.contains(where: { punctuationChars.contains($0) }) else { continue }
                // 禁止用时间/星期/条件/人称代词做共享锚点（「他说周五交，不对，周五我不在」「他今天来，不对，今天是周日」「如果答错了，不对，如果没答…」）
                guard !blockedRepairAnchorPrefixes.contains(where: { anchor.hasPrefix($0) }) else { continue }
                let afterAnchor = String(afterChars[anchorLen...])
                // 保护「我把钥匙给你了，不对，给你的是门卡」这类「锚点+的…」定语转折结构
                guard !afterAnchor.hasPrefix("的") else { continue }
                if let idx = findAnchorInClauseTail(anchor, in: before) {
                    // 锚点里的数值前后一样，是在补充说明而不是改口（「两本书，不对，两本是我买的」「五点到，不对，五点是飞机起飞」）；
                    // 数值变了才往下走（「三十七度五，不对，三十八度五」「138，不对，是139」）
                    if let k = afterChars[..<anchorLen].firstIndex(where: VoicePolishEditGuard.numerals.contains) {
                        let newValue = VoicePolishEditGuard.numericValue(in: afterChars, at: k)
                        guard newValue.isEmpty || VoicePolishEditGuard.numericValue(in: Array(before[idx...]), at: k) != newValue else { continue }
                    }
                    let replacedSpan = String(before[before.index(idx, offsetBy: anchor.count)...])
                    // 若后半句直接以「锚点 + 被替片段」原样开头（如「二十块，不对，二十块是运费」「八十分，错了，八十分是他弟弟」），
                    // 说明原值并未被替换，而是重复原值做补充说明，绝不可当改口截断
                    guard !after.hasPrefix(anchor + replacedSpan) else { continue }
                    let replacedLen = contentCount(replacedSpan)
                    if replacedLen >= 1 && replacedLen <= 10 && !repairAspectParticles.contains(replacedSpan) {
                        return replacing(from: idx, with: after)
                    }
                }
            }
        }

        // 2) 同类别边界槽位（相对日期 / 星期 / 时刻 / 同量词数词）
        let afterCore = stripRepairCopula(after)
        for pair in slotPairs {
            if let endMatch = firstMatch(pair.end, in: before),
               let startMatch = firstMatch(pair.start, in: afterCore),
               let endRange = Range(endMatch.range, in: before),
               let startRange = Range(startMatch.range, in: afterCore) {
                let beforeSlot = String(before[endRange])
                let afterSlot = String(afterCore[startRange])
                let afterRemainder = String(afterCore[startRange.upperBound...])
                // 前后槽位值相同（如「三点…三点」「今天…今天」）或后半句槽位做「是」字主语（「今天是周日」）时绝不是改口
                guard beforeSlot != afterSlot, !afterRemainder.hasPrefix("是") else { continue }
                return replacing(from: endRange.lowerBound, with: afterCore)
            }
        }

        if let endMatch = firstMatch(numClassifierEndRegex, in: before),
           let startMatch = firstMatch(numClassifierStartRegex, in: afterCore),
           let beforeUnitRange = Range(endMatch.range(at: 2), in: before),
           let afterUnitRange = Range(startMatch.range(at: 2), in: afterCore),
           before[beforeUnitRange] == afterCore[afterUnitRange],
           let endRange = Range(endMatch.range, in: before),
           let startRange = Range(startMatch.range, in: afterCore) {
            let beforeSlot = String(before[endRange])
            let afterSlot = String(afterCore[startRange])
            let afterRemainder = String(afterCore[startRange.upperBound...])
            // 保护「二十块，不对，二十块是运费」「八十分，错了，八十分是他弟弟」「五次，错了，三次是手滑」
            if beforeSlot != afterSlot && !afterRemainder.hasPrefix("是") {
                return replacing(from: endRange.lowerBound, with: afterCore)
            }
        }

        // 2b) 纯数词槽位改口（例：「价格是三百，不对，是五百」→「价格是五百」）
        if let endMatch = firstMatch(bareNumberEndRegex, in: before),
           let numRange = Range(endMatch.range(at: 1), in: before),
           let startMatch = firstMatch(bareNumberStartRegex, in: afterCore),
           let afterNumRange = Range(startMatch.range(at: 1), in: afterCore) {
            let beforeNum = String(before[numRange])
            let afterNum = String(afterCore[afterNumRange])
            let afterRemainder = String(afterCore[afterNumRange.upperBound...])
            if beforeNum != afterNum && !afterRemainder.hasPrefix("是") {
                return replacing(from: numRange.lowerBound, with: afterCore)
            }
        }

        // 3) 「还是」后面常常只说后半句（「我觉得他是对的，不对，还是错的」），前半句的主语还要用：
        //    从前一小句里同样的词开始换（「先去北京，不对不对，还是先去上海吧」），找不到就原样保留
        if after.hasPrefix("还是") {
            let rest = after.dropFirst(2)
            let anchor = String(rest.prefix(2))
            guard anchor.count == 2, !anchor.contains(where: { punctuationChars.contains($0) || VoicePolishEditGuard.numerals.contains($0) }),
                  !blockedRepairAnchorPrefixes.contains(where: anchor.hasPrefix),
                  let idx = findAnchorInClauseTail(anchor, in: before) else { return nil }
            // 接在前半句后面时不留「还是」：「你先联系小赵，不对，还是联系小周吧」→「你先联系小周吧」
            return replacing(from: idx, with: idx == clauseStart ? after : String(rest))
        }

        // 4) 短前句被「改成 / 换成」整体推翻（例：「明天下午，不对不对，改成周五开会」）
        if after.hasPrefix("改成") || after.hasPrefix("换成") {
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

    private static func trimTrailingClauseBreaks(_ text: String) -> String {
        var end = text.endIndex
        while end > text.startIndex {
            let prev = text.index(before: end)
            let ch = text[prev]
            if clauseBreakChars.contains(ch) || ch.isWhitespace {
                end = prev
            } else {
                break
            }
        }
        return String(text[..<end])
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
