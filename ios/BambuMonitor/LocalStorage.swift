import Foundation
import Security

enum Keychain {
    private static var item: [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: Bundle.main.bundleIdentifier ?? "BambuMonitor",
            kSecAttrAccount as String: "monitor-api",
        ]
    }

    static func read() throws -> String? {
        var query = item
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data else {
            throw NSError(domain: NSOSStatusErrorDomain, code: Int(status))
        }
        return String(data: data, encoding: .utf8)
    }

    static func write(_ token: String?) throws {
        let status: OSStatus
        if let token {
            let values: [String: Any] = [
                kSecValueData as String: Data(token.utf8),
                kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
            ]
            let result = SecItemUpdate(item as CFDictionary, values as CFDictionary)
            status =
                result == errSecItemNotFound
                ? SecItemAdd(item.merging(values) { _, new in new } as CFDictionary, nil) : result
        } else {
            status = SecItemDelete(item as CFDictionary)
            if status == errSecItemNotFound { return }
        }
        if status != errSecSuccess { throw NSError(domain: NSOSStatusErrorDomain, code: Int(status)) }
    }
}

struct LocalStorage {
    var defaults = UserDefaults.standard

    private struct Cache: Codable {
        let address: String
        let snapshot: PrinterState
    }

    var address: String { defaults.string(forKey: "server") ?? "" }
    var removalPending: Bool {
        get { defaults.bool(forKey: "removalPending") }
        nonmutating set { defaults.set(newValue, forKey: "removalPending") }
    }
    var preferences: Preferences {
        guard let data = defaults.data(forKey: "preferences"),
            let result = try? JSONDecoder().decode(Preferences.self, from: data)
        else { return Preferences() }
        return result
    }

    var deviceID: String {
        if let id = defaults.string(forKey: "device") { return id }
        let id = UUID().uuidString.lowercased()
        defaults.set(id, forKey: "device")
        return id
    }

    func save(address: String, preferences: Preferences) {
        defaults.set(address, forKey: "server")
        defaults.set(try? JSONEncoder().encode(preferences), forKey: "preferences")
    }

    func cache(_ state: PrinterState, for address: String) {
        defaults.set(try? JSONEncoder().encode(Cache(address: address, snapshot: state)), forKey: "cache")
    }

    func cached(for address: String) -> PrinterState? {
        guard let data = defaults.data(forKey: "cache"),
            let cached = try? JSONDecoder().decode(Cache.self, from: data),
            cached.address == address, !address.isEmpty
        else { return nil }
        return cached.snapshot
    }

    func reset() {
        for key in [
            "server", "preferences", "cache", "lastActivity", "lastActivityTime", "dismissedJob",
            "removalPending",
        ] {
            defaults.removeObject(forKey: key)
        }
    }
}
