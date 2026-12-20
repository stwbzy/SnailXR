#ifndef SNAIL_NVENC_CUDA_ENC_H
#define SNAIL_NVENC_CUDA_ENC_H

#include <stddef.h>
#include <stdint.h>

#include "nvenc_av1_obu.h"

#ifdef __cplusplus
extern "C" {
#endif

typedef struct SnailNvEnc SnailNvEnc;

/* Returns 1 if an NVIDIA GPU matching `vk_uuid` (or device 0 when NULL) exposes
 * NVENC hardware encode for `codec` (0 = H.264, 1 = HEVC, 2 = AV1) with 8-bit NV12;
 * 0 otherwise. */
int snail_nvenc_supports_codec(const uint8_t *vk_uuid, int codec);

/* Returns 1 if an NVIDIA GPU matching `vk_uuid` (or device 0 when NULL) exposes
 * NVENC hardware encode for `codec` (0 = H.264, 1 = HEVC, 2 = AV1) and `pixfmt`
 * (0 = NV12 8-bit, 1 = P010 10-bit); 0 otherwise. */
int snail_nvenc_supports_codec_fmt(const uint8_t *vk_uuid, int codec, int pixfmt);

/* Optional tuning; zero in every field (or a NULL pointer) keeps the preset
 * behaviour. */
typedef struct SnailNvTuning {
    /* Rolling intra refresh cycle in frames (H.264 / HEVC / AV1). */
    uint32_t intra_refresh_frames;
    /* Horizontal slices per picture (2-4, H.264 / HEVC). */
    uint32_t slices;
    /* Spatial AQ strength 1 (low) - 15; 0 leaves AQ as the preset has it. */
    uint32_t aq_strength;
    /* NVENC preset P1-P7; 0 keeps P2. */
    uint32_t preset;
} SnailNvTuning;

/* Opens a zero-copy CUDA + NVENC 8-bit NV12 encoder session bound to the CUDA device
 * whose UUID matches `vk_uuid` (16 bytes). Returns 0 on success. */
int snail_nvenc_open(
    const uint8_t *vk_uuid,
    int codec,
    uint32_t width,
    uint32_t height,
    uint32_t fps_num,
    uint32_t bitrate_bps,
    uint32_t ring_len,
    const SnailNvTuning *tuning,
    SnailNvEnc **out_enc,
    char *err_buf,
    size_t err_cap
);

/* Opens a zero-copy CUDA + NVENC encoder session for `codec` and `pixfmt`
 * (SNAIL_NVENC_PIXFMT_NV12 or SNAIL_NVENC_PIXFMT_P010). Returns 0 on success. */
int snail_nvenc_open_fmt(
    const uint8_t *vk_uuid,
    int codec,
    int pixfmt,
    uint32_t width,
    uint32_t height,
    uint32_t fps_num,
    uint32_t bitrate_bps,
    uint32_t ring_len,
    const SnailNvTuning *tuning,
    SnailNvEnc **out_enc,
    char *err_buf,
    size_t err_cap
);

/* Registers an exported Vulkan OPAQUE_FD linear NV12/P010 buffer into slot `index`.
 * Always consumes `opaque_fd` (closes on failure before CUDA import). */
int snail_nvenc_register_slot(
    SnailNvEnc *enc,
    uint32_t index,
    int opaque_fd,
    uint64_t mem_size,
    uint64_t buffer_bytes,
    uint32_t pitch,
    int dedicated,
    char *err_buf,
    size_t err_cap
);

/* Unregisters and frees all registered slot resources (caller must quiesce GPU first). */
void snail_nvenc_clear_slots(SnailNvEnc *enc);

/* Updates CBR bitrate live without tearing down the session. */
int snail_nvenc_set_bitrate(
    SnailNvEnc *enc,
    uint32_t bitrate_bps,
    char *err_buf,
    size_t err_cap
);

/* Encodes slot `index` into Annex-B (H.264/HEVC) or canonical low-overhead OBUs (AV1)
 * in `out_buf`, honoring `allow_p` and `force_idr`. */
int snail_nvenc_encode_slot_gop(
    SnailNvEnc *enc,
    uint32_t index,
    uint64_t frame_seq,
    int allow_p,
    int force_idr,
    uint8_t *out_buf,
    size_t out_cap,
    size_t *out_len,
    int *out_is_idr,
    char *err_buf,
    size_t err_cap
);

/* Returns 1 if an already-open NVENC session supports `codec` (NV12) without creating
 * a second CUDA context or concurrent NVENC session; 0 otherwise. */
int snail_nvenc_session_supports_codec(const SnailNvEnc *enc, int codec);

/* Returns 1 if an already-open NVENC session supports `codec` with `pixfmt`. */
int snail_nvenc_session_supports_codec_fmt(const SnailNvEnc *enc, int codec, int pixfmt);

int snail_nvenc_pixel_format(const SnailNvEnc *enc);
const char *snail_nvenc_profile_name(const SnailNvEnc *enc);
void snail_nvenc_close(SnailNvEnc *enc);

#ifdef __cplusplus
}
#endif

#endif
