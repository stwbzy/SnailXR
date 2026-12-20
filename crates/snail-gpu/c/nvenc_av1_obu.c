#include "nvenc_av1_obu.h"

#include <string.h>

const SnailNvGuid SNAIL_NV_CODEC_AV1_GUID = {
    0x0a352289u,
    0x0aa7u,
    0x4759u,
    {0x86u, 0x2du, 0x5du, 0x15u, 0xcdu, 0x16u, 0xd2u, 0x54u},
};

const SnailNvGuid SNAIL_NV_AV1_PROFILE_MAIN_GUID = {
    0x5f2a39f5u,
    0xf14eu,
    0x4f95u,
    {0x9au, 0x9eu, 0xb7u, 0x6du, 0x56u, 0x8fu, 0xcfu, 0x97u},
};

const SnailNvGuid SNAIL_NV_HEVC_PROFILE_MAIN10_GUID = {
    0xfa4d2b6cu,
    0x3a5bu,
    0x411au,
    {0x80u, 0x18u, 0x0au, 0x3fu, 0x5eu, 0x3cu, 0x9bu, 0xe5u},
};

#define AV1_OBU_SEQUENCE_HEADER 1u
#define AV1_OBU_TEMPORAL_DELIMITER 2u
#define AV1_OBU_FRAME_HEADER 3u
#define AV1_OBU_TILE_GROUP 4u
#define AV1_OBU_METADATA 5u
#define AV1_OBU_FRAME 6u
#define AV1_OBU_PADDING 15u

#define AV1_FRAME_KEY 0u
#define AV1_FRAME_INTER 1u

int snail_nvenc_validate_open_params(
    int codec,
    int pixfmt,
    uint32_t width,
    uint32_t height,
    uint32_t fps_num,
    uint32_t bitrate_bps,
    uint32_t ring_len,
    uint32_t max_slots
) {
    if (codec != SNAIL_NVENC_CODEC_H264 && codec != SNAIL_NVENC_CODEC_HEVC &&
        codec != SNAIL_NVENC_CODEC_AV1)
    {
        return -1;
    }
    if (pixfmt != SNAIL_NVENC_PIXFMT_NV12 && pixfmt != SNAIL_NVENC_PIXFMT_P010) {
        return -1;
    }
    if (pixfmt == SNAIL_NVENC_PIXFMT_P010 && codec == SNAIL_NVENC_CODEC_H264) {
        return -1;
    }
    if (width == 0u || height == 0u || width > 16384u || height > 16384u ||
        (width & 1u) != 0u || (height & 1u) != 0u || fps_num == 0u || bitrate_bps == 0u ||
        ring_len == 0u || ring_len > max_slots)
    {
        return -1;
    }
    return 0;
}

uint32_t snail_nvenc_min_pitch(uint32_t width, int pixfmt) {
    if (width == 0u || (width & 1u) != 0u) {
        return 0u;
    }
    if (pixfmt == SNAIL_NVENC_PIXFMT_P010) {
        if (width > UINT32_MAX / 2u) {
            return 0u;
        }
        return width * 2u;
    }
    if (pixfmt == SNAIL_NVENC_PIXFMT_NV12) {
        return width;
    }
    return 0u;
}

uint64_t snail_nvenc_min_buffer_bytes(uint32_t pitch, uint32_t height) {
    return (uint64_t)pitch * (uint64_t)(height + height / 2u);
}

typedef struct {
    uint8_t kind;
    const uint8_t *obu_ptr;
    size_t obu_len;
    const uint8_t *payload_ptr;
    size_t payload_len;
} ParsedObu;

static int parse_next_obu(const uint8_t *buf, size_t len, size_t *offset, ParsedObu *out) {
    size_t at = *offset;
    if (at >= len) {
        return 0;
    }
    uint8_t header = buf[at];
    /* obu_forbidden_bit must be 0. */
    if ((header & 0x80u) != 0u) {
        return -1;
    }
    size_t ext = ((header & 0x04u) != 0u) ? 1u : 0u;
    size_t pos = at + 1u + ext;
    if (pos > len) {
        return -1;
    }
    uint8_t kind = (uint8_t)((header >> 3) & 0x0fu);
    if ((header & 0x02u) == 0u) {
        /* Final OBU without size field covers the remainder of the temporal unit. */
        out->kind = kind;
        out->obu_ptr = buf + at;
        out->obu_len = len - at;
        out->payload_ptr = buf + pos;
        out->payload_len = len - pos;
        *offset = len;
        return 1;
    }
    uint64_t size = 0u;
    int terminated = 0;
    size_t cur = pos;
    for (unsigned i = 0; i < 8u; ++i) {
        if (cur >= len) {
            return -1;
        }
        uint8_t b = buf[cur++];
        size |= ((uint64_t)(b & 0x7fu)) << (7u * i);
        if ((b & 0x80u) == 0u) {
            terminated = 1;
            break;
        }
    }
    if (!terminated || size > (uint64_t)UINT32_MAX) {
        return -1;
    }
    size_t sz = (size_t)size;
    if (sz > len - cur) {
        return -1;
    }
    out->kind = kind;
    out->obu_ptr = buf + at;
    out->obu_len = (cur - at) + sz;
    out->payload_ptr = buf + cur;
    out->payload_len = sz;
    *offset = cur + sz;
    return 1;
}

static int append_bytes(uint8_t *dst, size_t cap, size_t *pos, const uint8_t *src, size_t n) {
    if (n > cap - *pos) {
        return -1;
    }
    memcpy(dst + *pos, src, n);
    *pos += n;
    return 0;
}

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
) {
    if (!in_buf || in_len == 0u || !out_buf || !out_len || !out_is_keyframe) {
        return -1;
    }
    *out_len = 0u;
    *out_is_keyframe = 0;

    /* Pass 1: validate OBU structure, inspect frame header, and cache sequence header. */
    size_t off = 0u;
    int frame_seen = 0;
    int frame_is_obu_frame = 0;
    int tile_groups = 0;
    int is_key = 0;
    const uint8_t *seq_ptr = NULL;
    size_t seq_len = 0u;

    while (off < in_len) {
        ParsedObu obu;
        int r = parse_next_obu(in_buf, in_len, &off, &obu);
        if (r <= 0) {
            return -1;
        }
        switch (obu.kind) {
        case AV1_OBU_TEMPORAL_DELIMITER:
        case AV1_OBU_PADDING:
        case AV1_OBU_METADATA:
            break;
        case AV1_OBU_SEQUENCE_HEADER:
            if (frame_seen || obu.payload_len == 0u) {
                return -1;
            }
            if (!seq_ptr) {
                seq_ptr = obu.obu_ptr;
                seq_len = obu.obu_len;
            }
            break;
        case AV1_OBU_FRAME:
        case AV1_OBU_FRAME_HEADER: {
            if (frame_seen || obu.payload_len == 0u) {
                return -1;
            }
            uint8_t b0 = obu.payload_ptr[0];
            int show_existing = (b0 & 0x80u) != 0u;
            uint8_t frame_type = (uint8_t)((b0 >> 5) & 0x03u);
            int show_frame = (b0 & 0x10u) != 0u;
            if (show_existing || !show_frame) {
                return -1;
            }
            if (frame_type != AV1_FRAME_KEY && frame_type != AV1_FRAME_INTER) {
                return -1;
            }
            is_key = (frame_type == AV1_FRAME_KEY) ? 1 : 0;
            frame_seen = 1;
            frame_is_obu_frame = (obu.kind == AV1_OBU_FRAME) ? 1 : 0;
            break;
        }
        case AV1_OBU_TILE_GROUP:
            if (!frame_seen || frame_is_obu_frame) {
                return -1;
            }
            tile_groups++;
            break;
        default:
            return -1;
        }
    }

    if (!frame_seen || (!frame_is_obu_frame && tile_groups == 0)) {
        return -1;
    }
    if (force_keyframe && !is_key) {
        /* Respect actual bitstream frame type; caller still sees keyframe=0 if driver emitted inter. */
    }

    /* Update sequence header cache if a fresh sequence header arrived in this temporal unit. */
    if (seq_ptr && seq_len > 0u && cached_seq_hdr && cached_seq_len && seq_len <= cached_seq_cap) {
        memcpy(cached_seq_hdr, seq_ptr, seq_len);
        *cached_seq_len = seq_len;
    }

    /* Pass 2: emit canonical low-overhead OBUs matching SnailXR's VA-API AV1 layout:
     *   Keyframe:    [OBU_SEQUENCE_HEADER] [optional OBU_METADATA] [OBU_FRAME | OBU_FRAME_HEADER+TILE_GROUP]
     *   Inter frame: [optional OBU_METADATA] [OBU_FRAME | OBU_FRAME_HEADER+TILE_GROUP]
     */
    size_t dst_pos = 0u;
    if (is_key) {
        if (seq_ptr && seq_len > 0u) {
            if (append_bytes(out_buf, out_cap, &dst_pos, seq_ptr, seq_len) != 0) {
                return -1;
            }
        } else if (cached_seq_hdr && cached_seq_len && *cached_seq_len > 0u) {
            if (append_bytes(out_buf, out_cap, &dst_pos, cached_seq_hdr, *cached_seq_len) != 0) {
                return -1;
            }
        } else {
            /* Keyframe without any sequence header cannot be admitted. */
            return -1;
        }
    }

    off = 0u;
    while (off < in_len) {
        ParsedObu obu;
        int r = parse_next_obu(in_buf, in_len, &off, &obu);
        if (r <= 0) {
            return -1;
        }
        if (obu.kind == AV1_OBU_TEMPORAL_DELIMITER || obu.kind == AV1_OBU_PADDING ||
            obu.kind == AV1_OBU_SEQUENCE_HEADER)
        {
            continue;
        }
        if (append_bytes(out_buf, out_cap, &dst_pos, obu.obu_ptr, obu.obu_len) != 0) {
            return -1;
        }
    }

    *out_len = dst_pos;
    *out_is_keyframe = is_key;
    return 0;
}
