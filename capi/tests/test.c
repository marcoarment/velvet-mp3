/* Uses the C interface as a stranger would, also wrongly. cc -I../include test.c libfmp3.a -o test && ./test */
#include "fmp3.h"
#include <assert.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static unsigned char *all;
static size_t used;

static void take(fmp3_encoder *e) {
    all = realloc(all, used + fmp3_output_size(e) + 1);
    memcpy(all + used, fmp3_output(e), fmp3_output_size(e));
    used += fmp3_output_size(e);
}

enum { N = 200000 };
static float f[2 * N], l[N], r[N];
static int16_t s[2 * N];

/* A push that is refused leaves no output, so that a caller who ignores the status writes nothing twice. */
static void refused(void) {
    for (int way = 0; way < 3; way++) {
        fmp3_config c = fmp3_defaults(48000, 2);
        c.live = 1;
        fmp3_encoder *e = fmp3_new(&c, NULL);
        assert(e);
        for (int bad = 0; bad < 4; bad++) {
            fmp3_status q = way == 0 ? fmp3_push(e, l, r, N) : way == 1 ? fmp3_push_interleaved(e, f, N) : fmp3_push_interleaved_i16(e, s, N);
            assert(q == FMP3_OK && fmp3_output_size(e) > 0);
            q = bad == 0   ? fmp3_push(e, l, NULL, 5)
                : bad == 1 ? fmp3_push_interleaved(e, NULL, 5)
                : bad == 2 ? fmp3_push_interleaved_i16(e, NULL, 5)
                           : way == 0 ? fmp3_push(e, l, r, SIZE_MAX) : way == 1 ? fmp3_push_interleaved(e, f, SIZE_MAX / 2) : fmp3_push_interleaved_i16(e, s, SIZE_MAX / 2);
            assert(q == FMP3_BAD_CALL && fmp3_output_size(e) == 0);
        }
        assert(fmp3_push_interleaved_i16(e, s, N) == FMP3_OK && fmp3_output_size(e) > 0);
        assert(fmp3_push_interleaved_i16(e, NULL, 0) == FMP3_OK && fmp3_output_size(e) == 0);
        assert(fmp3_finish(e) == FMP3_OK && fmp3_output_size(e) > 0 && fmp3_header_size(e) > 0);
        fmp3_free(e);
    }
}

int main(void) {
    for (int i = 0; i < N; i++) {
        s[2 * i] = (int16_t)(9000 * sin(i * .05));
        s[2 * i + 1] = (int16_t)(5000 * sin(i * .11));
        f[2 * i] = l[i] = s[2 * i] / 32768.f;
        f[2 * i + 1] = r[i] = s[2 * i + 1] / 32768.f;
    }
    unsigned char *first = NULL;
    size_t first_size = 0;
    for (int way = 0; way < 3; way++) {
        fmp3_config c = fmp3_defaults(48000, 2);
        c.mode = FMP3_CBR;
        c.kbps = 96;
        fmp3_status status = 99;
        fmp3_encoder *e = fmp3_new(&c, &status);
        assert(e && status == FMP3_OK);
        used = 0;
        for (int i = 0; i < N; i += 70000) {
            size_t n = N - i < 70000 ? N - i : 70000;
            fmp3_status q = way == 0 ? fmp3_push(e, l + i, r + i, n) : way == 1 ? fmp3_push_interleaved(e, f + 2 * i, n) : fmp3_push_interleaved_i16(e, s + 2 * i, n);
            assert(q == FMP3_OK);
            take(e);
        }
        assert(fmp3_push(e, NULL, NULL, 5) == FMP3_BAD_CALL);
        assert(fmp3_push(e, NULL, NULL, 0) == FMP3_OK);
        assert(fmp3_push_interleaved(e, f, SIZE_MAX) == FMP3_BAD_CALL);
        assert(fmp3_header_size(e) == 0);
        assert(fmp3_finish(e) == FMP3_OK);
        take(e);
        assert(fmp3_header_size(e) == 288);
        memcpy(all, fmp3_header(e), 288);
        /* after the end nothing changes: the last output and the header stay readable */
        size_t last = fmp3_output_size(e);
        unsigned char *copy = malloc(last + 288);
        assert(last > 0);
        memcpy(copy, fmp3_output(e), last);
        memcpy(copy + last, fmp3_header(e), 288);
        assert(fmp3_push_interleaved(e, f, 1) == FMP3_BAD_CALL);
        assert(fmp3_push_interleaved_i16(e, s, 1) == FMP3_BAD_CALL);
        assert(fmp3_push_interleaved_i16(e, s, 0) == FMP3_BAD_CALL);
        assert(fmp3_push(e, l, r, 1) == FMP3_BAD_CALL);
        assert(fmp3_push(e, NULL, NULL, 5) == FMP3_BAD_CALL);
        assert(fmp3_finish(e) == FMP3_BAD_CALL);
        assert(fmp3_output_size(e) == last && memcmp(copy, fmp3_output(e), last) == 0);
        assert(fmp3_header_size(e) == 288 && memcmp(copy + last, fmp3_header(e), 288) == 0);
        free(copy);
        fmp3_free(e);
        assert(used % 288 == 0 && all[0] == 0xff && memcmp(all + 36, "Info", 4) == 0);
        if (way == 0) {
            first = malloc(first_size = used);
            memcpy(first, all, used);
        }
        assert(used == first_size && memcmp(first, all, used) == 0);
    }
    refused();
    fmp3_status status;
    fmp3_config c = fmp3_defaults(22051, 2);
    assert(!fmp3_new(&c, &status) && status == FMP3_BAD_SAMPLE_RATE);
    c = fmp3_defaults(44100, 6);
    assert(!fmp3_new(&c, &status) && status == FMP3_BAD_CHANNELS);
    c = fmp3_defaults(44100, 2);
    c.quality = NAN;
    assert(!fmp3_new(&c, &status) && status == FMP3_BAD_QUALITY);
    c.mode = 7;
    assert(!fmp3_new(&c, NULL));
    assert(!fmp3_new(NULL, &status) && status == FMP3_BAD_CALL);
    assert(strlen(fmp3_error_text(FMP3_BAD_BITRATE)) > 5);
    assert(fmp3_finish(NULL) == FMP3_BAD_CALL && fmp3_output(NULL) == NULL && fmp3_output_size(NULL) == 0);
    fmp3_free(NULL);

    fmp3_tag *t = fmp3_tag_new();
    size_t n = 1;
    assert(!fmp3_tag_bytes(t, 0, &n) || n == 0);
    assert(fmp3_tag_text(t, "TIT2", "Zo\xc3\xab") == FMP3_OK);
    assert(fmp3_tag_text(t, "nope", "x") == FMP3_BAD_TAG && fmp3_tag_text(t, NULL, "x") == FMP3_BAD_CALL);
    assert(fmp3_tag_cover(t, (const uint8_t *)"GIF", 3) == FMP3_BAD_TAG);
    assert(fmp3_tag_chapter(t, 1000, "one", NULL, NULL, 0) == FMP3_OK);
    assert(fmp3_tag_chapter(t, 0, "intro", "https://example.com", (const uint8_t *)"\xff\xd8", 2) == FMP3_OK);
    const uint8_t *b = fmp3_tag_bytes(t, 5000, &n);
    assert(b && n > 100 && memcmp(b, "ID3\3", 4) == 0 && ((size_t)b[8] << 7 | b[9]) + 10 == n);
    fmp3_tag_free(t);
    fmp3_tag_free(NULL);
    assert(!fmp3_tag_bytes(NULL, 0, &n) && n == 0);
    puts("C interface: ok");
    return 0;
}
