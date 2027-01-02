#ifndef SNAIL_VAAPI_DMABUF_ENC_H
#define SNAIL_VAAPI_DMABUF_ENC_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define SNAIL_VA_CODEC_H264 0
#define SNAIL_VA_CODEC_HEVC 1
#define SNAIL_VA_CODEC_AV1 2

#define SNAIL_VA_PIXFMT_NV12 0
#define SNAIL_VA_PIXFMT_P010 1

#define SNAIL_VA_RC_DEFAULT 0
#define SNAIL_VA_RC_CBR 1

typedef struct SnailVaEnc SnailVaEnc;

/* Optional encoder tuning. All zeroes keeps the default behaviour; anything the
 * driver does not offer is ignored. */
typedef struct SnailVaTuning {
    uint32_t intra_refresh_frames; /* refresh cycle; also drops the periodic IDR */
    uint32_t rate_control;         /* SNAIL_VA_RC_* */
    uint32_t rc_window_ms;
    uint32_t max_frame_percent;    /* P frame cap, percent of bitrate / fps */
    uint32_t quality_level;
    uint32_t slices;               /* horizontal slices per picture */
    uint32_t chroma_qp_boost;      /* QP steps U and V are finer than Y (AV1, HEVC) */
    uint32_t max_keyframe_percent; /* IDR cap, as above; 0 = 250 on HEVC, none on the rest */
    uint32_t ref_history;          /* AV1: keep older pictures to recover from */
    uint32_t center_boost;         /* QP steps the middle of each eye is finer (HEVC, H.264) */
} SnailVaTuning;

typedef struct SnailVaSurfaceExport {
    int dmabuf_fd;
    int uv_dmabuf_fd;
    uint32_t width;
    uint32_t height;
    uint32_t aligned_width;
    uint32_t aligned_height;
    uint32_t object_size;
    uint32_t uv_object_size;
    uint64_t drm_modifier;
    uint64_t uv_drm_modifier;
    uint32_t y_offset;
    uint32_t y_pitch;
    uint32_t uv_offset;
    uint32_t uv_pitch;
    uint32_t pixel_format; /* SNAIL_VA_PIXFMT_* */
} SnailVaSurfaceExport;

int snail_va_enc_supports_codec(const char *render_node, int codec);
int snail_va_enc_supports_codec_fmt(const char *render_node, int codec, int pixfmt);

int snail_va_enc_open(
    const char *render_node,
    uint32_t width,
    uint32_t height,
    uint32_t fps_num,
    uint32_t bitrate_bps,
    uint32_t ring_len,
    SnailVaEnc **out_enc,
    char *err_buf,
    size_t err_cap
);

int snail_va_enc_open_tuned(
    const char *render_node,
    int codec,
    uint32_t width,
    uint32_t height,
    uint32_t fps_num,
    uint32_t bitrate_bps,
    uint32_t ring_len,
    const SnailVaTuning *tuning,
    SnailVaEnc **out_enc,
    char *err_buf,
    size_t err_cap
);

int snail_va_enc_open_tuned_fmt(
    const char *render_node,
    int codec,
    int pixfmt,
    uint32_t width,
    uint32_t height,
    uint32_t fps_num,
    uint32_t bitrate_bps,
    uint32_t ring_len,
    const SnailVaTuning *tuning,
    SnailVaEnc **out_enc,
    char *err_buf,
    size_t err_cap
);

int snail_va_enc_reconfigure(
    SnailVaEnc *enc,
    uint32_t width,
    uint32_t height,
    uint32_t fps_num,
    uint32_t bitrate_bps,
    uint32_t ring_len,
    char *err_buf,
    size_t err_cap
);

int snail_va_enc_reconfigure_with_codec(
    SnailVaEnc *enc,
    int codec,
    uint32_t width,
    uint32_t height,
    uint32_t fps_num,
    uint32_t bitrate_bps,
    uint32_t ring_len,
    char *err_buf,
    size_t err_cap
);

int snail_va_enc_reconfigure_with_codec_fmt(
    SnailVaEnc *enc,
    int codec,
    int pixfmt,
    uint32_t width,
    uint32_t height,
    uint32_t fps_num,
    uint32_t bitrate_bps,
    uint32_t ring_len,
    char *err_buf,
    size_t err_cap
);

int snail_va_enc_set_bitrate(
    SnailVaEnc *enc,
    uint32_t bitrate_bps,
    char *err_buf,
    size_t err_cap
);

/* The network cannot carry the video: keep every frame, keyframes too, close
 * to its share of the bitrate. */
void snail_va_enc_set_narrow(SnailVaEnc *enc, int narrow);

/* Rate the rate control works to, without touching the stream's nominal bitrate
 * (nor its AV1 level). The encoder gives every frame rc_bitrate_bps / fps_num, so
 * the host uses this to spend the bits of the frames a slow game never sends.
 * snail_va_enc_set_bitrate and a reconfigure go back to the nominal bitrate. */
int snail_va_enc_set_rc_bitrate(
    SnailVaEnc *enc,
    uint32_t rc_bitrate_bps,
    char *err_buf,
    size_t err_cap
);

int snail_va_enc_codec(const SnailVaEnc *enc);
int snail_va_enc_pixel_format(const SnailVaEnc *enc);

const char *snail_va_enc_profile_name(const SnailVaEnc *enc);

/* New SnailVaTuning.chroma_qp_boost. The HEVC picture parameter set carries it,
 * so a change makes the next picture an IDR. */
void snail_va_enc_set_chroma_qp_boost(SnailVaEnc *enc, uint32_t steps);

int snail_va_enc_export_surface(
    const SnailVaEnc *enc,
    uint32_t index,
    SnailVaSurfaceExport *out_surface,
    char *err_buf,
    size_t err_cap
);

int snail_va_enc_encode_surface(
    SnailVaEnc *enc,
    uint32_t index,
    uint64_t idr_seq,
    uint8_t *out_buf,
    size_t out_cap,
    size_t *out_len,
    char *err_buf,
    size_t err_cap
);

int snail_va_enc_encode_surface_gop(
    SnailVaEnc *enc,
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

/* With SnailVaTuning.ref_history: the next P frame predicts from the newest
 * picture up to last_good_seq (a frame_seq) instead of the previous one, so a
 * decoder that lost what came after needs no IDR. Returns 0 when no such
 * picture is left: ask for an IDR. */
int snail_va_enc_recover_from(SnailVaEnc *enc, uint64_t last_good_seq);

void snail_va_enc_close(SnailVaEnc *enc);

#ifdef __cplusplus
}
#endif

#endif
