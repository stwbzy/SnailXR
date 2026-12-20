#ifndef SNAIL_NVENC_AV1_OBU_H
#define SNAIL_NVENC_AV1_OBU_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define SNAIL_NVENC_CODEC_H264 0
#define SNAIL_NVENC_CODEC_HEVC 1
#define SNAIL_NVENC_CODEC_AV1 2

#define SNAIL_NVENC_PIXFMT_NV12 0
#define SNAIL_NVENC_PIXFMT_P010 1

#define SNAIL_NVENC_MAX_AV1_SEQ_HDR 128

/* ABI-exact copy of NVIDIA NVENC GUID layout. */
typedef struct SnailNvGuid {
    uint32_t Data1;
    uint16_t Data2;
    uint16_t Data3;
    uint8_t Data4[8];
} SnailNvGuid;

/* {0a352289-0aa7-4759-862d-5d15cd16d254} - NV_ENC_CODEC_AV1_GUID (NVENC 12.0+) */
extern const SnailNvGuid SNAIL_NV_CODEC_AV1_GUID;
/* {5f2a39f5-f14e-4f95-9a9e-b76d568fcf97} - NV_ENC_AV1_PROFILE_MAIN_GUID (NVENC 12.0+) */
extern const SnailNvGuid SNAIL_NV_AV1_PROFILE_MAIN_GUID;
/* {fa4d2b6c-3a5b-411a-8018-0a3f5e3c9be5} - NV_ENC_HEVC_PROFILE_MAIN10_GUID */
extern const SnailNvGuid SNAIL_NV_HEVC_PROFILE_MAIN10_GUID;

/* Validates NVENC session open parameters (codec, pixfmt, even dimensions, bounds).
 * Rejects P010 for H.264. Returns 0 on success, -1 on invalid arguments. */
int snail_nvenc_validate_open_params(
    int codec,
    int pixfmt,
    uint32_t width,
    uint32_t height,
    uint32_t fps_num,
    uint32_t bitrate_bps,
    uint32_t ring_len,
    uint32_t max_slots
);

/* Minimum linear row pitch in bytes for `width` pixels in `pixfmt`
 * (`width` for NV12, `width * 2` for P010). Returns 0 on invalid inputs. */
uint32_t snail_nvenc_min_pitch(uint32_t width, int pixfmt);

/* Minimum total byte size of a linear NV12/P010 buffer (`pitch * (height + height/2)`). */
uint64_t snail_nvenc_min_buffer_bytes(uint32_t pitch, uint32_t height);

/* Normalizes a low-overhead AV1 OBU temporal unit from NVENC into SnailXR's canonical
 * OBU framing (matching VA-API AV1 and `snail_codec::validate_access_unit`):
 * - Strips OBU_TEMPORAL_DELIMITER (2) and OBU_PADDING (15).
 * - Caches OBU_SEQUENCE_HEADER (1) when seen.
 * - Ensures keyframes begin with exactly one OBU_SEQUENCE_HEADER (re-injecting cached
 *   sequence header if the driver omitted it on a forced IDR).
 * - Strips stray OBU_SEQUENCE_HEADER from inter frames.
 * - Sets `*out_is_keyframe` from the parsed uncompressed frame header (1 = KEY, 0 = INTER).
 *
 * Returns 0 on success, -1 on malformed OBU stream or insufficient output capacity. */
int snail_nvenc_normalize_av1_au(
    const uint8_t *in_buf,
    size_t in_len,
    int force_keyframe,
    uint8_t *cached_seq_hdr,
    size_t *cached_seq_len,
    size_t cached_seq_cap,
    uint8_t *out_buf,
    size_t out_cap,
    size_t *out_len,
    int *out_is_keyframe
);

#ifdef __cplusplus
}
#endif

#endif
