// Times the headset's hardware decoder on streams from the PC encoder (VQ-0,
// docs/plans/VIDEO_QUALITY_BITRATE_PLAN.md). Runs from `adb shell`, without the
// app; decode_bench.py builds it, makes the streams and drives it.
//
//   decode_bench <stream> <av1|hevc|hevc-ll> <width> <height> <fps> <operating rate> [second stream]
//
// A stream is a list of access units: u32 little-endian size, then the bytes.
// The decoder is set up as in apps/snail-quest/src/android_decoder.rs and draws
// to an AImageReader; hevc-ll is the low-latency HEVC component, which the app
// does not open. One access unit goes in every 1/fps seconds, as when
// streaming. Prints the decoder's name, then "frame,bytes,decoded_ms,image_ms":
// from the start of the copy into the codec to its output, and to the image.
//
// With a second stream (D1) two decoders work at once, one eye each, both of
// <width>x<height>. A frame then counts from the first copy to the later eye.
//
// With DECODE_CRC=1 in the environment it checks pictures instead of times:
// the decoder writes to memory and it prints "frame,crc32" of the 8-bit NV12
// picture, -1 if it never came out. AV1 and HEVC decode to exact values, so
// they must be those of any other decoder.

#include <media/NdkImageReader.h>
#include <media/NdkMediaCodec.h>
#include <media/NdkMediaFormat.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <zlib.h>

#define MAX_FRAMES 4096
#define STEP_US 8333

typedef struct {
    int64_t sent[MAX_FRAMES], decoded[MAX_FRAMES], shown[MAX_FRAMES];
    uint32_t sizes[MAX_FRAMES];
    uint8_t *units[MAX_FRAMES];
    int count;
    AImageReader *reader;
    AMediaCodec *codec;
    pthread_t thread;
    int width, height;
    int64_t crc[MAX_FRAMES]; // plus one: 0 is a picture that never came out
} Decoder;

static Decoder decoders[2];
static int check_pictures;

static int64_t now_ns(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000000000LL + t.tv_nsec;
}

static void sleep_until(int64_t when) {
    struct timespec t = {when / 1000000000LL, when % 1000000000LL};
    clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &t, NULL);
}

static void die(const char *what, long code) {
    fprintf(stderr, "%s: %ld\n", what, code);
    exit(1);
}

static void on_image(void *context, AImageReader *reader) {
    Decoder *d = context;
    int64_t at = now_ns(), stamp = 0;
    AImage *image = NULL;
    if (AImageReader_acquireNextImage(reader, &image) != AMEDIA_OK || !image) return;
    AImage_getTimestamp(image, &stamp);
    int64_t frame = stamp / 1000 / STEP_US - 1;
    if (frame >= 0 && frame < MAX_FRAMES) __atomic_store_n(&d->shown[frame], at, __ATOMIC_RELEASE);
    AImage_delete(image);
}

static int64_t picture_crc(Decoder *d, size_t slot, const AMediaCodecBufferInfo *info) {
    int32_t stride = d->width, rows = d->height;
    AMediaFormat *format = AMediaCodec_getOutputFormat(d->codec);
    AMediaFormat_getInt32(format, "stride", &stride);
    AMediaFormat_getInt32(format, "slice-height", &rows);
    AMediaFormat_delete(format);
    size_t capacity;
    const uint8_t *data = AMediaCodec_getOutputBuffer(d->codec, slot, &capacity);
    if (!data || info->offset + (size_t)stride * (rows + d->height / 2 - 1) + d->width > capacity)
        die("picture layout", stride);
    data += info->offset;
    uLong crc = crc32(0, NULL, 0);
    for (int y = 0; y < d->height; y++) crc = crc32(crc, data + (size_t)y * stride, d->width);
    data += (size_t)stride * rows;
    for (int y = 0; y < d->height / 2; y++) crc = crc32(crc, data + (size_t)y * stride, d->width);
    return (int64_t)crc;
}

static void *drain(void *argument) {
    Decoder *d = argument;
    for (;;) {
        AMediaCodecBufferInfo info;
        ssize_t slot = AMediaCodec_dequeueOutputBuffer(d->codec, &info, 200000);
        int64_t at = now_ns();
        if (slot < 0) {
            if (slot < AMEDIACODEC_INFO_OUTPUT_BUFFERS_CHANGED) die("output", slot);
            continue;
        }
        if (info.flags & AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM) return NULL;
        int64_t frame = info.presentationTimeUs / STEP_US - 1;
        if (frame >= 0 && frame < MAX_FRAMES) {
            d->decoded[frame] = at;
            if (check_pictures) d->crc[frame] = picture_crc(d, slot, &info) + 1;
        }
        AMediaCodec_releaseOutputBuffer(d->codec, slot, !check_pictures);
    }
}

static void load(Decoder *d, const char *path) {
    FILE *file = fopen(path, "rb");
    if (!file) die("open", 0);
    uint32_t size;
    while (d->count < MAX_FRAMES && fread(&size, 4, 1, file) == 1) {
        uint8_t *unit = malloc(size);
        if (!unit || fread(unit, 1, size, file) != size) die("read", d->count);
        d->units[d->count] = unit;
        d->sizes[d->count++] = size;
    }
    fclose(file);
}

static void open_decoder(Decoder *d, const char *kind, int width, int height, int rate) {
    int av1 = !strcmp(kind, "av1");
    d->width = width;
    d->height = height;
    int status = AImageReader_newWithUsage(width, height, AIMAGE_FORMAT_PRIVATE,
                                           AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE, 6, &d->reader);
    if (status) die("reader", status);
    AImageReader_ImageListener listener = {d, on_image};
    AImageReader_setImageListener(d->reader, &listener);
    ANativeWindow *window;
    AImageReader_getWindow(d->reader, &window);

    d->codec = av1 ? AMediaCodec_createCodecByName("c2.qti.av1.decoder.low_latency")
               : !strcmp(kind, "hevc-ll")
                   ? AMediaCodec_createCodecByName("c2.qti.hevc.decoder.low_latency")
                   : AMediaCodec_createDecoderByType("video/hevc");
    if (!d->codec) die("create", 0);
    AMediaFormat *format = AMediaFormat_new();
    AMediaFormat_setString(format, "mime", av1 ? "video/av01" : "video/hevc");
    AMediaFormat_setInt32(format, "width", width);
    AMediaFormat_setInt32(format, "height", height);
    AMediaFormat_setInt32(format, "max-input-size", 4 << 20);
    AMediaFormat_setInt32(format, "low-latency", 1);
    AMediaFormat_setInt32(format, "vendor.qti-ext-dec-low-latency.enable", 1);
    AMediaFormat_setInt32(format, "priority", 0);
    AMediaFormat_setInt32(format, "operating-rate", rate);
    if (check_pictures) AMediaFormat_setInt32(format, "color-format", 21); // NV12
    if ((status = AMediaCodec_configure(d->codec, format, check_pictures ? NULL : window, NULL, 0))) die("configure", status);
    if ((status = AMediaCodec_start(d->codec))) die("start", status);
    AMediaFormat_delete(format);
}

/// Sends access unit `i`, or the end of the stream when it is `count`.
static void feed(Decoder *d, int i) {
    ssize_t slot = AMediaCodec_dequeueInputBuffer(d->codec, 1000000);
    if (slot < 0) die("input", slot);
    if (i == d->count) {
        AMediaCodec_queueInputBuffer(d->codec, slot, 0, 0, (i + 1LL) * STEP_US,
                                     AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM);
        return;
    }
    size_t capacity;
    uint8_t *buffer = AMediaCodec_getInputBuffer(d->codec, slot, &capacity);
    if (capacity < d->sizes[i]) die("access unit too large", d->sizes[i]);
    d->sent[i] = now_ns();
    memcpy(buffer, d->units[i], d->sizes[i]);
    AMediaCodec_queueInputBuffer(d->codec, slot, 0, d->sizes[i], (i + 1LL) * STEP_US, 0);
}

int main(int argc, char **argv) {
    if (argc != 7 && argc != 8)
        die("usage: decode_bench <stream> <av1|hevc|hevc-ll> <width> <height> <fps> <operating rate> [second stream]", argc);
    int eyes = argc - 6;
    check_pictures = getenv("DECODE_CRC") != NULL;
    double fps = atof(argv[5]);
    load(&decoders[0], argv[1]);
    if (eyes == 2) load(&decoders[1], argv[7]);
    int count = decoders[0].count;
    if (eyes == 2 && decoders[1].count != count) die("the streams differ in length", decoders[1].count);
    for (int e = 0; e < eyes; e++) open_decoder(&decoders[e], argv[2], atoi(argv[3]), atoi(argv[4]), atoi(argv[6]));
    char *name = NULL;
    AMediaCodec_getName(decoders[0].codec, &name);
    printf("%s\n", name ? name : "?");

    for (int e = 0; e < eyes; e++) pthread_create(&decoders[e].thread, NULL, drain, &decoders[e]);
    int64_t start = now_ns() + 50000000;
    for (int i = 0; i <= count; i++) {
        if (i < count) sleep_until(start + (int64_t)(i * 1e9 / fps));
        // The eyes take turns to go first.
        for (int e = 0; e < eyes; e++) feed(&decoders[eyes == 2 ? (e + i) % 2 : 0], i);
    }
    for (int e = 0; e < eyes; e++) pthread_join(decoders[e].thread, NULL);
    sleep_until(now_ns() + 100000000);
    if (check_pictures) {
        for (int i = 0; i < count; i++) printf("%d,%lld\n", i, (long long)decoders[0].crc[i] - 1);
        return 0;
    }
    for (int i = 0; i < count; i++) {
        int64_t sent = INT64_MAX, decoded = 0, image = 0;
        uint32_t size = 0;
        int lost_output = 0, lost_image = 0;
        for (int e = 0; e < eyes; e++) {
            Decoder *d = &decoders[e];
            int64_t shown = __atomic_load_n(&d->shown[i], __ATOMIC_ACQUIRE);
            size += d->sizes[i];
            if (d->sent[i] < sent) sent = d->sent[i];
            if (d->decoded[i] > decoded) decoded = d->decoded[i];
            if (shown > image) image = shown;
            lost_output |= !d->decoded[i];
            lost_image |= !shown;
        }
        printf("%d,%u,%.3f,%.3f\n", i, size, lost_output ? -1.0 : (decoded - sent) / 1e6,
               lost_image ? -1.0 : (image - sent) / 1e6);
    }
    for (int e = 0; e < eyes; e++) {
        AMediaCodec_stop(decoders[e].codec);
        AMediaCodec_delete(decoders[e].codec);
        AImageReader_delete(decoders[e].reader);
    }
    return 0;
}
