// Compare full-range NV12 planes directly. Avoid automatic range and color
// matrix conversions when FFmpeg combines sources with different metadata.
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

static double psnr(double error, size_t count) {
    return error > 0 ? 10 * log10(255.0 * 255 * count / error) : INFINITY;
}

static void measure(const uint8_t *src, const uint8_t *dst, size_t w, size_t h,
                    size_t x0, size_t y0, int16_t *previous_error, size_t frame) {
    const size_t right = x0 + w/2, bottom = y0 + h/2, count = w*h/4;
    uint64_t error = 0, edgeError = 0, edgeCount = 0, uvError[2] = {0};
    uint64_t temporal_change = 0, retained_edges = 0;
    double ssim = 0;
    // Pixel-weighted mean of uniform 8x8 block SSIM. Use population moments
    // and include partial blocks at ROI edges. These values are specific to
    // this fixture and are not interchangeable with Gaussian-window SSIM.
    for (size_t by = y0; by < bottom; by += 8) {
        for (size_t bx = x0; bx < right; bx += 8) {
            unsigned n = 0, a = 0, b = 0, aa = 0, bb = 0, ab = 0;
            for (size_t y = by; y < by+8 && y < bottom; y++) {
                for (size_t x = bx; x < bx+8 && x < right; x++) {
                    size_t i = y*w + x;
                    int l = src[i], r = dst[i], d = l-r;
                    a += l; b += r; aa += l*l; bb += r*r; ab += l*r; n++;
                    error += d*d;
                    // Change in reconstruction error at the same screen pixel.
                    // Reference motion cancels in (source - decoded) differences.
                    if (frame) temporal_change += abs(d - previous_error[i]);
                    previous_error[i] = (int16_t)d;
                    int dx = x+1 < right ? l-src[i+1] : 0;
                    int dy = y+1 < bottom ? l-src[i+w] : 0;
                    int gradient = abs(dx) >= abs(dy) ? dx : dy;
                    if (abs(gradient) >= 24) {
                        int neighbour = abs(dx) >= abs(dy) ? dst[i+1] : dst[i+w];
                        int contrast = r-neighbour;
                        // Polarity and at least 75% of the source's edge contrast.
                        retained_edges += 4 * (gradient < 0 ? -contrast : contrast)
                                          >= 3 * abs(gradient);
                        edgeError += abs(d);
                        edgeCount++;
                    }
                }
            }
            double c1 = 6.5025*n*n, c2 = 58.5225*n*n;
            ssim += n * ((2.0*a*b+c1)*(2.0*((double)ab*n-(double)a*b)+c2)) /
                (((double)a*a+(double)b*b+c1)*((double)(aa+bb)*n-(double)a*a-(double)b*b+c2));
        }
    }
    for (size_t y = y0/2; y < bottom/2; y++) {
        for (size_t x = x0; x < right; x++) {
            size_t i = w*h+y*w+x; int d = src[i]-dst[i];
            uvError[x%2] += d*d;
        }
    }
    printf(",%.7f,%.5f,%.5f,%.5f,%.5f,%.5f,%.5f", ssim/count, psnr(error, count),
           psnr(uvError[0], count/4), psnr(uvError[1], count/4),
           edgeCount ? (double)edgeError/edgeCount : NAN,
           edgeCount ? 100.0 * retained_edges/edgeCount : NAN,
           frame ? (double)temporal_change/count : NAN);
}

int main(int argc, char **argv) {
    if (argc != 4) return 2;
    size_t h = (size_t)atoi(argv[1]), frames = (size_t)atoi(argv[2]);
    if ((h != 720 && h != 1080 && h != 1440 && h != 2048) || !frames || frames > 900) return 2;
    size_t w = h == 2048 ? 2732 : h*16/9, bytes = w*h*3/2;
    FILE *source = fopen(argv[3], "rb");
    uint8_t *a = malloc(bytes), *b = malloc(bytes);
    int16_t *previous_error = malloc(w*h*sizeof(*previous_error));
    if (!source || !a || !b || !previous_error) return 1;
    printf("frame");
    const char *regions[] = {"light", "dark", "photo", "motion"};
    for (size_t r = 0; r < 4; r++) {
        printf(",%s_ssim_Y,%s_psnr_y,%s_psnr_u,%s_psnr_v,%s_edge_mae,%s_edge75_pct,%s_temporal_mae",
               regions[r], regions[r], regions[r], regions[r], regions[r], regions[r], regions[r]);
    }
    putchar('\n');
    for (size_t i = 0; i < frames; i++) {
        if (fread(a, 1, bytes, source) != bytes || fread(b, 1, bytes, stdin) != bytes) return 1;
        printf("%zu", i);
        for (size_t r = 0; r < 4; r++) measure(a, b, w, h, (r%2)*(w/2), (r/2)*(h/2), previous_error, i);
        putchar('\n');
    }
    int complete = fgetc(stdin) == EOF && !ferror(stdin);
    fclose(source); free(a); free(b); free(previous_error);
    return !complete;
}
