// Jailbroken-device benchmark controller; never linked into the SDK or test
// App.
#import <Foundation/Foundation.h>
#include <dlfcn.h>
#include <limits.h>
#include <mach/mach_time.h>
#import <objc/message.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static volatile sig_atomic_t running = 1;

static void stop(int signum) { running = 0; }

int main(int argc, char **argv) {
  @autoreleasepool {
    id connection = nil;
    if (argc == 2 && (strcmp(argv[1], "holdawake") == 0 ||
                      strcmp(argv[1], "lockconfig") == 0)) {
      void *managed =
          dlopen("/System/Library/PrivateFrameworks/"
                 "ManagedConfiguration.framework/ManagedConfiguration",
                 RTLD_NOW);
      Class connectionClass = NSClassFromString(@"MCProfileConnection");
      connection = managed ? ((id (*)(id, SEL))objc_msgSend)(
                                 connectionClass,
                                 NSSelectorFromString(@"sharedConnection"))
                           : nil;
    }
    SEL getSetting = NSSelectorFromString(@"userValueForSetting:");
    SEL effectiveSetting = NSSelectorFromString(@"effectiveValueForSetting:");
    SEL setSetting = NSSelectorFromString(@"setValue:forSetting:");
    if (argc == 2 && strcmp(argv[1], "lockconfig") == 0) {
      id user = connection ? ((id (*)(id, SEL, id))objc_msgSend)(
                                 connection, getSetting, @"maxInactivity")
                           : nil;
      id effective = connection
                         ? ((id (*)(id, SEL, id))objc_msgSend)(
                               connection, effectiveSetting, @"maxInactivity")
                         : nil;
      printf("IOS_LOCK_CONFIG user=%s effective=%s\n",
             [[user description] UTF8String],
             [[effective description] UTF8String]);
      return connection ? 0 : 10;
    }
    if (argc == 2 && strcmp(argv[1], "holdawake") == 0) {
      void *iokit =
          dlopen("/System/Library/Frameworks/IOKit.framework/IOKit", RTLD_NOW);
      int (*create)(CFStringRef, uint32_t, CFStringRef, uint32_t *) =
          dlsym(iokit, "IOPMAssertionCreateWithName");
      int (*release)(uint32_t) = dlsym(iokit, "IOPMAssertionRelease");
      uint32_t assertion = 0;
      int code =
          create ? create(CFSTR("PreventUserIdleDisplaySleep"), 255,
                          CFSTR("Flex physical-device benchmark"), &assertion)
                 : -1;
      printf("IOS_AWAKE_ASSERTION code=%d id=%u\n", code, assertion);
      fflush(stdout);
      if (code != 0 || !release)
        return 9;
      id previous = ((id (*)(id, SEL, id))objc_msgSend)(connection, getSetting,
                                                        @"maxInactivity");
      ((void (*)(id, SEL, id, id))objc_msgSend)(connection, setSetting,
                                                @(INT_MAX), @"maxInactivity");
      printf("IOS_AUTOLOCK original=%s effective=%s\n",
             [[previous description] UTF8String],
             [[((id (*)(id, SEL, id))objc_msgSend)(
                 connection, effectiveSetting, @"maxInactivity") description]
                 UTF8String]);
      fflush(stdout);
      signal(SIGTERM, stop);
      signal(SIGINT, stop);
      signal(SIGHUP, stop);
      for (int seconds = 0; running && seconds < 1800; ++seconds)
        sleep(1);
      ((void (*)(id, SEL, id, id))objc_msgSend)(connection, setSetting,
                                                previous, @"maxInactivity");
      release(assertion);
      return 0;
    }
    void *springboard =
        dlopen("/System/Library/PrivateFrameworks/"
               "SpringBoardServices.framework/SpringBoardServices",
               RTLD_NOW);
    mach_port_t (*server)(void) =
        dlsym(springboard, "SBSSpringBoardServerPort");
    void (*lockStatus)(mach_port_t, BOOL *, BOOL *) =
        dlsym(springboard, "SBGetScreenLockStatus");
    void (*undim)(void) = dlsym(springboard, "SBSUndimScreen");
    if (!server || !lockStatus || !undim)
      return 1;
    BOOL locked = NO, passcode = NO;
    lockStatus(server(), &locked, &passcode);
    fprintf(stderr, "IOS_SCREEN locked=%d passcode=%d\n", locked, passcode);
    if (argc == 2 && strcmp(argv[1], "keepawake") == 0) {
      undim();
      return locked ? 8 : 0;
    }
    undim();
    if (argc > 1) {
      Class cls = NSClassFromString(@"LSApplicationWorkspace");
      SEL selector = NSSelectorFromString(@"openApplicationWithBundleID:");
      id workspace = ((id (*)(id, SEL))objc_msgSend)(
          cls, NSSelectorFromString(@"defaultWorkspace"));
      if (![workspace respondsToSelector:selector])
        return 4;
      BOOL opened = ((BOOL (*)(id, SEL, id))objc_msgSend)(
          workspace, selector, [NSString stringWithUTF8String:argv[1]]);
      fprintf(stderr, "IOS_LAUNCH opened=%d\n", opened);
      return opened ? 0 : 5;
    }
    if (!locked)
      return 0;
    if (passcode)
      return 6;
    void *library =
        dlopen("/System/Library/Frameworks/IOKit.framework/IOKit", RTLD_NOW);
    CFTypeRef (*clientCreate)(CFAllocatorRef) =
        dlsym(library, "IOHIDEventSystemClientCreate");
    CFTypeRef (*keyCreate)(CFAllocatorRef, uint64_t, uint32_t, uint32_t,
                           Boolean, uint32_t) =
        dlsym(library, "IOHIDEventCreateKeyboardEvent");
    void (*dispatch)(CFTypeRef, CFTypeRef) =
        dlsym(library, "IOHIDEventSystemClientDispatchEvent");
    if (!clientCreate || !keyCreate || !dispatch)
      return 2;
    CFTypeRef client = clientCreate(kCFAllocatorDefault);
    if (!client)
      return 3;
    // Short Home presses wake and unlock a device without a configured
    // passcode.
    for (int press = 0; press < 2; ++press) {
      for (int down = 1; down >= 0; --down) {
        CFTypeRef event = keyCreate(kCFAllocatorDefault, mach_absolute_time(),
                                    0x0c, 0x40, down, 0);
        if (!event) {
          CFRelease(client);
          return 7;
        }
        dispatch(client, event);
        CFRelease(event);
        usleep(80000);
      }
      usleep(300000);
    }
    CFRelease(client);
    lockStatus(server(), &locked, &passcode);
    return locked ? 8 : 0;
  }
}
