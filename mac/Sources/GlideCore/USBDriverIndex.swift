import Foundation

/// macOS drivers that match a USB device by vendor and product, whatever its class (USB_REDIRECTION.md
/// §4.4, PROTOCOL.md §8.5). The descriptor check only lets HID and CCID interfaces through, but a
/// kext or dext personality on IOUSBHostDevice or IOUSBHostInterface that names idVendor (and
/// optionally idProduct) and no bInterfaceClass or bDeviceClass binds to any device with those IDs:
/// a viewer could pick IDs that reach it. So does one whose classes are all ones an allowed device
/// can have (0, 0xEF, HID, CCID): a vendor's own HID or CCID driver, not the generic one; and one on
/// the HID layer (IOHIDInterface or IOHIDDevice) that names a VendorID, which every HID interface
/// reaches. The host refuses such devices at UsbAttach (reason 2), and Apple's vendor id outright.
///
/// Sans-IO: built from IOKitPersonalities dictionaries (glide-host reads the Info.plists).
/// Conservative: bcdDevice, bcdDeviceRange, idProductBlackList, bInterfaceNumber,
/// bConfigurationValue, bInterfaceSubClass and HID usages don't narrow a personality here (a device
/// can claim any of them), and a value it can't read counts as matching (a class as one an allowed
/// device has, a product list or mask as every product). Only AppleUSBHostMergeProperties
/// personalities are skipped: they merge properties into the device and bind nothing.
public struct USBDriverIndex: Sendable, Equatable {
    public struct Entry: Sendable, Equatable {
        public var vendor: UInt16
        /// nil: every product of the vendor.
        public var products: [UInt16]?
        /// idProductMask: a product matches when `product & mask == p & mask` for one of `products`.
        public var mask: UInt16?
        /// "bundle id: personality name", for the log and the refusal.
        public var name: String

        public func matches(_ product: UInt16) -> Bool {
            guard let products else { return true }
            let m = mask ?? 0xFFFF
            return products.contains { $0 & m == product & m }
        }
    }

    static let providers: Set<String> = ["IOUSBHostDevice", "IOUSBHostInterface", "IOUSBDevice", "IOUSBInterface"]
    /// The HID layer above an allowed HID interface, with its own matching keys.
    static let hidProviders: Set<String> = ["IOHIDInterface", "IOHIDDevice"]
    static let classKeys = ["bInterfaceClass", "bDeviceClass"]
    /// The matching keys of each layer: vendor, vendor array, product, product array, mask.
    static let usbKeys = (vendor: "idVendor", vendors: "idVendorArray", product: "idProduct", products: "idProductArray", mask: "idProductMask")
    static let hidKeys = (vendor: "VendorID", vendors: "VendorIDArray", product: "ProductID", products: "ProductIDArray", mask: "ProductIDMask")
    /// Classes a device that passes the descriptor check can have (by default): a personality
    /// naming only these still reaches it by its IDs.
    static let reachableClasses: Set<UInt16> = [0x00, 0x03, 0x0B, 0xEF]
    static let bindsNothing: Set<String> = ["AppleUSBHostMergeProperties"]

    public private(set) var byVendor: [UInt16: [Entry]] = [:]
    public var count: Int { byVendor.values.reduce(0) { $0 + $1.count } }

    public init() {}

    /// The personalities of one bundle (its Info.plist's IOKitPersonalities).
    public mutating func add(personalities: [String: Any], bundle: String) {
        for (name, p) in personalities.sorted(by: { $0.key < $1.key }) {
            guard let p = p as? [String: Any] else { continue }
            for e in Self.entries(p, name: "\(bundle): \(name)") { byVendor[e.vendor, default: []].append(e) }
        }
    }

    /// The vendor-and-product entries of one personality (several with idVendorArray); none if it
    /// isn't on a USB device or interface, names a class an allowed device can't have, or names no
    /// vendor.
    public static func entries(_ p: [String: Any], name: String) -> [Entry] {
        guard let provider = p["IOProviderClass"] as? String else { return [] }
        let k: (vendor: String, vendors: String, product: String, products: String, mask: String)
        if providers.contains(provider) {
            k = usbKeys
            // A class it can't read counts as one an allowed device has.
            let classes = classKeys.compactMap { p[$0] }
            if !classes.isEmpty && !classes.allSatisfy({ number($0).map(reachableClasses.contains) ?? true }) { return [] }
        } else if hidProviders.contains(provider) {
            k = hidKeys
        } else {
            return []
        }
        if let c = p["IOClass"] as? String, bindsNothing.contains(c) { return [] }
        var vendors: [UInt16] = []
        if let v = p[k.vendor].flatMap(number) { vendors.append(v) }
        if let a = p[k.vendors] as? [Any] { vendors += a.compactMap(number) }
        guard !vendors.isEmpty else { return [] }
        // nil: every product. A product key present but not all readable counts as every product.
        var products: [UInt16]? = []
        var unreadable = false
        if let raw = p[k.products] {
            let a = raw as? [Any] ?? []
            let n = a.compactMap(number)
            if n.count != a.count || a.isEmpty { unreadable = true }
            products? += n
        }
        if let raw = p[k.product] {
            if let v = number(raw) { products?.append(v) } else { unreadable = true }
        }
        if unreadable || products?.isEmpty == true { products = nil }
        // A mask it can't read: every product.
        var mask: UInt16?
        if let raw = p[k.mask] { mask = number(raw) ?? 0 }
        return vendors.map { Entry(vendor: $0, products: products, mask: mask, name: name) }
    }

    /// Apple's USB vendor id: refused whatever the drivers (Apple's own match by it, on every layer).
    public static let appleVendor: UInt16 = 0x05AC

    /// The first driver that matches these IDs by vendor and product, if any.
    public func match(vendor: UInt16, product: UInt16) -> Entry? {
        byVendor[vendor]?.first { $0.matches(product) }
    }

    /// A personality number: an integer, or a string in decimal or 0x hex; within 16 bits.
    static func number(_ v: Any) -> UInt16? {
        let n: Int?
        switch v {
        case let i as Int: n = i
        case let x as NSNumber: n = x.intValue
        case let s as String:
            let t = s.trimmingCharacters(in: .whitespaces).lowercased()
            n = t.hasPrefix("0x") ? Int(t.dropFirst(2), radix: 16) : Int(t)
        default: n = nil
        }
        guard let n, (0...0xFFFF).contains(n) else { return nil }
        return UInt16(n)
    }

    // MARK: reading the installed drivers

    /// Where kexts and dexts are installed (Apple's own, the cryptex-like /Library/Apple, third
    /// parties', system extensions).
    public static let roots = ["/System/Library/Extensions", "/Library/Apple/System/Library/Extensions", "/Library/Extensions",
                               "/System/Library/DriverExtensions", "/Library/DriverExtensions", "/Library/SystemExtensions"]

    /// The installed drivers: every kext and dext bundle under `roots` (their plug-ins too, and in
    /// /Library/SystemExtensions one folder down). Unreadable bundles are skipped.
    public static func scan(roots: [String]) -> USBDriverIndex {
        var index = USBDriverIndex()
        for root in roots {
            for b in bundles(in: root, depth: 0) { add(b, to: &index) }
        }
        return index
    }

    /// Kext and dext bundles under `dir`: its own, the plug-ins inside them, and (for
    /// /Library/SystemExtensions) those one folder down.
    private static func bundles(in dir: String, depth: Int) -> [String] {
        guard depth < 4, let names = try? FileManager.default.contentsOfDirectory(atPath: dir) else { return [] }
        var out: [String] = []
        for n in names.sorted() where !n.hasPrefix(".") {
            let path = (dir as NSString).appendingPathComponent(n)
            if n.hasSuffix(".kext") || n.hasSuffix(".dext") {
                out.append(path)
                for plugins in ["Contents/PlugIns", "PlugIns"] {
                    out += bundles(in: (path as NSString).appendingPathComponent(plugins), depth: depth + 1)
                }
            } else if depth == 0, (dir as NSString).lastPathComponent == "SystemExtensions" {
                out += bundles(in: path, depth: depth + 1)
            }
        }
        return out
    }

    private static func add(_ bundle: String, to index: inout USBDriverIndex) {
        for plist in ["Contents/Info.plist", "Info.plist"] {
            let url = URL(fileURLWithPath: (bundle as NSString).appendingPathComponent(plist))
            guard let data = try? Data(contentsOf: url),
                  let p = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any] else { continue }
            if let pers = p["IOKitPersonalities"] as? [String: Any] {
                index.add(personalities: pers, bundle: p["CFBundleIdentifier"] as? String ?? (bundle as NSString).lastPathComponent)
            }
            return
        }
    }
}

/// What bound to a presented device (the IORegistry entries under its IOUSBHostDevice): the HID and
/// USB host families' classes and user clients are expected (a security key's FIDO, CCID through
/// CryptoTokenKit's user-space reader), and only from Apple's bundles: a dext's entry has Apple's
/// class (AppleUserHIDEventService, …) whoever wrote it, so its bundle id is what tells.
/// Anything else means a driver outside HID and CCID took it, and the host detaches it
/// (USB_REDIRECTION.md §4.4). Every class here was seen on macOS 27.4 under real HID devices; the
/// list wants confirming under a YubiKey on a VM with the entitlement (a class missing from it
/// detaches a device that should have worked).
public enum USBBoundDrivers {
    public static let allowedPrefixes = ["IOUSBHost", "IOHID", "AppleUserHID", "AppleUserUSBHostHID", "AppleUSBHostCompositeDevice",
                                         "AppleUSBHostMergeProperties", "AppleUSBHostHID", "AppleHIDKeyboard", "AppleHIDMouse",
                                         "AppleUSBHostDevice", "AppleUSBHostInterface"]
    /// The USB host family's user-space access objects (IOUSBLib's and IOUSBHost.framework's), not
    /// seen on macOS 27.4 under these devices but named for macOS releases that make them.
    public static let allowedNames: Set<String> = ["AppleUSBHostLegacyClient", "AppleUSBHostFrameworkInterfaceClient"]
    public static let allowedSuffixes = ["UserClient"]
    /// Bundle ids an entry may carry (CFBundleIdentifier, from the personality that matched it).
    public static let applePrefix = "com.apple."

    /// One registry entry: its class and the bundle that matched it (nil for user clients and
    /// entries no personality made).
    public struct Entry: Equatable, Sendable {
        public var cls: String
        public var bundle: String?
        public init(_ cls: String, bundle: String? = nil) { self.cls = cls; self.bundle = bundle }
        var expected: Bool {
            (allowedNames.contains(cls) || allowedPrefixes.contains(where: cls.hasPrefix) || allowedSuffixes.contains(where: cls.hasSuffix))
                && (bundle.map { $0.hasPrefix(applePrefix) } ?? true)
        }
        var label: String { bundle.map { "\(cls) (\($0))" } ?? cls }
    }

    /// An IOUSBHostInterface under the device: its configuration and number, and the entries
    /// directly under it.
    public struct Interface: Equatable, Sendable {
        public var config: UInt8?
        public var number: UInt8?
        public var bound: [Entry]
        public init(config: UInt8?, number: UInt8?, bound: [Entry]) { self.config = config; self.number = number; self.bound = bound }
    }

    /// One IOUSBHostDevice with the presented device's ids under this controller.
    public struct Device: Equatable, Sendable {
        /// Every entry under it, the interfaces' included.
        public var entries: [Entry]
        public var interfaces: [Interface]
        /// IOKit is still matching drivers in its subtree (IOServiceGetBusyState).
        public var busy: Bool
        public init(entries: [Entry], interfaces: [Interface], busy: Bool) { self.entries = entries; self.interfaces = interfaces; self.busy = busy }
    }

    /// The entries of `entries` that aren't expected, as labels, in order, each once.
    public static func unexpected(_ entries: [Entry]) -> [String] {
        var seen = Set<String>(), out: [String] = []
        for e in entries where !e.expected {
            if seen.insert(e.label).inserted { out.append(e.label) }
        }
        return out
    }

    /// The look shows the device as macOS settled it: found, matching done, the configuration it
    /// selected has every one of its interfaces, and something is bound to one of them. Until a
    /// look does, the device's drivers aren't known (and USBBindWatch detaches it in time).
    public static func settled(_ devices: [Device], configs: [[UInt8]]) -> Bool {
        !devices.isEmpty && devices.allSatisfy { d in
            guard !d.busy, let value = d.interfaces.first?.config, d.interfaces.allSatisfy({ $0.config == value }),
                  let config = configs.first(where: { $0.count >= 9 && $0[5] == value }) else { return false }
            let expected = interfaceNumbers(config)
            let present = Set(d.interfaces.compactMap(\.number))
            return !expected.isEmpty && expected.isSubset(of: present) && d.interfaces.contains { !$0.bound.isEmpty }
        }
    }

    /// The interface numbers a configuration descriptor declares.
    static func interfaceNumbers(_ c: [UInt8]) -> Set<UInt8> {
        var out = Set<UInt8>(), p = 0
        while p + 2 <= c.count {
            let len = Int(c[p])
            guard len >= 2, p + len <= c.count else { break }
            if c[p + 1] == 4, len >= 9 { out.insert(c[p + 2]) }
            p += len
        }
        return out
    }
}

/// When a presented device's drivers are looked at, and what comes of each look (sans-IO; the
/// session walks the IORegistry every `every` seconds while the device is presented). A driver
/// outside HID and CCID detaches it at once. A device the looks can't settle (not found, matching
/// never done, its interfaces missing or nothing bound) for `deadline` seconds is detached too,
/// from the first look and again after any later look that stops settling: the check fails
/// closed.
public struct USBBindWatch: Sendable {
    public static let every: Double = 2
    public static let deadline: Double = 15

    public enum Verdict: Equatable, Sendable {
        case keep
        /// Detach it: `log` says why on the host (classes and bundles); the viewer gets a generic
        /// reason.
        case eject(log: String)
    }

    /// The last time a look settled (or the watch started).
    private var since: Double
    public private(set) var settledOnce = false

    public init(now: Double) { since = now }

    /// One look: nil when the IORegistry couldn't be read; `configs` are the device's
    /// configuration descriptors as checked before presenting it.
    public mutating func look(_ devices: [USBBoundDrivers.Device]?, configs: [[UInt8]], now: Double) -> Verdict {
        if let devices {
            let bad = USBBoundDrivers.unexpected(devices.flatMap(\.entries))
            if !bad.isEmpty { return .eject(log: "macOS bound a driver outside HID and smart card: \(bad.prefix(4).joined(separator: ", "))") }
            if USBBoundDrivers.settled(devices, configs: configs) {
                since = now
                settledOnce = true
                return .keep
            }
        }
        guard now - since >= Self.deadline else { return .keep }
        let what = devices == nil ? "the IORegistry couldn't be read"
            : devices!.isEmpty ? "it isn't in the IORegistry under this controller"
            : "its interfaces didn't come up with a driver"
        return .eject(log: "couldn't confirm its drivers for \(Int(Self.deadline)) s\(settledOnce ? " (after they were)" : ""): \(what)")
    }
}
