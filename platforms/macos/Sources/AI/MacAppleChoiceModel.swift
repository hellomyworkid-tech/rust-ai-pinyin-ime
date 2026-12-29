import Foundation
#if canImport(FoundationModels)
import FoundationModels
#endif

/// macOS 26+ Apple 端侧模型（FoundationModels）选词后端。
/// 低于 macOS 26 或硬件不支持 Apple 智能时优雅降级为不可用，绝不崩溃。
final class MacAppleChoiceModel: MacChoiceModel {
    enum Availability: Equatable {
        case available
        case unavailable(String)

        var isAvailable: Bool {
            if case .available = self { return true }
            return false
        }

        var description: String {
            switch self {
            case .available: return "可用（系统端侧智能）"
            case .unavailable(let reason): return "不可用：\(reason)"
            }
        }
    }

    static func probeAvailability() -> Availability {
        #if canImport(FoundationModels)
        if #available(macOS 26.0, *) {
            switch SystemLanguageModel.default.availability {
            case .available:
                return .available
            case .unavailable(.deviceNotEligible):
                return .unavailable("当前设备或地区暂不支持 Apple 智能")
            case .unavailable(.appleIntelligenceNotEnabled):
                return .unavailable("请在系统设置中开启 Apple 智能")
            case .unavailable(.modelNotReady):
                return .unavailable("系统模型尚未下载就绪")
            case .unavailable:
                return .unavailable("系统模型暂不可用")
            @unknown default:
                return .unavailable("系统模型状态未知")
            }
        }
        #endif
        return .unavailable("需要 macOS 26 或更高版本")
    }

    func choose(_ request: MacChoiceRequest) async throws -> String? {
        #if canImport(FoundationModels)
        if #available(macOS 26.0, *) {
            guard case .available = SystemLanguageModel.default.availability else { return nil }
            let options = MacChoicePrompt.deduplicatedOptions(from: request.candidates)
            guard options.count >= 2 else { return options.first }

            let rootSchema = DynamicGenerationSchema(name: "Choice", anyOf: options)
            let schema = try GenerationSchema(root: rootSchema, dependencies: [])
            let session = LanguageModelSession(instructions: MacChoicePrompt.instructions)
            let prompt = MacChoicePrompt.userPrompt(for: request, options: options)
            let response = try await session.respond(
                to: prompt,
                schema: schema,
                options: GenerationOptions(samplingMode: .greedy)
            )
            let raw = try response.content.value(String.self)
            return MacChoicePrompt.matchCandidate(from: raw, options: options)
        }
        #endif
        return nil
    }
}
