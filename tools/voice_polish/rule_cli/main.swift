import Foundation

@main
struct RuleCLI {
    struct OutputRow: Encodable {
        let id: String
        let rule: String
    }

    static func main() {
        let args = CommandLine.arguments
        guard args.count >= 2 else {
            fputs("用法: rulecli <cases.tsv> [out.jsonl]\n", stderr)
            exit(2)
        }
        let inputPath = args[1]
        let outputPath: String? = args.count >= 3 ? args[2] : nil

        guard let content = try? String(contentsOfFile: inputPath, encoding: .utf8) else {
            fputs("无法读取输入文件: \(inputPath)\n", stderr)
            exit(1)
        }

        let encoder = JSONEncoder()
        encoder.outputFormatting = [.withoutEscapingSlashes]
        var lines: [String] = []

        for (index, rawLine) in content.components(separatedBy: .newlines).enumerated() {
            let line = rawLine.trimmingCharacters(in: CharacterSet.newlines)
            if line.isEmpty { continue }
            let cols = line.components(separatedBy: "\t")
            guard cols.count >= 2 else { continue }
            // 跳过表头
            if index == 0 && cols[0] == "id" { continue }
            let id = cols[0]
            // 支持 2 列 (id, input) 或 4 列 (id, category, input, refs)
            let input = cols.count >= 3 ? cols[2] : cols[1]
            let cleaned = VoiceRulePolisher.polish(input)
            let row = OutputRow(id: id, rule: cleaned)
            if let data = try? encoder.encode(row), let json = String(data: data, encoding: .utf8) {
                lines.append(json)
            }
        }

        let outputText = lines.joined(separator: "\n") + (lines.isEmpty ? "" : "\n")
        if let outputPath {
            do {
                try outputText.write(toFile: outputPath, atomically: true, encoding: .utf8)
            } catch {
                fputs("写入失败: \(error)\n", stderr)
                exit(1)
            }
        } else {
            print(outputText, terminator: "")
        }
    }
}
