#pragma once
#import <ScreenCaptureKit/ScreenCaptureKit.h>

// Keep the isolated capture benchmark on the same settings as a live session.
API_AVAILABLE(macos(12.3))
static inline SCStreamConfiguration *ld_stream_settings(uint32_t width, uint32_t height, uint32_t fps,
                                                        bool shorterInterval) {
    SCStreamConfiguration *settings = [SCStreamConfiguration new];
    settings.width = width;
    settings.height = height;
    settings.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarFullRange;
    settings.minimumFrameInterval =
        shorterInterval ? CMTimeMake(9, (int32_t)fps * 10) : CMTimeMake(1, (int32_t)fps);
    settings.queueDepth = 3;
    settings.showsCursor = YES;
    settings.colorMatrix = kCGDisplayStreamYCbCrMatrix_ITU_R_709_2;
    settings.colorSpaceName = kCGColorSpaceITUR_709;
    return settings;
}
