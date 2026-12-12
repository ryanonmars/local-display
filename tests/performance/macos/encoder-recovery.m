// Offline hardware probe. See --help. Scalar metadata only; four synthetic buffers.
// clang -O2 -fobjc-arc -Wall -Wextra -Werror -framework Foundation -framework CoreMedia \
//   -framework CoreVideo -framework VideoToolbox encoder-recovery.m -o encoder-recovery
#import <Foundation/Foundation.h>
#import <VideoToolbox/VideoToolbox.h>

enum { FrameCount = 210, ForceIDR = 97, ForceUnacknowledgedLTR = 137 };
typedef struct { CMSampleBufferRef sample; OSStatus status; } Packet;

static void encoded(void *unused, void *source, OSStatus status, VTEncodeInfoFlags flags,
                    CMSampleBufferRef sample) {
    (void)unused;
    Packet *packet = source;
    packet->status = status;
    if (sample && !(flags & kVTEncodeInfo_FrameDropped)) packet->sample = (CMSampleBufferRef)CFRetain(sample);
}

static CVPixelBufferRef picture(int width, int height, int step) {
    CVPixelBufferRef pixel = NULL;
    NSDictionary *attributes = @{(__bridge id)kCVPixelBufferIOSurfacePropertiesKey: @{}};
    if (CVPixelBufferCreate(NULL, width, height, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                            (__bridge CFDictionaryRef)attributes, &pixel)) return NULL;
    if (CVPixelBufferLockBaseAddress(pixel, 0)) { CFRelease(pixel); return NULL; }
    for (size_t plane = 0; plane < 2; plane++) {
        size_t stride = CVPixelBufferGetBytesPerRowOfPlane(pixel, plane);
        uint8_t *dst = CVPixelBufferGetBaseAddressOfPlane(pixel, plane);
        for (size_t y = 0; y < CVPixelBufferGetHeightOfPlane(pixel, plane); y++) {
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

static OSStatus decodeRange(Packet *packets, int first, int compareAt, CVPixelBufferRef *images) {
    if (!packets[first].sample) return kVTVideoDecoderBadDataErr;
    VTDecompressionSessionRef decoder = NULL;
    NSDictionary *spec = @{(__bridge id)kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder: @YES};
    NSDictionary *attrs = @{(__bridge id)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange)};
    OSStatus status = VTDecompressionSessionCreate(NULL, CMSampleBufferGetFormatDescription(packets[first].sample),
        (__bridge CFDictionaryRef)spec, (__bridge CFDictionaryRef)attrs, NULL, &decoder);
    if (status) return status;
    for (int i = first; !status && i < compareAt + RecoveryPictures; i++) {
        if (!packets[i].sample) { status = kVTVideoDecoderBadDataErr; break; }
        status = VTDecompressionSessionDecodeFrameWithOutputHandler(decoder, packets[i].sample, 0, NULL,
            ^(OSStatus err, VTDecodeInfoFlags flags, CVImageBufferRef image, CMTime pts, CMTime duration) {
                (void)duration;
                if (err || !image || (flags & kVTDecodeInfo_FrameDropped)) return;
                int64_t index = CMTimeConvertScale(pts, 60, kCMTimeRoundingMethod_Default).value - compareAt;
                if (index >= 0 && index < RecoveryPictures && !images[index])
                    images[index] = CVPixelBufferRetain(image);
            });
    }
    if (!status) status = VTDecompressionSessionFinishDelayedFrames(decoder);
    if (!status) status = VTDecompressionSessionWaitForAsynchronousFrames(decoder);
    VTDecompressionSessionInvalidate(decoder);
    CFRelease(decoder);
    return status;
}

static bool restartDecoder(Packet *packets, int start) {
    CVPixelBufferRef intact[RecoveryPictures] = {}, cold[RecoveryPictures] = {};
    OSStatus referenceStatus = decodeRange(packets, 0, start, intact);
    OSStatus coldStatus = decodeRange(packets, start, start, cold);
    unsigned outputs = 0, matches = 0;
    for (int i = 0; i < RecoveryPictures; i++) {
        outputs += cold[i] != NULL;
        matches += sameImage(intact[i], cold[i]);
        if (cold[i]) CVPixelBufferRelease(cold[i]);
        if (intact[i]) CVPixelBufferRelease(intact[i]);
    }
    printf("cold_start=%d outputs=%u pixel_matches=%u of %d status=%d reference_status=%d\n",
           start, outputs, matches, RecoveryPictures, coldStatus, referenceStatus);
    return !referenceStatus && !coldStatus && matches == RecoveryPictures;
}

int main(int argc, const char *argv[]) { @autoreleasepool {
    if (argc != 3 || (strcmp(argv[1], "1080") && strcmp(argv[1], "1440") && strcmp(argv[1], "2048")) ||
        (strcmp(argv[2], "ordinary") && strcmp(argv[2], "sparse") && strcmp(argv[2], "auto") && strcmp(argv[2], "demand") && strcmp(argv[2], "cap100") && strcmp(argv[2], "cap100x2") &&
         strcmp(argv[2], "slice16k") &&
         strcmp(argv[2], "lowlat") && strcmp(argv[2], "lowlat-slice16k") && strcmp(argv[2], "lowlat-ltr"))) {
        fprintf(stderr, "Usage: encoder-recovery 1080|1440|2048 ordinary|sparse|auto|demand|cap100|cap100x2|slice16k|lowlat|lowlat-slice16k|lowlat-ltr\n");
        return 2;
    }
    int height = atoi(argv[1]), width = height == 2048 ? 2732 : height * 16 / 9;
    bool automatic = !strcmp(argv[2], "auto");
    bool demand = !strcmp(argv[2], "demand");
    bool sparse = automatic || demand || !strcmp(argv[2], "sparse");
    bool ltr = !strcmp(argv[2], "lowlat-ltr");
    bool low = !strncmp(argv[2], "lowlat", 6);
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
        for (NSString *key in @[(__bridge id)kVTCompressionPropertyKey_MaxKeyFrameInterval,
                                (__bridge id)kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration]) {
            CFTypeRef value = NULL;
            OSStatus read = VTSessionCopyProperty(encoder, (__bridge CFStringRef)key, NULL, &value);
            printf("readback %s status=%d value=%s\n", key.UTF8String, read,
                   value ? [(__bridge NSObject *)value description].UTF8String : "absent");
            if (value) CFRelease(value);
        }
    }
    CVPixelBufferRef pictures[4] = {};
    Packet packets[FrameCount] = {};
    for (int i = 0; i < 4 && !status; i++) if (!(pictures[i] = picture(width,height,i))) status = -1;
    for (int i = 0; i < FrameCount && !status; i++) {
        NSDictionary *request = nil;
        if (i == ForceIDR) request = @{(__bridge id)kVTEncodeFrameOptionKey_ForceKeyFrame:@YES};
        if (ltr && i == ForceUnacknowledgedLTR)
            request = @{(__bridge id)kVTEncodeFrameOptionKey_ForceLTRRefresh:@YES};
        status = VTCompressionSessionEncodeFrame(encoder, pictures[i % 4], CMTimeMake(i,60), CMTimeMake(1,60),
            (__bridge CFDictionaryRef)request, &packets[i], NULL);
    }
    if (!status) status = VTCompressionSessionCompleteFrames(encoder,kCMTimeInvalid);
    VTCompressionSessionInvalidate(encoder);
    CFRelease(encoder);
    bool forcedIDR = false;
    unsigned outputs = 0, tokens = 0;
    for (int i = 0; i < FrameCount; i++) {
        if (!packets[i].sample) continue;
        bool idr = false;
        size_t slices = 0, maxSliceBytes = 0;
        if (!inspect(packets[i].sample, &idr, &slices, &maxSliceBytes) || packets[i].status) status = -1;
        if (i == ForceIDR) forcedIDR = idr;
        if (idr || (ltr && i == ForceUnacknowledgedLTR))
            printf("frame=%d idr=%d slices=%zu max_slice_bytes=%zu bytes=%zu\n", i, idr, slices, maxSliceBytes, CMSampleBufferGetTotalSampleSize(packets[i].sample));
        NSDictionary *attachment = [(__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(packets[i].sample,false) firstObject];
        if (attachment[(__bridge id)kVTSampleAttachmentKey_RequireLTRAcknowledgementToken] ||
            CMGetAttachment(packets[i].sample,kVTSampleAttachmentKey_RequireLTRAcknowledgementToken,NULL)) tokens++;
        outputs++;
    }
    bool recovered = !status && forcedIDR && restartDecoder(packets, ForceIDR);
    if (ltr && !status) (void)restartDecoder(packets, ForceUnacknowledgedLTR);
    printf("outputs=%u ltr_token_frames=%u force_idr=%d status=%d\n",outputs,tokens,forcedIDR,status);
    for (int i = 0; i < FrameCount; i++) if (packets[i].sample) CFRelease(packets[i].sample);
    for (int i = 0; i < 4; i++) if (pictures[i]) CFRelease(pictures[i]);
    return !(recovered && outputs == FrameCount);
}}
