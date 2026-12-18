#ifndef LOCAL_DISPLAY_ENGINE_H
#define LOCAL_DISPLAY_ENGINE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef struct LDReceiver LDReceiver;

typedef struct {
    uint64_t submitted, decoded, decode_ns, input, dropped;
    // -1 unavailable, 0 software, 1 hardware.
    int8_t hardware_decoder;
    uint64_t resident_bytes; // 0 unavailable
} LDVideoStatistics;

// Called serially on the receiver worker. All strings and slices are borrowed
// until the callback returns, and must not be retained. Use no blocking UI calls.
typedef struct {
    void *context;
    void (*event)(void *context, const uint8_t *json, size_t count);
    bool (*start_video)(void *context, uint16_t width, uint16_t height);
    bool (*decode)(void *context, const uint8_t *video, size_t video_count,
                   const uint8_t *sps, size_t sps_count, const uint8_t *pps,
                   size_t pps_count, uint64_t frame_id, uint64_t host_capture_id,
                   uint64_t receiver_read_elapsed_us);
    void (*stats)(void *context, bool include_resources, LDVideoStatistics *out);
    void (*finish_video)(void *context);
    void (*release)(void *context);
    void (*cursor_shape)(void *context, uint32_t revision, uint16_t width, uint16_t height,
                         const float *geometry, const uint8_t *rgba, size_t count);
    void (*cursor_position)(void *context, uint32_t revision, uint16_t x, uint16_t y, bool visible);
} LDCallbacks;

// On success owns the context and calls release when the worker has exited.
// On failure the caller still owns the context. path is the private data
// directory. The caller owns the returned handle until ld_receiver_destroy.
LDReceiver *ld_receiver_create(const char *path, const char *name, bool ipad,
                               bool auto_accept, bool hardware_available,
                               LDCallbacks callbacks);
// A bounded command queue. Returns false on malformed input or a closed/busy worker.
bool ld_receiver_command(LDReceiver *receiver, const uint8_t *json, size_t count);
// id is the current nonzero input grant. Kinds: cancel, move, left down/up,
// right down/up, scroll. Position: current, absolute fraction, relative delta.
void ld_mobile_input(LDReceiver *receiver, uint64_t id, uint8_t kind, uint8_t position,
                     float x, float y, uint8_t clicks);
// Stops work and waits for the worker and all callbacks. Call off the UI thread.
void ld_receiver_destroy(LDReceiver *receiver);

#endif
