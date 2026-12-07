#import <Foundation/Foundation.h>
#import <VideoToolbox/VideoToolbox.h>

#include <stdbool.h>
#include <stdio.h>
#include <string.h>

bool display_probe_render_decoded_frame(CVPixelBufferRef pixels);

enum { width = 1280, height = 720, frame_count = 4, frame_rate = 60 };

struct EncodeResult {
    CMSampleBufferRef frames[frame_count];
    bool failed;
};

struct DecodeResult {
    CVPixelBufferRef frames[frame_count];
    bool failed;
};

static int frame_index(CMTime timestamp) {
    if (!CMTIME_IS_NUMERIC(timestamp)) {
        return -1;
    }
    int64_t index = CMTimeConvertScale(timestamp, frame_rate, kCMTimeRoundingMethod_Default).value;
    return index >= 0 && index < frame_count ? (int)index : -1;
}

static void encoded_frame(void *context, void *source, OSStatus status,
                          VTEncodeInfoFlags flags, CMSampleBufferRef frame) {
    (void)source;
    struct EncodeResult *result = context;
    if (status != noErr || (flags & kVTEncodeInfo_FrameDropped) != 0 ||
        frame == NULL || !CMSampleBufferDataIsReady(frame)) {
        fprintf(stderr, "Encoder callback failed (%d, flags=%u).\n", status, flags);
        result->failed = true;
        return;
    }
    int index = frame_index(CMSampleBufferGetPresentationTimeStamp(frame));
    if (index < 0 || result->frames[index] != NULL) {
        result->failed = true;
        return;
    }
    result->frames[index] = (CMSampleBufferRef)CFRetain(frame);
}

static void decoded_frame(void *context, void *source, OSStatus status, VTDecodeInfoFlags flags,
                          CVImageBufferRef frame, CMTime timestamp, CMTime duration) {
    (void)source;
    (void)duration;
    struct DecodeResult *result = context;
    if (status != noErr || (flags & kVTDecodeInfo_FrameDropped) != 0 || frame == NULL) {
        fprintf(stderr, "Decoder callback failed (%d, flags=%u).\n", status, flags);
        result->failed = true;
        return;
    }
    int index = frame_index(timestamp);
    if (index < 0 || result->frames[index] != NULL) {
        result->failed = true;
        return;
    }
    result->frames[index] = (CVPixelBufferRef)CFRetain(frame);
}

static bool ok(OSStatus status, const char *operation) {
    if (status == noErr) {
        return true;
    }
    fprintf(stderr, "%s failed (%d).\n", operation, status);
    return false;
}

static NSDictionary *pixel_attributes(void) {
    return @{
        (__bridge NSString *)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange),
        (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{},
        (__bridge NSString *)kCVPixelBufferMetalCompatibilityKey: @YES,
        (__bridge NSString *)kCVPixelBufferWidthKey: @(width),
        (__bridge NSString *)kCVPixelBufferHeightKey: @(height)
    };
}

static OSStatus make_input(int index, CVPixelBufferRef *frame) {
    CVReturn status = CVPixelBufferCreate(kCFAllocatorDefault, width, height,
                                          kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                                          (__bridge CFDictionaryRef)pixel_attributes(), frame);
    if (status != kCVReturnSuccess) {
        return status;
    }
    status = CVPixelBufferLockBaseAddress(*frame, 0);
    if (status != kCVReturnSuccess) {
        return status;
    }
    size_t stride = CVPixelBufferGetBytesPerRowOfPlane(*frame, 0);
    uint8_t *luma = CVPixelBufferGetBaseAddressOfPlane(*frame, 0);
    for (int y = 0; y < height; y++) {
        // Four different moving-brightness patterns let us check actual decoded pixels.
        memset(luma + y * stride, 36 + index * 40, width / 2);
        memset(luma + y * stride + width / 2, 74 + index * 40, width / 2);
    }
    memset(CVPixelBufferGetBaseAddressOfPlane(*frame, 1), 128,
           CVPixelBufferGetBytesPerRowOfPlane(*frame, 1) * CVPixelBufferGetHeightOfPlane(*frame, 1));
    return CVPixelBufferUnlockBaseAddress(*frame, 0);
}

static bool check_output(CVPixelBufferRef frame, int index) {
    if (frame == NULL || CVPixelBufferGetWidth(frame) != width || CVPixelBufferGetHeight(frame) != height ||
        CVPixelBufferGetPixelFormatType(frame) != kCVPixelFormatType_420YpCbCr8BiPlanarFullRange ||
        CVPixelBufferGetIOSurface(frame) == NULL) {
        return false;
    }
    if (!ok(CVPixelBufferLockBaseAddress(frame, kCVPixelBufferLock_ReadOnly), "Map decoded pixels")) {
        return false;
    }
    size_t stride = CVPixelBufferGetBytesPerRowOfPlane(frame, 0);
    const uint8_t *row = (const uint8_t *)CVPixelBufferGetBaseAddressOfPlane(frame, 0) + stride * (height / 2);
    int left_error = abs((int)row[width / 4] - (36 + index * 40));
    int right_error = abs((int)row[width * 3 / 4] - (74 + index * 40));
    return ok(CVPixelBufferUnlockBaseAddress(frame, kCVPixelBufferLock_ReadOnly), "Unmap decoded pixels") &&
           left_error <= 12 && right_error <= 12;
}

static bool hardware_active(VTSessionRef session, CFStringRef key) {
    CFTypeRef value = NULL;
    OSStatus status = VTSessionCopyProperty(session, key, kCFAllocatorDefault, &value);
    bool active = status == noErr && value != NULL && CFEqual(value, kCFBooleanTrue);
    if (value != NULL) {
        CFRelease(value);
    }
    return active;
}

int display_probe_h264(bool render, CVPixelBufferRef *output) {
    @autoreleasepool {
        struct EncodeResult encoded = {0};
        struct DecodeResult decoded = {0};
        VTCompressionSessionRef encoder = NULL;
        VTDecompressionSessionRef decoder = NULL;
        CVPixelBufferRef input = NULL;
        bool codec_passed = false;
        bool render_passed = !render;

        if (!ok(VTCompressionSessionCreate(
                    kCFAllocatorDefault, width, height, kCMVideoCodecType_H264,
                    (__bridge CFDictionaryRef)@{
                        (__bridge NSString *)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: @YES
                    },
                    (__bridge CFDictionaryRef)pixel_attributes(), NULL,
                    encoded_frame, &encoded, &encoder), "Create hardware H.264 encoder") ||
            !ok(VTSessionSetProperty(encoder, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue),
                "Enable real-time encoding") ||
            !ok(VTSessionSetProperty(encoder, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse),
                "Disable frame reordering") ||
            !ok(VTCompressionSessionPrepareToEncodeFrames(encoder), "Prepare encoder")) {
            goto cleanup;
        }

        for (int index = 0; index < frame_count; index++) {
            if (!ok(make_input(index, &input), "Prepare synthetic NV12 frame") ||
                !ok(VTCompressionSessionEncodeFrame(encoder, input, CMTimeMake(index, frame_rate),
                                                    CMTimeMake(1, frame_rate), NULL, NULL, NULL),
                    "Submit H.264 frame")) {
                goto cleanup;
            }
            CFRelease(input);
            input = NULL;
        }

        if (!ok(VTCompressionSessionCompleteFrames(encoder, kCMTimeInvalid), "Drain H.264 encoder") ||
            encoded.failed ||
            !hardware_active(encoder, kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder)) {
            goto cleanup;
        }

        size_t total_bytes = 0;
        for (int index = 0; index < frame_count; index++) {
            if (encoded.frames[index] == NULL || CMSampleBufferGetTotalSampleSize(encoded.frames[index]) == 0) {
                fprintf(stderr, "The encoder produced no H.264 sample for frame %d.\n", index);
                goto cleanup;
            }
            total_bytes += CMSampleBufferGetTotalSampleSize(encoded.frames[index]);
        }

        CMFormatDescriptionRef format = CMSampleBufferGetFormatDescription(encoded.frames[0]);
        VTDecompressionOutputCallbackRecord callback = {decoded_frame, &decoded};
        if (format == NULL || CMFormatDescriptionGetMediaSubType(format) != kCMVideoCodecType_H264 ||
            !ok(VTDecompressionSessionCreate(kCFAllocatorDefault, format,
                    (__bridge CFDictionaryRef)@{
                        (__bridge NSString *)kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder: @YES
                    },
                    (__bridge CFDictionaryRef)pixel_attributes(), &callback, &decoder),
                "Create hardware H.264 decoder")) {
            goto cleanup;
        }

        for (int index = 0; index < frame_count; index++) {
            if (!ok(VTDecompressionSessionDecodeFrame(decoder, encoded.frames[index], 0, NULL, NULL),
                    "Submit encoded H.264 sample to decoder")) {
                goto cleanup;
            }
        }

        if (!ok(VTDecompressionSessionWaitForAsynchronousFrames(decoder), "Drain H.264 decoder") ||
            decoded.failed ||
            !hardware_active(decoder, kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder)) {
            goto cleanup;
        }

        for (int index = 0; index < frame_count; index++) {
            if (!check_output(decoded.frames[index], index)) {
                fprintf(stderr, "Decoded frame %d failed format, IOSurface, or pixel verification.\n", index);
                goto cleanup;
            }
        }
        printf("H.264 round-trip verified for %d synthetic %dx%d NV12 frames (%zu encoded bytes).\n",
               frame_count, width, height, total_bytes);
        puts("VideoToolbox reported hardware encoding and hardware decoding. All decoded frames have IOSurface backing.");
        codec_passed = true;
        render_passed = !render || display_probe_render_decoded_frame(decoded.frames[0]);
        if (render_passed && output != NULL) {
            *output = CVPixelBufferRetain(decoded.frames[frame_count - 1]);
        }

    cleanup:
        if (encoder != NULL) {
            VTCompressionSessionInvalidate(encoder);
            CFRelease(encoder);
        }
        if (decoder != NULL) {
            VTDecompressionSessionInvalidate(decoder);
            CFRelease(decoder);
        }
        if (input != NULL) {
            CFRelease(input);
        }
        for (int index = 0; index < frame_count; index++) {
            if (encoded.frames[index] != NULL) {
                CFRelease(encoded.frames[index]);
            }
            if (decoded.frames[index] != NULL) {
                CFRelease(decoded.frames[index]);
            }
        }
        if (!codec_passed) {
            fputs("Hardware H.264 round-trip verification failed.\n", stderr);
        } else if (!render_passed) {
            fputs("Offscreen Metal render verification failed.\n", stderr);
        }
        return codec_passed && render_passed ? 0 : 1;
    }
}
