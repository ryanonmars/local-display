#import <AppKit/AppKit.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>

void ld_update_version(char *output, size_t capacity) {
    NSDictionary *info = NSBundle.mainBundle.infoDictionary;
    NSString *version = info[@"CFBundleShortVersionString"];
    NSString *build = info[@"CFBundleVersion"];
    if ([version isKindOfClass:NSString.class] && [build isKindOfClass:NSString.class]) {
        snprintf(output, capacity, "%s (%s)", version.UTF8String, build.UTF8String);
    }
}

enum {
    LDUpdateConfigured = 1 << 0,
    LDUpdateReady = 1 << 1,
    LDUpdateAutomatic = 1 << 2,
    LDUpdatePreview = 1 << 3,
    LDUpdateWaitingForSession = 1 << 4,
    LDUpdateInstalling = 1 << 5,
};

#ifdef LD_SPARKLE_UPDATER
#import <Sparkle/Sparkle.h>

static SPUStandardUpdaterController *controller;
static bool busy;
static bool installing;
static bool preview;
static bool backgroundCheckDeferred;
static void (^resumeInstallation)(void);
static NSString *const previewPreference = @"LocalDisplayPreviewUpdates";

static void checkAfterSession(void) {
    SPUUpdater *updater = controller.updater;
    if (!backgroundCheckDeferred || busy || installing || !updater.canCheckForUpdates ||
        updater.sessionInProgress || !updater.automaticallyChecksForUpdates) {
        return;
    }
    backgroundCheckDeferred = false;
    [updater checkForUpdatesInBackground];
}

@interface LDUpdateDelegate : NSObject <SPUUpdaterDelegate>
@end

@implementation LDUpdateDelegate
- (NSSet<NSString *> *)allowedChannelsForUpdater:(SPUUpdater *)updater {
    return preview ? [NSSet setWithObject:@"preview"] : [NSSet set];
}

- (NSArray *)feedParametersForUpdater:(SPUUpdater *)updater sendingSystemProfile:(BOOL)sendingProfile {
    return @[];
}

- (BOOL)updater:(SPUUpdater *)updater mayPerformUpdateCheck:(SPUUpdateCheck)check error:(NSError **)error {
    if (!busy && !installing) {
        backgroundCheckDeferred = false;
        return YES;
    }
    if (busy && check == SPUUpdateCheckUpdatesInBackground && updater.automaticallyChecksForUpdates) {
        backgroundCheckDeferred = true;
    }
    if (error != NULL) {
        *error = [NSError errorWithDomain:@"LocalDisplayUpdater" code:1 userInfo:@{
            NSLocalizedDescriptionKey: @"Finish the display session before checking for updates."
        }];
    }
    return NO;
}

- (BOOL)updater:(SPUUpdater *)updater shouldPostponeRelaunchForUpdate:(SUAppcastItem *)item
    untilInvokingBlock:(void (^)(void))handler {
    // Sparkle has reached installation after the user agreed. Exclude new
    // sessions before returning control to Sparkle or the AppKit run loop.
    installing = true;
    if (!busy) {
        return NO;
    }
    resumeInstallation = [handler copy];
    return YES;
}

- (void)updater:(SPUUpdater *)updater didFinishUpdateCycleForUpdateCheck:(SPUUpdateCheck)check
    error:(NSError *)error {
    resumeInstallation = nil;
    installing = false;
    if (backgroundCheckDeferred && !busy) {
        dispatch_async(dispatch_get_main_queue(), ^{ checkAfterSession(); });
    }
}
@end

static LDUpdateDelegate *delegate;

static bool validFeed(NSDictionary *info, NSString *identifier) {
    NSString *value = info[@"SUFeedURL"];
    if (![value isKindOfClass:NSString.class]) {
        return false;
    }
    NSURLComponents *url = [NSURLComponents componentsWithString:value];
    if (url.host.length == 0 || url.user != nil || url.password != nil ||
        url.query != nil || url.fragment != nil) {
        return false;
    }
    if ([url.scheme isEqualToString:@"https"]) {
        return true;
    }
    return [identifier isEqualToString:@"local.localdisplay.updatetest"] &&
        [info[@"LocalDisplayUpdateTest"] isEqual:@YES] &&
        [url.scheme isEqualToString:@"http"] &&
        ([url.host isEqualToString:@"localhost"] || [url.host isEqualToString:@"127.0.0.1"]);
}

void ld_update_start(void) {
    NSCAssert(NSThread.isMainThread, @"Sparkle requires the main thread");
    NSBundle *app = NSBundle.mainBundle;
    NSDictionary *info = app.infoDictionary;
    bool release = [app.bundleIdentifier isEqualToString:@"local.localdisplay.development"];
    bool test = [app.bundleIdentifier isEqualToString:@"local.localdisplay.updatetest"] &&
        [info[@"LocalDisplayUpdateTest"] isEqual:@YES];
    if ((!release && !test) || controller != nil ||
        ![info[@"LocalDisplayUpdatesEnabled"] isEqual:@YES] ||
        ![info[@"SURequireSignedFeed"] isEqual:@YES] ||
        ![info[@"SUVerifyUpdateBeforeExtraction"] isEqual:@YES] ||
        ![info[@"SUAllowsAutomaticUpdates"] isEqual:@NO] ||
        ![info[@"SUSignedFeedFailureExpirationInterval"] isEqual:@0] ||
        info[@"LocalDisplayDevelopmentSourceDigest"] != nil ||
        !validFeed(info, app.bundleIdentifier)) {
        return;
    }
    NSString *path = [app.privateFrameworksPath stringByAppendingPathComponent:@"Sparkle.framework"];
    NSBundle *framework = [NSBundle bundleWithPath:path];
    if (framework == nil || ![framework loadAndReturnError:nil]) {
        NSLog(@"Local Display could not load its update framework.");
        return;
    }
    Class type = [framework classNamed:@"SPUStandardUpdaterController"];
    delegate = [LDUpdateDelegate new];
    NSUserDefaults *defaults = NSUserDefaults.standardUserDefaults;
    preview = [defaults objectForKey:previewPreference] == nil
        ? [info[@"LocalDisplayReleaseChannel"] isEqual:@"preview"]
        : [defaults boolForKey:previewPreference];
    SPUStandardUpdaterController *candidate = [[type alloc] initWithStartingUpdater:NO
        updaterDelegate:delegate userDriverDelegate:nil];
    [candidate.updater clearFeedURLFromUserDefaults];
    if (![candidate.updater startUpdater:nil]) {
        NSLog(@"Local Display could not initialize its update scheduler.");
        return;
    }
    controller = candidate;
}

uint32_t ld_update_status(void) {
    uint32_t flags = [NSBundle.mainBundle.infoDictionary[@"LocalDisplayUpdatesEnabled"] isEqual:@YES]
        ? LDUpdateConfigured : 0;
    if (controller != nil) {
        flags |= LDUpdateReady;
        if (controller.updater.automaticallyChecksForUpdates) flags |= LDUpdateAutomatic;
        if (preview) flags |= LDUpdatePreview;
        if (resumeInstallation != nil) flags |= LDUpdateWaitingForSession;
        if (installing) flags |= LDUpdateInstalling;
    }
    return flags;
}

void ld_update_check(void) {
    if (!busy && !installing && controller.updater.canCheckForUpdates) {
        [controller checkForUpdates:nil];
    }
}

void ld_update_set_optional(bool automatic) {
    controller.updater.automaticallyChecksForUpdates = automatic;
    if (!automatic) backgroundCheckDeferred = false;
}

void ld_update_set_preview(bool enabled) {
    if (controller == nil || preview == enabled) return;
    preview = enabled;
    [NSUserDefaults.standardUserDefaults setBool:enabled forKey:previewPreference];
    if (controller.updater.automaticallyChecksForUpdates) {
        [controller.updater resetUpdateCycleAfterShortDelay];
    }
}

void ld_update_display_busy(bool value) {
    bool becameIdle = busy && !value;
    busy = value;
    if (!becameIdle) return;

    // Let GPUI finish releasing capture and presentation windows first.
    dispatch_async(dispatch_get_main_queue(), ^{
        if (busy) return;
        if (resumeInstallation != nil) {
            void (^resume)(void) = resumeInstallation;
            resumeInstallation = nil;
            resume();
        } else {
            checkAfterSession();
        }
    });
}
#else
void ld_update_start(void) {}
uint32_t ld_update_status(void) {
    return [NSBundle.mainBundle.infoDictionary[@"LocalDisplayUpdatesEnabled"] isEqual:@YES]
        ? LDUpdateConfigured : 0;
}
void ld_update_check(void) {}
void ld_update_set_optional(bool automatic) { (void)automatic; }
void ld_update_set_preview(bool enabled) { (void)enabled; }
void ld_update_display_busy(bool value) { (void)value; }
#endif
