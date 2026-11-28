// Conversation deep links in the desktop's grammar (crates/ui/src/links.rs):
// `zeron://open/chat/<chatId>?workspace=<locator>`. The desktop's copy-link
// action writes them, so a link pasted from the Mac opens the same chat on
// the phone. `workspace` is optional here: the phone routes by chat id and
// only opens chats its own registry knows, which is the same guard the
// locator gives the desktop. `zeron://callback` stays WorkOS's.
//
// Shared with the widget extension (Live Activity and widget taps build these
// URLs), so Foundation only; the app's router is DeepLinkRouter.

import Foundation

enum ZeronDeepLink {
    static let prefix = "zeron://open/chat/"

    struct Conversation: Equatable {
        var chatId: String
        var workspace: String?
    }

    /// links.rs `zeron_conversation_link`, same percent-encoding.
    static func url(chatId: String, workspace: String? = nil) -> URL? {
        guard !chatId.isEmpty else { return nil }
        var raw = prefix + encode(chatId)
        if let workspace { raw += "?workspace=" + encode(workspace) }
        return URL(string: raw)
    }

    /// An in-app chat link: `zeron-chat:<id>` (what an agent writes) or
    /// `zeron://open/chat/<id>` (the conversation deep link). The phone opens
    /// either by id; a workspace locator stays optional.
    static func inAppChatId(_ url: URL) -> String? {
        if url.scheme?.caseInsensitiveCompare("zeron-chat") == .orderedSame {
            // A query or fragment is not part of a chat id. URL parsing would
            // otherwise keep only the path and open the wrong chat.
            guard url.query == nil, url.fragment == nil else { return nil }
            return isPlainChatId(url.path) ? url.path : nil
        }
        return parse(url)?.chatId
    }

    /// chat_mentions.rs `is_plain_chat_id`.
    static func isPlainChatId(_ id: String) -> Bool {
        let bytes = Array(id.utf8)
        return !bytes.isEmpty && bytes.count <= 128 && bytes.allSatisfy { byte in
            (byte >= UInt8(ascii: "a") && byte <= UInt8(ascii: "z"))
                || (byte >= UInt8(ascii: "A") && byte <= UInt8(ascii: "Z"))
                || (byte >= UInt8(ascii: "0") && byte <= UInt8(ascii: "9"))
                || byte == UInt8(ascii: "-")
                || byte == UInt8(ascii: "_")
        }
    }

    /// links.rs `parse_zeron_conversation_link`, with the locator optional.
    static func parse(_ url: URL) -> Conversation? {
        let raw = url.absoluteString
        guard raw.hasPrefix(prefix) else { return nil }
        let rest = raw.dropFirst(prefix.count)
        let idPart = rest.prefix { $0 != "?" }
        let query = rest.firstIndex(of: "?").map { rest[rest.index(after: $0)...] }
        guard !idPart.isEmpty, !idPart.contains("/"),
              let chatId = idPart.removingPercentEncoding, !chatId.isEmpty else { return nil }
        var workspace: String?
        if let query {
            for item in query.split(separator: "&") where item.hasPrefix("workspace=") {
                guard let value = item.dropFirst("workspace=".count).removingPercentEncoding else { return nil }
                workspace = value
                break
            }
        }
        return Conversation(chatId: chatId, workspace: workspace)
    }

    /// links.rs `encode_component`: unreserved bytes pass, the rest escape.
    private static func encode(_ value: String) -> String {
        var out = ""
        for byte in value.utf8 {
            switch byte {
            case UInt8(ascii: "a")...UInt8(ascii: "z"), UInt8(ascii: "A")...UInt8(ascii: "Z"),
                 UInt8(ascii: "0")...UInt8(ascii: "9"), UInt8(ascii: "-"), UInt8(ascii: "_"),
                 UInt8(ascii: "."), UInt8(ascii: "~"):
                out.append(Character(UnicodeScalar(byte)))
            default:
                out += String(format: "%%%02X", byte)
            }
        }
        return out
    }
}
