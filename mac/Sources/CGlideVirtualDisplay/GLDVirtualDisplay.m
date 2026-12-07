#import "GLDVirtualDisplay.h"
#import <objc/runtime.h>
#include <string.h>

#if !__has_feature(objc_arc)
#error "GLDVirtualDisplay.m must be compiled with ARC"
#endif

// Selector declarations only (protocols, not @interfaces of the real class names): nothing here
// references the private classes' symbols, so dyld never needs them. Signatures match the runtime
// metadata (type encodings) on macOS 14 through 27; see docs/VIRTUAL_DISPLAY.md.
@protocol GLDCGVirtualDisplayDescriptor <NSObject>
- (void)setName:(NSString *)name;
- (void)setVendorID:(unsigned int)v;
- (void)setProductID:(unsigned int)v;
- (void)setMaxPixelsWide:(unsigned int)v;
- (void)setMaxPixelsHigh:(unsigned int)v;
- (void)setSizeInMillimeters:(CGSize)size;
- (void)setQueue:(dispatch_queue_t)queue;
- (void)setTerminationHandler:(void (^)(id _Nullable, id _Nullable))handler;
@optional
- (void)setSerialNumber:(unsigned int)v;  // newer name
- (void)setSerialNum:(unsigned int)v;     // older name
@end

@protocol GLDCGVirtualDisplayMode <NSObject>
- (instancetype)initWithWidth:(unsigned int)width height:(unsigned int)height refreshRate:(double)refreshRate;
@end

@protocol GLDCGVirtualDisplaySettings <NSObject>
- (void)setModes:(NSArray *)modes;
- (void)setHiDPI:(unsigned int)hiDPI;
@end

@protocol GLDCGVirtualDisplay <NSObject>
- (nullable instancetype)initWithDescriptor:(id)descriptor;
- (BOOL)applySettings:(id)settings;
- (unsigned int)displayID;
@end

static NSString *const GLDErrorDomain = @"GlideVirtualDisplay";

static NSError *GLDError(NSInteger code, NSString *msg) {
    return [NSError errorWithDomain:GLDErrorDomain code:code userInfo:@{NSLocalizedDescriptionKey : msg}];
}

static BOOL GLDMatchesMethod(Class cls, Protocol *protocol, SEL selector, BOOL required) {
    Method actual = class_getInstanceMethod(cls, selector);
    struct objc_method_description declared = protocol_getMethodDescription(protocol, selector, required, YES);
    if (!actual || !declared.types) return NO;
    NSMethodSignature *expected = [NSMethodSignature signatureWithObjCTypes:declared.types];
    NSMethodSignature *found = [NSMethodSignature signatureWithObjCTypes:method_getTypeEncoding(actual)];
    if (found.numberOfArguments != expected.numberOfArguments ||
        strcmp(found.methodReturnType, expected.methodReturnType) != 0) return NO;
    for (NSUInteger i = 0; i < found.numberOfArguments; ++i) {
        if (strcmp([found getArgumentTypeAtIndex:i], [expected getArgumentTypeAtIndex:i]) != 0) return NO;
    }
    return YES;
}

static NSString *GLDCheckClass(NSString *name, Protocol *protocol, NSArray<NSString *> *selectors) {
    Class cls = NSClassFromString(name);
    if (!cls) return [NSString stringWithFormat:@"%@ is not present in this macOS", name];
    for (NSString *s in selectors) {
        if (!GLDMatchesMethod(cls, protocol, NSSelectorFromString(s), YES))
            return [NSString stringWithFormat:@"%@ has no compatible -%@", name, s];
    }
    return nil;
}

@implementation GLDVirtualDisplay {
    id<GLDCGVirtualDisplay> _display;
    CGDirectDisplayID _displayID;
}

+ (NSString *)unavailableReason {
    static NSString *reason;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        Protocol *descriptor = @protocol(GLDCGVirtualDisplayDescriptor);
        NSString *r = GLDCheckClass(@"CGVirtualDisplayDescriptor", descriptor, @[
            @"setName:", @"setVendorID:", @"setProductID:", @"setMaxPixelsWide:", @"setMaxPixelsHigh:",
            @"setSizeInMillimeters:", @"setQueue:", @"setTerminationHandler:"
        ]);
        if (!r) {
            Class d = NSClassFromString(@"CGVirtualDisplayDescriptor");
            if (!GLDMatchesMethod(d, descriptor, @selector(setSerialNumber:), NO) &&
                !GLDMatchesMethod(d, descriptor, @selector(setSerialNum:), NO))
                r = @"CGVirtualDisplayDescriptor has no compatible serial number setter";
        }
        if (!r) r = GLDCheckClass(@"CGVirtualDisplayMode", @protocol(GLDCGVirtualDisplayMode), @[ @"initWithWidth:height:refreshRate:" ]);
        if (!r) r = GLDCheckClass(@"CGVirtualDisplaySettings", @protocol(GLDCGVirtualDisplaySettings), @[ @"setModes:", @"setHiDPI:" ]);
        if (!r) r = GLDCheckClass(@"CGVirtualDisplay", @protocol(GLDCGVirtualDisplay), @[ @"initWithDescriptor:", @"applySettings:", @"displayID" ]);
        reason = r;
    });
    return reason;
}

- (instancetype)initWithName:(NSString *)name
                    vendorID:(uint32_t)vendorID
                   productID:(uint32_t)productID
                serialNumber:(uint32_t)serialNumber
               maxPixelsWide:(uint32_t)maxPixelsWide
               maxPixelsHigh:(uint32_t)maxPixelsHigh
           sizeInMillimeters:(CGSize)sizeInMillimeters
                       queue:(dispatch_queue_t)queue
                 onTerminate:(void (^)(void))onTerminate
                       error:(NSError **)error {
    NSString *why = [GLDVirtualDisplay unavailableReason];
    if (why) {
        if (error) *error = GLDError(1, why);
        return nil;
    }
    if (!(self = [super init])) return nil;
    @try {
        id<GLDCGVirtualDisplayDescriptor> desc = [[NSClassFromString(@"CGVirtualDisplayDescriptor") alloc] init];
        if (!desc) {
            if (error) *error = GLDError(2, @"CGVirtualDisplayDescriptor init returned nil");
            return nil;
        }
        [desc setName:name];
        [desc setVendorID:vendorID];
        [desc setProductID:productID];
        if (GLDMatchesMethod([desc class], @protocol(GLDCGVirtualDisplayDescriptor), @selector(setSerialNumber:), NO)) [desc setSerialNumber:serialNumber];
        else [desc setSerialNum:serialNumber];
        [desc setMaxPixelsWide:maxPixelsWide];
        [desc setMaxPixelsHigh:maxPixelsHigh];
        [desc setSizeInMillimeters:sizeInMillimeters];
        [desc setQueue:queue];
        void (^term)(void) = [onTerminate copy];
        [desc setTerminationHandler:^(id _Nullable a, id _Nullable b) {
            (void)a; (void)b;
            if (term) term();
        }];
        _display = [[NSClassFromString(@"CGVirtualDisplay") alloc] initWithDescriptor:desc];
        if (_display) _displayID = _display.displayID;
    } @catch (NSException *e) {
        if (error) *error = GLDError(3, [NSString stringWithFormat:@"CGVirtualDisplay threw %@: %@", e.name, e.reason]);
        _display = nil;
    }
    if (!_display) {
        if (error && !*error) *error = GLDError(4, @"WindowServer refused the virtual display (initWithDescriptor: returned nil)");
        return nil;
    }
    if (_displayID == 0) {
        if (error) *error = GLDError(5, @"virtual display has no display ID");
        _display = nil;
        return nil;
    }
    _maxPixelsWide = maxPixelsWide;
    _maxPixelsHigh = maxPixelsHigh;
    return self;
}

- (CGDirectDisplayID)displayID {
    return _displayID;
}

- (BOOL)applyModeWidth:(uint32_t)width
                height:(uint32_t)height
           refreshRate:(double)refreshRate
                 hiDPI:(BOOL)hiDPI
                 error:(NSError **)error {
    if (!_display) {
        if (error) *error = GLDError(6, @"virtual display was already removed");
        return NO;
    }
    @try {
        id<GLDCGVirtualDisplayMode> mode = [[NSClassFromString(@"CGVirtualDisplayMode") alloc] initWithWidth:width height:height refreshRate:refreshRate];
        id<GLDCGVirtualDisplaySettings> settings = [[NSClassFromString(@"CGVirtualDisplaySettings") alloc] init];
        if (!mode || !settings) {
            if (error) *error = GLDError(7, @"could not build CGVirtualDisplaySettings");
            return NO;
        }
        [settings setModes:@[ mode ]];
        [settings setHiDPI:hiDPI ? 1 : 0];
        if (![_display applySettings:settings]) {
            if (error) *error = GLDError(8, [NSString stringWithFormat:@"applySettings: refused %ux%u @ %.0f Hz%@", width, height, refreshRate, hiDPI ? @" HiDPI" : @""]);
            return NO;
        }
        return YES;
    } @catch (NSException *e) {
        if (error) *error = GLDError(9, [NSString stringWithFormat:@"applySettings: threw %@: %@", e.name, e.reason]);
        return NO;
    }
}

- (void)invalidate {
    _displayID = 0;
    _display = nil;
}

@end
