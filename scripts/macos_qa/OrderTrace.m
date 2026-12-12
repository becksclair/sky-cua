// Injected into the overlay host for the stacking checks only. Records every
// window ordering request the host makes, so a check can count re-orders
// independently of the code under test.
#import <AppKit/AppKit.h>
#import <objc/runtime.h>

static const char *trace;
static IMP order_window;
static IMP order_front;

// Opened per record: the host closes inherited descriptors at startup.
static void record(const char *call, NSWindow *window, long mode, NSInteger relative_to) {
    FILE *out = fopen(trace, "a");
    if (!out) return;
    fprintf(out, "{\"call\":\"%s\",\"window\":%ld,\"mode\":%ld,\"relative_to\":%ld,\"time\":%.6f}\n",
            call, (long)window.windowNumber, mode, (long)relative_to, NSDate.date.timeIntervalSince1970);
    fclose(out);
}

static void traced_order_window(id self, SEL cmd, NSWindowOrderingMode mode, NSInteger other) {
    record("orderWindow", self, mode, other);
    ((void (*)(id, SEL, NSWindowOrderingMode, NSInteger))order_window)(self, cmd, mode, other);
}

static void traced_order_front(id self, SEL cmd) {
    record("orderFrontRegardless", self, NSWindowAbove, 0);
    ((void (*)(id, SEL))order_front)(self, cmd);
}

__attribute__((constructor)) static void install(void) {
    if (!(trace = getenv("SKY_CUA_QA_ORDER_TRACE"))) return;
    Class panel = NSPanel.class;
    order_window = method_setImplementation(
        class_getInstanceMethod(panel, @selector(orderWindow:relativeTo:)), (IMP)traced_order_window);
    order_front = method_setImplementation(
        class_getInstanceMethod(panel, @selector(orderFrontRegardless)), (IMP)traced_order_front);
}
