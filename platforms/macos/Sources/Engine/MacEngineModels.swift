import Foundation

/// 与 crates/ime-ffi/src/view.rs 一一对应的 macOS 引擎视图与动作模型。
struct MacIMECandidate: Decodable, Equatable, Identifiable {
    let text: String
    let preedit: String
    let consumedLen: Int
    let tag: String
    let aiBoosted: Bool
    let pronunciationHint: String?

    var id: String { "\(text)#\(tag)#\(consumedLen)" }

    var isCompletion: Bool { tag == "[联想补全]" }
    var isEmoji: Bool { tag == "[表情]" }
    var isAIHighlight: Bool { aiBoosted || tag.contains("AI") || tag.contains("优选") }
}

struct MacSyllableSpan: Decodable, Equatable {
    let start: Int
    let end: Int
    let text: String
    let codeKey: String
}

struct MacSentencePart: Equatable {
    let text: String
    let isPinned: Bool
}

struct MacIMEView: Decodable, Equatable {
    let visible: Bool
    let preeditText: String
    let pageIndex: Int
    let pageSize: Int
    let totalCandidates: Int
    let visibleCandidates: [MacIMECandidate]
    let selectedCandidateIndex: Int
    let fullSentenceSelected: Bool
    let composedFullSentence: String
    let fullSentenceParts: [MacSentencePart]
    let syllableSpans: [MacSyllableSpan]
    let cursorBytePos: Int
    let activeSyllableIndex: Int?
    let editedByteRange: Range<Int>?
    let aiSemanticHint: String
    let ghostTextPreview: String?

    static let idle = MacIMEView(
        visible: false,
        preeditText: "",
        pageIndex: 0,
        pageSize: 6,
        totalCandidates: 0,
        visibleCandidates: [],
        selectedCandidateIndex: 0,
        fullSentenceSelected: false,
        composedFullSentence: "",
        fullSentenceParts: [],
        syllableSpans: [],
        cursorBytePos: 0,
        activeSyllableIndex: nil,
        editedByteRange: nil,
        aiSemanticHint: "",
        ghostTextPreview: nil
    )

    var totalPages: Int {
        guard pageSize > 0, totalCandidates > 0 else { return 0 }
        return (totalCandidates + pageSize - 1) / pageSize
    }

    private enum CodingKeys: String, CodingKey {
        case visible, preeditText, pageIndex, pageSize, totalCandidates
        case visibleCandidates, selectedCandidateIndex, fullSentenceSelected
        case composedFullSentence, fullSentenceParts, syllableSpans
        case cursorBytePos, activeSyllableIndex, editedByteRange
        case aiSemanticHint, ghostTextPreview
    }

    init(
        visible: Bool,
        preeditText: String,
        pageIndex: Int,
        pageSize: Int,
        totalCandidates: Int,
        visibleCandidates: [MacIMECandidate],
        selectedCandidateIndex: Int,
        fullSentenceSelected: Bool,
        composedFullSentence: String,
        fullSentenceParts: [MacSentencePart],
        syllableSpans: [MacSyllableSpan],
        cursorBytePos: Int,
        activeSyllableIndex: Int?,
        editedByteRange: Range<Int>?,
        aiSemanticHint: String,
        ghostTextPreview: String?
    ) {
        self.visible = visible
        self.preeditText = preeditText
        self.pageIndex = pageIndex
        self.pageSize = pageSize
        self.totalCandidates = totalCandidates
        self.visibleCandidates = visibleCandidates
        self.selectedCandidateIndex = selectedCandidateIndex
        self.fullSentenceSelected = fullSentenceSelected
        self.composedFullSentence = composedFullSentence
        self.fullSentenceParts = fullSentenceParts
        self.syllableSpans = syllableSpans
        self.cursorBytePos = cursorBytePos
        self.activeSyllableIndex = activeSyllableIndex
        self.editedByteRange = editedByteRange
        self.aiSemanticHint = aiSemanticHint
        self.ghostTextPreview = ghostTextPreview
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        visible = try c.decode(Bool.self, forKey: .visible)
        preeditText = try c.decode(String.self, forKey: .preeditText)
        pageIndex = try c.decode(Int.self, forKey: .pageIndex)
        pageSize = try c.decode(Int.self, forKey: .pageSize)
        totalCandidates = try c.decode(Int.self, forKey: .totalCandidates)
        visibleCandidates = try c.decode([MacIMECandidate].self, forKey: .visibleCandidates)
        selectedCandidateIndex = try c.decode(Int.self, forKey: .selectedCandidateIndex)
        fullSentenceSelected = try c.decodeIfPresent(Bool.self, forKey: .fullSentenceSelected) ?? false
        composedFullSentence = try c.decode(String.self, forKey: .composedFullSentence)
        syllableSpans = try c.decode([MacSyllableSpan].self, forKey: .syllableSpans)
        cursorBytePos = try c.decode(Int.self, forKey: .cursorBytePos)
        activeSyllableIndex = try c.decodeIfPresent(Int.self, forKey: .activeSyllableIndex)
        aiSemanticHint = try c.decode(String.self, forKey: .aiSemanticHint)
        ghostTextPreview = try c.decodeIfPresent(String.self, forKey: .ghostTextPreview)

        var parts: [MacSentencePart] = []
        if var arr = try? c.nestedUnkeyedContainer(forKey: .fullSentenceParts) {
            while !arr.isAtEnd {
                var tuple = try arr.nestedUnkeyedContainer()
                let text = try tuple.decode(String.self)
                let pinned = try tuple.decode(Bool.self)
                parts.append(MacSentencePart(text: text, isPinned: pinned))
            }
        }
        fullSentenceParts = parts

        if let pair = try c.decodeIfPresent([Int].self, forKey: .editedByteRange), pair.count == 2, pair[0] <= pair[1] {
            editedByteRange = pair[0]..<pair[1]
        } else {
            editedByteRange = nil
        }
    }
}

enum MacIMEResult: Equatable {
    case update(MacIMEView)
    case commit(text: String, ghost: String?, view: MacIMEView)
    case passThrough
}

struct MacChoiceRequest: Decodable, Equatable, Sendable {
    let id: UInt64
    let context: String
    let pinyin: String
    let candidates: [String]
}

enum MacAppScene: String, Codable, Equatable {
    case general = "General"
    case codeEditor = "CodeEditor"
    case chat = "Chat"
    case academic = "Academic"
    case document = "Document"
}

enum MacIMEKey: Equatable {
    case character(Character)
    case spaceSelected
    case enter
    case backspace
    case deleteForward
    case escape
    case tab
    case shiftTab
    case toggleEnglish
    case pageUp
    case pageDown
    case up
    case down
    case digit(UInt32)
    case cursorLeft
    case cursorRightSyllable
    case cursorRightChar
    case home
    case end
}

enum MacIMEJSON {
    private struct Envelope: Decodable {
        let action: String
        let view: MacIMEView?
        let text: String?
        let ghost: String?
    }

    private static let decoder: JSONDecoder = {
        let d = JSONDecoder()
        d.keyDecodingStrategy = .convertFromSnakeCase
        return d
    }()

    static func decodeResult(_ data: Data) -> MacIMEResult {
        guard let env = try? decoder.decode(Envelope.self, from: data) else {
            return .passThrough
        }
        switch env.action {
        case "update":
            return .update(env.view ?? .idle)
        case "commit":
            return .commit(text: env.text ?? "", ghost: env.ghost, view: env.view ?? .idle)
        default:
            return .passThrough
        }
    }

    static func decodeView(_ data: Data) -> MacIMEView {
        (try? decoder.decode(MacIMEView.self, from: data)) ?? .idle
    }

    static func decodeChoiceRequest(_ data: Data) -> MacChoiceRequest? {
        try? decoder.decode(MacChoiceRequest.self, from: data)
    }
}
