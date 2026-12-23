import Carbon.HIToolbox

enum VoiceShortcutAction: String, Identifiable, CaseIterable {
    case toggle = "4"
    case hold = "2"
    case stop = "3"
    case volumeUp = "5"
    case volumeDown = "6"

    var optional: Bool { self == .volumeUp || self == .volumeDown }

    var id: Self { self }
    var button: String {
        switch self {
        case .toggle: "录音与暂停键"
        case .hold: "MARK 键"
        case .stop: "STOP 键"
        case .volumeUp: "音量加键"
        case .volumeDown: "音量减键"
        }
    }
}

struct VoiceShortcutMappings: Equatable {
    let toggle: Shortcut
    let hold: Shortcut
    let stop: Shortcut
    let volumeUp, volumeDown: Shortcut?

    static let defaults = Self(
        toggle: Shortcut(key: UInt16(kVK_ANSI_V), modifiers: [UInt16(kVK_RightControl), UInt16(kVK_Command)]),
        hold: Shortcut(key: VoiceShortcutKeys.fn.code, modifiers: []),
        stop: Shortcut(key: VoiceShortcutKeys.returnKey.code, modifiers: [])
    )

    init(toggle: Shortcut, hold: Shortcut, stop: Shortcut, volumeUp: Shortcut? = nil, volumeDown: Shortcut? = nil) {
        self.toggle = toggle
        self.hold = hold
        self.stop = stop
        self.volumeUp = volumeUp
        self.volumeDown = volumeDown
    }

    init(shortcuts: [String: Shortcut]) {
        self.init(toggle: shortcuts[VoiceShortcutAction.toggle.rawValue] ?? Self.defaults.toggle,
                  hold: shortcuts[VoiceShortcutAction.hold.rawValue] ?? Self.defaults.hold,
                  stop: shortcuts[VoiceShortcutAction.stop.rawValue] ?? Self.defaults.stop,
                  volumeUp: shortcuts[VoiceShortcutAction.volumeUp.rawValue],
                  volumeDown: shortcuts[VoiceShortcutAction.volumeDown.rawValue])
    }

    subscript(_ action: VoiceShortcutAction) -> Shortcut? {
        switch action {
        case .toggle: toggle
        case .hold: hold
        case .stop: stop
        case .volumeUp: volumeUp
        case .volumeDown: volumeDown
        }
    }

    func replacing(_ action: VoiceShortcutAction, with shortcut: Shortcut?) -> Self {
        Self(toggle: action == .toggle ? shortcut ?? toggle : toggle,
             hold: action == .hold ? shortcut ?? hold : hold,
             stop: action == .stop ? shortcut ?? stop : stop,
             volumeUp: action == .volumeUp ? shortcut : volumeUp,
             volumeDown: action == .volumeDown ? shortcut : volumeDown)
    }

    var conflicts: Bool {
        let assigned = VoiceShortcutAction.allCases.compactMap { self[$0] }
        return assigned.enumerated().contains { i, item in
            assigned.dropFirst(i + 1).contains { item.conflictsWithVoiceShortcut($0) }
        }
    }
}

extension SetVoiceShortcuts {
    init(mappings: VoiceShortcutMappings) {
        self.init(toggle: mappings.toggle, hold: mappings.hold, stop: mappings.stop,
                  volumeUp: mappings.volumeUp, volumeDown: mappings.volumeDown)
    }
}

enum VoiceModifier: String, CaseIterable {
    case control = "Control"
    case option = "Option"
    case shift = "Shift"
    case command = "Command"

    enum Side: String, CaseIterable {
        case left = "左"
        case right = "右"
    }

    func key(_ side: Side) -> VoiceShortcutKey {
        let code = switch (self, side) {
        case (.control, .left): kVK_Control
        case (.control, .right): kVK_RightControl
        case (.option, .left): kVK_Option
        case (.option, .right): kVK_RightOption
        case (.shift, .left): kVK_Shift
        case (.shift, .right): kVK_RightShift
        case (.command, .left): kVK_Command
        case (.command, .right): kVK_RightCommand
        }
        return VoiceShortcutKey(code, "\(side.rawValue) \(rawValue)")
    }
}

struct VoiceShortcutKey {
    let code: UInt16
    let title: String

    init(_ code: Int, _ title: String) {
        self.code = UInt16(code)
        self.title = title
    }
}

enum VoiceShortcutKeys {
    static let fn = VoiceShortcutKey(kVK_Function, "Fn（地球键）")
    static let returnKey = VoiceShortcutKey(kVK_Return, "回车")
    static let functions = [
        kVK_F1, kVK_F2, kVK_F3, kVK_F4, kVK_F5, kVK_F6,
        kVK_F7, kVK_F8, kVK_F9, kVK_F10, kVK_F11, kVK_F12
    ].enumerated().map { VoiceShortcutKey($0.element, "F\($0.offset + 1)") }
    static let singles = [fn, returnKey] + modifierKeys + functions
    static let main = zip(
        [kVK_ANSI_A, kVK_ANSI_B, kVK_ANSI_C, kVK_ANSI_D, kVK_ANSI_E, kVK_ANSI_F, kVK_ANSI_G,
         kVK_ANSI_H, kVK_ANSI_I, kVK_ANSI_J, kVK_ANSI_K, kVK_ANSI_L, kVK_ANSI_M, kVK_ANSI_N,
         kVK_ANSI_O, kVK_ANSI_P, kVK_ANSI_Q, kVK_ANSI_R, kVK_ANSI_S, kVK_ANSI_T, kVK_ANSI_U,
         kVK_ANSI_V, kVK_ANSI_W, kVK_ANSI_X, kVK_ANSI_Y, kVK_ANSI_Z, kVK_ANSI_0, kVK_ANSI_1,
         kVK_ANSI_2, kVK_ANSI_3, kVK_ANSI_4, kVK_ANSI_5, kVK_ANSI_6, kVK_ANSI_7, kVK_ANSI_8, kVK_ANSI_9],
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"
    ).map { VoiceShortcutKey($0, String($1)) } + [VoiceShortcutKey(kVK_Space, "空格")] + functions

    static let modifierKeys = VoiceModifier.allCases.flatMap { modifier in
        VoiceModifier.Side.allCases.map { modifier.key($0) }
    }
    static let labels = Dictionary(uniqueKeysWithValues: (modifierKeys + [fn, returnKey] + main).map { ($0.code, $0.title) })
    static let modifierGroups = Dictionary(uniqueKeysWithValues: VoiceModifier.allCases.flatMap { modifier in
        VoiceModifier.Side.allCases.map { (modifier.key($0).code, modifier) }
    })
}

extension Shortcut {
    var voiceLabel: String {
        (modifiers + [key]).map { VoiceShortcutKeys.labels[$0] ?? "未知按键" }.joined(separator: " + ")
    }

    private var voiceModifierGroups: Set<VoiceModifier> {
        Set(modifiers.compactMap { VoiceShortcutKeys.modifierGroups[$0] })
    }

    var isValidVoiceShortcut: Bool {
        if modifiers.isEmpty { return VoiceShortcutKeys.singles.contains { $0.code == key } }
        return voiceModifierGroups.count == modifiers.count && VoiceShortcutKeys.main.contains { $0.code == key }
    }

    // Apps may recognize a combination by modifier flags, irrespective of side.
    func conflictsWithVoiceShortcut(_ other: Shortcut) -> Bool {
        key == other.key && voiceModifierGroups == other.voiceModifierGroups
    }
}
