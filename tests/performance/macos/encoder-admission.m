// Native congestion and static recovery regression. Build this translation unit with
// clang -fobjc-arc -mmacosx-version-min=13.0 and link Foundation, ScreenCaptureKit,
// CoreGraphics, CoreMedia, CoreVideo and VideoToolbox. No screen recording is required.
#import "../../../crates/platform-macos/native/stream.m"
#include <assert.h>
#ifdef NDEBUG
#error This regression test requires assertions.
#endif

@interface AdmissionTestCapture : LDDisplayCapture
@property(atomic) bool deferNextCallback;
@property(atomic) uintptr_t deferredToken;
@property(nonatomic, strong) dispatch_semaphore_t deferred;
- (void)submit:(int)index;
- (void)failDeferredCallback;
@end

@implementation AdmissionTestCapture
- (bool)hasSyncCount:(int)count {
    return _encoder && encoder_property_matches(_encoder, kVTCompressionPropertyKey_MaxKeyFrameInterval,
                                                 (__bridge CFNumberRef)@(count));
}

- (bool)hasRealTimeHint:(bool)realtime {
    return _encoder && encoder_property_matches(_encoder, kVTCompressionPropertyKey_RealTime,
                                                 realtime ? kCFBooleanTrue : kCFBooleanFalse);
}

// Hold one completion without blocking a VideoToolbox callback thread. The
// test can now deliver a newer source before a genuine submission fails.
- (void)encoded:(uintptr_t)token status:(OSStatus)status flags:(VTEncodeInfoFlags)flags
         sample:(CMSampleBufferRef)sample {
    if (self.deferNextCallback) {
        self.deferNextCallback = false;
        self.deferredToken = token;
        dispatch_semaphore_signal(self.deferred);
    } else {
        [super encoded:token status:status flags:flags sample:sample];
    }
}

- (void)failDeferredCallback {
    assert(self.deferredToken != 0);
    [super encoded:self.deferredToken status:kVTVideoEncoderMalfunctionErr flags:0 sample:NULL];
    self.deferredToken = 0;
}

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

static void exercise(bool realtime) {
    @autoreleasepool {
        AdmissionTestCapture *capture = [AdmissionTestCapture new];
        LDCaptureConfig config = {.width = 640, .height = 360, .fps = 60, .bitrate = 6000000};
        assert([capture configureEncoder:config realTime:realtime]);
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
        [capture writeCompleted:sync[0] requestSync:false];
        assert([capture read:2000 output:&frame] == 1);
        assert(frame.source_pts_ns == 550000000);
        bool postStallKey = frame.keyframe;
        decode_frame(decoder, frame, 33);
        for (int i = 1; i < 3; i++) {
            [capture writeCompleted:sync[i] requestSync:false];
        }
        [capture writeCompleted:postStallKey requestSync:false];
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
        [capture writeCompleted:true requestSync:false];
        assert([capture read:100 output:&frame] == 0);
        LDCaptureMetrics recovered = [capture metrics];
        assert(recovered.captured == 33 && recovered.submitted == 5 && recovered.encoded == 5);
        assert(recovered.recovery_replays == 1 && recovered.force_keyframe_submissions == 2);
        assert(recovered.encoder_dropped == 0 && recovered.queue_dropped == 0);
        // An independent decoder reset after the earlier write must recover
        // even though the same static source has already been replayed.
        ld_decoder_free(decoder);
        decoder = ld_decoder_create();
        [capture requestKeyframe];
        assert([capture read:2000 output:&frame] == 1 && frame.keyframe);
        decode_frame(decoder, frame, 33);
        assert([capture metrics].recovery_replays == 2);
        // The decoder rejected that sync itself. Its own outstanding ticket
        // cannot satisfy a repair request made by the same receipt.
        [capture writeCompleted:true requestSync:true];
        assert([capture read:2000 output:&frame] == 1 && frame.keyframe);
        assert(frame.source_pts_ns == 550000000);
        decode_frame(decoder, frame, 33);
        [capture writeCompleted:true requestSync:false];
        assert([capture metrics].recovery_replays == 3);

        // Fail an already submitted recovery after a fresh capture becomes
        // available. Keep two access units in transport to exercise admission.
        bool held[2];
        for (int i = 34; i <= 35; i++) {
            [capture submit:i];
            assert([capture read:2000 output:&frame] == 1);
            held[i-34] = frame.keyframe;
            decode_frame(decoder, frame, i);
        }
        // Complete any sync samples so the next request represents a new loss.
        for (int i = 0; i < 2; i++) {
            if (held[i]) {
                [capture writeCompleted:true requestSync:false];
            }
        }
        capture.deferred = dispatch_semaphore_create(0);
        capture.deferNextCallback = true;
        [capture requestKeyframe];
        assert(dispatch_semaphore_wait(capture.deferred, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)) == 0);
        [capture submit:36];
        [capture failDeferredCallback];
        for (int i = 0; i < 2; i++) {
            if (!held[i]) {
                [capture writeCompleted:false requestSync:false];
            }
        }
        assert([capture read:2000 output:&frame] == 1 && frame.keyframe);
        decode_frame(decoder, frame, 36);
        [capture writeCompleted:true requestSync:false];

        // A failed static recovery with no newer source must terminate the
        // session rather than leave the remote permanently waiting or spin.
        capture.deferNextCallback = true;
        [capture requestKeyframe];
        assert(dispatch_semaphore_wait(capture.deferred, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)) == 0);
        [capture failDeferredCallback];
        assert([capture read:100 output:&frame] == -1);
        [capture stop];
        ld_decoder_free(decoder);
        puts("PASS: bounded admission, latest image after congestion, decodable deltas, coalesced static recovery");
    }
}


static void check_schedule_policy(void) {
    LDCaptureConfig config = {.width = 2732, .height = 2048, .fps = 60, .extended_display = true};
    CFStringRef id = measured_encoder(config, "Apple M3 Pro", 27);
    assert(id && CFEqual(id, CFSTR("com.apple.videotoolbox.videoencoder.ave.avc")));
    assert(!measured_encoder(config, NULL, 27));
    assert(!measured_encoder(config, "Apple M1", 27));
    assert(!measured_encoder(config, "Intel", 27));
    assert(!measured_encoder(config, "Apple M3 Pro", 26));
    assert(!measured_encoder(config, "Apple M3 Pro", 28));
    config.extended_display = false;
    assert(!measured_encoder(config, "Apple M3 Pro", 27));
    config.extended_display = true;
    config.width = 2560;
    config.height = 1440;
    assert(measured_encoder(config, "Apple M3 Pro", 27));
    config.fps = 30;
    assert(!measured_encoder(config, "Apple M3 Pro", 27));
    config.fps = 60;
    config.width = 1920;
    config.height = 1080;
    assert(measured_encoder(config, "Apple M3 Pro", 27));
    config.width = 1280;
    config.height = 720;
    assert(!measured_encoder(config, "Apple M3 Pro", 27));
    assert(!encoder_value_matches(NULL, kCFBooleanFalse));
    assert(!encoder_value_matches((__bridge CFTypeRef)@0, kCFBooleanFalse));
    assert(!encoder_value_matches((__bridge CFTypeRef)@1, kCFBooleanTrue));
    assert(!encoder_value_matches(kCFBooleanTrue, kCFBooleanFalse));
    assert(encoder_value_matches((__bridge CFTypeRef)@NO, kCFBooleanFalse));
    puts("PASS: measured scheduling profiles and strict property types");
}

static void check_prepared_encoder(void) {
    LDCaptureConfig config = {.width = 1920, .height = 1080, .fps = 60, .bitrate = 12441600,
                              .extended_display = true};
    AdmissionTestCapture *automatic = [AdmissionTestCapture new];
    assert([automatic configureEncoder:config]);
    bool measured = measured_host_encoder(config) != NULL;
    assert(ld_measured_extended_encoder(1920, 1080, 60000) == measured);
    assert(!ld_measured_extended_encoder(1920, 1080, 60001));
    assert(!ld_measured_extended_encoder(1280, 720, 60000));
    assert([automatic hasRealTimeHint:!measured]);
    assert([automatic hasSyncCount:60]);
    [automatic stop];

    config.demand_refresh = true;
    AdmissionTestCapture *feedback = [AdmissionTestCapture new];
    assert([feedback configureEncoder:config]);
    assert([feedback hasRealTimeHint:!measured]);
    assert([feedback hasSyncCount:60] || (measured && [feedback hasSyncCount:18000]));
    printf("demand sync verified=%d\n", [feedback hasSyncCount:18000]);
    [feedback stop];

    // Simulate a different encoder being allocated by the driver. The
    // previous session must be discarded before any sample can reach it.
    AdmissionTestCapture *fallback = [AdmissionTestCapture new];
    assert([fallback configureEncoder:config measuredEncoder:CFSTR("unavailable-test-encoder")]);
    assert([fallback hasRealTimeHint:true]);
    assert([fallback hasSyncCount:60]);
    [fallback stop];
    printf("PASS: prepared encoder realtime=%d, mismatched encoder fallback verified\n", !measured);
}

int main(int argc, const char *argv[]) {
    @autoreleasepool {
        check_schedule_policy();
        if (argc == 2 && strcmp(argv[1], "--policy-only") == 0) return 0;
        if (argc != 1) return 2;
        check_prepared_encoder();
    }
    exercise(true);
    exercise(false);
}
