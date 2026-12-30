/* fmp3: an MP3 encoder. Public domain (CC0-1.0), or 0BSD at your option.
 *
 *   fmp3_config c = fmp3_defaults(44100, 2);
 *   c.mode = FMP3_CBR; c.kbps = 128;
 *   fmp3_status status;
 *   fmp3_encoder *e = fmp3_new(&c, &status);
 *   if (!e) fail(fmp3_error_text(status));
 *   while (there is input) {
 *       status = fmp3_push_interleaved(e, samples, frames);
 *       if (status != FMP3_OK) break;
 *       write(file, fmp3_output(e), fmp3_output_size(e));
 *   }
 *   if (status == FMP3_OK) status = fmp3_finish(e);
 *   if (status == FMP3_OK) {
 *       write(file, fmp3_output(e), fmp3_output_size(e));
 *       seek to the start of the file, then
 *       write(file, fmp3_header(e), fmp3_header_size(e));     (skip this for a live stream)
 *   }
 *   fmp3_free(e);
 *
 * An encoder may move between threads, but only one may use it at a time. */
#ifndef FMP3_H
#define FMP3_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct fmp3_encoder fmp3_encoder;

typedef enum {
    FMP3_CBR = 0, /* constant bitrate: `kbps` is one of 32 40 48 56 64 80 96 112 128 160 192 224 256 320 */
    FMP3_ABR = 1, /* average bitrate: `kbps` is any number from 32 to 320 */
    FMP3_VBR = 2  /* constant quality: `quality` from 0 (best) to below 10 (smallest), sized like LAME's -V */
} fmp3_mode;

typedef enum {
    FMP3_OK = 0,
    FMP3_BAD_CHANNELS = 1,    /* not 1 or 2 */
    FMP3_BAD_SAMPLE_RATE = 2, /* see fmp3_config */
    FMP3_BAD_BITRATE = 3,
    FMP3_BAD_QUALITY = 4,
    FMP3_BAD_CALL = 5,     /* null pointer, impossible size, or a call after fmp3_finish */
    FMP3_INTERNAL_ERROR = 6, /* a bug; the encoder can only be freed */
    FMP3_BAD_TAG = 7       /* see fmp3_tag */
} fmp3_status;

typedef struct {
    uint32_t sample_rate; /* of the input: 8000 11025 12000 16000 22050 24000 32000 44100 48000 64000 88200 96000
                             176400 192000 */
    uint32_t channels;
    int32_t mode; /* fmp3_mode */
    uint32_t kbps;
    float quality;
    uint32_t threads; /* 0: one per processor core. The output is the same for any number. */
    int32_t live;     /* not 0: delay the output by about one second instead of six, at a small loss in quality */
    uint32_t output_rate; /* 32000, 44100 or 48000; 0 keeps that of the input where possible; only VBR of
                             low quality goes down to 32000. */
} fmp3_config;

/* VBR quality 2, all cores, automatic output rate. */
fmp3_config fmp3_defaults(uint32_t sample_rate, uint32_t channels);

/* Null if the configuration is not valid; `status` (may be null) says why. */
fmp3_encoder *fmp3_new(const fmp3_config *config, fmp3_status *status);

/* `frames`: samples per channel. Floats have a full scale of 1; samples beyond it are clipped. Every push replaces
 * the output, also one that fails: then the output is empty, so nothing is written twice. Only a push after
 * fmp3_finish changes nothing. */
fmp3_status fmp3_push(fmp3_encoder *e, const float *left, const float *right, size_t frames); /* right: null for mono */
fmp3_status fmp3_push_interleaved(fmp3_encoder *e, const float *pcm, size_t frames);
fmp3_status fmp3_push_interleaved_i16(fmp3_encoder *e, const int16_t *pcm, size_t frames);

/* Encodes what is left. After this only the output and the header may be read, and both stay as they are until
 * fmp3_free: further pushes and a second fmp3_finish return FMP3_BAD_CALL and change nothing. */
fmp3_status fmp3_finish(fmp3_encoder *e);

/* What the last push or finish produced; often empty. The pointer is valid until the next push or finish with this
 * encoder. After FMP3_INTERNAL_ERROR the output is not the whole of what that call should have produced. */
const uint8_t *fmp3_output(const fmp3_encoder *e);
size_t fmp3_output_size(const fmp3_encoder *e);

/* After fmp3_finish: bytes that replace the first ones of the stream. They give players the length, exact
 * seeking, and gapless playback. Empty before, and if fmp3_finish failed. */
const uint8_t *fmp3_header(const fmp3_encoder *e);
size_t fmp3_header_size(const fmp3_encoder *e);

/* Sample rate of the stream. */
uint32_t fmp3_output_rate(const fmp3_encoder *e);

void fmp3_free(fmp3_encoder *e); /* null is fine */

const char *fmp3_error_text(fmp3_status status);

/* An ID3v2.3 tag, to be written in front of the stream. Text is UTF-8. */
typedef struct fmp3_tag fmp3_tag;

fmp3_tag *fmp3_tag_new(void); /* null only after an internal error; the functions below then return FMP3_BAD_CALL */

/* A text by the name of its frame: "TIT2" title, "TPE1" artist, "TALB" album, "TYER" year, "TRCK" track, "TCON"
 * genre, "COMM" comment, or any other text frame but TXXX. */
fmp3_status fmp3_tag_text(fmp3_tag *t, const char *name, const char *text);

/* A JPEG or PNG file. */
fmp3_status fmp3_tag_cover(fmp3_tag *t, const uint8_t *image, size_t size);

/* A chapter, in any order; it ends where the next one starts. `link` and `image` may be null. */
fmp3_status fmp3_tag_chapter(fmp3_tag *t, uint32_t start_ms, const char *title, const char *link, const uint8_t *image,
                             size_t size);

/* The tag; null if it is too big or `t` is null. Valid until the next call with this tag. The duration is where the
 * last chapter ends. It does not change the size, so a tag with a guess can be overwritten after encoding. */
const uint8_t *fmp3_tag_bytes(fmp3_tag *t, uint32_t duration_ms, size_t *size);

void fmp3_tag_free(fmp3_tag *t); /* null is fine */

#ifdef __cplusplus
}
#endif
#endif
