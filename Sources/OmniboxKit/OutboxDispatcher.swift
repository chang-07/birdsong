import Foundation

public enum OutboxDispatcher {
    public static let blockedNetworks: Set<String> = ["discord"]

    public static func dispatch(_ item: OutboxItem, beeper: BeeperClient?, configURL: URL = MailDispatch.defaultConfigURL) async throws {
        if item.envelope != nil {
            try await MailDispatch.send(item, configURL: configURL)
            return
        }
        if item.network == "iMessage" {
            try await IMessageSender.send(text: item.body, toChatGUID: item.conversationExternalID)
            return
        }
        guard let beeper else { throw ConnectorError("no Beeper token available to send this") }
        let live = try await beeper.chat(id: item.conversationExternalID)
        if let net = live.network?.lowercased(), blockedNetworks.contains(net) {
            throw ConnectorError("sending on \(net) is blocked by policy")
        }
        _ = try await beeper.send(chatID: item.conversationExternalID, text: item.body)
    }
}
