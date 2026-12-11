// Diagnostic build only. Run on the serial encoder submission queue.
// Frame IDs use the existing host capture clock; no clock comparison with the receiver.
#import <VideoToolbox/VideoToolbox.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef struct {
    const char *startFile;
    uint64_t start, nextCheck;
    uint32_t fps, bitrate;
    int phase, fixedGOPSeconds;
    bool capAtCreation;
} LDEncoderTrial;

static LDEncoderTrial ld_encoder_trial(uint32_t fps, uint32_t bitrate) {
    const char *path = getenv("LOCAL_DISPLAY_GOP_TRIAL_START");
    const char *fixed = getenv("LOCAL_DISPLAY_GOP_SESSION_SECONDS");
    int seconds = 0;
    if (fixed) {
        seconds = !strcmp(fixed, "1") ? 1 : !strcmp(fixed, "2") ? 2 : -1;
    }
    const char *cap = getenv("LOCAL_DISPLAY_GOP_SESSION_RATE");
    bool capAtCreation = cap && !strcmp(cap, "capped");
    if (cap && (!capAtCreation || seconds <= 0)) seconds = -1;
    return (LDEncoderTrial){.startFile = path && path[0] == '/' ? path : NULL,
                            .fps = fps, .bitrate = bitrate, .phase = -1, .fixedGOPSeconds = seconds,
                            .capAtCreation = capAtCreation};
}

static void ld_encoder_trial_step(LDEncoderTrial *trial, VTCompressionSessionRef encoder, uint64_t frameID) {
    if (!trial->startFile) return;
    if (!trial->start) {
        if (frameID < trial->nextCheck) return;
        trial->nextCheck = frameID + NSEC_PER_SEC / 2;
        if (access(trial->startFile, F_OK) != 0) return;
        trial->start = frameID;
    }
    if (frameID < trial->start) return;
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
