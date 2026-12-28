import Foundation

@main
struct GuardCLI {
    struct InputRow: Decodable {
        let id: String
        let source: String
        let polished: String
    }

    struct OutputRow: Encodable {
        let id: String
        let accept: Bool
    }

    static func main() {
        let args = CommandLine.arguments
        guard args.count >= 2 else {
            fputs("用法: guardcli <in.jsonl> [out.jsonl]\n", stderr)
            exit(2)
        }
        let inputPath = args[1]
        let outputPath: String? = args.count >= 3 ? args[2] : nil

        guard let content = try? String(contentsOfFile: inputPath, encoding: .utf8) else {
            fputs("无法读取输入文件: \(inputPath)\n", stderr)
            exit(1)
        }

        let decoder = JSONDecoder()
        let encoder = JSONEncoder()
        var lines: [String] = []

        for rawLine in content.components(separatedBy: .newlines) {
            let trimmed = rawLine.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty { continue }
            guard let data = trimmed.data(using: .utf8),
                  let row = try? decoder.decode(InputRow.self, from: data) else {
                fputs("JSON 解析失败: \(trimmed)\n", stderr)
                exit(1)
            }
            let accepted = VoicePolishEditGuard.accept(source: row.source, polished: row.polished)
            let out = OutputRow(id: row.id, accept: accepted)
            guard let encoded = try? encoder.encode(out),
                  let jsonLine = String(data: encoded, encoding: .utf8) else {
                exit(1)
            }
            lines.append(jsonLine)
        }

        let joined = lines.joined(separator: "\n") + (lines.isEmpty ? "" : "\n")
        if let outputPath {
            do {
                try joined.write(toFile: outputPath, atomically: true, encoding: .utf8)
            } catch {
                fputs("写入失败: \(error)\n", stderr)
                exit(1)
            }
        } else {
            print(joined, terminator: "")
        }
    }
}
