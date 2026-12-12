#pragma once
#import <CoreVideo/CoreVideo.h>

#include <stdlib.h>
#include <string.h>

static inline bool ld_read_tags_enabled(void) {
    const char *enabled = getenv("LOCAL_DISPLAY_CAPTURE_TAGS");
    return enabled && !strcmp(enabled, "1");
}

// Opt-in benchmark only, on a test display with a tagged motion source.
// Production sessions never lock a surface to inspect pixels.
static inline uint32_t ld_read_tag(CVPixelBufferRef pixels) {
    const bool bgra = CVPixelBufferGetPixelFormatType(pixels) == kCVPixelFormatType_32BGRA;
    if ((!bgra && CVPixelBufferGetPixelFormatType(pixels) != kCVPixelFormatType_420YpCbCr8BiPlanarFullRange) ||
        CVPixelBufferLockBaseAddress(pixels, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) return 0;
    const uint8_t *base = bgra ? CVPixelBufferGetBaseAddress(pixels) : CVPixelBufferGetBaseAddressOfPlane(pixels, 0);
    size_t stride = bgra ? CVPixelBufferGetBytesPerRow(pixels) : CVPixelBufferGetBytesPerRowOfPlane(pixels, 0);
    uint64_t bits = 0;
    if (base) {
        const uint8_t *row = base + stride * (CVPixelBufferGetHeight(pixels) / 2);
        for (int i = 0; i < 40; ++i) {
            size_t x = (2 * i + 1) * CVPixelBufferGetWidth(pixels) / 80;
            uint8_t value = row[x * (bgra ? 4 : 1)];
            if (value > 64 && value < 192) { bits = 0; break; }
            bits |= (uint64_t)(value >= 192) << i;
        }
    }
    CVPixelBufferUnlockBaseAddress(pixels, kCVPixelBufferLock_ReadOnly);
    uint16_t n = (uint16_t)(bits >> 8);
    return (bits & 255) == 0xa5 && (uint16_t)(bits >> 24) == (uint16_t)~n ? n : 0;
}
