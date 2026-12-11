// Native congestion and static recovery regression. Build this translation unit with
// clang -fobjc-arc -mmacosx-version-min=13.0 and link Foundation, ScreenCaptureKit,
// CoreGraphics, CoreMedia, CoreVideo and VideoToolbox. No screen recording is required.
#import "../../../crates/platform-macos/native/stream.m"
#include <assert.h>
#ifdef NDEBUG
#error This regression test requires assertions.
#endif

@interface AdmissionTestCapture : LDDisplayCapture
- (void)submit:(int)index;
@end

@implementation AdmissionTestCapture
- (void)submit:(int)index {
    dispatch_sync(_sampleQueue, ^{
        @autoreleasepool {
            CVPixelBufferRef pixels = NULL;
            NSDictionary *attributes = @{(__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{}};
            assert(CVPixelBufferCreate(NULL, 640, 360, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                                       (__bridge CFDictionaryRef)attributes, &pixels) == kCVReturnSuccess);
            CVPixelBufferLockBaseAddress(pixels, 0);
            for (size_t plane = 0; plane < 2; ++plane) {
                memset(CVPixelBufferGetBaseAddressOfPlane(pixels, plane), plane ? 128 : index * 4,
                       CVPixelBufferGetHeightOfPlane(pixels, plane) * CVPixelBufferGetBytesPerRowOfPlane(pixels, plane));
            }
            CVPixelBufferUnlockBaseAddress(pixels, 0);
            CMVideoFormatDescriptionRef format = NULL;
            assert(CMVideoFormatDescriptionCreateForImageBuffer(NULL, pixels, &format) == noErr);
            CMSampleTimingInfo timing = {CMTimeMake(1, 60), CMTimeMake(index, 60), kCMTimeInvalid};
            CMSampleBufferRef sample = NULL;
            assert(CMSampleBufferCreateReadyWithImageBuffer(NULL, pixels, format, &timing, &sample) == noErr);
            NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, true);
            NSMutableDictionary *metadata = attachments.firstObject;
            metadata[SCStreamFrameInfoStatus] = @(SCFrameStatusComplete);
            [self consumeScreenSample:sample];
            CFRelease(sample);
            CFRelease(format);
            CVPixelBufferRelease(pixels);
        }
    });
}
@end

// Decode every delivered access unit with the production hardware decoder and
// verify the source image. Color luma permits small H.264 quantization errors.
static void decode_frame(void *decoder, LDNativeFrame frame, int index) {
    const uint8_t *video = CFDataGetBytePtr(frame.data);
    size_t size = CFDataGetLength(frame.data);
    const uint8_t *sets[2] = {0};
    size_t lengths[2] = {0};
    if (frame.keyframe) {
        for (size_t i = 0; i < 2; ++i) {
            uint32_t n;
            assert(size > sizeof(n));
            memcpy(&n, video, sizeof(n));
            lengths[i] = CFSwapInt32BigToHost(n);
            assert(lengths[i] > 0 && lengths[i] < size - sizeof(n));
            sets[i] = video + sizeof(n);
            video = sets[i] + lengths[i];
            size -= sizeof(n) + lengths[i];
        }
    }
    CVPixelBufferRef result = NULL;
    assert(ld_decoder_decode(decoder, video, size, sets[0], lengths[0], sets[1], lengths[1], &result) == 0);
    CVPixelBufferLockBaseAddress(result, kCVPixelBufferLock_ReadOnly);
    uint8_t luma = *(uint8_t *)CVPixelBufferGetBaseAddressOfPlane(result, 0);
    assert(abs(luma - index * 4) <= 4);
    CVPixelBufferUnlockBaseAddress(result, kCVPixelBufferLock_ReadOnly);
    CVPixelBufferRelease(result);
    CFRelease(frame.data);
}

int main(void) {
    @autoreleasepool {
        AdmissionTestCapture *capture = [AdmissionTestCapture new];
        LDCaptureConfig config = {.width = 640, .height = 360, .fps = 60, .bitrate = 6000000};
        assert([capture configureEncoder:config]);
        void *decoder = ld_decoder_create();
        LDNativeFrame frame;
        bool sync[3];
        for (int i = 1; i <= 3; i++) {
            [capture submit:i];
            assert([capture read:2000 output:&frame] == 1);
            sync[i-1] = frame.keyframe;
            decode_frame(decoder, frame, i);
        }
        assert(sync[0]);
        // All three reservations are in the writer. Thirty new source frames
        // arrive while Quinn is blocked; only the last raw image may survive.
        for (int i = 4; i <= 33; i++) {
            [capture submit:i];
        }
        assert([capture read:10 output:&frame] == 0);
        LDCaptureMetrics stalled = [capture metrics];
        assert(stalled.submitted == 3 && stalled.raw_replaced == 29);
        [capture writeCompleted:sync[0]];
        assert([capture read:2000 output:&frame] == 1);
        assert(frame.source_pts_ns == 550000000);
        bool postStallKey = frame.keyframe;
        decode_frame(decoder, frame, 33);
        for (int i = 1; i < 3; i++) {
            [capture writeCompleted:sync[i]];
        }
        [capture writeCompleted:postStallKey];
        assert([capture metrics].force_keyframe_submissions == 1);
        // Simulate a decoder reset on an idle desktop. No further SC frame
        // arrives. Many peer requests before write completion must yield one IDR.
        ld_decoder_free(decoder);
        decoder = ld_decoder_create();
        [capture requestKeyframe];
        [capture requestKeyframe];
        assert([capture read:2000 output:&frame] == 1);
        assert(frame.keyframe && frame.source_pts_ns == 550000000);
        decode_frame(decoder, frame, 33);
        [capture requestKeyframe];
        [capture writeCompleted:true];
        assert([capture read:100 output:&frame] == 0);
        LDCaptureMetrics recovered = [capture metrics];
        assert(recovered.captured == 33 && recovered.submitted == 5 && recovered.encoded == 5);
        assert(recovered.recovery_replays == 1 && recovered.force_keyframe_submissions == 2);
        assert(recovered.encoder_dropped == 0 && recovered.queue_dropped == 0);
        [capture stop];
        ld_decoder_free(decoder);
        puts("PASS: bounded admission, latest image after congestion, decodable deltas, coalesced static recovery");
    }
}
