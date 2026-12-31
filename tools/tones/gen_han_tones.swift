// 从系统的 ICU 汉字注音表（Unicode CLDR 的 Han-Latin 转写规则）生成 data/tones/han_tones.tsv：每个常用字的带调读音。
//
// 词库里的拼音不带声调（rime-ice 的词表就没有），语音的同音纠正要用声调判断「听错」有多大可能，所以单独放一张小表。
// 只收雾凇拼音 8105 字表（data/raw/rime_ice_8105.dict.yaml，GPL-3.0；《通用规范汉字表》加少量扩展字）里的单字，
// 只用它收了哪些字，不用它的注音和字频。每个字只有最常用的一个读音。
// 名字里常见、同一个音节有两个声调的字不收，见 `twoTones`。
//
// 用法：swift tools/tones/gen_han_tones.swift data/raw/rime_ice_8105.dict.yaml data/tones/han_tones.tsv
import Foundation

guard CommandLine.arguments.count == 3,
      let source = try? String(contentsOfFile: CommandLine.arguments[1], encoding: .utf8) else {
    print("用法：gen_han_tones.swift <8105 字表> <输出 tsv>")
    exit(1)
}

let toneMarks: [Unicode.Scalar: Int] = ["\u{304}": 1, "\u{301}": 2, "\u{30C}": 3, "\u{300}": 4]

/// 「任」当姓是 rén、平时是 rèn，「兴」在名字里多是 xīng、平时是 xìng：分不清说的是哪个，就不能拿声调判断
let twoTones: Set<Character> = ["任", "葛", "纪", "兴", "少", "冠", "为", "予", "媛", "旋"]

/// 「李」→ "li3"；轻声记 5，ü 写成 v。转写不出来的返回 nil
func tonedSyllable(_ character: Character) -> String? {
    let text = NSMutableString(string: String(character))
    CFStringTransform(text, nil, kCFStringTransformMandarinLatin, false)
    var letters = "", tone = 5
    for scalar in (text as String).decomposedStringWithCanonicalMapping.unicodeScalars {
        if let mark = toneMarks[scalar] {
            tone = mark
        } else if scalar == "\u{308}", letters.last == "u" {
            letters.removeLast()
            letters.append("v")
        } else if ("a"..."z").contains(scalar) {
            letters.unicodeScalars.append(scalar)
        } else {
            return nil
        }
    }
    return letters.isEmpty ? nil : "\(letters)\(tone)"
}

var groups: [String: Set<Character>] = [:]
for line in source.split(separator: "\n") {
    guard let word = line.split(separator: "\t").first, word.count == 1, let character = word.first,
          let scalar = character.unicodeScalars.first, scalar.properties.isIdeographic, !twoTones.contains(character),
          let syllable = tonedSyllable(character) else { continue }
    groups[syllable, default: []].insert(character)
}

var output = """
    # 带调音节 → 读这个音的字（由 tools/tones/gen_han_tones.swift 从 Unicode CLDR 的汉字注音规则生成；Unicode License v3，见 data/emoji/LICENSE-CLDR）
    # 格式：音节和声调（5 是轻声，ü 写成 v）<TAB>字。每个字只有最常用的一个读音；名字里有两种声调的字（任、葛、兴）不收

    """
for syllable in groups.keys.sorted() {
    output += syllable + "\t" + String(groups[syllable]!.sorted()) + "\n"
}
try! output.write(toFile: CommandLine.arguments[2], atomically: true, encoding: .utf8)
print("\(groups.count) 个带调音节，\(groups.values.reduce(0) { $0 + $1.count }) 个字")
