#ifndef IME_SENSE_VOICE_SHIM_H
#define IME_SENSE_VOICE_SHIM_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/// 加载 SenseVoice-Small GGUF 模型（强制 CPU + 只读 mmap，不把权重计入 iOS phys_footprint）。
/// 成功返回不透明句柄，失败返回 NULL。
void *ime_sv_load(const char *model_path, int32_t use_itn);

/// 释放模型、计算图缓冲与 mmap 映射。允许传入 NULL。
void ime_sv_free(void *handle);

/// 对一段 16 kHz 单声道 Int16 PCM 音频执行离线转写。
/// - lang: "auto" / "zh" / "en" / "yue" / "ja" / "ko"，传入 NULL 时默认为 "auto"
/// - n_threads: 推理线程数（<= 0 时默认为 4）
/// 返回堆分配的 UTF-8 字符串（已剔除 `<|...|>` 控制标签），调用方必须用 `ime_sv_free_string` 释放；
/// 失败或无有效音频时返回 NULL。
char *ime_sv_transcribe_pcm16(void *handle,
                              const int16_t *samples,
                              int32_t n_samples,
                              const char *lang,
                              int32_t n_threads);

/// 释放 `ime_sv_transcribe_pcm16` 返回的字符串。
void ime_sv_free_string(char *text);

#ifdef __cplusplus
}
#endif

#endif // IME_SENSE_VOICE_SHIM_H
