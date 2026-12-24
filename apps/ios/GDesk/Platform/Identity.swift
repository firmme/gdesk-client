import Foundation
import Security

enum IdentityFailure: Error, LocalizedError {
    case keychain(OSStatus), invalid
    var errorDescription: String? {
        switch self {
        case .invalid: return "设备身份记录格式无效。已保留原记录，没有创建第二个设备。"
        case .keychain(let status): return "无法打开设备身份（\(status)）。请解锁设备后重试。"
        }
    }
}

/// One stable mobile-controller seed, never logged, exported, synchronized or placed in preferences.
enum DeskIdentity {
    static func seed(service: String = "fun.gblg.gdesk.ios.device") throws -> Data {
        let query: [String:Any] = [kSecClass as String:kSecClassGenericPassword,
            kSecAttrService as String:service, kSecAttrAccount as String:"identity-v1",
            kSecAttrSynchronizable as String:false]
        func read() throws -> Data? {
            var lookup=query; lookup[kSecReturnData as String]=true; lookup[kSecMatchLimit as String]=kSecMatchLimitOne
            var found: CFTypeRef?
            let status=SecItemCopyMatching(lookup as CFDictionary,&found)
            if status == errSecItemNotFound { return nil }
            guard status == errSecSuccess else { throw IdentityFailure.keychain(status) }
            guard let secret=found as? Data, secret.count==32 else {throw IdentityFailure.invalid}
            return secret
        }
        if let old=try read(){return old}
        var seed=Data(count:32)
        let result=seed.withUnsafeMutableBytes { SecRandomCopyBytes(kSecRandomDefault,$0.count,$0.baseAddress!) }
        guard result == errSecSuccess else {throw IdentityFailure.keychain(result)}
        var insert=query; insert[kSecValueData as String]=seed
        insert[kSecAttrAccessible as String]=kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        let result2=SecItemAdd(insert as CFDictionary,nil)
        if result2 == errSecDuplicateItem, let existing=try read(){ return existing }
        guard result2 == errSecSuccess else { throw IdentityFailure.keychain(result2) }
        return seed
    }
}
