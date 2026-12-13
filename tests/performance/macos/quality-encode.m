// Encode a deterministic file of full-range NV12 reference frames. Quality
// runs preserve every input; no real-time throughput is inferred from them.
#import <Foundation/Foundation.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <VideoToolbox/VideoToolbox.h>
#include <math.h>
enum { FPS = 60 };
#import "benchmark_encoder.h"

typedef struct {
    CMSampleBufferRef sample;
    dispatch_semaphore_t ready;
} Frame;

static void encoded(void *context, void *source, OSStatus status,
                    VTEncodeInfoFlags flags, CMSampleBufferRef sample) {
    (void)context;
    Frame *frame = source;
    if (!status && sample && !(flags & kVTEncodeInfo_FrameDropped)) {
        frame->sample = (CMSampleBufferRef)CFRetain(sample);
    }
    dispatch_semaphore_signal(frame->ready);
}

static bool write_nal(FILE *output, const uint8_t *nal, size_t length) {
    const uint8_t start[] = {0, 0, 0, 1};
    return fwrite(start, 1, sizeof(start), output) == sizeof(start) &&
           fwrite(nal, 1, length, output) == length;
}

// Elementary streams for offline scoring only. Never send these through
// the application's H.264 session or infer restartability from a CRA.
static bool save_annex_b(FILE *output, CMSampleBufferRef sample, bool sync, CMVideoCodecType codec) {
    CMFormatDescriptionRef format = CMSampleBufferGetFormatDescription(sample);
    if (!format || CMFormatDescriptionGetMediaSubType(format) != codec) return false;
    bool hevc = codec == kCMVideoCodecType_HEVC;
    OSStatus (*parameter)(CMFormatDescriptionRef, size_t, const uint8_t **, size_t *, size_t *, int *) =
        hevc ? CMVideoFormatDescriptionGetHEVCParameterSetAtIndex
             : CMVideoFormatDescriptionGetH264ParameterSetAtIndex;
    size_t sets = 0;
    int nalLength = 0;
    if (parameter(format, 0, NULL, NULL, &sets, &nalLength) || nalLength != 4 ||
        sets < (hevc ? 3u : 2u)) return false;
    if (sync) {
        for (size_t i = 0; i < sets; i++) {
            const uint8_t *set; size_t size;
            if (parameter(format, i, &set, &size, NULL, NULL) ||
                !write_nal(output, set, size)) return false;
        }
    }
    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sample);
    size_t size = CMBlockBufferGetDataLength(block);
    NSMutableData *copy = [NSMutableData dataWithLength:size];
    if (CMBlockBufferCopyDataBytes(block, 0, size, copy.mutableBytes)) return false;
    const uint8_t *bytes = copy.bytes;
    int accessPoint = -1;
    for (size_t i = 0; i < size;) {
        if (size - i < 4) return false;
        uint32_t length;
        memcpy(&length, bytes + i, 4);
        length = CFSwapInt32BigToHost(length);
        i += 4;
        if (length < (hevc ? 2u : 1u) || size - i < length || !write_nal(output, bytes + i, length)) return false;
        int type = hevc ? (bytes[i] >> 1) & 63 : bytes[i] & 31;
        if (hevc ? (type >= 16 && type <= 21) : type == 5) accessPoint = type;
        i += length;
    }
    if (sync) {
        fprintf(stderr, "sync codec=%s access_point_nal=%d\n", hevc ? "hevc" : "h264", accessPoint);
        if (accessPoint < 0) return false;
    }
    return true;
}

static CVPixelBufferRef read_source(FILE *file, int width, int height) {
    CVPixelBufferRef buffer = NULL;
    if (CVPixelBufferCreate(NULL, width, height, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                            (__bridge CFDictionaryRef)source_attributes(), &buffer)) return NULL;
    if (CVPixelBufferLockBaseAddress(buffer, 0)) { CVPixelBufferRelease(buffer); return NULL; }
    bool ok = true;
    for (size_t p = 0; p < 2; p++) {
        uint8_t *base = CVPixelBufferGetBaseAddressOfPlane(buffer, p);
        size_t stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, p);
        for (size_t y = 0; y < CVPixelBufferGetHeightOfPlane(buffer, p); y++) {
            if (fread(base + y * stride, 1, width, file) != (size_t)width) { ok = false; break; }
        }
    }
    CVPixelBufferUnlockBaseAddress(buffer, 0);
    if (!ok) { CVPixelBufferRelease(buffer); return NULL; }
    return buffer;
}

static bool consume(Frame *frame, int i, int timeScale, FILE *output, CMVideoCodecType codec) {
    if (dispatch_semaphore_wait(frame->ready, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC))) return false;
    CMSampleBufferRef sample = frame->sample;
    if (!sample) return false;
    frame->sample = NULL;
    NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
    bool sync = ![attachments.firstObject[(__bridge NSString *)kCMSampleAttachmentKey_NotSync] boolValue];
    bool ok = CMTimeCompare(CMSampleBufferGetPresentationTimeStamp(sample), CMTimeMake(i, timeScale)) == 0 &&
              save_annex_b(output, sample, sync, codec);
    if (ok) printf("%d,%d,%zu\n", i, sync, CMSampleBufferGetTotalSampleSize(sample));
    CFRelease(sample);
    return ok;
}

int main(int argc, const char **argv) { @autoreleasepool {
    if (argc != 9 && argc != 10) {
        fprintf(stderr, "Usage: quality-encode HEIGHT FRAMES TARGET_BPS WINDOW_MS PEAK_MULTIPLE stock|offline|sparse|demand|demand-step|lowlat|vbv|speed|double-clock|hevc|hevc-offline|hevc-demand INPUT.nv12 OUTPUT [REPEATS]\n");
        return 2;
    }
    int h = atoi(argv[1]), w = h == 2048 ? 2732 : h * 16 / 9, count = atoi(argv[2]), bps = atoi(argv[3]);
    double window = atof(argv[4]) / 1000, peak = atof(argv[5]);
    BenchmarkRateControl policy = BenchmarkAverage;
    bool hevcDemand = !strcmp(argv[6], "hevc-demand");
    bool hevc = hevcDemand || !strcmp(argv[6], "hevc") || !strcmp(argv[6], "hevc-offline");
    CMVideoCodecType codec = hevc ? kCMVideoCodecType_HEVC : kCMVideoCodecType_H264;
    // Change only the encoder-local clock and matching rate budget. The
    // quality harness still measures one picture per 1/60 s of real content.
    bool fastClock = !strcmp(argv[6], "double-clock");
    bool step = !strcmp(argv[6], "demand-step");
    bool demand = hevcDemand || step || !strcmp(argv[6], "demand");
    bool sparse = !strcmp(argv[6], "sparse");
    int timeScale = fastClock ? FPS * 2 : FPS;
    if (!strcmp(argv[6], "lowlat")) policy = BenchmarkLowLatency;
    else if (!strcmp(argv[6], "vbv")) policy = BenchmarkVBV;
    else if (demand || sparse || !strcmp(argv[6], "offline") || !strcmp(argv[6], "hevc-offline")) policy = BenchmarkOffline;
    else if (!strcmp(argv[6], "speed")) policy = BenchmarkSpeed;
    else if (!hevc && !fastClock && strcmp(argv[6], "stock")) return 2;
    if ((h != 720 && h != 1080 && h != 1440 && h != 2048) || count < 60 || count > 900 || bps < 1000000 ||
        bps > 100000000 || !isfinite(window) || window < 0 || window > 2 ||
        !isfinite(peak) || peak < 1 || peak > 5) return 2;
    int repeats = argc == 10 ? atoi(argv[9]) : 1;
    if (repeats < 1 || repeats > 20000 / count || (step && repeats != 4)) return 2;
    FILE *file = fopen(argv[7], "rb");
    FILE *output = fopen(argv[8], "wx");
    if (!file || !output) {
        perror("quality fixture");
        if (file) fclose(file);
        if (output) fclose(output);
        return 1;
    }
    // Keep output ordered and bounded even across a multi-minute GOP.
    // Never drain, reconfigure or reset timestamps at a reference wrap.
    enum { Depth = 4 };
    Frame frames[Depth] = {0};
    for (int i = 0; i < Depth; i++) frames[i].ready = dispatch_semaphore_create(0);
    VTCompressionSessionRef session = NULL;
    int countLimit = demand ? 300 * FPS : sparse ? 60 * FPS : FPS;
    OSStatus status = make_test_encoder(codec, w, h, bps, countLimit, demand ? 0 : countLimit / (double)FPS,
                                       FPS, window, peak, policy, encoded,
                                       NULL, &session, NULL);
    bool ok = !status;
    int total = count * repeats;
    puts("frame,key,bytes");
    for (int i = 0; ok && i < total; i++) { @autoreleasepool {
        Frame *slot = &frames[i % Depth];
        if (i >= Depth && !consume(slot, i - Depth, timeScale, output, codec)) { ok = false; break; }
        if (i && !(i % count) && (fgetc(file) != EOF || ferror(file) || fseek(file, 0, SEEK_SET))) {
            ok = false; break;
        }
        // Four identical loops in one session. Compare against "demand" x4.
        // No drain or IDR at transitions. Score emitted bytes independently.
        if (step && (i == count || i == 3 * count)) {
            NSNumber *target = @(i == count ? bps * 3 / 4 : bps);
            CFStringRef key = kVTCompressionPropertyKey_AverageBitRate;
            status = VTSessionSetProperty(session, key, (__bridge CFNumberRef)target);
            fprintf(stderr, "rate_step frame=%d bps=%d status=%d\n", i, target.intValue, status);
            if (status || !benchmark_readback(session, key, (__bridge CFTypeRef)target)) {
                ok = false; break;
            }
        }
        CVPixelBufferRef buffer = read_source(file, w, h);
        if (!buffer) { ok = false; break; }
        NSDictionary *options = policy == BenchmarkLowLatency && i % FPS == 0 ?
            @{(__bridge NSString *)kVTEncodeFrameOptionKey_ForceKeyFrame: @YES} : nil;
        status = VTCompressionSessionEncodeFrame(session, buffer, CMTimeMake(i, timeScale), CMTimeMake(1, timeScale),
            (__bridge CFDictionaryRef)options, slot, NULL);
        CVPixelBufferRelease(buffer);
        ok = status == noErr;
    } }
    if (session) {
        OSStatus drain = VTCompressionSessionCompleteFrames(session, kCMTimeInvalid);
        if (!status) status = drain;
        VTCompressionSessionInvalidate(session);
        CFRelease(session);
    }
    ok = ok && !status && fgetc(file) == EOF && !ferror(file);
    for (int i = total - Depth; ok && i < total; i++) { @autoreleasepool {
        ok = consume(&frames[i % Depth], i, timeScale, output, codec);
    } }
    for (int i = 0; i < Depth; i++) if (frames[i].sample) CFRelease(frames[i].sample);
    fclose(file);
    if (fclose(output)) ok = false;
    if (!ok) fprintf(stderr, "Incomplete quality fixture or VideoToolbox failure (status %d).\n", (int)status);
    return ok ? 0 : 1;
} }
