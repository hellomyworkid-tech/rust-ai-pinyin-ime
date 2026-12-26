import Foundation
import ImeFFI

/// 引擎里的一种双拼方案，键帽上标声母和韵母用
struct ShuangpinKeymap: Decodable {
    struct Key: Decodable, Equatable {
        /// 只有敲 zh、ch、sh 的三个键才有，别的声母就是键上的字母
        let initial: String?
        let finals: [String]
    }

    let id: String
    let name: String
    let keys: [String: Key]

    /// 引擎有的全部方案。第一次用双拼时才读
    static let all: [ShuangpinKeymap] = {
        guard let pointer = ime_shuangpin_schemes() else { return [] }
        defer { ime_string_free(pointer) }
        let data = Data(bytes: pointer, count: strlen(pointer))
        return (try? JSONDecoder().decode([ShuangpinKeymap].self, from: data)) ?? []
    }()

    static func keymap(for scheme: IMESettings.ShuangpinScheme) -> ShuangpinKeymap? {
        all.first { $0.id == scheme.rawValue }
    }
}
