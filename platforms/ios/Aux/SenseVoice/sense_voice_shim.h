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

/// 识别结果里的一个标点
typedef struct {
    int32_t text_end;    ///< 到这个标点为止的 UTF-8 字节数
    int32_t last_sample; ///< 标点前最后一个字在录音里的位置
    int32_t next_sample; ///< 标点后第一个字在录音里的位置，后面没有字时为 -1
} ime_sv_mark;

/// 同 `ime_sv_transcribe_pcm16`，另外写出前 `mark_cap` 个标点的位置，`*n_marks` 是写了几个。
/// 模型每 60 毫秒一帧，位置精确到帧
char *ime_sv_transcribe_pcm16_marks(void *handle,
                                    const int16_t *samples,
                                    int32_t n_samples,
                                    const char *lang,
                                    int32_t n_threads,
                                    ime_sv_mark *marks,
                                    int32_t mark_cap,
                                    int32_t *n_marks);

/// 释放 `ime_sv_transcribe_pcm16` 返回的字符串。
void ime_sv_free_string(char *text);

#ifdef __cplusplus
}
#endif

#endif // IME_SENSE_VOICE_SHIM_H
