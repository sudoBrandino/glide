import Foundation

/// macOS drivers that match a USB device by vendor and product, whatever its class (USB_REDIRECTION.md
/// §4.4, PROTOCOL.md §8.5). The descriptor check only lets HID and CCID interfaces through, but a
/// kext or dext personality on IOUSBHostDevice or IOUSBHostInterface that names idVendor (and
/// optionally idProduct) and no bInterfaceClass or bDeviceClass binds to any device with those IDs:
/// a viewer could pick IDs that reach it. So does one whose classes are all ones an allowed device
/// can have (0, 0xEF, HID, CCID): a vendor's own HID or CCID driver, not the generic one. The host
/// refuses such devices at UsbAttach (reason 2).
///
/// Sans-IO: built from IOKitPersonalities dictionaries (glide-host reads the Info.plists).
/// Conservative: bcdDevice, bcdDeviceRange, idProductBlackList, bInterfaceNumber,
/// bConfigurationValue and bInterfaceSubClass don't narrow a personality here (a device can claim
/// any of them). Only AppleUSBHostMergeProperties personalities are skipped: they merge
/// properties into the device and bind nothing.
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
    static let classKeys = ["bInterfaceClass", "bDeviceClass"]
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
        guard let provider = p["IOProviderClass"] as? String, providers.contains(provider) else { return [] }
        let classes = classKeys.compactMap { p[$0] }
        if !classes.isEmpty && !classes.allSatisfy({ number($0).map(reachableClasses.contains) ?? false }) { return [] }
        if let c = p["IOClass"] as? String, bindsNothing.contains(c) { return [] }
        var vendors: [UInt16] = []
        if let v = p["idVendor"].flatMap(number) { vendors.append(v) }
        if let a = p["idVendorArray"] as? [Any] { vendors += a.compactMap(number) }
        guard !vendors.isEmpty else { return [] }
        var products: [UInt16]?
        if let a = p["idProductArray"] as? [Any] { products = a.compactMap(number) }
        if let v = p["idProduct"].flatMap(number) { products = (products ?? []) + [v] }
        if products?.isEmpty == true { products = nil }  // an array of nothing usable: every product
        let mask = p["idProductMask"].flatMap(number)
        return vendors.map { Entry(vendor: $0, products: products, mask: mask, name: name) }
    }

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

/// What bound to a presented device (the IORegistry classes under its IOUSBHostDevice): the HID and
/// USB host families and user clients are expected (a security key's FIDO, CCID through
/// CryptoTokenKit's user-space reader); anything else means a driver outside HID and CCID took
/// it, and the host detaches it (USB_REDIRECTION.md §4.4). The list wants confirming on a VM with
/// the entitlement: a class missing from it detaches a device that should have worked.
public enum USBBoundDrivers {
    public static let allowedPrefixes = ["IOUSBHost", "IOHID", "AppleUserHID", "AppleUserUSBHostHID", "AppleUSBHostCompositeDevice",
                                         "AppleUSBHostMergeProperties", "AppleUSBHostHID", "AppleHIDKeyboard", "AppleHIDMouse",
                                         "AppleUSBHostDevice", "AppleUSBHostInterface"]
    public static let allowedSuffixes = ["UserClient"]

    /// The classes of `names` that aren't expected, in order, each once.
    public static func unexpected(_ names: [String]) -> [String] {
        var seen = Set<String>(), out: [String] = []
        for n in names where !allowedPrefixes.contains(where: n.hasPrefix) && !allowedSuffixes.contains(where: n.hasSuffix) {
            if seen.insert(n).inserted { out.append(n) }
        }
        return out
    }
}
