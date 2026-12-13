#import "capture_settings.h"
#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <VideoToolbox/VideoToolbox.h>
#ifdef LD_ENCODER_TRIAL
#import "encoder_trial.h"
#import "capture_tag.h"
#endif
#import <CoreGraphics/CoreGraphics.h>

#include <stdbool.h>
#include <stdint.h>
#include <mach/mach.h>
#include <sys/resource.h>
#include <sys/sysctl.h>

enum {
    MaxAccessUnit = 8 * 1024 * 1024,
    MaxEncoderFrames = 3,
};

typedef struct {
    uint32_t display_id;
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    uint32_t bitrate;
    bool exclude_own_application;
    bool shorter_capture_interval;
    bool separate_cursor;
    bool extended_display;
    bool demand_refresh;
} LDCaptureConfig;

// Once per successful startup, snapshot prepared session properties before
// capture begins. -1 means the driver supplied no usable readback. These
// settings do not establish the cadence or size of emitted sync pictures.
typedef struct {
    int64_t real_time;
    int64_t reordering;
    int64_t average_bps;
    int64_t sync_frames;
    int64_t sync_seconds;
} LDEncoderSettings;

static int64_t read_setting(VTCompressionSessionRef encoder, CFStringRef key, bool boolean) {
    CFTypeRef value = NULL;
    OSStatus status = VTSessionCopyProperty(encoder, key, NULL, &value);
    int64_t result = -1;
    if (status == noErr && value) {
        if (boolean && CFGetTypeID(value) == CFBooleanGetTypeID()) {
            result = CFBooleanGetValue((CFBooleanRef)value) ? 1 : 0;
        } else if (!boolean && CFGetTypeID(value) == CFNumberGetTypeID()) {
            int64_t number;
            if (CFNumberGetValue((CFNumberRef)value, kCFNumberSInt64Type, &number) && number >= 0) {
                result = number;
            }
        }
    }
    if (value) CFRelease(value);
    return result;
}

// A writable RealTime hint alone cannot establish low latency. On the measured
// AVE path, disabling the hint avoids a slowdown after ~3 * ExpectedFrameRate
// inputs. Other encoders may buffer. Extend these H.264 profiles only after
// paced, warmed-up comparisons of service time, recovery and decoded quality.
typedef struct {
    uint32_t width, height, fps;
} LDMeasuredMode;

typedef struct {
    const char *chip;
    NSInteger osMajor;
    CFStringRef encoderID;
    const LDMeasuredMode *modes;
    size_t modeCount;
} LDMeasuredSchedule;

static CFStringRef measured_encoder(LDCaptureConfig config, const char *chip, NSInteger osMajor) {
    static const LDMeasuredMode aveModes[] = {{1920, 1080, 60}, {2560, 1440, 60}, {2732, 2048, 60}};
    static const LDMeasuredSchedule profiles[] = {
        {"Apple M3 Pro", 27, CFSTR("com.apple.videotoolbox.videoencoder.ave.avc"),
         aveModes, sizeof(aveModes) / sizeof(aveModes[0])},
    };
    if (!config.extended_display || !chip) return NULL;
    for (size_t n = 0; n < sizeof(profiles) / sizeof(profiles[0]); ++n) {
        const LDMeasuredSchedule *p = &profiles[n];
        if (p->osMajor != osMajor || strcmp(p->chip, chip)) continue;
        for (size_t i = 0; i < p->modeCount; ++i) {
            LDMeasuredMode mode = p->modes[i];
            if (mode.width == config.width && mode.height == config.height && mode.fps == config.fps) {
                return p->encoderID;
            }
        }
    }
    return NULL;
}

static CFStringRef measured_host_encoder(LDCaptureConfig config) {
    char chip[128] = {0};
    size_t size = sizeof(chip) - 1;
    if (sysctlbyname("machdep.cpu.brand_string", chip, &size, NULL, 0) != 0) return NULL;
    return measured_encoder(config, chip, NSProcessInfo.processInfo.operatingSystemVersion.majorVersion);
}

// Negotiation precedes creation of the display. Use exactly the same profile
// as the encoder and still verify the prepared session before the first input.
bool ld_measured_extended_encoder(uint32_t width, uint32_t height, uint32_t millihertz) {
    if (millihertz % 1000 != 0) return false;
    @autoreleasepool {
        LDCaptureConfig config = {.extended_display = true, .width = width, .height = height,
                                  .fps = millihertz / 1000};
        return measured_host_encoder(config) != NULL;
    }
}

// NSNumber compares @0 and @NO equal. VideoToolbox properties have exact types.
static bool encoder_value_matches(CFTypeRef actual, CFTypeRef expected) {
    return actual && CFGetTypeID(actual) == CFGetTypeID(expected) && CFEqual(actual, expected);
}

static bool encoder_property_matches(VTCompressionSessionRef session, CFStringRef key, CFTypeRef expected) {
    CFTypeRef actual = NULL;
    OSStatus status = VTSessionCopyProperty(session, key, NULL, &actual);
    bool matched = status == noErr && encoder_value_matches(actual, expected);
    if (actual) CFRelease(actual);
    return matched;
}

typedef struct {
    uint64_t captured;
    uint64_t submitted;
    uint64_t encoded;
    uint64_t capture_dropped;
    uint64_t encoder_dropped;
    uint64_t queue_dropped;
    uint64_t queue_depth;
    uint64_t encoder_pending;
    uint64_t idle_samples;
    uint64_t other_samples;
    uint64_t complete_gap_ns;
    uint64_t complete_gap_count;
    uint64_t complete_gaps_over_24_ms;
    uint64_t display_time_missing;
    uint64_t display_time_ahead;
    uint64_t display_time_at_or_before_callback;
    uint64_t force_keyframe_submissions;
    uint64_t output_queue_full_events;
    uint64_t output_dependency_skips;
    uint64_t raw_replaced;
    uint64_t recovery_replays;
    uint32_t encoded_width;
    uint32_t encoded_height;
} LDCaptureMetrics;

unsigned ld_process_usage(uint64_t *cpu_ns, uint64_t *resident_bytes) {
    unsigned available = 0;
    struct rusage usage;
    if (getrusage(RUSAGE_SELF, &usage) == 0) {
        uint64_t seconds = (uint64_t)usage.ru_utime.tv_sec + (uint64_t)usage.ru_stime.tv_sec;
        uint64_t micros = (uint64_t)usage.ru_utime.tv_usec + (uint64_t)usage.ru_stime.tv_usec;
        *cpu_ns = seconds * NSEC_PER_SEC + micros * NSEC_PER_USEC;
        available |= 1;
    }
    mach_task_basic_info_data_t task;
    mach_msg_type_number_t count = MACH_TASK_BASIC_INFO_COUNT;
    if (task_info(mach_task_self(), MACH_TASK_BASIC_INFO, (task_info_t)&task, &count) == KERN_SUCCESS) {
        *resident_bytes = task.resident_size;
        available |= 2;
    }
    return available;
}

typedef struct {
    CFDataRef data;
    uint64_t captured_ns;
    uint64_t source_pts_ns;
    uint64_t capture_delay_ns;
    uint64_t encode_ns;
    bool keyframe;
} LDNativeFrame;

typedef struct {
    uintptr_t token;
    uint64_t capturedNs;
    uint64_t sourcePtsNs;
    uint64_t captureDelayNs;
    uint64_t encodeStartedNs;
} LDPendingFrame;

bool ld_capture_access_available(void) {
    return CGPreflightScreenCaptureAccess();
}

bool ld_request_capture_access(void) {
    return CGRequestScreenCaptureAccess();
}

uint32_t ld_main_display_id(void) {
    return CGMainDisplayID();
}

static uint64_t time_ns(CMTime time) {
    if (!CMTIME_IS_NUMERIC(time) || time.value <= 0) {
        return 0;
    }
    return (uint64_t)CMTimeConvertScale(time, NSEC_PER_SEC, kCMTimeRoundingMethod_Default).value;
}

uint64_t ld_media_monotonic_ns(void) {
    return time_ns(CMClockGetTime(CMClockGetHostTimeClock()));
}

static uint64_t elapsed_ns(uint64_t from, uint64_t to) {
    return from != 0 && to >= from ? to - from : 0;
}

// Count complete callbacks before any frame drops. The wire format can express
// only positive offsets. Keep its zero sentinel for the other cases.
uint64_t ld_capture_record_display_time(LDCaptureMetrics *metrics, uint64_t display_ns, uint64_t callback_ns) {
    if (display_ns == 0 || callback_ns == 0) {
        metrics->display_time_missing++;
        return 0;
    }
    if (display_ns > callback_ns) {
        metrics->display_time_ahead++;
        return 0;
    }
    metrics->display_time_at_or_before_callback++;
    return callback_ns - display_ns;
}

static bool hardware_active(VTSessionRef session, CFStringRef key) {
    CFTypeRef value = NULL;
    OSStatus status = VTSessionCopyProperty(session, key, kCFAllocatorDefault, &value);
    BOOL active = status == noErr && value != NULL && CFEqual(value, kCFBooleanTrue);
    if (value != NULL) {
        CFRelease(value);
    }
    return active;
}

static bool keyframe_sample(CMSampleBufferRef sample) {
    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sample, false);
    if (attachments == NULL || CFArrayGetCount(attachments) == 0) {
        return true;
    }
    CFDictionaryRef first = CFArrayGetValueAtIndex(attachments, 0);
    return CFDictionaryGetValue(first, kCMSampleAttachmentKey_NotSync) != kCFBooleanTrue;
}

static bool append_parameter_set(NSMutableData *output, const uint8_t *bytes, size_t size) {
    if (bytes == NULL || size == 0 || size > UINT16_MAX ||
        output.length + sizeof(uint32_t) + size > MaxAccessUnit) {
        return false;
    }
    uint32_t length = CFSwapInt32HostToBig((uint32_t)size);
    [output appendBytes:&length length:sizeof(length)];
    [output appendBytes:bytes length:size];
    return true;
}

static NSData *avcc_access_unit(CMSampleBufferRef sample, bool keyframe) {
    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sample);
    CMFormatDescriptionRef format = CMSampleBufferGetFormatDescription(sample);
    if (block == NULL || format == NULL) {
        return nil;
    }
    size_t length = CMBlockBufferGetDataLength(block);
    if (length == 0 || length > MaxAccessUnit) {
        return nil;
    }

    const uint8_t *sps = NULL;
    const uint8_t *pps = NULL;
    size_t spsSize = 0;
    size_t ppsSize = 0;
    size_t count = 0;
    int lengthBytes = 0;
    if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            format, 0, &sps, &spsSize, &count, &lengthBytes) != noErr || lengthBytes != 4) {
        return nil;
    }
    if (keyframe && (count != 2 || CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                         format, 1, &pps, &ppsSize, NULL, NULL) != noErr)) {
        return nil;
    }

    NSMutableData *output = [NSMutableData data];
    if (keyframe && (!append_parameter_set(output, sps, spsSize) ||
                     !append_parameter_set(output, pps, ppsSize))) {
        return nil;
    }
    size_t offset = output.length;
    if (length > MaxAccessUnit - offset) {
        return nil;
    }
    [output setLength:offset + length];
    if (CMBlockBufferCopyDataBytes(block, 0, length, (uint8_t *)output.mutableBytes + offset) != noErr) {
        return nil;
    }
    return output;
}

@interface LDEncodedBuffer : NSObject
@property(nonatomic, strong) NSData *data;
@property(nonatomic) LDPendingFrame timing;
@property(nonatomic) uint64_t encodeNs;
@property(nonatomic) bool keyframe;
@end

@implementation LDEncodedBuffer
@end

API_AVAILABLE(macos(12.3))
@interface LDDisplayCapture : NSObject <SCStreamDelegate, SCStreamOutput> {
    NSCondition *_lock;
    SCStream *_stream;
    dispatch_queue_t _sampleQueue;
    NSMutableArray<LDEncodedBuffer *> *_frames;
    VTCompressionSessionRef _encoder;
#ifdef LD_ENCODER_TRIAL
    LDEncoderTrial _trial;
    LDCaptureConfig _trialConfig;
    bool _readTags;
#endif
    LDCaptureMetrics _metrics;
    LDEncoderSettings _initialSettings;
    uint64_t _previousCompletePtsNs;
    LDPendingFrame _pending[MaxEncoderFrames];
    uintptr_t _nextToken;
    uintptr_t _lastOutputToken;
    bool _stopping;
    bool _failed;
    // All stages share three reservations, including completed frames already
    // handed to the network writer. One replaceable raw source waits outside
    // this budget. Its lifetime is independent of SC's sample attachments.
    NSUInteger _inTransport;
    NSUInteger _syncFramesInTransport;
    CVImageBufferRef _latestPixels;
    LDPendingFrame _latestTiming;
    CMTime _latestPts;
    CMTime _latestDuration;
    CMTime _lastSubmissionPts;
    bool _newSource;
    bool _drainScheduled;
    uintptr_t _recoveryToken;
    uint64_t _lastReplayedCapture;
    bool _waitingForIDR;
}
#ifdef LD_ENCODER_TRIAL
@property(nonatomic) BOOL probeExtraSurfaces;
#endif
- (int)start:(LDCaptureConfig)config;
- (void)stop;
- (int)read:(uint32_t)waitMs output:(LDNativeFrame *)output;
- (void)requestKeyframe;
- (void)writeCompleted:(bool)keyframe requestSync:(bool)requestSync;
- (void)consumeScreenSample:(CMSampleBufferRef)sample;
- (void)drainLatest;
- (void)scheduleDrainLocked;
- (LDCaptureMetrics)metrics;
- (LDEncoderSettings)initialSettings;
- (void)encoded:(uintptr_t)token status:(OSStatus)status flags:(VTEncodeInfoFlags)flags sample:(CMSampleBufferRef)sample;
@end

API_AVAILABLE(macos(12.3))
static void capture_encoder_output(void *context, void *source, OSStatus status,
                                   VTEncodeInfoFlags flags, CMSampleBufferRef sample) {
    @autoreleasepool {
        LDDisplayCapture *capture = (__bridge LDDisplayCapture *)context;
        [capture encoded:(uintptr_t)source status:status flags:flags sample:sample];
    }
}

@implementation LDDisplayCapture

- (instancetype)init {
    if (!(self = [super init])) {
        return nil;
    }
    _lock = [NSCondition new];
    _frames = [NSMutableArray arrayWithCapacity:MaxEncoderFrames];
    _sampleQueue = dispatch_queue_create("local-display.screen-capture", DISPATCH_QUEUE_SERIAL);
    _waitingForIDR = true;
    return self;
}

- (bool)configureEncoder:(LDCaptureConfig)config realTime:(bool)realTime {
#ifdef LD_ENCODER_TRIAL
    if (_trial.fixedGOPSeconds < 0) {
        fprintf(stderr, "Invalid encoder trial. Use a 1s or 2s session GOP with an optional capped rate.\n");
        return false;
    }
    const uint32_t keyframeSeconds = _trial.sparse ? 60 : (_trial.fixedGOPSeconds ?: 1);
    const uint32_t averageBitrate = _trial.order && !_trial.capAtCreation && !_trial.lowLatency
        ? config.bitrate : _trial.bitrate;
#else
    const uint32_t keyframeSeconds = 1;
    const uint32_t averageBitrate = config.bitrate;
#endif
    // Only the negotiated, verified path sets this. Zero frame count
    // selects the driver default (30 pictures on the measured AVC encoder).
    // Count pictures, not elapsed idle time. A request or broken dependency
    // always forces sync immediately, regardless of the safety ceiling.
    const uint32_t maxFrames = config.fps * (config.demand_refresh ? 300 : keyframeSeconds);
    const uint32_t maxSeconds = config.demand_refresh ? 0 : keyframeSeconds;
    NSDictionary *encoderSpec = @{
        (__bridge NSString *)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: @YES,
    };
#ifdef LD_ENCODER_TRIAL
    if (_trial.lowLatency) {
        NSMutableDictionary *spec = [encoderSpec mutableCopy];
        spec[(__bridge NSString *)kVTVideoEncoderSpecification_EnableLowLatencyRateControl] = @YES;
        encoderSpec = spec;
    }
#endif
    NSDictionary *pixelAttributes = @{
        (__bridge NSString *)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange),
        (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{},
    };
    if (VTCompressionSessionCreate(kCFAllocatorDefault, (int32_t)config.width, (int32_t)config.height,
                                   kCMVideoCodecType_H264, (__bridge CFDictionaryRef)encoderSpec,
                                   (__bridge CFDictionaryRef)pixelAttributes, NULL,
                                   capture_encoder_output, (__bridge void *)self, &_encoder) != noErr) {
        return false;
    }

    NSDictionary *properties = @{
        (__bridge NSString *)kVTCompressionPropertyKey_RealTime: (realTime ? @YES : @NO),
        (__bridge NSString *)kVTCompressionPropertyKey_AllowFrameReordering: @NO,
        (__bridge NSString *)kVTCompressionPropertyKey_ExpectedFrameRate: @(config.fps),
        (__bridge NSString *)kVTCompressionPropertyKey_AverageBitRate: @(averageBitrate),
        (__bridge NSString *)kVTCompressionPropertyKey_MaxKeyFrameInterval: @(maxFrames),
        (__bridge NSString *)kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration: @(maxSeconds),
        (__bridge NSString *)kVTCompressionPropertyKey_ProfileLevel: (__bridge NSString *)kVTProfileLevel_H264_High_AutoLevel,
        (__bridge NSString *)kVTCompressionPropertyKey_ColorPrimaries: (__bridge NSString *)kCMFormatDescriptionColorPrimaries_ITU_R_709_2,
        (__bridge NSString *)kVTCompressionPropertyKey_TransferFunction: (__bridge NSString *)kCMFormatDescriptionTransferFunction_ITU_R_709_2,
        (__bridge NSString *)kVTCompressionPropertyKey_YCbCrMatrix: (__bridge NSString *)kCMFormatDescriptionYCbCrMatrix_ITU_R_709_2,
    };
    if (VTSessionSetProperties(_encoder, (__bridge CFDictionaryRef)properties) != noErr) return false;
#ifdef LD_ENCODER_TRIAL
    if (_trial.fixedGOPSeconds) fprintf(stderr, "gop_trial configured target_bps=%u window_ms=%u peak_percent=%u\n",
                                         averageBitrate, _trial.capAtCreation ? _trial.windowMs : 0,
                                         _trial.capAtCreation ? _trial.peakPercent : 0);
    if (_trial.capAtCreation) {
        uint64_t bytes = (uint64_t)averageBitrate * _trial.windowMs * _trial.peakPercent / 800000;
        NSArray *limit = @[@(bytes), @(_trial.windowMs / 1000.0)];
        if (VTSessionSetProperty(_encoder, kVTCompressionPropertyKey_DataRateLimits,
                                 (__bridge CFArrayRef)limit) != noErr) return false;
    }
#endif
    if (VTCompressionSessionPrepareToEncodeFrames(_encoder) != noErr) return false;
#ifdef LD_ENCODER_TRIAL
    if (_trial.lowLatency) {
        // RTVC may omit this optional readback. The hardware requirement
        // above stays mandatory. Reject any explicit negative indication.
        CFTypeRef active = NULL;
        OSStatus status = VTSessionCopyProperty(_encoder,
            kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, NULL, &active);
        bool confirmed = status == noErr && encoder_value_matches(active, kCFBooleanTrue);
        if (active) CFRelease(active);
        fprintf(stderr, "trial_low_latency hardware_required=1 activation_readback=%d\n", (int)status);
        return confirmed || status == kVTPropertyNotSupportedErr;
    }
#endif
    if (!encoder_property_matches(_encoder, kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
                                  kCFBooleanTrue)) return false;
    bool verifySync = config.demand_refresh;
#ifdef LD_ENCODER_TRIAL
    verifySync |= _trial.compareSync;
#endif
    if (verifySync &&
        (!encoder_property_matches(_encoder, kVTCompressionPropertyKey_MaxKeyFrameInterval,
                                  (__bridge CFTypeRef)@(maxFrames)) ||
         !encoder_property_matches(_encoder, kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration,
                                  (__bridge CFTypeRef)@(maxSeconds)))) return false;
#ifdef LD_ENCODER_TRIAL
    if (_trial.compareOffline || _trial.compareSync) {
        if (!encoder_property_matches(_encoder, kVTCompressionPropertyKey_RealTime,
                                      realTime ? kCFBooleanTrue : kCFBooleanFalse)) return false;
        fprintf(stderr, "vt_schedule realtime=%d verified=1\n", realTime);
    }
#endif
    return true;
}

- (bool)configureEncoder:(LDCaptureConfig)config measuredEncoder:(CFStringRef)encoderID {
    // A failed refresh probe must not disable a separately verified
    // scheduling improvement. Retry the old GOP before the realtime path.
    while (encoderID) {
        // The driver chooses the actual encoder. Verify the prepared session
        // before submitting any input, including for systems with multiple GPUs.
        if ([self configureEncoder:config realTime:false] &&
            encoder_property_matches(_encoder, kVTCompressionPropertyKey_EncoderID, encoderID) &&
            encoder_property_matches(_encoder, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse) &&
            encoder_property_matches(_encoder, kVTCompressionPropertyKey_RealTime, kCFBooleanFalse)) {
#ifdef LD_ENCODER_TRIAL
            fprintf(stderr, "vt_schedule realtime=0 verified=1 automatic=1 demand=%d\n", config.demand_refresh);
#endif
            return true;
        }
        // No sample has been submitted. Fall back with a fresh session so
        // an unsupported hint cannot carry over to the working encoder.
        if (_encoder) {
            VTCompressionSessionInvalidate(_encoder);
            CFRelease(_encoder);
            _encoder = NULL;
        }
        if (!config.demand_refresh) break;
        config.demand_refresh = false;
    }
    config.demand_refresh = false;
    return [self configureEncoder:config realTime:true];
}

- (bool)configureEncoder:(LDCaptureConfig)config {
#ifdef LD_ENCODER_TRIAL
    // Explicit experiments must fail if their requested hint is unavailable.
    if (_trial.fixedGOPSeconds || _trial.startFile) {
        if (config.demand_refresh) return false;
        return [self configureEncoder:config realTime:!_trial.offline];
    }
#endif
    return [self configureEncoder:config measuredEncoder:measured_host_encoder(config)];
}

- (int)start:(LDCaptureConfig)config {
    SCDisplay *display = nil;
    SCShareableContent *shareable = nil;
    dispatch_time_t listingDeadline = dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC);
    // WindowServer can report a virtual display before ScreenCaptureKit lists it.
    // Re-query the display ID within the same fixed startup window.
    for (unsigned attempt = 0; display == nil && attempt < 10; attempt++) {
        dispatch_semaphore_t listed = dispatch_semaphore_create(0);
        __block SCShareableContent *snapshot = nil;
        [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                                  onScreenWindowsOnly:YES
                                                    completionHandler:^(SCShareableContent *content, NSError *error) {
            snapshot = error == nil ? content : nil;
            dispatch_semaphore_signal(listed);
        }];
        if (dispatch_semaphore_wait(listed, listingDeadline) != 0) {
            return 4;
        }
        if (snapshot == nil) {
            return CGPreflightScreenCaptureAccess() ? 5 : 2;
        }
        for (SCDisplay *candidate in snapshot.displays) {
            if (candidate.displayID == config.display_id) {
                display = candidate;
                shareable = snapshot;
                break;
            }
        }
        if (display == nil && attempt < 9) {
            [NSThread sleepForTimeInterval:0.15];
        }
    }
    if (display == nil) {
        return 3;
    }
#ifdef LD_ENCODER_TRIAL
    _trialConfig = config;
    _readTags = ld_read_tags_enabled() && config.display_id != CGMainDisplayID() &&
                CGDisplayVendorNumber(config.display_id) == 0xF405 && CGDisplayModelNumber(config.display_id) == 1;
    _trial = ld_encoder_trial(config.fps, config.bitrate);
#endif
    if (![self configureEncoder:config]) {
        return 6;
    }
    _initialSettings = (LDEncoderSettings){
        .real_time = read_setting(_encoder, kVTCompressionPropertyKey_RealTime, true),
        .reordering = read_setting(_encoder, kVTCompressionPropertyKey_AllowFrameReordering, true),
        .average_bps = read_setting(_encoder, kVTCompressionPropertyKey_AverageBitRate, false),
        .sync_frames = read_setting(_encoder, kVTCompressionPropertyKey_MaxKeyFrameInterval, false),
        .sync_seconds = read_setting(_encoder, kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, false),
    };
    SCContentFilter *filter = nil;
    if (config.exclude_own_application) {
        NSMutableArray<SCRunningApplication *> *excluded = [NSMutableArray arrayWithCapacity:1];
        for (SCRunningApplication *app in shareable.applications) {
            if (app.processID == NSProcessInfo.processInfo.processIdentifier) {
                [excluded addObject:app];
                break;
            }
        }
        filter = [[SCContentFilter alloc] initWithDisplay:display
                                    excludingApplications:excluded exceptingWindows:@[]];
    } else {
        filter = [[SCContentFilter alloc] initWithDisplay:display excludingWindows:@[]];
    }

    SCStreamConfiguration *settings = ld_stream_settings(
        config.width, config.height, config.fps, config.shorter_capture_interval);
    settings.showsCursor = !config.separate_cursor;
#ifdef LD_ENCODER_TRIAL
    // Isolate SC surface starvation without changing the three-frame
    // admission budget or adding a decoded or encoded frame queue.
    if (self.probeExtraSurfaces) settings.queueDepth = 5;
#endif
    _stream = [[SCStream alloc] initWithFilter:filter configuration:settings delegate:self];
    if (![_stream addStreamOutput:self type:SCStreamOutputTypeScreen
         sampleHandlerQueue:_sampleQueue error:nil]) {
        return 5;
    }
    dispatch_semaphore_t started = dispatch_semaphore_create(0);
    __block bool success = false;
    __weak LDDisplayCapture *weakOwner = self;
    SCStream *starting = _stream;
    [_stream startCaptureWithCompletionHandler:^(NSError *error) {
        success = error == nil;
        LDDisplayCapture *owner = weakOwner;
        bool stopped = owner == nil;
        if (owner != nil) {
            [owner->_lock lock];
            stopped = owner->_stopping;
            [owner->_lock unlock];
        }
        if (success && stopped) {
            [starting stopCaptureWithCompletionHandler:nil];
        }
        dispatch_semaphore_signal(started);
    }];

    if (dispatch_semaphore_wait(started, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)) != 0) {
        return 4;
    }
    return success ? 0 : (CGPreflightScreenCaptureAccess() ? 5 : 2);
}

- (void)stop {
    [_lock lock];
    _stopping = true;
    [_frames removeAllObjects];
    if (_latestPixels != NULL) {
        CVPixelBufferRelease(_latestPixels);
        _latestPixels = NULL;
    }
    [_lock broadcast];
    [_lock unlock];

    if (_stream != nil) {
        [_stream removeStreamOutput:self type:SCStreamOutputTypeScreen error:nil];
        dispatch_semaphore_t stopped = dispatch_semaphore_create(0);
        [_stream stopCaptureWithCompletionHandler:^(NSError *error) {
            (void)error;
            dispatch_semaphore_signal(stopped);
        }];
        dispatch_semaphore_wait(stopped, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
        _stream = nil;
    }
    dispatch_sync(_sampleQueue, ^{
        if (self->_encoder != NULL) {
            VTCompressionSessionInvalidate(self->_encoder);
            CFRelease(self->_encoder);
            self->_encoder = NULL;
        }
    });
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    (void)stream;
    (void)error;
    [_lock lock];
    _failed = true;
    [_frames removeAllObjects];
    [_lock broadcast];
    [_lock unlock];
}

// Caller holds _lock. Already enqueued transport frames keep their ordering.
// Discard native dependencies only after an actual loss or peer request.
- (void)discardDependencies {
    _metrics.queue_dropped += _frames.count;
    [_frames removeAllObjects];
    _waitingForIDR = true;
    _recoveryToken = 0;
    [self scheduleDrainLocked];
}

- (void)requestKeyframeLocked {
    if (!_waitingForIDR) {
        // A queued sync sample already repairs the receiver before subsequent
        // deltas. Avoid discarding it in response to a duplicate request.
        bool syncQueued = _syncFramesInTransport != 0;
        for (LDEncodedBuffer *frame in _frames) {
            syncQueued |= frame.keyframe;
        }
        if (!syncQueued) {
            _lastReplayedCapture = 0;
            [self discardDependencies];
        }
    }
}

- (void)requestKeyframe {
    [_lock lock];
    [self requestKeyframeLocked];
    [_lock unlock];
}

// Called after the negotiated receipt, or after the legacy QUIC write. No encoded frame
// is discarded merely because the sender took longer than a refresh period.
- (void)writeCompleted:(bool)keyframe requestSync:(bool)requestSync {
    [_lock lock];
    NSAssert(_inTransport > 0, @"unbalanced video write completion");
    _inTransport--;
    if (keyframe) {
        NSAssert(_syncFramesInTransport > 0, @"unbalanced sync sample write completion");
        _syncFramesInTransport--;
    }
    // Mark reference loss before the sample queue can use this credit for a delta.
    if (requestSync) [self requestKeyframeLocked];
    [self scheduleDrainLocked];
    [_lock unlock];
}

// Caller holds the lock. All submissions, including write-triggered resumes,
// must occur on the serial sample queue.
- (void)scheduleDrainLocked {
    if (!_drainScheduled && !_stopping && !_failed && _latestPixels != NULL &&
        (_newSource || (_waitingForIDR && !_recoveryToken &&
                        _lastReplayedCapture != _latestTiming.capturedNs))) {
        _drainScheduled = true;
        dispatch_async(_sampleQueue, ^{
            [self->_lock lock];
            self->_drainScheduled = false;
            [self->_lock unlock];
            [self drainLatest];
        });
    }
}

- (LDEncoderSettings)initialSettings { return _initialSettings; }

- (LDCaptureMetrics)metrics {
    [_lock lock];
    LDCaptureMetrics result = _metrics;
    result.queue_depth = _frames.count;
    for (size_t i = 0; i < MaxEncoderFrames; i++) {
        result.encoder_pending += _pending[i].token != 0;
    }
    [_lock unlock];
    return result;
}

- (int)read:(uint32_t)waitMs output:(LDNativeFrame *)output {
    NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:waitMs / 1000.0];
    [_lock lock];
    while (!_stopping && !_failed && _frames.count == 0) {
        if (waitMs == 0 || ![_lock waitUntilDate:deadline]) {
            break;
        }
    }
    if (_stopping || _failed) {
        [_lock unlock];
        return -1;
    }
    LDEncodedBuffer *frame = _frames.firstObject;
    if (frame == nil) {
        [_lock unlock];
        return 0;
    }
    [_frames removeObjectAtIndex:0];
    _inTransport++;
    _syncFramesInTransport += frame.keyframe;
    *output = (LDNativeFrame) {
        .data = (__bridge_retained CFDataRef)frame.data,
        .captured_ns = frame.timing.capturedNs,
        .source_pts_ns = frame.timing.sourcePtsNs,
        .capture_delay_ns = frame.timing.captureDelayNs,
        .encode_ns = frame.encodeNs,
        .keyframe = frame.keyframe,
    };
    [_lock unlock];
    return 1;
}

- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sample
        ofType:(SCStreamOutputType)type {
    (void)stream;
    if (type == SCStreamOutputTypeScreen) {
        [self consumeScreenSample:sample];
    }
}

- (void)consumeScreenSample:(CMSampleBufferRef)sample {
    @autoreleasepool {
#ifdef LD_ENCODER_TRIAL
        uint64_t entry = _readTags ? ld_media_monotonic_ns() : 0;
#endif
        CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sample, false);
        NSDictionary *metadata = attachments != NULL && CFArrayGetCount(attachments) > 0
            ? (__bridge NSDictionary *)CFArrayGetValueAtIndex(attachments, 0) : nil;
        NSNumber *status = metadata[SCStreamFrameInfoStatus];
        if (status == nil || status.integerValue != SCFrameStatusComplete ||
            !CMSampleBufferDataIsReady(sample)) {
            [_lock lock];
            if (status != nil && status.integerValue == SCFrameStatusIdle) {
                _metrics.idle_samples++;
            } else {
                _metrics.other_samples++;
            }
            [_lock unlock];
            return;
        }
        CVImageBufferRef pixels = CMSampleBufferGetImageBuffer(sample);
        CMTime pts = CMSampleBufferGetPresentationTimeStamp(sample);
        if (pixels == NULL || !CMTIME_IS_NUMERIC(pts)) {
            [_lock lock];
            _metrics.other_samples++;
            [_lock unlock];
            return;
        }

        uint64_t captured = ld_media_monotonic_ns();
        NSNumber *displayTime = metadata[SCStreamFrameInfoDisplayTime];
        uint64_t displayNs = displayTime == nil ? 0 : time_ns(
            CMClockMakeHostTimeFromSystemUnits(displayTime.unsignedLongLongValue));
        uint64_t ptsNs = time_ns(pts);
#ifdef LD_ENCODER_TRIAL
        if (_readTags) {
            uint32_t tag = ld_read_tag(pixels);
            fprintf(stderr, "tag %llu %u %llu %llu\n", (unsigned long long)captured, tag,
                    (unsigned long long)(captured - entry), (unsigned long long)(ld_media_monotonic_ns() - captured));
        }
#endif

        [_lock lock];
        if (_stopping || _failed) {
            [_lock unlock];
            return;
        }
        _metrics.captured++;
        uint64_t captureDelayNs = ld_capture_record_display_time(&_metrics, displayNs, captured);
        uint64_t frameGapNs = elapsed_ns(_previousCompletePtsNs, ptsNs);
#ifdef LD_ENCODER_TRIAL
        if (_trial.order && frameGapNs >= 40 * NSEC_PER_MSEC) {
            fprintf(stderr, "capture_gap frame_id=%llu source_pts_ns=%llu source_gap_ns=%llu idle_total=%llu other_total=%llu\n",
                    (unsigned long long)captured, (unsigned long long)ptsNs, (unsigned long long)frameGapNs,
                    (unsigned long long)_metrics.idle_samples, (unsigned long long)_metrics.other_samples);
        }
#endif
        _previousCompletePtsNs = ptsNs;
        if (frameGapNs != 0) {
            _metrics.complete_gap_ns += frameGapNs;
            _metrics.complete_gap_count++;
            _metrics.complete_gaps_over_24_ms += frameGapNs > 24 * NSEC_PER_MSEC;
        }
        if (_newSource) {
            _metrics.raw_replaced++;
            _metrics.capture_dropped++;
        }
        CVPixelBufferRetain(pixels);
        if (_latestPixels != NULL) {
            CVPixelBufferRelease(_latestPixels);
        }
        _latestPixels = pixels;
        _latestTiming = (LDPendingFrame){
            .capturedNs = captured, .sourcePtsNs = ptsNs, .captureDelayNs = captureDelayNs,
        };
        _latestPts = pts;
        _latestDuration = CMSampleBufferGetDuration(sample);
        _newSource = true;
        [_lock unlock];
        [self drainLatest];
    }
}

- (void)drainLatest {
    [_lock lock];
    bool replay = !_newSource && _waitingForIDR && !_recoveryToken &&
                  _lastReplayedCapture != _latestTiming.capturedNs;
    if (_stopping || _failed || _latestPixels == NULL || (!_newSource && !replay)) {
        [_lock unlock];
        return;
    }
    NSUInteger occupied = _frames.count + _inTransport;
    LDPendingFrame *slot = NULL;
    for (NSUInteger i = 0; i < MaxEncoderFrames; i++) {
        if (_pending[i].token != 0) {
            occupied++;
        } else {
            slot = &_pending[i];
        }
    }
    if (occupied >= MaxEncoderFrames || slot == NULL) {
        [_lock unlock];
        return;
    }
    // All ready/retry callbacks share _sampleQueue. A final dirty frame
    // still gets submitted when a slot reopens on a stationary desktop.
    uintptr_t token = ++_nextToken;
    *slot = _latestTiming;
    slot->token = token;
    slot->encodeStartedNs = ld_media_monotonic_ns();
    CVImageBufferRef pixels = CVPixelBufferRetain(_latestPixels);
    CMTime pts = _latestPts;
    if (CMTIME_IS_NUMERIC(_lastSubmissionPts) && CMTimeCompare(pts, _lastSubmissionPts) <= 0) {
        pts = CMTimeAdd(_lastSubmissionPts, CMTimeMake(1, NSEC_PER_SEC));
    }
    _lastSubmissionPts = pts;
    CMTime duration = _latestDuration;
    _newSource = false;
    if (replay) {
        _lastReplayedCapture = _latestTiming.capturedNs;
        _metrics.recovery_replays++;
    }
    bool forceIDR = _waitingForIDR && _recoveryToken == 0;
    if (forceIDR) {
        _recoveryToken = token;
        _metrics.force_keyframe_submissions++;
    }
    _metrics.submitted++;
#ifdef LD_ENCODER_TRIAL
    uint64_t trialFrameID = slot->capturedNs;
#endif
    [_lock unlock];
#ifdef LD_ENCODER_TRIAL
    if (!_trial.order) {
        ld_encoder_trial_step(&_trial, _encoder, trialFrameID);
    } else if (ld_trial_next_encoder(&_trial, trialFrameID)) {
        // This serial queue owns submissions and teardown. Drain callbacks
        // without holding _lock, preserving the previous GOP's write order.
        uint64_t started = ld_media_monotonic_ns();
        OSStatus result = VTCompressionSessionCompleteFrames(_encoder, kCMTimeInvalid);
        VTCompressionSessionInvalidate(_encoder);
        CFRelease(_encoder);
        _encoder = NULL;
        if (result != noErr || ![self configureEncoder:_trialConfig]) {
            CVPixelBufferRelease(pixels);
            fprintf(stderr, "gop_trial invalid_phase=%d status=restart_failed\n", _trial.phase);
            [_lock lock];
            _failed = true;
            [_lock broadcast];
            [_lock unlock];
            return;
        }
        forceIDR = true;
        fprintf(stderr, "gop_trial phase=%d start_frame_id=%llu gop_seconds=%d rate=%s restart_us=%llu\n",
                _trial.phase, (unsigned long long)trialFrameID, _trial.sparse ? 60 : 1,
                _trial.sparse ? "sparse" : _trial.offline ? "offline" : _trial.lowLatency ? "lowlat" : _trial.capAtCreation ? "capped" : "average",
                (unsigned long long)((ld_media_monotonic_ns() - started) / 1000));
    }
    // Measure actual autonomous sync cadence. A second timer forcing a
    // one-second IDR can double up with the encoder's own duration limit.
#endif

    CFDictionaryRef options = forceIDR
        ? (__bridge CFDictionaryRef)@{(__bridge NSString *)kVTEncodeFrameOptionKey_ForceKeyFrame: @YES}
        : NULL;
#ifdef LD_ENCODER_TRIAL
    uint64_t beforeSubmit = _readTags ? ld_media_monotonic_ns() : 0;
#endif
    OSStatus failed = VTCompressionSessionEncodeFrame(_encoder, pixels, pts, duration,
                                                      options, (void *)token, NULL);
#ifdef LD_ENCODER_TRIAL
    if (_readTags) {
        fprintf(stderr, "submit_vt %llu %llu %lu %llu\n", (unsigned long long)trialFrameID,
                (unsigned long long)ld_media_monotonic_ns(), (unsigned long)occupied, (unsigned long long)beforeSubmit);
    }
#endif
    CVPixelBufferRelease(pixels);
    if (failed != noErr) {
        [self encoded:token status:failed flags:0 sample:NULL];
    }
}

- (void)encoded:(uintptr_t)token status:(OSStatus)status flags:(VTEncodeInfoFlags)flags
         sample:(CMSampleBufferRef)sample {
    uint64_t completed = ld_media_monotonic_ns();
    [_lock lock];
    LDPendingFrame timing = {0};
    for (size_t i = 0; i < MaxEncoderFrames; i++) {
        if (_pending[i].token == token) {
            timing = _pending[i];
            _pending[i].token = 0;
            break;
        }
    }
    if (timing.token == 0 || _stopping || _failed) {
        [_lock unlock];
        return;
    }
    // One replay repairs a still desktop. If its forced submission itself
    // fails and ScreenCaptureKit has no newer content, surface a session
    // failure instead of spinning or leaving the peer permanently stale.
    bool lastRecoveryAttempt = token == _recoveryToken && !_newSource &&
        _lastReplayedCapture == timing.capturedNs && _latestTiming.capturedNs == timing.capturedNs;
    if (status != noErr || (flags & kVTEncodeInfo_FrameDropped) != 0 ||
        sample == NULL || !CMSampleBufferDataIsReady(sample) || token <= _lastOutputToken) {
        _metrics.encoder_dropped++;
        if (lastRecoveryAttempt) {
            _failed = true;
            [_lock broadcast];
        } else if (!_waitingForIDR || token >= _recoveryToken) {
            [self discardDependencies];
        } else {
            [self scheduleDrainLocked];
        }
        [_lock unlock];
        return;
    }

    _lastOutputToken = token;
    _metrics.encoded++;
    bool keyframe = keyframe_sample(sample);
    if (_waitingForIDR && (!keyframe || !_recoveryToken || token < _recoveryToken)) {
        if (lastRecoveryAttempt) {
            _failed = true;
            [_lock broadcast];
        } else if (token == _recoveryToken) {
            _recoveryToken = 0;
        }
        [self scheduleDrainLocked];
        _metrics.output_dependency_skips++;
        _metrics.queue_dropped++;
        [_lock unlock];
        return;
    }

    NSData *bytes = avcc_access_unit(sample, keyframe);
    if (bytes == nil) {
        _metrics.encoder_dropped++;
        if (lastRecoveryAttempt) {
            _failed = true;
            [_lock broadcast];
        } else {
            [self discardDependencies];
        }
        [_lock unlock];
        return;
    }
    // Read the actual compressed sample, not the VT session request or
    // the display's logical dimensions. avcc_access_unit validated its format.
    if (keyframe) {
        CMVideoDimensions size = CMVideoFormatDescriptionGetDimensions(CMSampleBufferGetFormatDescription(sample));
        _metrics.encoded_width = (uint32_t)size.width;
        _metrics.encoded_height = (uint32_t)size.height;
    }
    _waitingForIDR = false;
    _recoveryToken = 0;
    LDEncodedBuffer *encoded = [LDEncodedBuffer new];
    encoded.data = bytes;
    encoded.timing = timing;
    encoded.encodeNs = elapsed_ns(timing.encodeStartedNs, completed);
    encoded.keyframe = keyframe;
    [_frames addObject:encoded];
    [_lock signal];
    [_lock unlock];
}

@end

int ld_capture_start(const LDCaptureConfig *config, void **output, LDEncoderSettings *settings) {
    @autoreleasepool {
        if (@available(macOS 12.3, *)) {
            if (!CGPreflightScreenCaptureAccess()) {
                return 2;
            }
            if (config->width < 320 || config->width > 3840 || (config->width & 1) != 0 ||
                config->height < 200 || config->height > 2160 || (config->height & 1) != 0 ||
                config->fps < 1 || config->fps > 60 || config->bitrate < 100000 ||
                config->bitrate > 100000000) {
                return 5;
            }
            LDDisplayCapture *capture = [LDDisplayCapture new];
            int status = [capture start:*config];
            if (status != 0) {
                [capture stop];
                return status;
            }
            *settings = [capture initialSettings];
            *output = (__bridge_retained void *)capture;
            return 0;
        }
        return 1;
    }
}

void ld_capture_stop(void *handle) {
    @autoreleasepool {
        if (@available(macOS 12.3, *)) {
            LDDisplayCapture *capture = (__bridge_transfer LDDisplayCapture *)handle;
            [capture stop];
        }
    }
}

int ld_capture_read(void *handle, uint32_t wait_ms, LDNativeFrame *output) {
    @autoreleasepool {
        if (@available(macOS 12.3, *)) {
            return [(__bridge LDDisplayCapture *)handle read:wait_ms output:output];
        }
        return -1;
    }
}

void ld_capture_write_completed(void *handle, bool keyframe, bool requestSync) {
    if (@available(macOS 12.3, *)) {
        [(__bridge LDDisplayCapture *)handle writeCompleted:keyframe requestSync:requestSync];
    }
}

void ld_capture_request_keyframe(void *handle) {
    @autoreleasepool {
        if (@available(macOS 12.3, *)) {
            [(__bridge LDDisplayCapture *)handle requestKeyframe];
        }
    }
}

void ld_capture_metrics(void *handle, LDCaptureMetrics *output) {
    if (@available(macOS 12.3, *)) {
        *output = [(__bridge LDDisplayCapture *)handle metrics];
    }
}

#ifdef LD_ENCODER_TRIAL
// Exercise the actual capture, encode and admission path without even
// opening a socket. Drain immediately instead of waiting for a QUIC write.
API_AVAILABLE(macos(12.3))
int ld_bench_encoder(uint32_t display, uint32_t width, uint32_t height, uint32_t seconds, NSString *variant) {
    if (!CGPreflightScreenCaptureAccess()) return 2;
    LDCaptureConfig config = {
        .display_id = display, .width = width, .height = height, .fps = 60,
        .bitrate = MIN(48000000, MAX(2000000, width * height * 6)),
        .shorter_capture_interval = [variant hasPrefix:@"encode-short"], .separate_cursor = true,
    };
    LDDisplayCapture *capture = [LDDisplayCapture new];
    capture.probeExtraSurfaces = [variant isEqualToString:@"encode-short-depth5"];
    int status = [capture start:config];
    if (status != 0) {
        [capture stop];
        return status;
    }
    uint64_t start = ld_media_monotonic_ns() + NSEC_PER_SEC;
    uint64_t end = start + seconds * NSEC_PER_SEC;
    uint32_t outputs = 0;
    while (ld_media_monotonic_ns() < end + NSEC_PER_MSEC * 200) {
        LDNativeFrame frame;
        int got = [capture read:50 output:&frame];
        if (got < 0) { status = 6; break; }
        if (!got) continue;
        [capture writeCompleted:frame.keyframe requestSync:false];
        if (frame.captured_ns >= start && frame.captured_ns < end) {
            printf("encoded %llu %llu %llu %ld %d\n", (unsigned long long)frame.captured_ns,
                   (unsigned long long)frame.source_pts_ns, (unsigned long long)frame.encode_ns,
                   (long)CFDataGetLength(frame.data), frame.keyframe);
            outputs++;
        }
        CFRelease(frame.data);
    }
    LDCaptureMetrics metrics = [capture metrics];
    [capture stop];
    printf("encode_span %s %llu %llu %u whole_arm_raw_replaced=%llu whole_arm_encoder_dropped=%llu whole_arm_queue_full=%llu\n",
           variant.UTF8String, (unsigned long long)start, (unsigned long long)end, outputs,
           (unsigned long long)metrics.raw_replaced, (unsigned long long)metrics.encoder_dropped,
           (unsigned long long)metrics.output_queue_full_events);
    return status || !outputs ? 6 : 0;
}
#endif

typedef struct {
    VTDecompressionSessionRef session;
    CMVideoFormatDescriptionRef format;
    int64_t timestamp;
    bool hardwareConfirmed;
} LDDecoder;

typedef struct {
    CVPixelBufferRef output;
    OSStatus status;
} LDDecodeResult;

static void decoded(void *context, void *source, OSStatus status, VTDecodeInfoFlags flags,
                    CVImageBufferRef frame, CMTime timestamp, CMTime duration) {
    (void)context;
    (void)timestamp;
    (void)duration;
    LDDecodeResult *result = source;
    result->status = status;
    if (status == noErr && !(flags & kVTDecodeInfo_FrameDropped) && frame != NULL) {
        result->output = CVPixelBufferRetain(frame);
    }
}

static void free_decoder_session(LDDecoder *decoder) {
    if (decoder->session != NULL) {
        VTDecompressionSessionInvalidate(decoder->session);
        CFRelease(decoder->session);
        decoder->session = NULL;
    }
    if (decoder->format != NULL) {
        CFRelease(decoder->format);
        decoder->format = NULL;
    }
    decoder->hardwareConfirmed = false;
}

void *ld_decoder_create(void) {
    return calloc(1, sizeof(LDDecoder));
}

void ld_decoder_free(void *handle) {
    LDDecoder *decoder = handle;
    free_decoder_session(decoder);
    free(decoder);
}

static int configure_decoder(LDDecoder *decoder, const uint8_t *sps, size_t sps_len,
                              const uint8_t *pps, size_t pps_len) {
    const uint8_t *sets[] = {sps, pps};
    const size_t lengths[] = {sps_len, pps_len};
    CMVideoFormatDescriptionRef format = NULL;
    if (CMVideoFormatDescriptionCreateFromH264ParameterSets(kCFAllocatorDefault, 2, sets,
                                                           lengths, 4, &format) != noErr) {
        return 3;
    }
    CMVideoDimensions dimensions = CMVideoFormatDescriptionGetDimensions(format);
    if (dimensions.width < 320 || dimensions.width > 3840 ||
        dimensions.height < 200 || dimensions.height > 2160) {
        CFRelease(format);
        return 3;
    }
    if (decoder->format != NULL && CMFormatDescriptionEqual(decoder->format, format)) {
        CFRelease(format);
        return 0;
    }

    free_decoder_session(decoder);
    NSDictionary *specification = @{
        (__bridge NSString *)kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder: @YES
    };
    NSDictionary *pixelAttributes = @{
        (__bridge NSString *)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange),
        (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{},
        (__bridge NSString *)kCVPixelBufferMetalCompatibilityKey: @YES,
    };
    VTDecompressionOutputCallbackRecord callback = {decoded, NULL};
    OSStatus status = VTDecompressionSessionCreate(kCFAllocatorDefault, format,
                        (__bridge CFDictionaryRef)specification,
                        (__bridge CFDictionaryRef)pixelAttributes, &callback, &decoder->session);
    if (status != noErr) {
        CFRelease(format);
        return 2;
    }
    decoder->format = format;
    return 0;
}

int ld_decoder_decode(void *handle, const uint8_t *data, size_t length,
                      const uint8_t *sps, size_t sps_len, const uint8_t *pps, size_t pps_len,
                      CVPixelBufferRef *output) {
    @autoreleasepool {
        LDDecoder *decoder = handle;
        if (sps_len != 0) {
            int configured = configure_decoder(decoder, sps, sps_len, pps, pps_len);
            if (configured != 0) {
                return configured;
            }
        }
        if (decoder->session == NULL) {
            return 1;
        }

        CMBlockBufferRef block = NULL;
        OSStatus status = CMBlockBufferCreateWithMemoryBlock(kCFAllocatorDefault, (void *)data,
                            length, kCFAllocatorNull, NULL, 0, length, 0, &block);
        if (status != noErr) {
            return status;
        }
        CMSampleBufferRef sample = NULL;
        CMSampleTimingInfo timing = {
            .duration = kCMTimeInvalid,
            .presentationTimeStamp = CMTimeMake(decoder->timestamp++, 60),
            .decodeTimeStamp = kCMTimeInvalid,
        };
        status = CMSampleBufferCreateReady(kCFAllocatorDefault, block, decoder->format, 1,
                                           1, &timing, 1, &length, &sample);
        if (status != noErr) {
            CFRelease(block);
            return status;
        }

        LDDecodeResult result = {0};
        status = VTDecompressionSessionDecodeFrame(decoder->session, sample, 0, &result, NULL);
        OSStatus drained = VTDecompressionSessionWaitForAsynchronousFrames(decoder->session);
        CFRelease(sample);
        CFRelease(block);
        if (status != noErr || drained != noErr || result.status != noErr) {
            if (result.output != NULL) {
                CVPixelBufferRelease(result.output);
            }
            return status != noErr ? status : (drained != noErr ? drained : result.status);
        }
        if (result.output == NULL) {
            return 1;
        }
        if (!decoder->hardwareConfirmed) {
            decoder->hardwareConfirmed = hardware_active(decoder->session,
                                            kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder);
        }
        if (!decoder->hardwareConfirmed || CVPixelBufferGetIOSurface(result.output) == NULL ||
            CVPixelBufferGetPixelFormatType(result.output) != kCVPixelFormatType_420YpCbCr8BiPlanarFullRange) {
            CVPixelBufferRelease(result.output);
            return 2;
        }
        *output = result.output;
        return 0;
    }
}
