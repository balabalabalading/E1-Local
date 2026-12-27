import Foundation

@MainActor func testVoiceShortcuts() {
    let defaults = VoiceShortcutMappings.defaults
    let returnKey = Shortcut(key: 36, modifiers: [])
    precondition(returnKey.isValidVoiceShortcut && returnKey.voiceLabel == "回车")
    precondition(VoiceShortcutKeys.singles.contains { $0.code == returnKey.key })
    precondition(Shortcut(key: 36, modifiers: [55]).isValidVoiceShortcut == false)
    precondition(defaults.toggle == Shortcut(key: 9, modifiers: [62, 55]))
    precondition(defaults.hold == Shortcut(key: 63, modifiers: []))
    precondition(defaults.stop == returnKey)
    precondition(VoiceShortcutMappings(shortcuts: [:]) == defaults)
    precondition(VoiceShortcutMappings(shortcuts: ["4": defaults.hold, "2": defaults.toggle])
        == VoiceShortcutMappings(toggle: defaults.hold, hold: defaults.toggle, stop: returnKey))
    precondition(defaults.toggle.voiceLabel == "右 Control + 左 Command + V")
    precondition(defaults.hold.voiceLabel == "Fn（地球键）")

    let leftCommandV = Shortcut(key: 9, modifiers: [55])
    let rightCommandV = Shortcut(key: 9, modifiers: [54])
    precondition(leftCommandV.conflictsWithVoiceShortcut(rightCommandV))
    precondition(defaults.toggle.conflictsWithVoiceShortcut(Shortcut(key: 9, modifiers: [54, 59])))
    precondition(!defaults.toggle.conflictsWithVoiceShortcut(leftCommandV))
    precondition(!defaults.hold.conflictsWithVoiceShortcut(Shortcut(key: 54, modifiers: [])))

    let bareLetter = Shortcut(key: 9, modifiers: [])
    let doubleCommand = Shortcut(key: 9, modifiers: [55, 54])
    precondition(!bareLetter.isValidVoiceShortcut && !doubleCommand.isValidVoiceShortcut)
    precondition(!Shortcut(key: 63, modifiers: [55]).isValidVoiceShortcut)
    precondition(!Shortcut(key: 9, modifiers: [63]).isValidVoiceShortcut)
    let modifierPairs: [(left: UInt16, right: UInt16)] = [(55, 54), (56, 60), (58, 61), (59, 62)]
    for (left, right) in modifierPairs {
        let leftSingle = Shortcut(key: left, modifiers: [])
        let rightSingle = Shortcut(key: right, modifiers: [])
        precondition(leftSingle.isValidVoiceShortcut, "Expected single-key support for \(leftSingle.voiceLabel)")
        precondition(rightSingle.isValidVoiceShortcut)
        precondition(leftSingle.conflictsWithVoiceShortcut(leftSingle))
        precondition(!leftSingle.conflictsWithVoiceShortcut(rightSingle))
        precondition(Shortcut(key: 9, modifiers: [left]).conflictsWithVoiceShortcut(
            Shortcut(key: 9, modifiers: [right])))
        precondition(!Shortcut(key: 9, modifiers: [left, right]).isValidVoiceShortcut)
    }
    precondition(!Shortcut(key: 53, modifiers: []).isValidVoiceShortcut)
    precondition(Shortcut(key: 111, modifiers: []).voiceLabel == "F12")
    precondition(Shortcut(key: 49, modifiers: [60]).voiceLabel == "右 Shift + 空格")
    precondition(Shortcut(key: 122, modifiers: [55]).isValidVoiceShortcut)
    precondition(defaults.replacing(.hold, with: leftCommandV).hold == leftCommandV)
    precondition(defaults.replacing(.toggle, with: defaults.hold).conflicts)
    precondition(defaults.replacing(.toggle, with: returnKey).conflicts)
    precondition(defaults.replacing(.hold, with: returnKey).conflicts)
    let reboundStop = defaults.replacing(.stop, with: Shortcut(key: 111, modifiers: []))
    precondition(reboundStop.toggle == defaults.toggle && reboundStop.hold == defaults.hold)
    precondition(reboundStop[.stop]?.voiceLabel == "F12")
    precondition(defaults[.volumeUp] == nil && defaults[.volumeDown] == nil)
    let sideKeys = VoiceShortcutMappings(shortcuts: ["5": leftCommandV, "6": returnKey])
    precondition(sideKeys.volumeUp == leftCommandV && sideKeys.volumeDown == returnKey && sideKeys.conflicts)
    let upOnly = sideKeys.replacing(.volumeDown, with: nil)
    precondition(!upOnly.conflicts && upOnly.replacing(.volumeUp, with: nil) == defaults)
    precondition(upOnly.replacing(.volumeDown, with: rightCommandV).conflicts)
    let changed = upOnly.replacing(.stop, with: Shortcut(key: 111, modifiers: []))
    precondition(changed.volumeUp == leftCommandV && changed.volumeDown == nil)
    let encoded = try! JSONEncoder().encode(SetVoiceShortcuts(mappings: changed))
    let request = try! JSONSerialization.jsonObject(with: encoded) as! [String: Any]
    precondition((request["volumeUp"] as? [String: Any])?["key"] as? Int == 9 && request["volumeDown"] == nil)
    for action in [VoiceShortcutAction.toggle, .hold] {
        let rebound = reboundStop.replacing(action, with: returnKey)
        precondition(!rebound.conflicts && rebound[action] == returnKey && rebound.stop == reboundStop.stop)
    }
}
