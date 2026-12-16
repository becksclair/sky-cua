// A second display for a disposable guest, so panel_recovery.py can be tested
// where no monitor can be attached. It proves nothing about real hardware.
//
//   VirtualDisplay <scale>    reads attach or detach from stdin, ends with it
//
// CGVirtualDisplay is private, and this is its only user. The display exists
// for as long as this process holds it. sequence.py also unplugs it mid-plan.
#import <AppKit/AppKit.h>

@interface CGVirtualDisplayDescriptor : NSObject
@property(strong) dispatch_queue_t queue;
@property(strong) NSString *name;
@property uint32_t maxPixelsWide, maxPixelsHigh, productID, vendorID, serialNum;
@property CGSize sizeInMillimeters;
@end
@interface CGVirtualDisplayMode : NSObject
- (instancetype)initWithWidth:(uint32_t)width height:(uint32_t)height refreshRate:(double)rate;
@end
@interface CGVirtualDisplaySettings : NSObject
@property(strong) NSArray<CGVirtualDisplayMode *> *modes;
@property uint32_t hiDPI;
@end
@interface CGVirtualDisplay : NSObject
@property(readonly) CGDirectDisplayID displayID;
- (instancetype)initWithDescriptor:(CGVirtualDisplayDescriptor *)descriptor;
- (BOOL)applySettings:(CGVirtualDisplaySettings *)settings;
@end

static CGVirtualDisplay *display;

static bool requestedMode(CGDisplayModeRef mode, size_t scale) {
    return mode && CGDisplayModeGetWidth(mode) == 1600 && CGDisplayModeGetHeight(mode) == 1000
        && CGDisplayModeGetPixelWidth(mode) == 1600 * scale
        && CGDisplayModeGetPixelHeight(mode) == 1000 * scale;
}

static bool arrange(CGDirectDisplayID screen, CGDisplayModeRef mode) {
    CGDisplayConfigRef config;
    if (CGBeginDisplayConfiguration(&config) != kCGErrorSuccess) return false;
    if (CGConfigureDisplayWithDisplayMode(config, screen, mode, NULL) != kCGErrorSuccess
        || CGConfigureDisplayOrigin(config, screen, -1600, 0) != kCGErrorSuccess) {
        CGCancelDisplayConfiguration(config);
        return false;
    }
    return CGCompleteDisplayConfiguration(config, kCGConfigureForAppOnly) == kCGErrorSuccess;
}

static const char *attach(int scale) {
    CGVirtualDisplayDescriptor *descriptor = [NSClassFromString(@"CGVirtualDisplayDescriptor") new];
    descriptor.queue = dispatch_get_main_queue();
    descriptor.name = @"Sky panel check";
    descriptor.maxPixelsWide = 1600 * scale;
    descriptor.maxPixelsHigh = 1000 * scale;
    descriptor.sizeInMillimeters = CGSizeMake(600, 375);
    descriptor.productID = 1;
    descriptor.vendorID = 0x5343;
    descriptor.serialNum = scale;
    display = [[NSClassFromString(@"CGVirtualDisplay") alloc] initWithDescriptor:descriptor];
    CGVirtualDisplaySettings *settings = [NSClassFromString(@"CGVirtualDisplaySettings") new];
    settings.hiDPI = scale > 1;
    settings.modes = @[[[NSClassFromString(@"CGVirtualDisplayMode") alloc] initWithWidth:1600 height:1000 refreshRate:60]];
    if (!display || ![display applySettings:settings]) return "the display was refused";

    // At 2x, the requested mode appears late. The initial display arrangement
    // can also overwrite a successful configuration with a 1x desktop on the
    // right. Confirm both the backing and the negative origin before replying.
    CGDirectDisplayID screen = display.displayID;
    NSDictionary *all = @{(id)kCGDisplayShowDuplicateLowResolutionModes : @YES};
    int stable = 0;
    for (int attempt = 0; attempt < 40; attempt++) {
        [NSThread sleepForTimeInterval:0.1];
        CGDisplayModeRef current = CGDisplayCopyDisplayMode(screen);
        bool matches = requestedMode(current, scale)
            && CGRectEqualToRect(CGDisplayBounds(screen), CGRectMake(-1600, 0, 1600, 1000));
        if (current) CGDisplayModeRelease(current);
        if (matches) {
            if (++stable == 3) return NULL;
            continue;
        }
        stable = 0;
        NSArray *modes = CFBridgingRelease(CGDisplayCopyAllDisplayModes(screen, (CFDictionaryRef)all));
        for (id entry in modes) {
            CGDisplayModeRef mode = (__bridge CGDisplayModeRef)entry;
            if (requestedMode(mode, scale) && arrange(screen, mode)) break;
        }
    }
    return "the requested display mode and position did not settle";
}

int main(int argc, const char **argv) {
    const char *box = getenv("SKY_BOX");
    if (!box || strcmp(box, "1") || argc != 2) return 2;
    int scale = atoi(argv[1]);
    [NSThread detachNewThreadWithBlock:^{
        char line[32];
        while (fgets(line, sizeof line, stdin)) {
            // Off the main thread, which must stay free to deliver the display's events.
            BOOL on = !strncmp(line, "attach", 6);
            const char *error = NULL;
            if (on) error = attach(scale);
            else display = nil;
            printf(error ? "{\"error\":\"%s\"}\n" : "{\"done\":\"%s\"}\n", error ?: (on ? "attach" : "detach"));
            fflush(stdout);
        }
        exit(0);
    }];
    [NSApplication.sharedApplication setActivationPolicy:NSApplicationActivationPolicyProhibited];
    // Only a running application can read the modes of a display attached later.
    [NSApp run];
}
