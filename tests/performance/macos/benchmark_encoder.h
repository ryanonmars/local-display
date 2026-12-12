// Shared VideoToolbox settings for the macOS encoder benchmarks.
static NSDictionary *source_attributes(void) {
    return @{
        (__bridge NSString *)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange),
        (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{},
    };
}

typedef enum {
    BenchmarkAverage, BenchmarkLowLatency, BenchmarkVBV, BenchmarkSpeed,
    BenchmarkMax60, BenchmarkOffline, BenchmarkDelay2, BenchmarkPowerOff,
} BenchmarkRateControl;

// Correctly typed readback is mandatory for these controlled comparisons.
// An accepted setting still needs to be checked against actual output timing.
static bool benchmark_readback(VTCompressionSessionRef session, CFStringRef key, CFTypeRef expected) {
    CFTypeRef actual = NULL;
    OSStatus status = VTSessionCopyProperty(session, key, NULL, &actual);
    bool ok = status == noErr && actual && CFGetTypeID(actual) == CFGetTypeID(expected) && CFEqual(actual, expected);
    fprintf(stderr, "VideoToolbox %s expected=%s actual=%s type_match_and_equal=%d status=%d\n",
            [(__bridge NSString *)key UTF8String], [[(__bridge id)expected description] UTF8String],
            actual ? [[(__bridge id)actual description] UTF8String] : "unavailable", ok, (int)status);
    if (actual) CFRelease(actual);
    return ok;
}

static bool benchmark_check_policy(VTCompressionSessionRef session, BenchmarkRateControl policy) {
    CFBooleanRef realtime = policy == BenchmarkOffline ? kCFBooleanFalse : kCFBooleanTrue;
    if (!benchmark_readback(session, kVTCompressionPropertyKey_RealTime, realtime)) return false;
    if (policy == BenchmarkPowerOff &&
        !benchmark_readback(session, kVTCompressionPropertyKey_MaximizePowerEfficiency, kCFBooleanFalse)) return false;
#if __MAC_OS_X_VERSION_MAX_ALLOWED >= 150000
    if (@available(macOS 15.0, *)) {
        if (policy == BenchmarkMax60 &&
            !benchmark_readback(session, kVTCompressionPropertyKey_MaximumRealTimeFrameRate,
                                (__bridge CFTypeRef)@(FPS))) return false;
    }
#endif
    return true;
}

static OSStatus make_test_encoder(CMVideoCodecType codec, int width, int height, int bitrate, int gop,
                                  int expected_fps, double window_seconds, double peak_multiple, BenchmarkRateControl policy,
                                  VTCompressionOutputCallback callback, void *state,
                                  VTCompressionSessionRef *session, bool *hardware_confirmed) {
    NSMutableDictionary *spec = [@{
        (__bridge NSString *)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: @YES,
    } mutableCopy];
    if (policy == BenchmarkLowLatency) spec[(__bridge NSString *)kVTVideoEncoderSpecification_EnableLowLatencyRateControl] = @YES;
    OSStatus status = VTCompressionSessionCreate(kCFAllocatorDefault, width, height,
        codec, (__bridge CFDictionaryRef)spec,
        (__bridge CFDictionaryRef)source_attributes(), NULL, callback, state, session);
    if (status != noErr) {
        return status;
    }
    NSMutableDictionary *settings = [@{
        // A boxed C comparison produces CFNumber. Explicit literals keep
        // the property a CFBoolean, as required by VideoToolbox.
        (__bridge NSString *)kVTCompressionPropertyKey_RealTime: (policy == BenchmarkOffline ? @NO : @YES),
        (__bridge NSString *)kVTCompressionPropertyKey_AllowFrameReordering: @NO,
        (__bridge NSString *)kVTCompressionPropertyKey_ExpectedFrameRate: @(expected_fps),
        (__bridge NSString *)kVTCompressionPropertyKey_MaxKeyFrameInterval: @(gop),
        (__bridge NSString *)kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration: @(gop / (double)FPS),
        (__bridge NSString *)kVTCompressionPropertyKey_ProfileLevel:
            (__bridge NSString *)(codec == kCMVideoCodecType_HEVC ? kVTProfileLevel_HEVC_Main_AutoLevel
                                                                 : kVTProfileLevel_H264_High_AutoLevel),
        (__bridge NSString *)kVTCompressionPropertyKey_ColorPrimaries: (__bridge NSString *)kCMFormatDescriptionColorPrimaries_ITU_R_709_2,
        (__bridge NSString *)kVTCompressionPropertyKey_TransferFunction: (__bridge NSString *)kCMFormatDescriptionTransferFunction_ITU_R_709_2,
        (__bridge NSString *)kVTCompressionPropertyKey_YCbCrMatrix: (__bridge NSString *)kCMFormatDescriptionYCbCrMatrix_ITU_R_709_2,
    } mutableCopy];
    if (!expected_fps) [settings removeObjectForKey:(__bridge NSString *)kVTCompressionPropertyKey_ExpectedFrameRate];
    if (policy != BenchmarkVBV) {
        settings[(__bridge NSString *)kVTCompressionPropertyKey_AverageBitRate] = @(bitrate);
    }
    if (policy == BenchmarkSpeed) {
        settings[(__bridge NSString *)kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality] = @YES;
    }
    if (policy == BenchmarkDelay2) {
        settings[(__bridge NSString *)kVTCompressionPropertyKey_MaxFrameDelayCount] = @2;
    }
    if (policy == BenchmarkPowerOff) {
        settings[(__bridge NSString *)kVTCompressionPropertyKey_MaximizePowerEfficiency] = @NO;
    }
    status = VTSessionSetProperties(*session, (__bridge CFDictionaryRef)settings);
    if (status == noErr && policy == BenchmarkMax60) {
        // Set after RealTime, which is a prerequisite. ExpectedFrameRate
        // alone describes the average cadence, not the maximum input rate.
#if __MAC_OS_X_VERSION_MAX_ALLOWED >= 150000
        if (@available(macOS 15.0, *)) {
            status = VTSessionSetProperty(*session, kVTCompressionPropertyKey_MaximumRealTimeFrameRate,
                                          (__bridge CFNumberRef)@(FPS));
        } else
#endif
        {
            status = kVTPropertyNotSupportedErr;
        }
    }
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
        if (hardware_confirmed) *hardware_confirmed = hardware;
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
    // Validate every throughput trial and the matching quality arms.
    // Keep the other historical quality modes on their original checks.
    if (status == noErr && (hardware_confirmed || policy == BenchmarkAverage || policy == BenchmarkOffline) &&
        !benchmark_check_policy(*session, policy)) return kVTParameterErr;
    return status;
}

// The quality fixture emits H.264 NAL units and must continue to request H.264.
static inline OSStatus make_encoder(int width, int height, int bitrate, int gop,
                                    double window_seconds, double peak_multiple, BenchmarkRateControl policy,
                                    VTCompressionOutputCallback callback, void *state,
                                    VTCompressionSessionRef *session) {
    return make_test_encoder(kCMVideoCodecType_H264, width, height, bitrate, gop, FPS, window_seconds,
                             peak_multiple, policy, callback, state, session, NULL);
}
