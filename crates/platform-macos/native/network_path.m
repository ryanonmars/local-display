#import <Foundation/Foundation.h>
#import <SystemConfiguration/SystemConfiguration.h>

#include <ifaddrs.h>
#include <netinet/in.h>

static const void *address_bytes(const struct sockaddr *address, size_t length) {
    if (!address) return NULL;
    if (address->sa_family == AF_INET && length == 4) {
        return &((const struct sockaddr_in *)address)->sin_addr;
    }
    if (address->sa_family == AF_INET6 && length == 16) {
        return &((const struct sockaddr_in6 *)address)->sin6_addr;
    }
    return NULL;
}

// Classify the host interface carrying the session. Duplicate addresses
// (e.g. scoped IPv6 addresses) cannot be assigned to an unambiguous path.
int ld_network_path(const uint8_t *bytes, size_t length) {
    @autoreleasepool {
        struct ifaddrs *list = NULL;
        if (getifaddrs(&list) != 0) return 0;
        NSMutableSet<NSString *> *names = [NSMutableSet set];
        for (struct ifaddrs *entry = list; entry; entry = entry->ifa_next) {
            const void *candidate = address_bytes(entry->ifa_addr, length);
            if (candidate && entry->ifa_name && memcmp(candidate, bytes, length) == 0) {
                NSString *name = [NSString stringWithUTF8String:entry->ifa_name];
                if (name) [names addObject:name];
            }
        }
        freeifaddrs(list);
        if (names.count != 1) return 0;
        NSArray *interfaces = CFBridgingRelease(SCNetworkInterfaceCopyAll());
        for (id entry in interfaces) {
            SCNetworkInterfaceRef interface = (__bridge SCNetworkInterfaceRef)entry;
            NSString *name = (__bridge NSString *)SCNetworkInterfaceGetBSDName(interface);
            if (name && [names containsObject:name]) {
                CFStringRef type = SCNetworkInterfaceGetInterfaceType(interface);
                if (!type) return 0;
                if (CFEqual(type, kSCNetworkInterfaceTypeIEEE80211)) return 1;
                if (CFEqual(type, kSCNetworkInterfaceTypeEthernet)
                    || CFEqual(type, kSCNetworkInterfaceTypeBond)
                    || CFEqual(type, kSCNetworkInterfaceTypeFireWire)) return 2;
                return 0;
            }
        }
        return 0;
    }
}
