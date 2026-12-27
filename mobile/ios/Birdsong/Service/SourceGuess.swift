import Foundation

extension Source {
    /// The network of a synced conversation. The replica knows only whether an
    /// account is mail or chat and its label (for example "WhatsApp" or "Beeper ·
    /// Signal"), so the label decides. Mail is always `.mail`; an unknown chat
    /// label is `.matrix`, the network the Mac reads chats through.
    static func guess(isEmail: Bool, label: String, network: String? = nil) -> Source {
        if isEmail { return .mail }
        if let network, let s = Source(rawValue: network.lowercased()) { return s }
        let text = label.lowercased()
        // Specific names before "beeper" and "matrix": a Beeper account label often names the network.
        let order: [Source] = [.whatsApp, .iMessage, .sms, .slack, .telegram, .teams, .googleChat, .signal, .instagram, .beeper, .matrix]
        for s in order where text.contains(s.displayName.lowercased()) || text.contains(s.rawValue) {
            return s
        }
        return .matrix
    }
}
