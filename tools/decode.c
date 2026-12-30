/* decode IN.mp3 OUT.f32: every frame with a strict check, as interleaved 32-bit floats. */
#define MINIMP3_IMPLEMENTATION
#define MINIMP3_FLOAT_OUTPUT
#include "minimp3.h"
#include <stdio.h>
#include <stdlib.h>
int main(int c, char **v) {
    FILE *f = fopen(v[1], "rb"), *o = fopen(v[2], "wb");
    fseek(f, 0, SEEK_END); long n = ftell(f), at = 0; rewind(f);
    unsigned char *d = malloc(n + 16); if (fread(d, 1, n, f) != n) return 1;
    static mp3dec_t dec; mp3dec_init(&dec); static float pcm[2304]; int frames = 0, bad = 0;
    while (at < n) {
        mp3dec_frame_info_t i; int s = mp3dec_decode_frame(&dec, d + at, (int)(n - at), pcm, &i);
        if (!i.frame_bytes) break;
        if (i.frame_offset || !s) bad++;
        frames++; at += i.frame_bytes; fwrite(pcm, 4, s * i.channels, o);
    }
    fprintf(stderr, "%d frames, %d bad, %ld bytes left\n", frames, bad, n - at); return bad != 0;
}
