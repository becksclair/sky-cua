// A second display for a disposable guest, so panel_recovery.py can be tested
// where no monitor can be attached. It proves nothing about real hardware.
//
//   VirtualDisplay <scale>    reads attach or detach from stdin, ends with it
//
// CGVirtualDisplay is private, and this is its only user. The display exists
// for as long as this process holds it.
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

    // At 2x, the same size in points is a separate mode, listed a little later.
    CGDisplayModeRef wanted = NULL;
    NSDictionary *all = @{(id)kCGDisplayShowDuplicateLowResolutionModes : @YES};
    for (int attempt = 0; !wanted && attempt < 30; attempt++) {
        [NSThread sleepForTimeInterval:0.1];
        NSArray *modes = CFBridgingRelease(CGDisplayCopyAllDisplayModes(display.displayID, (CFDictionaryRef)all));
        for (id entry in modes) {
            CGDisplayModeRef mode = (__bridge CGDisplayModeRef)entry;
            if (CGDisplayModeGetWidth(mode) == 1600 && CGDisplayModeGetPixelWidth(mode) == 1600 * scale)
                wanted = CGDisplayModeRetain(mode);
        }
    }
    if (!wanted) {
        for (id entry in CFBridgingRelease(CGDisplayCopyAllDisplayModes(display.displayID, (CFDictionaryRef)all)))
            NSLog(@"%@", entry);
        return "no mode at this scale";
    }
    // Left of the main display, as a negative origin.
    CGDisplayConfigRef config;
    if (CGBeginDisplayConfiguration(&config) != kCGErrorSuccess) return "no display configuration";
    CGConfigureDisplayWithDisplayMode(config, display.displayID, wanted, NULL);
    CGConfigureDisplayOrigin(config, display.displayID, -1600, 0);
    return CGCompleteDisplayConfiguration(config, kCGConfigureForAppOnly) == kCGErrorSuccess ? NULL : "not arranged";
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
