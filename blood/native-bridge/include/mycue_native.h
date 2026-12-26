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
int32_t  mycue_llm_poll(uint64_t gen, uint8_t *out_buf, size_t cap);
int32_t  mycue_llm_cancel(uint64_t gen);
int32_t  mycue_audio_save_recent_wav(const char *path);

#ifdef __cplusplus
}
#endif

#endif /* MYCUE_NATIVE_H */
