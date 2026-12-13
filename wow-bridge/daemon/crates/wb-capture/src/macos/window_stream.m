// ScreenCaptureKit owns the IOSurfaces. The serial queue owns stream state and hands
// one retained, complete BGRA buffer at a time to the Rust decoder.
#import <AppKit/AppKit.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#include <time.h>

static double monotonicSeconds(void) {
    return clock_gettime_nsec_np(CLOCK_UPTIME_RAW) / 1e9;
}

API_AVAILABLE(macos(14.0))
@interface WBWindowStream : NSObject <SCStreamOutput, SCStreamDelegate> {
@public
    dispatch_queue_t queue;
    NSArray<NSString *> *titles;
    int32_t fps;
    SCStream *stream;
    SCWindow *window;
    CGSize pixelSize;
    CVPixelBufferRef latest;
    double lastFrame, lastRefresh, lastActivity;
    uint64_t discoveryGeneration;
    BOOL refreshing, closed, userStopped;
    NSError *failure;
}
- (void)refreshIfDue;
- (void)stop;
- (BOOL)hasLiveFrame;
@end

@implementation WBWindowStream
- (void)clearFrame {
    if (latest) CVPixelBufferRelease(latest);
    latest = NULL;
    lastFrame = 0;
}

- (void)stop {
    SCStream *previous = stream;
    stream = nil;
    window = nil;
    [self clearFrame];
    [previous stopCaptureWithCompletionHandler:nil];
}

- (void)stream:(SCStream *)source didStopWithError:(NSError *)error {
    dispatch_async(queue, ^{
        if (source != self->stream) return;
        self->stream = nil;
        self->window = nil;
        [self clearFrame];
        self->failure = error;
        // ReplayKit can interrupt enumeration and streaming together.
        self->refreshing = NO;
        ++self->discoveryGeneration;
        self->userStopped = [error.domain isEqualToString:SCStreamErrorDomain] && error.code == SCStreamErrorUserStopped;
    });
}

- (void)stream:(SCStream *)source didOutputSampleBuffer:(CMSampleBufferRef)sample
        ofType:(SCStreamOutputType)type {
    if (source != stream || type != SCStreamOutputTypeScreen) return;
    lastActivity = monotonicSeconds();
    NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
    NSNumber *status = [attachments.firstObject objectForKey:SCStreamFrameInfoStatus];
    if (!status || status.integerValue == SCFrameStatusIdle) return;
    CVPixelBufferRef image = CMSampleBufferGetImageBuffer(sample);
    if (status.integerValue != SCFrameStatusComplete || !image) {
        [self clearFrame];
        return;
    }
    [self clearFrame];
    latest = CVPixelBufferRetain(image);
    lastFrame = monotonicSeconds();
}

- (SCWindow *)selectWindow:(SCShareableContent *)content {
    SCWindow *best = nil;
    NSInteger bestRank = -1;
    CGFloat bestArea = 0;
    CGWindowID liveID = [self hasLiveFrame] ? window.windowID : kCGNullWindowID;
    for (SCWindow *candidate in content.windows) {
        SCRunningApplication *app = candidate.owningApplication;
        if (![app.bundleIdentifier.lowercaseString isEqualToString:@"com.blizzard.worldofwarcraft"] ||
            candidate.windowLayer != 0 || CGRectIsEmpty(candidate.frame)) continue;
        NSString *name = candidate.title.length ? candidate.title : app.applicationName;
        BOOL matches = !titles.count; // Default selection uses the bundle ID across client languages.
        for (NSString *title in titles) {
            if (title.length && [name localizedCaseInsensitiveContainsString:title]) {
                matches = YES;
                break;
            }
        }
        if (!matches) continue;
        // The WindowServer can retain an ordered-out window after the game creates
        // a smaller replacement. Keep a healthy off-Space stream eligible, then
        // prefer an on-screen game window over a stale one or an untitled helper.
        NSInteger rank = (candidate.title.length ? 2 : 0) +
                         (candidate.isOnScreen || candidate.windowID == liveID ? 1 : 0);
        CGFloat area = candidate.frame.size.width * candidate.frame.size.height;
        if (rank > bestRank || (rank == bestRank &&
            (area > bestArea || (area == bestArea && candidate.windowID == window.windowID)))) {
            best = candidate;
            bestRank = rank;
            bestArea = area;
        }
    }
    return best;
}

- (void)useContent:(SCShareableContent *)content {
    SCWindow *selected = [self selectWindow:content];
    if (!selected) {
        [self stop];
        failure = nil;
        return;
    }
    SCContentFilter *filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:selected];
    CGSize size = CGSizeMake(round(filter.contentRect.size.width * filter.pointPixelScale),
                             round(filter.contentRect.size.height * filter.pointPixelScale));
    if (size.width < 1 || size.height < 1) {
        [self stop];
        return;
    }
    BOOL stalled = selected.isOnScreen && monotonicSeconds() - lastActivity > 10.0;
    if (stream && !stalled && window.windowID == selected.windowID && CGSizeEqualToSize(size, pixelSize)) {
        window = selected; // Refresh global coordinates even on moves with no pixel-size change.
        return;
    }

    [self stop];
    window = selected;
    pixelSize = size;
    SCStreamConfiguration *config = [SCStreamConfiguration new];
    config.width = (size_t)size.width;
    config.height = (size_t)size.height;
    config.minimumFrameInterval = CMTimeMake(1, fps);
    config.pixelFormat = kCVPixelFormatType_32BGRA;
    config.queueDepth = 3;
    config.showsCursor = NO;
    config.ignoreShadowsSingleWindow = YES;
    config.ignoreGlobalClipSingleWindow = YES;
    SCStream *next = [[SCStream alloc] initWithFilter:filter configuration:config delegate:self];
    NSError *error = nil;
    if (![next addStreamOutput:self type:SCStreamOutputTypeScreen sampleHandlerQueue:queue error:&error]) {
        window = nil;
        failure = error;
        return;
    }
    stream = next;
    lastActivity = monotonicSeconds();
    failure = nil;
    __weak WBWindowStream *owner = self;
    __weak SCStream *startingStream = next;
    [next startCaptureWithCompletionHandler:^(NSError *startError) {
        WBWindowStream *s = owner;
        SCStream *started = startingStream;
        if (!s || !started) return;
        dispatch_async(s->queue, ^{
            if (s->stream != started) {
                // Discovery or shutdown can supersede an in-flight start.
                if (!startError) [started stopCaptureWithCompletionHandler:nil];
            } else if (startError) {
                [s stop];
                s->failure = startError;
            }
        });
    }];
}

- (void)refreshIfDue {
    double now = monotonicSeconds();
    // An interrupted XPC request can lose its completion. Supersede it after
    // five seconds and ignore any late response from its generation.
    double retryInterval = refreshing ? 5.0 : 1.0;
    if (closed || userStopped || (lastRefresh && now - lastRefresh < retryInterval)) return;
    lastRefresh = now;
    uint64_t generation = ++discoveryGeneration;
    if (!CGPreflightScreenCaptureAccess()) {
        refreshing = NO;
        [self stop];
        failure = [NSError errorWithDomain:SCStreamErrorDomain code:SCStreamErrorUserDeclined
                                  userInfo:@{NSLocalizedDescriptionKey: @"macOS Screen Recording permission required"}];
        return;
    }
    refreshing = YES;
    __weak WBWindowStream *owner = self;
    [SCShareableContent getShareableContentExcludingDesktopWindows:YES onScreenWindowsOnly:NO
                                          completionHandler:^(SCShareableContent *content, NSError *error) {
        WBWindowStream *s = owner;
        if (!s) return;
        dispatch_async(s->queue, ^{
            if (s->closed || generation != s->discoveryGeneration) return;
            s->refreshing = NO;
            if (error) {
                [s stop];
                s->failure = error;
            } else {
                [s useContent:content];
            }
        });
    }];
}

- (BOOL)hasLiveFrame {
    // A minimized window may stop delivering callbacks altogether. Expire its
    // geometry and beacon so an old image cannot keep the input gate open.
    return window && lastFrame && monotonicSeconds() - lastFrame < MAX(1.0, 3.0 / fps);
}

- (void)dealloc {
    if (latest) CVPixelBufferRelease(latest);
}
@end

static bool activateGame(NSRunningApplication *app) {
    if (![app.bundleIdentifier isEqualToString:@"com.blizzard.worldofwarcraft"] || app.terminated) return false;
    if (app.hidden) [app unhide];
    if (app.active || [app activateWithOptions:0]) return true;
    NSURL *url = app.bundleURL;
    if (!url) return false;
    NSWorkspaceOpenConfiguration *options = NSWorkspaceOpenConfiguration.configuration;
    options.activates = YES;
    options.createsNewApplicationInstance = NO;
    [NSWorkspace.sharedWorkspace openApplicationAtURL:url configuration:options completionHandler:nil];
    return true;
}

bool wb_focus_game(void) {
    @autoreleasepool {
        NSArray *apps = [NSRunningApplication runningApplicationsWithBundleIdentifier:@"com.blizzard.worldofwarcraft"];
        return apps.count == 1 && activateGame(apps.firstObject);
    }
}

API_AVAILABLE(macos(14.0))
bool wb_window_focus(void *handle) {
    @autoreleasepool {
        WBWindowStream *s = (__bridge WBWindowStream *)handle;
        __block pid_t pid = 0;
        dispatch_sync(s->queue, ^{ pid = s->window.owningApplication.processID; });
        return pid > 0 && activateGame([NSRunningApplication runningApplicationWithProcessIdentifier:pid]);
    }
}

bool wb_window_available(void) {
    if (@available(macOS 14.0, *)) return true;
    return false;
}

API_AVAILABLE(macos(14.0))
void *wb_window_create(const char *title, int32_t fps) {
    @autoreleasepool {
        // Initialize the WindowServer connection even in a headless CLI process.
        (void)CGMainDisplayID();
        WBWindowStream *s = [WBWindowStream new];
        s->fps = fps;
        s->queue = dispatch_queue_create("wow-bridge.window-capture", DISPATCH_QUEUE_SERIAL);
        NSMutableArray *titles = [NSMutableArray array];
        NSString *pattern = title ? [NSString stringWithUTF8String:title] : nil;
        for (NSString *part in [pattern componentsSeparatedByString:@"|"]) {
            [titles addObject:[part stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet]];
        }
        s->titles = [titles copy];
        dispatch_async(s->queue, ^{ [s refreshIfDue]; });
        return (__bridge_retained void *)s;
    }
}

API_AVAILABLE(macos(14.0))
void wb_window_destroy(void *handle) {
    @autoreleasepool {
        WBWindowStream *s = (__bridge_transfer WBWindowStream *)handle;
        dispatch_sync(s->queue, ^{
            s->closed = YES;
            [s stop];
        });
    }
}

// 1: live, 0: missing/suspended/waiting, -1: stream error, -2: permission denied.
API_AVAILABLE(macos(14.0))
int wb_window_info(void *handle, CGRect *bounds, CGSize *pixels, bool *foreground,
                   char *text, size_t capacity) {
    WBWindowStream *s = (__bridge WBWindowStream *)handle;
    __block int state = 0;
    dispatch_sync(s->queue, ^{ @autoreleasepool {
        [s refreshIfDue];
        if (s->failure) {
            NSError *e = s->failure;
            snprintf(text, capacity, "%s (%s %ld)", e.localizedDescription.UTF8String,
                     e.domain.UTF8String, (long)e.code);
            state = [e.domain isEqualToString:SCStreamErrorDomain] && e.code == SCStreamErrorUserDeclined ? -2 : -1;
        } else if ([s hasLiveFrame]) {
            *bounds = s->window.frame;
            *pixels = s->pixelSize;
            *foreground = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier == s->window.owningApplication.processID;
            NSString *title = s->window.title ?: s->window.owningApplication.applicationName;
            snprintf(text, capacity, "%s", title.UTF8String ?: "");
            state = 1;
        }
    }});
    return state;
}

API_AVAILABLE(macos(14.0))
CVPixelBufferRef wb_window_take_frame(void *handle) {
    WBWindowStream *s = (__bridge WBWindowStream *)handle;
    __block CVPixelBufferRef image = NULL;
    dispatch_sync(s->queue, ^{
        [s refreshIfDue];
        if ([s hasLiveFrame]) {
            image = s->latest;
            s->latest = NULL; // Transfer the retained reference; each surface is consumed once.
        }
    });
    return image;
}
