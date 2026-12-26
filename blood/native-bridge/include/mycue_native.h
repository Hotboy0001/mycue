#ifndef MYCUE_NATIVE_H
#define MYCUE_NATIVE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

uint32_t mycue_native_abi_version(void);
int32_t  mycue_mic_device_count(void);
int32_t  mycue_output_device_count(void);
int32_t  mycue_mic_default_name(uint8_t *buf, size_t cap);
int32_t  mycue_frontmost_pid(void);
int32_t  mycue_is_display_mirrored(void);
int32_t  mycue_audio_start_mic(void);
int32_t  mycue_audio_stop_mic(void);
uint32_t mycue_audio_mic_sample_rate(void);
int32_t  mycue_audio_read_pcm_i16(int16_t *buf, size_t max_samples);
int32_t  mycue_audio_start_system(void);
int32_t  mycue_audio_stop_system(void);
uint32_t mycue_audio_system_sample_rate(void);
int32_t  mycue_audio_read_system_pcm_i16(int16_t *buf, size_t max_samples);
int32_t  mycue_cursor_pos(double *out_x, double *out_y);
int32_t  mycue_hotkey_start(void);
int32_t  mycue_hotkey_stop(void);
int32_t  mycue_hotkey_poll(void);
uint64_t mycue_llm_start(const char *program, const char *arg1, const char *arg2, const char *arg3);
uint64_t mycue_llm_start_argv(const char *program, const uint8_t *packed_args, size_t packed_len);
int32_t  mycue_llm_poll(uint64_t gen, uint8_t *out_buf, size_t cap);
int32_t  mycue_llm_cancel(uint64_t gen);
int32_t  mycue_audio_save_recent_wav(const char *path);
int32_t  mycue_audio_save_turn_wav(const char *path, int32_t clear);
int32_t  mycue_stt_start(void);
int32_t  mycue_stt_stop(void);
int32_t  mycue_stt_set_mic_fallback(int32_t enabled);
int32_t  mycue_stt_push_pcm_i16(const int16_t *samples, size_t len, uint32_t sample_rate);
int32_t  mycue_stt_poll(int32_t *out_kind, uint8_t *out_buf, size_t cap);

#ifdef __cplusplus
}
#endif

#endif /* MYCUE_NATIVE_H */
