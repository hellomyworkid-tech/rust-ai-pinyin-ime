#include "sense_voice_shim.h"
#include "sense-voice.h"

#include <algorithm>
#include <cstdlib>
#include <cstring>
#include <iterator>
#include <mutex>
#include <string>
#include <vector>
#ifdef __APPLE__
#include <malloc/malloc.h>
#endif

namespace {

// 低于 100 ms（1600 采样点 @ 16 kHz）不足以构成有效音节，直接跳过避免极短张量触发边界退化。
constexpr int32_t kMinSamplesPerDecode = 1600;
// 兜底安全上限：30 秒 @ 16 kHz（去除编码器冗余副本与 CTC 32 帧分块后，30 秒峰值仅 ~63 MB，可安全支撑 15–20 秒整段重解）。
constexpr int32_t kMaxSamplesPerDecode = 16000 * 30;

struct ImeSenseVoiceHandle {
    sense_voice_context *ctx = nullptr;
    std::mutex mu;
};

/// 剔除 SenseVoice 词表里的特殊控制标签（如 `<|zh|>`, `<|NEUTRAL|>`, `<|Speech|>`, `<|withitn|>`）
std::string strip_special_tags(const std::string &raw) {
    std::string out;
    out.reserve(raw.size());
    size_t i = 0;
    while (i < raw.size()) {
        if (i + 1 < raw.size() && raw[i] == '<' && raw[i + 1] == '|') {
            size_t end = raw.find("|>", i + 2);
            if (end != std::string::npos) {
                i = end + 2;
                continue;
            }
        }
        out.push_back(raw[i]);
        i += 1;
    }
    return out;
}

bool is_punctuation(const std::string &token) {
    static const char *const kMarks[] = {"，", "。", "？", "！", "、", "；", "：", ",", ".", "?", "!", ";", ":"};
    return std::any_of(std::begin(kMarks), std::end(kMarks), [&](const char *mark) { return token == mark; });
}

} // namespace

extern "C" {

__attribute__((visibility("default")))
void *ime_sv_load(const char *model_path, int32_t use_itn) {
    if (!model_path || model_path[0] == '\0') {
        return nullptr;
    }
    try {
        sense_voice_context_params params = sense_voice_context_default_params();
        params.use_gpu = false;
        params.use_itn = (use_itn != 0);
        params.flash_attn = false;

        sense_voice_context *ctx = sense_voice_small_init_from_file_with_params(model_path, params);
        if (!ctx) {
            return nullptr;
        }
        auto *handle = new ImeSenseVoiceHandle();
        handle->ctx = ctx;
        return static_cast<void *>(handle);
    } catch (...) {
        return nullptr;
    }
}

__attribute__((visibility("default")))
void ime_sv_free(void *raw_handle) {
    if (!raw_handle) {
        return;
    }
    auto *handle = static_cast<ImeSenseVoiceHandle *>(raw_handle);
    {
        std::lock_guard<std::mutex> lock(handle->mu);
        if (handle->ctx) {
            sense_voice_free(handle->ctx);
            handle->ctx = nullptr;
        }
    }
    delete handle;
#ifdef __APPLE__
    // 立即归还空闲堆块给系统，避免后续本地 LLM 语音整理阶段与残留堆页叠加触碰 177 MiB 红线
    malloc_zone_pressure_relief(nullptr, 0);
#endif
}

__attribute__((visibility("default")))
char *ime_sv_transcribe_pcm16(void *raw_handle,
                              const int16_t *samples,
                              int32_t n_samples,
                              const char *lang,
                              int32_t n_threads) {
    return ime_sv_transcribe_pcm16_marks(raw_handle, samples, n_samples, lang, n_threads, nullptr, 0, nullptr);
}

__attribute__((visibility("default")))
char *ime_sv_transcribe_pcm16_marks(void *raw_handle,
                                    const int16_t *samples,
                                    int32_t n_samples,
                                    const char *lang,
                                    int32_t n_threads,
                                    ime_sv_mark *marks,
                                    int32_t mark_cap,
                                    int32_t *n_marks) {
    if (n_marks) {
        *n_marks = 0;
    }
    if (!raw_handle || !samples || n_samples < kMinSamplesPerDecode) {
        return nullptr;
    }
    try {
    auto *handle = static_cast<ImeSenseVoiceHandle *>(raw_handle);
    std::lock_guard<std::mutex> lock(handle->mu);
    if (!handle->ctx || !handle->ctx->state) {
        return nullptr;
    }

    const int32_t clamped = std::min(n_samples, kMaxSamplesPerDecode);
    // SenseVoice.cpp 的 fbank 前端按 Int16 幅度（[-32768, 32767]）计算特征，不能除以 32768。
    std::vector<double> pcm(static_cast<size_t>(clamped));
    for (int32_t i = 0; i < clamped; ++i) {
        pcm[static_cast<size_t>(i)] = static_cast<double>(samples[i]);
    }

    const char *lang_code = (lang && lang[0] != '\0') ? lang : "auto";
    int lang_id = sense_voice_lang_id(lang_code);
    if (lang_id < 0) {
        lang_id = sense_voice_lang_id("auto");
    }
    handle->ctx->language_id = lang_id;
    handle->ctx->state->duration = static_cast<float>(clamped) / 16000.0f;
    handle->ctx->state->ids.clear();
    handle->ctx->state->result_all.clear();

    sense_voice_full_params wparams = sense_voice_full_default_params(SENSE_VOICE_SAMPLING_GREEDY);
    wparams.language = lang_code;
    wparams.n_threads = n_threads > 0 ? n_threads : 4;
    wparams.print_progress = false;
    wparams.print_timestamps = false;

    const int rc = sense_voice_full_parallel(handle->ctx, wparams, pcm, clamped, 1);
    if (rc != 0) {
        return nullptr;
    }

    std::string raw_text;
    int32_t mark_count = 0;
    int32_t last_sample = 0;
    const auto &ids = handle->ctx->state->ids;
    if (ids.size() > 4) {
        auto token_of = [&](size_t idx) -> const std::string * {
            auto it = handle->ctx->vocab.id_to_token.find(ids[idx]);
            return it != handle->ctx->vocab.id_to_token.end() ? &it->second : nullptr;
        };
        // 若前置控制头明确标记无语音，直接返回空串
        for (size_t i = 0; i < 4; ++i) {
            if (const auto *tok = token_of(i)) {
                if (*tok == "<|nospeech|>") {
                    char *empty = static_cast<char *>(std::malloc(1));
                    if (empty) empty[0] = '\0';
                    return empty;
                }
            }
        }
        for (size_t i = 4; i < ids.size(); ++i) {
            const int id = ids[i];
            if (i > 0 && ids[i - 1] == id) {
                continue;
            }
            if (id > 0) {
                auto it = handle->ctx->vocab.id_to_token.find(id);
                if (it != handle->ctx->vocab.id_to_token.end()) {
                    raw_text += it->second;
                    // CTC 一帧出一个字：前 4 帧是语种等标签，之后每帧 60 毫秒，取帧的中点
                    const int32_t sample = std::min(clamped, static_cast<int32_t>(i - 4) * 960 + 480);
                    if (!is_punctuation(it->second)) {
                        for (int32_t k = mark_count - 1; k >= 0 && marks[k].next_sample < 0; --k) {
                            marks[k].next_sample = sample;
                        }
                        last_sample = sample;
                    } else if (mark_count < mark_cap) {
                        marks[mark_count++] = {static_cast<int32_t>(strip_special_tags(raw_text).size()), last_sample, -1};
                    }
                }
            }
        }

        const std::string cleaned_candidate = strip_special_tags(raw_text);
        // SenseVoice 在纯静音/白噪且 lang=auto 下常输出 `<|EMO_UNKNOWN|>`（搭配 `<|ko|>` 或 `<|yue|>` 等标签）
        // 与孤立非中英文字符（如韩文 `그.` 或零碎假名）：
        // 若情绪未知且输出既不含汉字也不含 ASCII 字母数字，过滤掉该静音/噪声幻觉，同时完整保留所有中英文短回答。
        const auto *emo_tok = token_of(1);
        if (emo_tok && *emo_tok == "<|EMO_UNKNOWN|>") {
            bool has_cjk_or_ascii_alnum = false;
            const auto *bytes = reinterpret_cast<const unsigned char *>(cleaned_candidate.data());
            const size_t n = cleaned_candidate.size();
            for (size_t i = 0; i < n; ++i) {
                const unsigned char b = bytes[i];
                if ((b >= '0' && b <= '9') || (b >= 'A' && b <= 'Z') || (b >= 'a' && b <= 'z')) {
                    has_cjk_or_ascii_alnum = true;
                    break;
                }
                // UTF-8 CJK Unified Ideographs (U+3400..U+4DBF => E3 90 80..E4 B6 BF, U+4E00..U+9FFF => E4 B8 80..E9 BF BF)
                if (i + 2 < n) {
                    if (b >= 0xE4 && b <= 0xE9) {
                        has_cjk_or_ascii_alnum = true;
                        break;
                    }
                    if (b == 0xE3 && bytes[i + 1] >= 0x90) {
                        has_cjk_or_ascii_alnum = true;
                        break;
                    }
                }
            }
            if (!has_cjk_or_ascii_alnum) {
                char *empty = static_cast<char *>(std::malloc(1));
                if (empty) empty[0] = '\0';
                return empty;
            }
        }
    }

    const std::string cleaned = strip_special_tags(raw_text);
    char *result = static_cast<char *>(std::malloc(cleaned.size() + 1));
    if (!result) {
        return nullptr;
    }
    std::memcpy(result, cleaned.c_str(), cleaned.size() + 1);
    if (n_marks) {
        *n_marks = mark_count;
    }
    return result;
    } catch (...) {
        return nullptr;
    }
}

__attribute__((visibility("default")))
void ime_sv_free_string(char *text) {
    std::free(text);
}

} // extern "C"
