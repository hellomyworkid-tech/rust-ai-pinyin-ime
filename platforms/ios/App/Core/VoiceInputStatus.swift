import AVFAudio
import Foundation
import Speech

/// 监测离线语音模型（普通话）安装状态与系统麦克风权限，供主 App 设置页展示与下载。
@MainActor
final class VoiceModelMonitor: ObservableObject {
    private static let defaultLocaleIdentifier = "zh_CN"

    @Published private(set) var modelStatus: AssetInventory.Status?
    @Published private(set) var micPermission: AVAudioApplication.recordPermission
    @Published private(set) var downloadProgress: Double?
    @Published private(set) var downloadError: String?

    private var refreshTask: Task<Void, Never>?
    private var downloadTask: Task<Void, Never>?

    init(
        initialModelStatus: AssetInventory.Status? = nil,
        initialMicPermission: AVAudioApplication.recordPermission = AVAudioApplication.shared.recordPermission
    ) {
        self.modelStatus = initialModelStatus
        self.micPermission = initialMicPermission
    }

    static func live() -> VoiceModelMonitor {
        let monitor = VoiceModelMonitor()
        monitor.refresh()
        return monitor
    }

    func refresh() {
        micPermission = AVAudioApplication.shared.recordPermission
        refreshTask?.cancel()
        refreshTask = Task { @MainActor [weak self] in
            let status = await OnDeviceTranscriber.modelStatus(localeIdentifier: Self.defaultLocaleIdentifier)
            guard let self, !Task.isCancelled else { return }
            self.modelStatus = status
        }
    }

    func download() {
        guard downloadTask == nil else { return }
        downloadError = nil
        downloadProgress = 0
        downloadTask = Task { @MainActor [weak self] in
            guard let self else { return }
            defer { self.downloadTask = nil }
            do {
                try await OnDeviceTranscriber.installModel(
                    localeIdentifier: Self.defaultLocaleIdentifier
                ) { [weak self] fraction in
                    self?.downloadProgress = fraction
                }
                self.downloadProgress = nil
                self.refresh()
            } catch {
                self.downloadProgress = nil
                self.downloadError = error.localizedDescription
                self.refresh()
            }
        }
    }

    func requestMicrophone() {
        Task { @MainActor [weak self] in
            _ = await AVAudioApplication.requestRecordPermission()
            self?.refresh()
        }
    }
}
