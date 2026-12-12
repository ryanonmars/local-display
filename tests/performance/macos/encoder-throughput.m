// Build with xcrun clang -O2 -fobjc-arc -Wall -Wextra -Werror \
//   -framework Foundation -framework CoreMedia -framework CoreVideo \
//   -framework VideoToolbox encoder-throughput.m -o encoder-throughput
// For the fresh-session native iPad comparison, see native-capacity.py.
#import <Foundation/Foundation.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <VideoToolbox/VideoToolbox.h>

#include <errno.h>
#include <math.h>
#include <pthread.h>
#include <stdbool.h>
#include <string.h>
#include <time.h>

enum { FPS = 60, SourceCount = 16, WarmupFrames = 60 };

typedef struct {
    uint64_t deadline;
    uint64_t start;
    uint64_t call_ns;
    uint64_t output;
    size_t bytes;
    bool keyframe;
    bool full;
    uint32_t in_flight;
} FrameSample;

typedef struct {
    pthread_mutex_t lock;
    pthread_cond_t changed;
    uint32_t in_flight;
    bool callback_failed;
    CMVideoCodecType codec;
    int width, height;
    bool format_verified;
} OutputState;

typedef struct {
    int source_hz;
    int expected_hz;
    bool host_pts;
    bool paced;
} ClockPolicy;

static uint64_t now_ns(void) {
    return clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
}

static void encoded(void *context, void *source, OSStatus status,
                    VTEncodeInfoFlags flags, CMSampleBufferRef sample) {
    uint64_t ended = now_ns();
    OutputState *state = context;
    FrameSample *frame = source;
    pthread_mutex_lock(&state->lock);
    frame->output = ended;
    if (status == noErr && (flags & kVTEncodeInfo_FrameDropped) == 0 &&
        sample != NULL && CMSampleBufferDataIsReady(sample)) {
        frame->bytes = CMSampleBufferGetTotalSampleSize(sample);
        CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sample, false);
        NSDictionary *attachment = [(__bridge NSArray *)attachments firstObject];
        frame->keyframe = ![attachment[(__bridge NSString *)kCMSampleAttachmentKey_NotSync] boolValue];
        // Validate the actual output once. Padded coded widths alone do not
        // establish the visible width of a 2732-pixel desktop.
        if (!state->format_verified) {
            CMFormatDescriptionRef format = CMSampleBufferGetFormatDescription(sample);
            if (format && CMFormatDescriptionGetMediaSubType(format) == state->codec) {
                CGSize size = CMVideoFormatDescriptionGetPresentationDimensions(format, false, true);
                size_t sets = 0;
                OSStatus result = state->codec == kCMVideoCodecType_HEVC
                    ? CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(format, 0, NULL, NULL, &sets, NULL)
                    : CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, 0, NULL, NULL, &sets, NULL);
                state->format_verified = !result && sets && size.width == state->width && size.height == state->height;
                if (!state->format_verified) {
                    fprintf(stderr, "Unexpected encoder output %.0fx%.0f (%zu parameter sets).\n",
                            size.width, size.height, sets);
                }
            }
            state->callback_failed |= !state->format_verified;
        }
    }
    state->callback_failed |= status != noErr;
    state->in_flight--;
    pthread_cond_signal(&state->changed);
    pthread_mutex_unlock(&state->lock);
}

#import "benchmark_encoder.h"

// Immutable synthetic motion. Preparing it before measurement avoids timing source generation,
// disk I/O, and a decoder. The pixels are identical across depth runs at a given resolution.
static uint8_t textured_luma(int x, int y, int step) {
    // Stationary, high-detail background and a moving strip. A sync sample
    // must represent the whole textured surface, while deltas can reuse it.
    uint32_t v = (uint32_t)x * 0x9e3779b9u ^ (uint32_t)y * 0x85ebca6bu;
    v ^= v >> 16;
    v *= 0x7feb352du;
    v ^= v >> 15;
    if ((x + step * 11) % 512 < 28) {
        return (uint8_t)(210 + ((x ^ y) & 15));
    }
    return (uint8_t)(48 + ((v >> 25) & 95) + (x / 64 + y / 32) % 5 * 10);
}

static CVPixelBufferRef make_source(int width, int height, int step, bool textured) {
    CVPixelBufferRef buffer = NULL;
    CVReturn result = CVPixelBufferCreate(kCFAllocatorDefault, (size_t)width, (size_t)height,
        kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
        (__bridge CFDictionaryRef)source_attributes(), &buffer);
    if (result != kCVReturnSuccess) {
        return NULL;
    }
    if (CVPixelBufferGetIOSurface(buffer) == NULL ||
        CVPixelBufferLockBaseAddress(buffer, 0) != kCVReturnSuccess) {
        CVPixelBufferRelease(buffer);
        return NULL;
    }
    for (size_t plane = 0; plane < 2; plane++) {
        uint8_t *base = CVPixelBufferGetBaseAddressOfPlane(buffer, plane);
        size_t stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, plane);
        int rows = (int)CVPixelBufferGetHeightOfPlane(buffer, plane);
        for (int y = 0; y < rows; y++) {
            uint8_t *row = base + (size_t)y * stride;
            for (int x = 0; x < width; x++) {
                int position = x + 11 * step + y / 2;
                if (plane == 0) {
                    if (textured) {
                        row[x] = textured_luma(x, y, step);
                        continue;
                    }
                    int background = 34 + (x / 63 + y / 31) % 6 * 27;
                    int moving = 38 + (position % 241) * 3 / 4;
                    row[x] = (uint8_t)((position / 123 % 5 < 2 ? moving : background) +
                                       ((x ^ y) & 15));
                } else {
                    row[x] = (uint8_t)(102 + (position / 127 + y / 59 + x % 2) % 4 * 14);
                }
            }
        }
    }
    CVPixelBufferUnlockBaseAddress(buffer, 0);
    return buffer;
}

static bool submit(VTCompressionSessionRef session, CVPixelBufferRef *sources, FrameSample *samples,
                   size_t count, uint32_t depth, ClockPolicy clock, OutputState *state) {
    uint64_t epoch = now_ns();
    for (size_t index = 0; index < count; index++) {
        FrameSample *frame = &samples[index];
        if (clock.paced) {
            frame->deadline = epoch + index * NSEC_PER_SEC / clock.source_hz;
            uint64_t now;
            while ((now = now_ns()) < frame->deadline) {
                uint64_t left = frame->deadline - now;
                nanosleep(&(struct timespec){.tv_sec = left / NSEC_PER_SEC,
                                             .tv_nsec = left % NSEC_PER_SEC}, NULL);
            }
        }
        pthread_mutex_lock(&state->lock);
        // Missed raw source slots can be skipped before encoding. Never submit
        // stale fixture frames in a burst to manufacture an on-time average.
        if (clock.paced && !state->callback_failed &&
            (state->in_flight >= depth || now_ns() - frame->deadline >= NSEC_PER_SEC / clock.source_hz)) {
            frame->full = state->in_flight >= depth;
            pthread_mutex_unlock(&state->lock);
            continue;
        }
        int wait_status = 0;
        while (state->in_flight >= depth && !state->callback_failed && wait_status == 0) {
            wait_status = pthread_cond_timedwait_relative_np(
                &state->changed, &state->lock, &(struct timespec){.tv_sec = 5});
        }
        if (wait_status != 0 || state->callback_failed) {
            pthread_mutex_unlock(&state->lock);
            fprintf(stderr, "Encoder stopped returning callbacks at frame %zu (wait status %d).\n",
                    index, wait_status);
            return false;
        }
        frame->in_flight = ++state->in_flight;
        frame->start = now_ns();
        pthread_mutex_unlock(&state->lock);
        // Host PTS follows real admission jitter, matching the time scale
        // of a live source without introducing capture or display work.
        CMTime pts = clock.host_pts ? CMTimeMake((int64_t)frame->start, NSEC_PER_SEC)
                                    : CMTimeMake((int64_t)index, clock.source_hz);
        OSStatus status = VTCompressionSessionEncodeFrame(session, sources[index % SourceCount],
            pts, CMTimeMake(1, clock.source_hz), NULL, frame, NULL);
        frame->call_ns = now_ns() - frame->start;
        if (status != noErr) {
            fprintf(stderr, "VideoToolbox submission failed at frame %zu (status %d).\n", index, (int)status);
            return false;
        }
    }
    OSStatus status = VTCompressionSessionCompleteFrames(session, kCMTimeInvalid);
    if (status != noErr) {
        fprintf(stderr, "VideoToolbox could not finish outstanding frames (status %d).\n", (int)status);
        return false;
    }
    pthread_mutex_lock(&state->lock);
    bool success = !state->callback_failed && state->in_flight == 0;
    pthread_mutex_unlock(&state->lock);
    if (!success) {
        fprintf(stderr, "VideoToolbox finished with failed or missing callbacks.\n");
    }
    return success;
}

static int compare_ns(const void *left, const void *right) {
    uint64_t a = *(const uint64_t *)left;
    uint64_t b = *(const uint64_t *)right;
    return (a > b) - (a < b);
}

static void print_percentiles(const char *field, uint64_t *values, size_t count) {
    if (count == 0) {
        printf(" %s=unavailable", field);
        return;
    }
    qsort(values, count, sizeof(*values), compare_ns);
    double sum_ns = 0;
    for (size_t i = 0; i < count; i++) {
        sum_ns += (double)values[i];
    }
    printf(" %s_mean/p50/p95/p99/max_ms=%.3f/%.3f/%.3f/%.3f/%.3f", field,
           sum_ns / (double)count / 1e6,
           values[(size_t)ceil((double)count * .50) - 1] / 1e6,
           values[(size_t)ceil((double)count * .95) - 1] / 1e6,
           values[(size_t)ceil((double)count * .99) - 1] / 1e6,
           values[count - 1] / 1e6);
}

static bool report(const FrameSample *samples, size_t count, uint64_t warmup_end, bool hardware_confirmed,
                   int source_hz) {
    uint64_t *timings = calloc(count * 4, sizeof(*timings));
    if (timings == NULL) {
        return false;
    }
    uint64_t *call = timings, *latency = timings + count, *completed = timings + count * 2;
    uint64_t *age = timings + count * 3;
    bool paced = samples[0].deadline != 0;
    size_t submitted = 0, output = 0, full = 0, sync = 0, largest = 0;
    uint64_t last_output = warmup_end;
    size_t bytes = 0;
    uint32_t peak = 0;
    uint64_t occupancy = 0;
    for (size_t i = 0; i < count; i++) {
        const FrameSample *frame = &samples[i];
        if (frame->start == 0) { full += frame->full; continue; }
        call[submitted++] = frame->call_ns;
        occupancy += frame->in_flight;
        peak = MAX(peak, frame->in_flight);
        last_output = MAX(last_output, frame->output);
        if (frame->bytes == 0) {
            continue;
        }
        bytes += frame->bytes;
        sync += frame->keyframe;
        largest = MAX(largest, frame->bytes);
        completed[output] = frame->output;
        if (paced) { age[output] = frame->output - frame->deadline; }
        latency[output++] = frame->output - frame->start;
    }
    double elapsed = paced
        ? (MAX(last_output, samples[count - 1].deadline + NSEC_PER_SEC / source_hz) - samples[0].deadline) / 1e9
        : (last_output - warmup_end) / 1e9;
    bool success = output != 0 && elapsed > 0;
    if (success) {
        printf("hardware=%s source=synthetic_nv12 mode=%s measured=%zu source_skipped=%zu completed=%zu encoder_dropped=%zu"
               " output_fps=%.2f bitrate_at_60fps_mbps=%.2f in_flight_at_submit_mean=%.2f in_flight_peak=%u",
               hardware_confirmed ? "true" : "required_readback_unavailable",
               paced ? "paced" : "unpaced", count, count - submitted, output, submitted - output, output / elapsed, (double)bytes * 8 * FPS / (count * 1e6),
               (double)occupancy / (double)submitted, peak);
        printf(" skipped_full=%zu skipped_late_only=%zu sync_samples=%zu peak_bytes=%zu",
               full, count - submitted - full, sync, largest);
        printf(" bitrate_per_source_second_mbps=%.2f", (double)bytes * 8 * source_hz / (count * 1e6));
        print_percentiles("submit_call", call, submitted);
        if (paced) { print_percentiles("source_deadline_to_callback", age, output); }
        print_percentiles("submit_to_callback", latency, output);
        qsort(completed, output, sizeof(*completed), compare_ns);
        for (size_t i = output - 1; i > 0; i--) {
            completed[i] -= completed[i - 1];
        }
        print_percentiles("successive_output_gap", completed + 1, output - 1);
        putchar('\n');
    } else {
        fprintf(stderr, "VideoToolbox produced no measurable output.\n");
    }
    free(timings);
    return success;
}

// Write after the run so tracing does not introduce per-frame disk I/O.
static bool save_trace(const char *path, const FrameSample *samples, size_t count) {
    FILE *file = fopen(path, "wx");
    if (file == NULL) {
        perror(path);
        return false;
    }
    bool ok = fprintf(file, "input_index,warmup,deadline_ns,start_ns,output_ns,bytes,keyframe\n") > 0;
    for (size_t i = 0; ok && i < count; i++) {
        const FrameSample *f = &samples[i];
        ok = fprintf(file, "%zu,%d,%llu,%llu,%llu,%zu,%d\n", i, i < WarmupFrames,
                     f->deadline, f->start, f->output, f->bytes, f->keyframe) > 0;
    }
    return fclose(file) == 0 && ok;
}

static bool run(int width, int height, uint32_t depth, size_t count, ClockPolicy clock,
                int gop, const char *rate, BenchmarkRateControl policy, const char *trace, bool textured,
                CMVideoCodecType codec, int bitrate) {
    OutputState state = {.lock = PTHREAD_MUTEX_INITIALIZER, .changed = PTHREAD_COND_INITIALIZER,
                         .codec = codec, .width = width, .height = height};
    CVPixelBufferRef sources[SourceCount] = {0};
    VTCompressionSessionRef session = NULL;
    FrameSample *samples = calloc(count + WarmupFrames, sizeof(*samples));
    bool success = false;
    if (samples == NULL) {
        goto cleanup;
    }
    for (int i = 0; i < SourceCount; i++) {
        sources[i] = make_source(width, height, i, textured);
        if (sources[i] == NULL) {
            fprintf(stderr, "Could not allocate IOSurface-backed NV12 inputs.\n");
            goto cleanup;
        }
    }
    bool hardware_confirmed = false;
    OSStatus status = make_test_encoder(codec, width, height, bitrate, gop, gop / (double)FPS, clock.expected_hz,
        !strcmp(rate, "cap100ms") ? 0.1 : 0, 1.5, policy, encoded, &state, &session, &hardware_confirmed);
    if (status != noErr) {
        fprintf(stderr, "VideoToolbox setup failed (status %d).\n", (int)status);
        goto cleanup;
    }
    if (submit(session, sources, samples, count + WarmupFrames, depth, clock, &state) && state.format_verified) {
        printf("width=%d height=%d target_fps=%d target_bitrate=%d max_in_flight=%u gop_frames=%d rate=%s texture=%s codec=%s ",
               width, height, FPS, bitrate, depth, gop, rate,
               textured ? "detailed" : "original", codec == kCMVideoCodecType_HEVC ? "hevc" : "h264");
        printf("source_hz=%d expected_hz=%d pts=%s ", clock.source_hz, clock.expected_hz,
               clock.host_pts ? "host" : "fixed");
        success = report(samples + WarmupFrames, count, samples[WarmupFrames - 1].output,
                         hardware_confirmed, clock.source_hz);
        if (success && trace != NULL) {
            success = save_trace(trace, samples, count + WarmupFrames);
        }
    }
cleanup:
    if (session != NULL) {
        VTCompressionSessionInvalidate(session);
        CFRelease(session);
    }
    for (int i = 0; i < SourceCount; i++) {
        if (sources[i] != NULL) {
            CVPixelBufferRelease(sources[i]);
        }
    }
    free(samples);
    pthread_cond_destroy(&state.changed);
    pthread_mutex_destroy(&state.lock);
    return success;
}

static long option(const char *input, long min, long max) {
    char *end = NULL;
    errno = 0;
    long value = strtol(input, &end, 10);
    return errno == 0 && input != end && *end == '\0' && value >= min && value <= max ? value : 0;
}

static int usage(void) {
    fprintf(stderr, "Usage: encoder-throughput [--codec h264|hevc] [--bitrate BPS] [--width EVEN_PIXELS] "
            "[--source-hz 30|60] [--expected-hz 30|60|omit] [--pts fixed|host] "
            "720|1080|1200|1440|1536|2048 DEPTH [MEASURED_FRAMES [paced|unpaced|paced-texture|unpaced-texture "
            "[GOP_FRAMES [average|cap100ms|lowlat|speed|max60|offline|delay2|power-off [TRACE.csv]]]]]\n");
    return 2;
}

int main(int argc, const char *argv[]) {
    @autoreleasepool {
        int width = 0, bitrate = 0;
        ClockPolicy clock = {.source_hz = FPS, .expected_hz = FPS};
        CMVideoCodecType codec = kCMVideoCodecType_H264;
        while (argc > 2 && !strncmp(argv[1], "--", 2)) {
            if (!strcmp(argv[1], "--codec")) {
                if (!strcmp(argv[2], "hevc")) codec = kCMVideoCodecType_HEVC;
                else if (!strcmp(argv[2], "h264")) codec = kCMVideoCodecType_H264;
                else return usage();
            } else if (!strcmp(argv[1], "--bitrate")) {
                bitrate = (int)option(argv[2], 1000000, 100000000);
                if (!bitrate) return usage();
            } else if (!strcmp(argv[1], "--width")) {
                width = (int)option(argv[2], 1280, 3840);
                if (!width || width % 2) return usage();
            } else if (!strcmp(argv[1], "--source-hz")) {
                clock.source_hz = (int)option(argv[2], 30, 60);
                if (clock.source_hz != 30 && clock.source_hz != 60) return usage();
            } else if (!strcmp(argv[1], "--expected-hz")) {
                clock.expected_hz = (int)option(argv[2], 30, 60);
                if (clock.expected_hz != 30 && clock.expected_hz != 60 && strcmp(argv[2], "omit")) return usage();
            } else if (!strcmp(argv[1], "--pts")) {
                clock.host_pts = !strcmp(argv[2], "host");
                if (!clock.host_pts && strcmp(argv[2], "fixed")) return usage();
            } else return usage();
            argc -= 2;
            argv += 2;
        }
        int height = argc > 1 ? (int)option(argv[1], 720, 2048) : 0;
        if (!width) {
            if (height == 2048) width = 2732;
            else if (height == 1200 || height == 1536) width = height * 4 / 3;
            else width = height * 16 / 9;
        }
        if (!bitrate) bitrate = MIN(48000000, MAX(2000000, width * height * FPS / 10));
        uint32_t depth = argc > 2 ? (uint32_t)option(argv[2], 1, 8) : 0;
        size_t count = argc > 3 ? (size_t)option(argv[3], 120, 3600) : 240;
        int gop = argc > 5 ? (int)option(argv[5], 1, 600) : FPS;
        const char *rate = argc > 6 ? argv[6] : "average";
        BenchmarkRateControl policy = BenchmarkAverage;
        if (!strcmp(rate, "lowlat")) policy = BenchmarkLowLatency;
        else if (!strcmp(rate, "speed")) policy = BenchmarkSpeed;
        else if (!strcmp(rate, "max60")) policy = BenchmarkMax60;
        else if (!strcmp(rate, "offline")) policy = BenchmarkOffline;
        else if (!strcmp(rate, "delay2")) policy = BenchmarkDelay2;
        else if (!strcmp(rate, "power-off")) policy = BenchmarkPowerOff;
        else if (strcmp(rate, "average") && strcmp(rate, "cap100ms")) return usage();
        const char *mode = argc > 4 ? argv[4] : "unpaced";
        clock.paced = !strcmp(mode, "paced") || !strcmp(mode, "paced-texture");
        bool textured = !strcmp(mode, "paced-texture") || !strcmp(mode, "unpaced-texture");
        if (argc < 3 || argc > 8 || (!clock.paced && !textured && strcmp(mode, "unpaced")) ||
            (clock.host_pts && !clock.paced) ||
            gop == 0 ||
            (height != 720 && height != 1080 && height != 1200 &&
             height != 1440 && height != 1536 && height != 2048) ||
            depth == 0 || count == 0) {
            return usage();
        }
        const char *trace = argc > 7 ? argv[7] : NULL;
        bool success = run(width, height, depth, count, clock, gop, rate, policy, trace, textured, codec, bitrate);
        return success ? 0 : 1;
    }
}
