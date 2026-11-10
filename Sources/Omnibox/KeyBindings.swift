import SwiftUI
import AppKit

enum ShortcutAction: String, CaseIterable, Identifiable {
    case newAsk, palette, search, shortcuts, accounts, approvals
    case nextChat, previousChat, nextSection, previousSection, toggleSidebar
    case assistant, inbox, unread, archived, calendar
    case reply, summarize, suggestReply, toggleRead, archive, mute
    case zoomIn, zoomOut, actualSize

    var id: String { rawValue }

    var title: String {
        switch self {
        case .newAsk: "New ask"
        case .palette: "Command palette"
        case .search: "Search"
        case .shortcuts: "Keyboard shortcuts"
        case .accounts: "Accounts"
        case .approvals: "Drafts to approve"
        case .nextChat: "Next chat"
        case .previousChat: "Previous chat"
        case .nextSection: "Next sidebar item"
        case .previousSection: "Previous sidebar item"
        case .toggleSidebar: "Show / hide sidebar"
        case .assistant: "Assistant"
        case .inbox: "Inbox"
        case .unread: "Unread"
        case .archived: "Archived"
        case .calendar: "Calendar"
        case .reply: "Jump to the message box"
        case .summarize: "Summarize"
        case .suggestReply: "Suggest a reply"
        case .toggleRead: "Mark read / unread"
        case .archive: "Archive"
        case .mute: "Mute"
        case .zoomIn: "Zoom in"
        case .zoomOut: "Zoom out"
        case .actualSize: "Actual size"
        }
    }

    var group: String {
        switch self {
        case .newAsk, .palette, .search, .shortcuts, .accounts, .approvals: "General"
        case .nextChat, .previousChat, .nextSection, .previousSection, .toggleSidebar,
             .assistant, .inbox, .unread, .archived, .calendar: "Navigate"
        case .reply, .summarize, .suggestReply, .toggleRead, .archive, .mute: "Conversation"
        case .zoomIn, .zoomOut, .actualSize: "View"
        }
    }

    var defaultBinding: KeyBinding? {
        switch self {
        case .newAsk: KeyBinding("n", [.command])
        case .palette: KeyBinding("k", [.command])
        case .search: KeyBinding("f", [.command])
        case .shortcuts: KeyBinding("/", [.command])
        case .accounts: KeyBinding(",", [.command])
        case .approvals: KeyBinding("e", [.command, .shift])
        case .nextChat: KeyBinding("]", [.command, .shift])
        case .previousChat: KeyBinding("[", [.command, .shift])
        case .nextSection: KeyBinding(KeyBinding.down, [.option])
        case .previousSection: KeyBinding(KeyBinding.up, [.option])
        case .toggleSidebar: KeyBinding("s", [.command, .control])
        case .assistant: KeyBinding("1", [.command])
        case .inbox: KeyBinding("2", [.command])
        case .unread: KeyBinding("3", [.command])
        case .archived: KeyBinding("4", [.command])
        case .calendar: KeyBinding("5", [.command])
        case .reply: KeyBinding("l", [.command])
        case .summarize: KeyBinding("s", [.command, .shift])
        case .suggestReply: KeyBinding("r", [.command, .shift])
        case .toggleRead: KeyBinding("u", [.command, .shift])
        case .archive: KeyBinding("e", [.command])
        case .mute: KeyBinding("m", [.command, .shift])
        case .zoomIn: KeyBinding("=", [.command])
        case .zoomOut: KeyBinding("-", [.command])
        case .actualSize: KeyBinding("0", [.command])
        }
    }
}

struct KeyBinding: Hashable, Codable {
    static let up = "↑", down = "↓", left = "←", right = "→"
    static let returnKey = "↵", tab = "⇥", space = "space", delete = "⌫", escape = "esc"

    var key: String
    var modifiers: Int

    init(_ key: String, _ modifiers: NSEvent.ModifierFlags) {
        self.key = key
        self.modifiers = Int(modifiers.intersection([.command, .shift, .option, .control]).rawValue)
    }

    var flags: NSEvent.ModifierFlags { NSEvent.ModifierFlags(rawValue: UInt(truncatingIfNeeded: modifiers)) }

    var display: String {
        var s = ""
        if flags.contains(.control) { s += "⌃" }
        if flags.contains(.option) { s += "⌥" }
        if flags.contains(.shift) { s += "⇧" }
        if flags.contains(.command) { s += "⌘" }
        return s + (key.count == 1 ? key.uppercased() : key)
    }

    var keyboardShortcut: KeyboardShortcut {
        var mods: EventModifiers = []
        let shifted = flags.contains(.shift) ? Self.shiftedSymbols[key] : nil
        if flags.contains(.command) { mods.insert(.command) }
        if flags.contains(.shift) && shifted == nil { mods.insert(.shift) }
        if flags.contains(.option) { mods.insert(.option) }
        if flags.contains(.control) { mods.insert(.control) }
        if let shifted { return KeyboardShortcut(KeyEquivalent(shifted), modifiers: mods) }
        return KeyboardShortcut(equivalent, modifiers: mods)
    }

    private static let shiftedSymbols: [String: Character] = [
        "[": "{", "]": "}", "\\": "|", ";": ":", "'": "\"", ",": "<", ".": ">", "/": "?",
        "-": "_", "=": "+", "`": "~", "1": "!", "2": "@", "3": "#", "4": "$", "5": "%",
        "6": "^", "7": "&", "8": "*", "9": "(", "0": ")",
    ]

    private var equivalent: KeyEquivalent {
        switch key {
        case Self.up: .upArrow
        case Self.down: .downArrow
        case Self.left: .leftArrow
        case Self.right: .rightArrow
        case Self.returnKey: .return
        case Self.tab: .tab
        case Self.space: .space
        case Self.delete: .delete
        case Self.escape: .escape
        default: KeyEquivalent(key.first ?? " ")
        }
    }

    init?(event: NSEvent) {
        let mods = event.modifierFlags.intersection([.command, .shift, .option, .control])
        let name: String
        switch event.keyCode {
        case 126: name = Self.up
        case 125: name = Self.down
        case 123: name = Self.left
        case 124: name = Self.right
        case 36, 76: name = Self.returnKey
        case 48: name = Self.tab
        case 49: name = Self.space
        case 51: name = Self.delete
        default:
            guard let chars = (event.characters(byApplyingModifiers: []) ?? event.charactersIgnoringModifiers)?.lowercased(),
                  let c = chars.first,
                  !c.isWhitespace, chars.count == 1 else { return nil }
            name = String(c)
        }
        let arrows = [Self.up, Self.down, Self.left, Self.right]
        guard !mods.subtracting(.shift).isEmpty || arrows.contains(name) && !mods.isEmpty else { return nil }
        self.init(name, mods)
    }
}

@MainActor
@Observable
final class KeyBindings {
    static let shared = KeyBindings()
    private static let defaultsKey = "birdsong.keyBindings"

    private(set) var overrides: [String: KeyBinding?] = [:]

    private init() {
        guard let data = UserDefaults.standard.data(forKey: Self.defaultsKey),
              let stored = try? JSONDecoder().decode([String: KeyBinding?].self, from: data) else { return }
        overrides = stored
    }

    func binding(_ action: ShortcutAction) -> KeyBinding? {
        if let override = overrides[action.rawValue] { return override }
        return action.defaultBinding
    }

    func shortcut(_ action: ShortcutAction) -> KeyboardShortcut? { binding(action)?.keyboardShortcut }

    func hint(_ action: ShortcutAction) -> String? { binding(action)?.display }

    func isCustom(_ action: ShortcutAction) -> Bool { overrides[action.rawValue] != nil }

    func conflict(for binding: KeyBinding, excluding action: ShortcutAction) -> ShortcutAction? {
        ShortcutAction.allCases.first { $0 != action && self.binding($0) == binding }
    }

    func set(_ binding: KeyBinding?, for action: ShortcutAction) {
        if let binding, let other = conflict(for: binding, excluding: action) {
            overrides[other.rawValue] = .some(nil)
        }
        overrides[action.rawValue] = binding == action.defaultBinding ? nil : .some(binding)
        save()
    }

    func reset(_ action: ShortcutAction) {
        overrides[action.rawValue] = nil
        save()
    }

    func resetAll() {
        overrides = [:]
        save()
    }

    private func save() {
        if let data = try? JSONEncoder().encode(overrides) {
            UserDefaults.standard.set(data, forKey: Self.defaultsKey)
        }
    }
}

extension View {
    func shortcut(_ action: ShortcutAction) -> some View {
        keyboardShortcut(KeyBindings.shared.shortcut(action))
    }
}
