// Shared VideoToolbox settings for the macOS encoder benchmarks.
static NSDictionary *source_attributes(void) {
    return @{
        (__bridge NSString *)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange),
        (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{},
    };
}

typedef enum { BenchmarkAverage, BenchmarkLowLatency, BenchmarkVBV, BenchmarkSpeed } BenchmarkRateControl;

static OSStatus make_encoder(int width, int height, int bitrate, int gop,
                             double window_seconds, double peak_multiple, BenchmarkRateControl policy,
                             VTCompressionOutputCallback callback, void *state,
                             VTCompressionSessionRef *session) {
    NSMutableDictionary *spec = [@{
        (__bridge NSString *)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: @YES,
    } mutableCopy];
    if (policy == BenchmarkLowLatency) spec[(__bridge NSString *)kVTVideoEncoderSpecification_EnableLowLatencyRateControl] = @YES;
    OSStatus status = VTCompressionSessionCreate(kCFAllocatorDefault, width, height,
        kCMVideoCodecType_H264, (__bridge CFDictionaryRef)spec,
        (__bridge CFDictionaryRef)source_attributes(), NULL, callback, state, session);
    if (status != noErr) {
        return status;
    }
    NSMutableDictionary *settings = [@{
        (__bridge NSString *)kVTCompressionPropertyKey_RealTime: @YES,
        (__bridge NSString *)kVTCompressionPropertyKey_AllowFrameReordering: @NO,
        (__bridge NSString *)kVTCompressionPropertyKey_ExpectedFrameRate: @(FPS),
        (__bridge NSString *)kVTCompressionPropertyKey_MaxKeyFrameInterval: @(gop),
        (__bridge NSString *)kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration: @(gop / (double)FPS),
        (__bridge NSString *)kVTCompressionPropertyKey_ProfileLevel: (__bridge NSString *)kVTProfileLevel_H264_High_AutoLevel,
        (__bridge NSString *)kVTCompressionPropertyKey_ColorPrimaries: (__bridge NSString *)kCMFormatDescriptionColorPrimaries_ITU_R_709_2,
        (__bridge NSString *)kVTCompressionPropertyKey_TransferFunction: (__bridge NSString *)kCMFormatDescriptionTransferFunction_ITU_R_709_2,
        (__bridge NSString *)kVTCompressionPropertyKey_YCbCrMatrix: (__bridge NSString *)kCMFormatDescriptionYCbCrMatrix_ITU_R_709_2,
    } mutableCopy];
    if (policy != BenchmarkVBV) {
        settings[(__bridge NSString *)kVTCompressionPropertyKey_AverageBitRate] = @(bitrate);
    }
    if (policy == BenchmarkSpeed) {
        settings[(__bridge NSString *)kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality] = @YES;
    }
    status = VTSessionSetProperties(*session, (__bridge CFDictionaryRef)settings);
    if (status == noErr && policy == BenchmarkVBV) {
        // These three properties exclude AverageBitRate, DataRateLimits, and
        // the low-latency encoder. Rates are UInt32 bps; duration is Float seconds.
#if __MAC_OS_X_VERSION_MAX_ALLOWED >= 260000
        if (@available(macOS 26.0, *)) {
            NSArray *keys = @[(__bridge id)kVTCompressionPropertyKey_VariableBitRate,
                              (__bridge id)kVTCompressionPropertyKey_VBVMaxBitRate,
                              (__bridge id)kVTCompressionPropertyKey_VBVBufferDuration];
            NSArray *values = @[@((uint32_t)bitrate), @((uint32_t)(bitrate * peak_multiple)), @((float)window_seconds)];
            for (NSUInteger i = 0; i < keys.count && status == noErr; i++) {
                status = VTSessionSetProperty(*session, (__bridge CFStringRef)keys[i], (__bridge CFTypeRef)values[i]);
                if (status) {
                    fprintf(stderr, "Rejected %s: OSStatus %d\n", [keys[i] UTF8String], (int)status);
                } else {
                    CFTypeRef reported = NULL;
                    OSStatus read = VTSessionCopyProperty(*session, (__bridge CFStringRef)keys[i], NULL, &reported);
                    if (!read && reported) {
                        fprintf(stderr, "VideoToolbox %s=%s\n", [keys[i] UTF8String],
                                [[(__bridge id)reported description] UTF8String]);
                    }
                    if (reported) CFRelease(reported);
                }
            }
        } else
#endif
        {
            status = kVTPropertyNotSupportedErr;
        }
    } else if (status == noErr && window_seconds > 0) {
        // Inspect measured sizes to see whether the encoder honored the request.
        NSArray *limit = @[@((int64_t)(bitrate * peak_multiple * window_seconds / 8)), @(window_seconds)];
        status = VTSessionSetProperty(*session, kVTCompressionPropertyKey_DataRateLimits,
                                      (__bridge CFArrayRef)limit);
    }
    if (status == noErr) {
        status = VTCompressionSessionPrepareToEncodeFrames(*session);
    }
    if (status == noErr) {
        CFTypeRef identifier = NULL;
        OSStatus idStatus = VTSessionCopyProperty(*session, kVTCompressionPropertyKey_EncoderID, NULL, &identifier);
        if (!idStatus && identifier) fprintf(stderr, "VideoToolbox encoder_id=%s\n", [[(__bridge id)identifier description] UTF8String]);
        if (identifier) CFRelease(identifier);
        CFTypeRef active = NULL;
        OSStatus read = VTSessionCopyProperty(*session,
            kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, NULL, &active);
        bool hardware = !read && active && CFEqual(active, kCFBooleanTrue);
        bool unavailable = read == kVTPropertyNotSupportedErr || (!read && !active);
        fprintf(stderr, "Hardware required at creation, activation flag=%s (OSStatus %d)\n",
                read || !active ? "unavailable" : hardware ? "true" : "false", (int)read);
        if (active) CFRelease(active);
        // Low-latency quality trials may use encoders lacking the readback.
        // A reported false value always invalidates the run.
        if (!hardware && !(policy == BenchmarkLowLatency && unavailable)) {
            return read ? read : kVTVideoEncoderNotAvailableNowErr;
        }
    }
    return status;
}
