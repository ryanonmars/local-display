// Diagnostic build only. Run on the serial encoder submission queue.
// Frame IDs use the existing host capture clock; no clock comparison with the receiver.
#import <VideoToolbox/VideoToolbox.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef struct {
    const char *startFile;
    uint64_t start, nextCheck;
    uint32_t fps, bitrate, windowMs, peakPercent;
    int phase, fixedGOPSeconds;
    bool capAtCreation;
    const char *order;
    uint32_t blockSeconds;
    bool compareLowLatency, lowLatency;
    bool compareOffline, offline;
    bool compareSync, sparse;
} LDEncoderTrial;

// Decimal-only parameters, bounded before multiplying by a bitrate or duration.
static uint32_t ld_trial_uint(const char *name, uint32_t fallback, uint32_t min, uint32_t max) {
    const char *v = getenv(name);
    if (!v) return fallback;
    if (!*v || strspn(v, "0123456789") != strlen(v)) return 0;
    unsigned long n = strtoul(v, NULL, 10);
    return n >= min && n <= max ? (uint32_t)n : 0;
}

static LDEncoderTrial ld_encoder_trial(uint32_t fps, uint32_t bitrate) {
    const char *path = getenv("LOCAL_DISPLAY_GOP_TRIAL_START");
    const char *fixed = getenv("LOCAL_DISPLAY_GOP_SESSION_SECONDS");
    int seconds = 0;
    if (fixed) {
        seconds = !strcmp(fixed, "1") ? 1 : !strcmp(fixed, "2") ? 2 : -1;
    }
    const char *cap = getenv("LOCAL_DISPLAY_GOP_SESSION_RATE");
    bool capAtCreation = cap && !strcmp(cap, "capped");
    bool low = cap && !strcmp(cap, "lowlat");
    // Test only the VT scheduling hint. Keep the app's real-time admission
    // limits, capture cadence, no-reorder setting, rate and GOP unchanged.
    bool offline = cap && !strcmp(cap, "offline");
    bool sparse = cap && !strcmp(cap, "sparse");
    uint32_t window = ld_trial_uint("LOCAL_DISPLAY_TRIAL_WINDOW_MS", 100, 20, 1000);
    uint32_t peak = ld_trial_uint("LOCAL_DISPLAY_TRIAL_PEAK_PERCENT", 150, 100, 400);
    uint32_t target = ld_trial_uint("LOCAL_DISPLAY_TRIAL_TARGET_BPS", bitrate, 1000000, 150000000);
    const char *order = getenv("LOCAL_DISPLAY_TRIAL_ORDER");
    uint32_t duration = ld_trial_uint("LOCAL_DISPLAY_TRIAL_SECONDS", 20, 12, 60);
    if (order && (!path || path[0] != '/' || !duration || (!capAtCreation && !low && !offline && !sparse) || seconds != 1 ||
                  (strcmp(order, "ABBA") && strcmp(order, "BAAB")))) seconds = -1;
    if (!window || !peak || !target || (cap && !capAtCreation && !low && !offline && !sparse) ||
        (sparse && seconds != 1) ||
        (cap && seconds <= 0) || (low && !order) ||
        (!capAtCreation && (getenv("LOCAL_DISPLAY_TRIAL_WINDOW_MS") || getenv("LOCAL_DISPLAY_TRIAL_PEAK_PERCENT"))) ||
        (getenv("LOCAL_DISPLAY_TRIAL_TARGET_BPS") && (seconds <= 0 || offline || sparse))) seconds = -1;
    return (LDEncoderTrial){.startFile = path && path[0] == '/' ? path : NULL,
                            .fps = fps, .bitrate = target, .windowMs = window, .peakPercent = peak, .phase = -1, .fixedGOPSeconds = seconds,
                            .order = order, .blockSeconds = duration,
                            .compareLowLatency = low,
                            .compareOffline = offline, .offline = sparse || (offline && !order),
                            .compareSync = sparse, .sparse = sparse && !order,
                            .capAtCreation = capAtCreation && !order};
}

static bool ld_trial_ready(LDEncoderTrial *trial, uint64_t frameID) {
    if (!trial->startFile) return false;
    if (!trial->start) {
        if (frameID < trial->nextCheck) return false;
        trial->nextCheck = frameID + NSEC_PER_SEC / 2;
        if (access(trial->startFile, F_OK) != 0) return false;
        trial->start = frameID;
    }
    return frameID >= trial->start;
}

static bool ld_trial_next_encoder(LDEncoderTrial *trial, uint64_t frameID) {
    if (!ld_trial_ready(trial, frameID)) return false;
    uint64_t phase = (frameID - trial->start) / (trial->blockSeconds * (uint64_t)NSEC_PER_SEC);
    if (phase >= 4) {
        fprintf(stderr, "gop_trial end_frame_id=%llu\n", (unsigned long long)frameID);
        trial->startFile = NULL;
        return false;
    }
    if (trial->phase == (int)phase) return false;
    trial->phase = (int)phase;
    bool candidate = trial->order[phase] == 'B';
    trial->capAtCreation = candidate && !trial->compareLowLatency && !trial->compareOffline && !trial->compareSync;
    trial->offline = trial->compareSync || (candidate && trial->compareOffline);
    trial->sparse = trial->compareSync && candidate;
    trial->lowLatency = candidate && trial->compareLowLatency;
    return true;
}

static void ld_encoder_trial_step(LDEncoderTrial *trial, VTCompressionSessionRef encoder, uint64_t frameID) {
    if (!ld_trial_ready(trial, frameID)) return;
    uint64_t phase = (frameID - trial->start) / (24ull * NSEC_PER_SEC);
    if (phase >= (trial->fixedGOPSeconds ? 1u : 8u)) {
        fprintf(stderr, "gop_trial end_frame_id=%llu\n", (unsigned long long)frameID);
        trial->startFile = NULL;
        return;
    }
    if ((int)phase == trial->phase) return;
    // ABBA within each rate policy. The unchanged middle block is a timing control.
    int seconds[] = {trial->fixedGOPSeconds ?: 1, 2, 2, 1, 1, 2, 2, 1};
    OSStatus status = noErr;
    bool capped = trial->capAtCreation || phase >= 4;
    if (!trial->capAtCreation && capped && trial->phase < 4) {
        NSArray *limit = @[@((uint64_t)trial->bitrate * 3 / 160), @0.1];
        status = VTSessionSetProperty(encoder, kVTCompressionPropertyKey_DataRateLimits,
                                      (__bridge CFArrayRef)limit);
    }
    if (status == noErr && trial->phase >= 0 && seconds[phase] != seconds[trial->phase]) {
        NSDictionary *properties = @{
            (__bridge NSString *)kVTCompressionPropertyKey_MaxKeyFrameInterval: @(trial->fps * seconds[phase]),
            (__bridge NSString *)kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration: @(seconds[phase])
        };
        status = VTSessionSetProperties(encoder, (__bridge CFDictionaryRef)properties);
    }
    if (status != noErr) {
        fprintf(stderr, "gop_trial invalid_phase=%llu status=%d end_frame_id=%llu\n",
                (unsigned long long)phase, (int)status, (unsigned long long)frameID);
        trial->startFile = NULL;
        return;
    }
    fprintf(stderr, "gop_trial phase=%llu start_frame_id=%llu gop_seconds=%d rate=%s\n",
            (unsigned long long)phase, (unsigned long long)frameID, seconds[phase],
            capped ? "capped" : "average");
    trial->phase = (int)phase;
}
