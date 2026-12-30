/* Prints the 512-tap prototype filter of the standard, measured from the impulse responses of a public-domain decoder. */
#define MINIMP3_IMPLEMENTATION
#define MINIMP3_FLOAT_OUTPUT
#define MINIMP3_NO_SIMD
#include "minimp3.h"
#include <stdio.h>
#include <math.h>
#include <string.h>
int main(void) {
    static double num[512], den[512];
    for (int k = 0; k < 32; k++) {
        float qmf[960] = {0}, syn[(18 + 15) * 64]; static float out[1152];
        for (int g = 0; g < 2; g++) {
            float gr[1152] = {0};
            if (!g) gr[18 * k] = 1.0f;
            mp3d_synth_granule(qmf, gr, 18, 1, out + 576 * g, syn);
        }
        for (int n = 0; n < 512; n++) {
            double c = cos((2 * k + 1) * (n + 16) * M_PI / 64);
            num[n] += out[n] * c; den[n] += c * c;
        }
    }
    double peak = 0;
    for (int n = 0; n < 512; n++) peak = fmax(peak, fabs(num[n] / den[n]));
    /* the largest entry of the standard's table is 75038 / 65536 */
    for (int n = 0; n < 512; n++) printf("%ld\n", lround(num[n] / den[n] / peak * 75038));
}
