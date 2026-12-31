/* Uses the C interface as a stranger would, also wrongly. cc -I../include test.c libvelvetmp3.a -o test && ./test */
#include "velvetmp3.h"
#include <assert.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static unsigned char *all;
static size_t used;

static void take(velvet_encoder *e) {
    all = realloc(all, used + velvet_output_size(e) + 1);
    memcpy(all + used, velvet_output(e), velvet_output_size(e));
    used += velvet_output_size(e);
}

enum { N = 200000 };
static float f[2 * N], l[N], r[N];
static int16_t s[2 * N];

/* A push that is refused leaves no output, so that a caller who ignores the status writes nothing twice. */
static void refused(void) {
    for (int way = 0; way < 3; way++) {
        velvet_config c = velvet_defaults(48000, 2);
        c.live = 1;
        velvet_encoder *e = velvet_new(&c, NULL);
        assert(e);
        for (int bad = 0; bad < 4; bad++) {
            velvet_status q = way == 0 ? velvet_push(e, l, r, N) : way == 1 ? velvet_push_interleaved(e, f, N) : velvet_push_interleaved_i16(e, s, N);
            assert(q == VELVET_OK && velvet_output_size(e) > 0);
            q = bad == 0   ? velvet_push(e, l, NULL, 5)
                : bad == 1 ? velvet_push_interleaved(e, NULL, 5)
                : bad == 2 ? velvet_push_interleaved_i16(e, NULL, 5)
                           : way == 0 ? velvet_push(e, l, r, SIZE_MAX) : way == 1 ? velvet_push_interleaved(e, f, SIZE_MAX / 2) : velvet_push_interleaved_i16(e, s, SIZE_MAX / 2);
            assert(q == VELVET_BAD_CALL && velvet_output_size(e) == 0);
        }
        assert(velvet_push_interleaved_i16(e, s, N) == VELVET_OK && velvet_output_size(e) > 0);
        assert(velvet_push_interleaved_i16(e, NULL, 0) == VELVET_OK && velvet_output_size(e) == 0);
        assert(velvet_finish(e) == VELVET_OK && velvet_output_size(e) > 0 && velvet_header_size(e) > 0);
        velvet_free(e);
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
        velvet_config c = velvet_defaults(48000, 2);
        c.mode = VELVET_CBR;
        c.kbps = 96;
        velvet_status status = 99;
        velvet_encoder *e = velvet_new(&c, &status);
        assert(e && status == VELVET_OK);
        used = 0;
        for (int i = 0; i < N; i += 70000) {
            size_t n = N - i < 70000 ? N - i : 70000;
            velvet_status q = way == 0 ? velvet_push(e, l + i, r + i, n) : way == 1 ? velvet_push_interleaved(e, f + 2 * i, n) : velvet_push_interleaved_i16(e, s + 2 * i, n);
            assert(q == VELVET_OK);
            take(e);
        }
        assert(velvet_push(e, NULL, NULL, 5) == VELVET_BAD_CALL);
        assert(velvet_push(e, NULL, NULL, 0) == VELVET_OK);
        assert(velvet_push_interleaved(e, f, SIZE_MAX) == VELVET_BAD_CALL);
        assert(velvet_header_size(e) == 0);
        assert(velvet_finish(e) == VELVET_OK);
        take(e);
        assert(velvet_header_size(e) == 288);
        memcpy(all, velvet_header(e), 288);
        /* after the end nothing changes: the last output and the header stay readable */
        size_t last = velvet_output_size(e);
        unsigned char *copy = malloc(last + 288);
        assert(last > 0);
        memcpy(copy, velvet_output(e), last);
        memcpy(copy + last, velvet_header(e), 288);
        assert(velvet_push_interleaved(e, f, 1) == VELVET_BAD_CALL);
        assert(velvet_push_interleaved_i16(e, s, 1) == VELVET_BAD_CALL);
        assert(velvet_push_interleaved_i16(e, s, 0) == VELVET_BAD_CALL);
        assert(velvet_push(e, l, r, 1) == VELVET_BAD_CALL);
        assert(velvet_push(e, NULL, NULL, 5) == VELVET_BAD_CALL);
        assert(velvet_finish(e) == VELVET_BAD_CALL);
        assert(velvet_output_size(e) == last && memcmp(copy, velvet_output(e), last) == 0);
        assert(velvet_header_size(e) == 288 && memcmp(copy + last, velvet_header(e), 288) == 0);
        free(copy);
        velvet_free(e);
        assert(used % 288 == 0 && all[0] == 0xff && memcmp(all + 36, "Info", 4) == 0);
        if (way == 0) {
            first = malloc(first_size = used);
            memcpy(first, all, used);
        }
        assert(used == first_size && memcmp(first, all, used) == 0);
    }
    refused();
    velvet_status status;
    velvet_config c = velvet_defaults(22051, 2);
    assert(!velvet_new(&c, &status) && status == VELVET_BAD_SAMPLE_RATE);
    c = velvet_defaults(44100, 6);
    assert(!velvet_new(&c, &status) && status == VELVET_BAD_CHANNELS);
    c = velvet_defaults(44100, 2);
    c.quality = NAN;
    assert(!velvet_new(&c, &status) && status == VELVET_BAD_QUALITY);
    c.mode = 7;
    assert(!velvet_new(&c, NULL));
    assert(!velvet_new(NULL, &status) && status == VELVET_BAD_CALL);
    assert(strlen(velvet_error_text(VELVET_BAD_BITRATE)) > 5);
    assert(velvet_finish(NULL) == VELVET_BAD_CALL && velvet_output(NULL) == NULL && velvet_output_size(NULL) == 0);
    velvet_free(NULL);

    velvet_tag *t = velvet_tag_new();
    size_t n = 1;
    assert(!velvet_tag_bytes(t, 0, &n) || n == 0);
    assert(velvet_tag_text(t, "TIT2", "Zo\xc3\xab") == VELVET_OK);
    assert(velvet_tag_text(t, "nope", "x") == VELVET_BAD_TAG && velvet_tag_text(t, NULL, "x") == VELVET_BAD_CALL);
    assert(velvet_tag_cover(t, (const uint8_t *)"GIF", 3) == VELVET_BAD_TAG);
    assert(velvet_tag_chapter(t, 1000, "one", NULL, NULL, 0) == VELVET_OK);
    assert(velvet_tag_chapter(t, 0, "intro", "https://example.com", (const uint8_t *)"\xff\xd8", 2) == VELVET_OK);
    const uint8_t *b = velvet_tag_bytes(t, 5000, &n);
    assert(b && n > 100 && memcmp(b, "ID3\3", 4) == 0 && ((size_t)b[8] << 7 | b[9]) + 10 == n);
    velvet_tag_free(t);
    velvet_tag_free(NULL);
    assert(!velvet_tag_bytes(NULL, 0, &n) && n == 0);
    puts("C interface: ok");
    return 0;
}
