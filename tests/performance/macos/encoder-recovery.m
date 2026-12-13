// Offline hardware probe. See --help. Scalar metadata only; synthetic or packed NV12 fixture.
// clang -O2 -fobjc-arc -Wall -Wextra -Werror -framework Foundation -framework CoreMedia \
//   -framework CoreVideo -framework VideoToolbox encoder-recovery.m -o encoder-recovery
#import <Foundation/Foundation.h>
#import <VideoToolbox/VideoToolbox.h>

enum { FrameCount = 210, ForceIDR = 97, AckAt = 129, GapStart = 132, Repair = 137 };
typedef struct { CMSampleBufferRef sample; OSStatus status; } Packet;

static void encoded(void *unused, void *source, OSStatus status, VTEncodeInfoFlags flags,
                    CMSampleBufferRef sample) {
    (void)unused;
    Packet *packet = source;
    packet->status = status;
    if (sample && !(flags & kVTEncodeInfo_FrameDropped)) packet->sample = (CMSampleBufferRef)CFRetain(sample);
}

static CVPixelBufferRef picture(int width, int height, int step, FILE *file) {
    CVPixelBufferRef pixel = NULL;
    NSDictionary *attributes = @{(__bridge id)kCVPixelBufferIOSurfacePropertiesKey: @{}};
    if (CVPixelBufferCreate(NULL, width, height, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                            (__bridge CFDictionaryRef)attributes, &pixel)) return NULL;
    if (CVPixelBufferLockBaseAddress(pixel, 0)) { CFRelease(pixel); return NULL; }
    for (size_t plane = 0; plane < 2; plane++) {
        size_t stride = CVPixelBufferGetBytesPerRowOfPlane(pixel, plane);
        uint8_t *dst = CVPixelBufferGetBaseAddressOfPlane(pixel, plane);
        for (size_t y = 0; y < CVPixelBufferGetHeightOfPlane(pixel, plane); y++) {
            if (file) {
                if (fread(dst + y * stride, 1, width, file) != (size_t)width) {
                    CVPixelBufferUnlockBaseAddress(pixel, 0);
                    CFRelease(pixel);
                    return NULL;
                }
                continue;
            }
            for (int x = 0; x < width; x++)
                dst[y * stride + x] = plane ? 128 :
                    ((x + step * 16) % 320 < 48 ? 220 : 48 + ((x / 5 ^ y / 7) & 63));
        }
    }
    CVPixelBufferUnlockBaseAddress(pixel, 0);
    return pixel;
}

// Parse the AVCC payload to distinguish real IDR slices from attachment flags.
static bool inspect(CMSampleBufferRef sample, bool *idr, size_t *slices, size_t *maxSliceBytes) {
    CMFormatDescriptionRef format = CMSampleBufferGetFormatDescription(sample);
    int prefix = 0;
    if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, 0, NULL, NULL, NULL, &prefix)
        || prefix < 1 || prefix > 4) return false;
    CMBlockBufferRef data = CMSampleBufferGetDataBuffer(sample);
    if (!data) return false;
    size_t length = CMBlockBufferGetDataLength(data);
    for (size_t offset = 0; offset < length;) {
        uint8_t header[5];
        if (length - offset < (size_t)prefix + 1 ||
            CMBlockBufferCopyDataBytes(data, offset, prefix + 1, header)) return false;
        size_t count = 0;
        for (int i = 0; i < prefix; i++) count = (count << 8) | header[i];
        offset += prefix;
        if (!count || count > length - offset) return false;
        unsigned type = header[prefix] & 31;
        if (type == 5) *idr = true;
        if (type == 1 || type == 5) {
            (*slices)++;
            if (count > *maxSliceBytes) *maxSliceBytes = count;
        }
        offset += count;
    }
    return *slices > 0;
}

enum { RecoveryPictures = 8 };

// Compare active NV12 pixels, excluding alignment padding.
static bool sameImage(CVPixelBufferRef a, CVPixelBufferRef b) {
    if (!a || !b || CVPixelBufferGetWidth(a) != CVPixelBufferGetWidth(b) ||
        CVPixelBufferGetHeight(a) != CVPixelBufferGetHeight(b) ||
        CVPixelBufferGetPixelFormatType(a) != kCVPixelFormatType_420YpCbCr8BiPlanarFullRange ||
        CVPixelBufferGetPixelFormatType(a) != CVPixelBufferGetPixelFormatType(b)) return false;
    if (CVPixelBufferLockBaseAddress(a, kCVPixelBufferLock_ReadOnly)) return false;
    if (CVPixelBufferLockBaseAddress(b, kCVPixelBufferLock_ReadOnly)) {
        CVPixelBufferUnlockBaseAddress(a, kCVPixelBufferLock_ReadOnly);
        return false;
    }
    bool equal = true;
    for (size_t p = 0; equal && p < 2; p++) {
        const uint8_t *left = CVPixelBufferGetBaseAddressOfPlane(a, p);
        const uint8_t *right = CVPixelBufferGetBaseAddressOfPlane(b, p);
        for (size_t y = 0; y < CVPixelBufferGetHeightOfPlane(a, p); y++) {
            if (memcmp(left, right, CVPixelBufferGetWidth(a))) { equal = false; break; }
            left += CVPixelBufferGetBytesPerRowOfPlane(a, p);
            right += CVPixelBufferGetBytesPerRowOfPlane(b, p);
        }
    }
    CVPixelBufferUnlockBaseAddress(b, kCVPixelBufferLock_ReadOnly);
    CVPixelBufferUnlockBaseAddress(a, kCVPixelBufferLock_ReadOnly);
    return equal;
}

// A null images array validates the input prefix before simulated feedback.
// The warm decoder replays it independently. The cold decoder starts at repair.
static OSStatus decodeRange(Packet *packets, int first, int compareAt, bool gap, CVPixelBufferRef *images) {
    if (!packets[first].sample) return kVTVideoDecoderBadDataErr;
    VTDecompressionSessionRef decoder = NULL;
    NSDictionary *spec = @{(__bridge id)kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder: @YES};
    NSDictionary *attrs = @{(__bridge id)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange)};
    OSStatus status = VTDecompressionSessionCreate(NULL, CMSampleBufferGetFormatDescription(packets[first].sample),
        (__bridge CFDictionaryRef)spec, (__bridge CFDictionaryRef)attrs, NULL, &decoder);
    if (status) return status;
    __block int next = first;
    int end = images ? compareAt + RecoveryPictures : compareAt;
    for (int i = first; !status && i < end; i++) {
        if (gap && i >= GapStart && i < compareAt) continue;
        if (!packets[i].sample) { status = kVTVideoDecoderBadDataErr; break; }
        status = VTDecompressionSessionDecodeFrameWithOutputHandler(decoder, packets[i].sample, 0, NULL,
            ^(OSStatus err, VTDecodeInfoFlags flags, CVImageBufferRef image, CMTime pts, CMTime duration) {
                (void)duration;
                if (err || !image || (flags & kVTDecodeInfo_FrameDropped)) return;
                int64_t index = CMTimeConvertScale(pts, 60, kCMTimeRoundingMethod_Default).value - compareAt;
                if (!images) {
                    if (index + compareAt == next) next++;
                } else if (index >= 0 && index < RecoveryPictures && !images[index])
                    images[index] = CVPixelBufferRetain(image);
            });
    }
    if (!status) status = VTDecompressionSessionFinishDelayedFrames(decoder);
    if (!status) status = VTDecompressionSessionWaitForAsynchronousFrames(decoder);
    if (!images && !status && next != end) status = kVTVideoDecoderBadDataErr;
    VTDecompressionSessionInvalidate(decoder);
    CFRelease(decoder);
    return status;
}

static bool compareDecoder(Packet *packets, int start, bool gap, bool negativeControl) {
    CVPixelBufferRef intact[RecoveryPictures] = {}, test[RecoveryPictures] = {};
    OSStatus referenceStatus = decodeRange(packets, 0, start, false, intact);
    OSStatus testStatus = decodeRange(packets, gap ? 0 : start, start, gap, test);
    unsigned outputs = 0, referenceOutputs = 0, matches = 0;
    for (int i = 0; i < RecoveryPictures; i++) {
        referenceOutputs += intact[i] != NULL;
        outputs += test[i] != NULL;
        matches += sameImage(intact[i], test[i]);
        if (test[i]) CVPixelBufferRelease(test[i]);
        if (intact[i]) CVPixelBufferRelease(intact[i]);
    }
    printf("%s=%d outputs=%u pixel_matches=%u of %d status=%d reference_status=%d\n",
           gap ? "warm_after_gap" : "cold_start", start, outputs, matches, RecoveryPictures, testStatus, referenceStatus);
    // A missing reference output or a decode error cannot prove divergence.
    return !referenceStatus && !testStatus && referenceOutputs == RecoveryPictures &&
           outputs == RecoveryPictures && (negativeControl ? matches < RecoveryPictures : matches == RecoveryPictures);
}

static NSNumber *ltrToken(CMSampleBufferRef sample) {
    if (!sample) return nil;
    NSDictionary *attachment = [(__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample,false) firstObject];
    id token = attachment[(__bridge id)kVTSampleAttachmentKey_RequireLTRAcknowledgementToken]
        ?: (__bridge id)CMGetAttachment(sample,kVTSampleAttachmentKey_RequireLTRAcknowledgementToken,NULL);
    return [token isKindOfClass:NSNumber.class] ? token : nil;
}

int main(int argc, const char *argv[]) { @autoreleasepool {
    // Optional lifecycle arm changes only the creation-time rate-control
    // requirement relative to demand-ltr. No production capability implied.
    NSString *scenario = argc == 5 ? [NSString stringWithUTF8String:argv[4]] : nil;
    bool lifecycle = scenario && !strcmp(argv[2], "demand-ltr") &&
        [@[@"ack", @"control", @"late", @"lost", @"auto-fallback", @"stale",
           @"decoder-reset", @"encoder-reset", @"full"] containsObject:scenario];
    if ((argc != 3 && argc != 4 && !lifecycle) ||
        (strcmp(argv[1], "1080") && strcmp(argv[1], "1440") && strcmp(argv[1], "2048")) ||
        (strcmp(argv[2], "ordinary") && strcmp(argv[2], "sparse") && strcmp(argv[2], "auto") && strcmp(argv[2], "demand") && strcmp(argv[2], "cap100") && strcmp(argv[2], "cap100x2") &&
         strcmp(argv[2], "slice16k") &&
         strcmp(argv[2], "lowlat") && strcmp(argv[2], "lowlat-slice16k") && strcmp(argv[2], "lowlat-ltr") &&
         strcmp(argv[2], "ltr-control") && strcmp(argv[2], "ltr-ack") &&
         strcmp(argv[2], "ltr-full") && strcmp(argv[2], "demand-ltr"))) {
        fprintf(stderr, "Usage: encoder-recovery 1080|1440|2048 ordinary|sparse|auto|demand|cap100|cap100x2|slice16k|lowlat|lowlat-slice16k|lowlat-ltr|ltr-control|ltr-ack|ltr-full|demand-ltr [INPUT.nv12]\nOptional demand-ltr INPUT.nv12 ack|control|late|lost|auto-fallback|stale|decoder-reset|encoder-reset|full selects low-latency rate control.\n");
        return 2;
    }
    int height = atoi(argv[1]), width = height == 2048 ? 2732 : height * 16 / 9;
    bool automatic = !strcmp(argv[2], "auto");
    bool demandLTR = !strcmp(argv[2], "demand-ltr");
    bool demand = demandLTR || !strcmp(argv[2], "demand");
    bool sparse = automatic || demand || !strcmp(argv[2], "sparse");
    bool control = !strcmp(argv[2], "ltr-control") || [scenario isEqual:@"control"];
    bool autoFallback = [scenario isEqual:@"auto-fallback"];
    bool lost = autoFallback || [scenario isEqual:@"lost"];
    bool stale = [scenario isEqual:@"stale"];
    bool restart = [scenario isEqual:@"encoder-reset"];
    int feedbackAt = [scenario isEqual:@"late"] ? Repair - 1 : AckAt;
    bool trustedReference = false;
    int epoch = 0;
    bool full = !strcmp(argv[2], "ltr-full");
    bool acknowledge = full || control || demandLTR || !strcmp(argv[2], "ltr-ack");
    bool ltr = acknowledge || !strcmp(argv[2], "lowlat-ltr");
    bool low = scenario || (ltr && !demandLTR) || !strncmp(argv[2], "lowlat", 6);
    NSMutableDictionary *spec = [@{(__bridge id)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder:@YES} mutableCopy];
    if (low) spec[(__bridge id)kVTVideoEncoderSpecification_EnableLowLatencyRateControl] = @YES;
    VTCompressionSessionRef encoder = NULL;
    OSStatus status = VTCompressionSessionCreate(NULL, width, height, kCMVideoCodecType_H264,
        (__bridge CFDictionaryRef)spec, NULL, NULL, encoded, NULL, &encoder);
    if (status) { fprintf(stderr, "create status=%d\n", status); return 1; }
    CFDictionaryRef caps = NULL;
    if (!VTSessionCopySupportedPropertyDictionary(encoder, &caps) && caps) {
        for (NSString *key in [[(__bridge NSDictionary *)caps allKeys] sortedArrayUsingSelector:@selector(compare:)])
            if ([key rangeOfString:@"intra|refresh|recovery|EnableLTR|VBV|RateLimits"
                           options:NSRegularExpressionSearch|NSCaseInsensitiveSearch].location != NSNotFound)
                printf("advertised=%s\n", key.UTF8String);
        CFRelease(caps);
    }
    NSMutableDictionary *settings = [@{(__bridge id)kVTCompressionPropertyKey_RealTime:(sparse ? @NO : @YES),
        (__bridge id)kVTCompressionPropertyKey_AllowFrameReordering:@NO,
        (__bridge id)kVTCompressionPropertyKey_ProfileLevel:(__bridge id)kVTProfileLevel_H264_High_AutoLevel,
        (__bridge id)kVTCompressionPropertyKey_ExpectedFrameRate:@60,
        (__bridge id)kVTCompressionPropertyKey_AverageBitRate:@(width * height * 6),
        (__bridge id)kVTCompressionPropertyKey_MaxKeyFrameInterval:@(automatic ? 0 : demand ? 18000 : sparse ? 3600 : 60),
        (__bridge id)kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration:@((automatic || demand) ? 0 : sparse ? 60 : 1)} mutableCopy];
    if (ltr) settings[(__bridge id)kVTCompressionPropertyKey_EnableLTR] = @YES;
    status = VTSessionSetProperties(encoder, (__bridge CFDictionaryRef)settings);
    if (!status && !strncmp(argv[2], "cap100", 6)) {
        double peak = !strcmp(argv[2], "cap100x2") ? 2.0 : 1.5;
        NSArray *limit = @[@((uint64_t)(width * height * 6 * peak * 0.1 / 8)), @0.1];
        status = VTSessionSetProperty(encoder, kVTCompressionPropertyKey_DataRateLimits,
                                      (__bridge CFArrayRef)limit);
    }
    if (!status && strstr(argv[2], "slice16k")) {
        status = VTSessionSetProperty(encoder, kVTCompressionPropertyKey_MaxH264SliceBytes,
                                      (__bridge CFNumberRef)@(16 * 1024));
        printf("slice_limit_bytes=16384 property_status=%d\n", status);
    }
    if (!status) status = VTCompressionSessionPrepareToEncodeFrames(encoder);
    if (!status && (automatic || demand)) {
        for (NSString *key in @[(__bridge id)kVTCompressionPropertyKey_EncoderID,
                                (__bridge id)kVTCompressionPropertyKey_EnableLTR,
                                (__bridge id)kVTCompressionPropertyKey_RealTime,
                                (__bridge id)kVTCompressionPropertyKey_MaxKeyFrameInterval,
                                (__bridge id)kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration]) {
            CFTypeRef value = NULL;
            OSStatus read = VTSessionCopyProperty(encoder, (__bridge CFStringRef)key, NULL, &value);
            printf("readback %s status=%d value=%s\n", key.UTF8String, read,
                   value ? [(__bridge NSObject *)value description].UTF8String : "absent");
            if (scenario && settings[key] &&
                (read || !value || ![settings[key] isEqual:(__bridge id)value])) status = -1;
            if (value) CFRelease(value);
        }
    }
    CVPixelBufferRef pictures[4] = {};
    Packet packets[FrameCount] = {};
    FILE *file = argc >= 4 ? fopen(argv[3], "rb") : NULL;
    if (argc >= 4 && !file) status = -1;
    for (int i = 0; !file && i < 4 && !status; i++)
        if (!(pictures[i] = picture(width, height, i, NULL))) status = -1;
    for (int i = 0; i < FrameCount && !status; i++) {
        NSDictionary *request = nil;
        if (i == ForceIDR) request = @{(__bridge id)kVTEncodeFrameOptionKey_ForceKeyFrame:@YES};
        // Model receipt only of post-IDR tokens before the omitted samples.
        if (stale && i == AckAt - 1) {
            // Invalidate the old token epoch before its delayed feedback arrives.
            epoch++;
            request = @{(__bridge id)kVTEncodeFrameOptionKey_ForceKeyFrame:@YES};
        }
        if (acknowledge && i == feedbackAt) {
            status = VTCompressionSessionCompleteFrames(encoder,kCMTimeInvalid);
            if (status) break;
            int cutoff = stale ? AckAt - 1 : AckAt;
            if (scenario) {
                status = decodeRange(packets, ForceIDR, cutoff, false, NULL);
                if (status) break;
            }
            NSMutableArray *tokens = [NSMutableArray array];
            for (int j = ForceIDR; j < cutoff; j++) {
                NSNumber *token = ltrToken(packets[j].sample);
                if (token) [tokens addObject:token];
            }
            trustedReference = !lost && epoch == 0;
            printf("ack_tokens=%lu at=%d withheld=[%d,%d) force=%d eligible_tokens=%lu\n",
                   trustedReference ? (unsigned long)tokens.count : 0UL, i,
                   GapStart, Repair, !control, (unsigned long)tokens.count);
            if (!tokens.count) { status = -1; break; }
            if (trustedReference)
                request = @{(__bridge id)kVTEncodeFrameOptionKey_AcknowledgedLTRTokens:tokens};
        }
        if (scenario && i == Repair) {
            if (restart) {
                status = VTCompressionSessionCompleteFrames(encoder,kCMTimeInvalid);
                if (status) break;
                VTCompressionSessionInvalidate(encoder);
                CFRelease(encoder);
                encoder = NULL;
                status = VTCompressionSessionCreate(NULL, width, height, kCMVideoCodecType_H264,
                    (__bridge CFDictionaryRef)spec, NULL, NULL, encoded, NULL, &encoder);
                if (!status) status = VTSessionSetProperties(encoder, (__bridge CFDictionaryRef)settings);
                if (!status) status = VTCompressionSessionPrepareToEncodeFrames(encoder);
                if (status) break;
            }
            if (restart || [scenario isEqual:@"decoder-reset"]) trustedReference = false;
            full = !trustedReference || [scenario isEqual:@"full"];
            printf("scenario=%s trusted_reference=%d full=%d\n", argv[4], trustedReference, full);
        }
        // In auto-fallback only, ask VideoToolbox for an LTR repair without
        // any acknowledgments. Require its documented IDR fallback on output.
        if (full && !autoFallback && i == Repair)
            request = @{(__bridge id)kVTEncodeFrameOptionKey_ForceKeyFrame:@YES};
        else if (ltr && !control && i == Repair)
            request = @{(__bridge id)kVTEncodeFrameOptionKey_ForceLTRRefresh:@YES};
        CVPixelBufferRef input = file ? picture(width, height, i, file) : pictures[i % 4];
        if (!input) { status = -1; break; }
        status = VTCompressionSessionEncodeFrame(encoder, input, CMTimeMake(i,60), CMTimeMake(1,60),
            (__bridge CFDictionaryRef)request, &packets[i], NULL);
        if (file) CVPixelBufferRelease(input);
    }
    if (file) fclose(file);
    if (!status) status = VTCompressionSessionCompleteFrames(encoder,kCMTimeInvalid);
    if (encoder) {
        VTCompressionSessionInvalidate(encoder);
        CFRelease(encoder);
    }
    bool forcedIDR = false, repairIDR = false;
    unsigned outputs = 0, tokens = 0;
    for (int i = 0; i < FrameCount; i++) {
        if (!packets[i].sample) continue;
        bool idr = false;
        size_t slices = 0, maxSliceBytes = 0;
        if (!inspect(packets[i].sample, &idr, &slices, &maxSliceBytes) || packets[i].status) status = -1;
        if (i == ForceIDR) forcedIDR = idr;
        if (i == Repair) repairIDR = idr;
        if (stale && i == AckAt - 1 && !idr) status = -1;
        if (scenario && !full && i == Repair && idr) status = -1;
        if (acknowledge && i >= GapStart && i < Repair && idr) status = -1;
        if (idr || (ltr && i == Repair))
            printf("frame=%d idr=%d slices=%zu max_slice_bytes=%zu bytes=%zu\n", i, idr, slices, maxSliceBytes, CMSampleBufferGetTotalSampleSize(packets[i].sample));
        if (ltrToken(packets[i].sample)) tokens++;
        outputs++;
    }
    bool recovered = !status && forcedIDR && compareDecoder(packets, ForceIDR, false, false);
    if (ltr && !status) {
        bool cold = compareDecoder(packets, Repair, false, false);
        if (full && (!repairIDR || !cold)) {
            fprintf(stderr, "unsafe_full_repair idr=%d cold_start=%d\n", repairIDR, cold);
            recovered = false;
        }
    }
    if (acknowledge && !status) {
        if (!compareDecoder(packets, Repair, true, control)) recovered = false;
    }
    if (!recovered && !status) status = -1;
    printf("outputs=%u ltr_token_frames=%u force_idr=%d status=%d\n",outputs,tokens,forcedIDR,status);
    for (int i = 0; i < FrameCount; i++) if (packets[i].sample) CFRelease(packets[i].sample);
    for (int i = 0; i < 4; i++) if (pictures[i]) CFRelease(pictures[i]);
    return !(recovered && outputs == FrameCount);
}}
