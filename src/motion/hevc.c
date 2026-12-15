// The bridge owns libavcodec's allocations. Only visible, sampled YUV pixels
// cross into Rust. No network, file handling, subprocesses or codec options
// from the camera are exposed by this interface.
#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <string.h>
#include <libavcodec/avcodec.h>
#include <libavutil/log.h>
#include <libavutil/mem.h>

typedef struct {
    AVCodecContext *ctx;
    AVPacket *packet;
    AVFrame *frame;
} Video;

static pthread_once_t log_once = PTHREAD_ONCE_INIT;

static void quiet(void) {
    // The only libav component in this process is the video decoder.
    av_log_set_level(AV_LOG_QUIET);
}

void nvr_video_close(Video *d) {
    if (!d) return;
    av_frame_free(&d->frame);
    av_packet_free(&d->packet);
    avcodec_free_context(&d->ctx);
    av_free(d);
}

// Input packets use four-byte NAL lengths. FFmpeg reads avcC/hvcC directly
// and keeps its own copy of the active parameter sets.
Video *nvr_video_open(const uint8_t *config, size_t length, int hevc) {
    if (length < (hevc ? 23u : 7u) || length > 1024 * 1024 ||
        config[0] != 1 || (config[hevc ? 21 : 4] & 3) != 3)
        return NULL;
    pthread_once(&log_once, quiet);
    const AVCodec *codec = avcodec_find_decoder(hevc ? AV_CODEC_ID_HEVC : AV_CODEC_ID_H264);
    if (!codec) return NULL;
    Video *d = av_mallocz(sizeof(*d));
    if (!d) return NULL;
    d->ctx = avcodec_alloc_context3(codec);
    d->packet = av_packet_alloc();
    d->frame = av_frame_alloc();
    if (!d->ctx || !d->packet || !d->frame) goto fail;

    AVCodecContext *ctx = d->ctx;
    ctx->thread_count = 1;
    ctx->thread_type = 0;
    ctx->max_pixels = 4096 * 2304;
    ctx->pkt_timebase = (AVRational){1, 90000};
    ctx->extradata = av_mallocz(length + AV_INPUT_BUFFER_PADDING_SIZE);
    if (!ctx->extradata) goto fail;
    memcpy(ctx->extradata, config, length);
    ctx->extradata_size = (int)length;
    if (avcodec_open2(ctx, codec, NULL) < 0) goto fail;
    return d;
fail:
    nvr_video_close(d);
    return NULL;
}

// One access unit per packet. An empty input is a terminal flush for a short
// archive preview. Output PTS follows display order, including for B pictures.
int nvr_video_push(Video *d, const uint8_t *data, size_t length,
                  int64_t pts, int64_t *shown) {
    av_frame_unref(d->frame);
    if (length > 8 * 1024 * 1024) return -1;
    if (length) {
        if (av_new_packet(d->packet, (int)length) < 0) return -1;
        // AVPacket must have zero padding beyond the camera's bytes.
        memcpy(d->packet->data, data, length);
        d->packet->pts = pts;
    }
    int result = avcodec_send_packet(d->ctx, length ? d->packet : NULL);
    av_packet_unref(d->packet);
    if (result < 0) return -1;
    result = avcodec_receive_frame(d->ctx, d->frame);
    if (result == AVERROR(EAGAIN) || result == AVERROR_EOF) return 0;
    if (result < 0 || (d->frame->flags & AV_FRAME_FLAG_CORRUPT) ||
        d->frame->pts == AV_NOPTS_VALUE) return -1;
    *shown = d->frame->pts;
    return 1;
}

// Downsample only selected pictures, directly from libav's strided planes.
// The caller supplies one bounded buffer, reused across samples.
int nvr_video_picture(const Video *d, uint8_t *dest, size_t capacity,
                     unsigned edge, unsigned *width, unsigned *height) {
    const AVFrame *f = d->frame;
    unsigned shift;
    switch (f->format) {
        case AV_PIX_FMT_YUV420P:
        case AV_PIX_FMT_YUVJ420P: shift = 0; break;
        case AV_PIX_FMT_YUV420P10LE: shift = 2; break;
        case AV_PIX_FMT_YUV420P12LE: shift = 4; break;
        default: return -1;
    }
    if (f->width < 2 || f->height < 2 || f->width > 8192 || f->height > 8192 ||
        edge < 2 || edge > 4096) return -1;
    unsigned w = f->width, h = f->height;
    unsigned scale = w > h ? w : h;
    if (scale < edge) scale = edge;
    *width = (w * edge / scale) & ~1u;
    *height = (h * edge / scale) & ~1u;
    if (!*width || !*height || capacity < (size_t)*width * *height * 3 / 2)
        return -1;
    for (unsigned plane = 0; plane < 3; plane++) {
        unsigned sub = plane != 0;
        unsigned sw = w >> sub, sh = h >> sub;
        unsigned dw = *width >> sub, dh = *height >> sub;
        int stride = f->linesize[plane];
        if (!f->data[plane] || stride < (int)(sw * (shift ? 2 : 1))) return -1;
        for (unsigned row = 0; row < dh; row++) {
            unsigned y = ((2 * row + 1) * sh) / (2 * dh);
            const uint8_t *line = f->data[plane] + (size_t)y * stride;
            if (!shift && sw == dw) {
                memcpy(dest, line, dw);
            } else {
                for (unsigned col = 0; col < dw; col++) {
                    unsigned x = ((2 * col + 1) * sw) / (2 * dw);
                    if (shift) {
                        unsigned v = line[2*x] | ((unsigned)line[2*x+1] << 8);
                        dest[col] = (uint8_t)(v >> shift);
                    } else {
                        dest[col] = line[x];
                    }
                }
            }
            dest += dw;
        }
    }
    return 0;
}
