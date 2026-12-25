import SwiftUI

struct KeySettingsView: View {
    let model: Companion
    let keys: Keys
    @State private var editing: VoiceShortcutAction?

    private var mappings: VoiceShortcutMappings { VoiceShortcutMappings(shortcuts: keys.settings.shortcuts) }
    private var savingUnavailable: Bool { !model.action.isEmpty || model.state?.usb.active == true }

    var body: some View {
        if !keys.accessibilityGranted {
            PanelCard {
                Label("需要「辅助功能」权限才能发送快捷键", systemImage: "exclamationmark.triangle.fill")
                    .font(Theme.heading).foregroundStyle(.orange)
                HelpText("允许 E1 Local 模拟键盘事件后，E1 按键才能发送快捷键。")
                HStack {
                    Button("申请权限…") { AccessCheck.requestAccessibility() }
                        .buttonStyle(.borderedProminent)
                    Button("打开系统设置…") { SystemPage.access.open() }
                    Button("定位应用") { NSWorkspace.shared.activateFileViewerSelecting([Bundle.main.bundleURL]) }
                }
            }
        }
        PanelCard(title: "按键接管") {
            Toggle(VoiceInputCopy.guideKeys, isOn: Binding(get: { model.keysEnabled }, set: model.setKeys))
                .toggleStyle(.switch)
                .disabled(!model.keysEnabled && (!keys.accessibilityGranted || model.state?.usb.active == true))
            HelpText("接管除锁屏键外的 E1 按键，原机按键功能会暂停。")
            if !model.paired {
                Button("连接 E1…") { model.showGuide(at: .connect) }
            }
            if model.keysEnabled {
                LabeledContent("状态", value: model.keysDetail)
                if let received = model.receivedKeyDetail {
                    LabeledContent("最近收到", value: received)
                }
                if model.keysWaiting && !model.mapping && model.keySetupRequired == nil {
                    Button("重新接管按键", action: model.retryButtons).disabled(model.working)
                }
            }
            if !model.followEnabled {
                HelpText("如需使用 E1 收音，请在「语音输入」中开启「\(VoiceInputCopy.shortcut)」。")
                Button("打开语音输入设置…") { model.pane = .voice }.buttonStyle(.link)
            }
        }
        PanelCard(title: "按键映射") {
            HelpText("按下实体键时按住对应快捷键，松开时释放。")
            Grid(alignment: .leading, horizontalSpacing: 10, verticalSpacing: 8) {
                shortcutRow(.toggle)
                Divider().gridCellUnsizedAxes(.horizontal)
                shortcutRow(.stop)
                Divider().gridCellUnsizedAxes(.horizontal)
                shortcutRow(.hold)
                Divider().gridCellUnsizedAxes(.horizontal)
                shortcutRow(.volumeUp)
                Divider().gridCellUnsizedAxes(.horizontal)
                shortcutRow(.volumeDown)
            }
            Button("恢复默认快捷键") { save(.defaults) }
                .disabled(savingUnavailable || mappings == .defaults)
        }
        .sheet(item: $editing) { action in
            VoiceShortcutEditor(action: action, mappings: mappings, save: save)
        }
    }

    private func shortcutRow(_ action: VoiceShortcutAction) -> some View {
        GridRow {
            Text(action.button).font(Theme.heading)
                .frame(maxWidth: .infinity, alignment: .leading)
            Text(mappings[action]?.voiceLabel ?? "未映射")
                .font(.caption.monospaced()).multilineTextAlignment(.trailing)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.horizontal, 6).padding(.vertical, 4)
                .background(Theme.surface, in: RoundedRectangle(cornerRadius: 5))
                .gridColumnAlignment(.trailing)
            Button("编辑…") { editing = action }
                .disabled(savingUnavailable)
                .accessibilityLabel("编辑\(action.button)快捷键")
        }
    }

    private func save(_ mappings: VoiceShortcutMappings) {
        model.setVoiceShortcuts(mappings)
    }
}

private struct VoiceShortcutEditor: View {
    private enum Kind: Hashable { case unbound, single, combination }

    let action: VoiceShortcutAction
    let mappings: VoiceShortcutMappings
    let save: (VoiceShortcutMappings) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var kind: Kind
    @State private var singleKey: UInt16
    @State private var mainKey: UInt16
    @State private var sides: [VoiceModifier: VoiceModifier.Side]

    init(action: VoiceShortcutAction, mappings: VoiceShortcutMappings, save: @escaping (VoiceShortcutMappings) -> Void) {
        self.action = action
        self.mappings = mappings
        self.save = save
        let current = mappings[action] ?? Shortcut(key: action == .volumeUp ? 111 : 103, modifiers: [])
        let single = current.modifiers.isEmpty
        let defaults = VoiceShortcutMappings.defaults
        _kind = State(initialValue: mappings[action] == nil ? .unbound : (single ? .single : .combination))
        _singleKey = State(initialValue: single ? current.key : defaults.hold.key)
        _mainKey = State(initialValue: single ? defaults.toggle.key : current.key)
        let modifierCodes = single ? defaults.toggle.modifiers : current.modifiers
        _sides = State(initialValue: Dictionary(uniqueKeysWithValues: VoiceModifier.allCases.compactMap { modifier in
            guard let side = VoiceModifier.Side.allCases.first(where: { modifierCodes.contains(modifier.key($0).code) })
            else { return nil }
            return (modifier, side)
        }))
    }

    private var proposed: Shortcut {
        if kind == .single { return Shortcut(key: singleKey, modifiers: []) }
        return Shortcut(key: mainKey, modifiers: VoiceModifier.allCases.compactMap { modifier in
            sides[modifier].map { modifier.key($0).code }
        })
    }

    var body: some View {
        let updated = mappings.replacing(action, with: kind == .unbound ? nil : proposed)
        let missingModifier = kind == .combination && proposed.modifiers.isEmpty
        VStack(alignment: .leading, spacing: 16) {
            VStack(alignment: .leading, spacing: 5) {
                Text("编辑\(action.button)快捷键").font(.title3.bold())
                HelpText("选择按下该实体按键时要发送的快捷键。")
            }
            Picker("类型", selection: $kind) {
                if action.optional { Text("未映射").tag(Kind.unbound) }
                Text("单键").tag(Kind.single)
                Text("组合键").tag(Kind.combination)
            }.pickerStyle(.segmented)
            if kind == .unbound {
                HelpText("Mac 接管按键时，此键不发送快捷键，也不会调节原机音量。")
            } else if kind == .single {
                keyPicker("按键", selection: $singleKey, choices: VoiceShortcutKeys.singles)
            } else {
                Grid(alignment: .leading, horizontalSpacing: 20, verticalSpacing: 8) {
                    GridRow {
                        modifierPicker(.control)
                        modifierPicker(.option)
                    }
                    GridRow {
                        modifierPicker(.shift)
                        modifierPicker(.command)
                    }
                    keyPicker("主键", selection: $mainKey, choices: VoiceShortcutKeys.main)
                        .gridCellColumns(2)
                }
            }
            if missingModifier {
                HelpText("组合键需要至少一个修饰键。")
            } else if updated.conflicts {
                HelpText("不同实体按键需使用不同的快捷键。")
            } else if kind != .unbound {
                LabeledContent("快捷键", value: proposed.voiceLabel)
            }
            HStack {
                Spacer()
                Button("取消") { dismiss() }.keyboardShortcut(.cancelAction)
                Button("保存") {
                    save(updated)
                    dismiss()
                }
                .keyboardShortcut(.defaultAction)
                .disabled(missingModifier || (kind != .unbound && !proposed.isValidVoiceShortcut) || updated.conflicts || updated == mappings)
            }
        }
        .padding(24).frame(width: 420)
    }

    private func keyPicker(_ title: String, selection: Binding<UInt16>, choices: [VoiceShortcutKey]) -> some View {
        Picker(title, selection: selection) {
            ForEach(choices, id: \.code) { key in Text(key.title).tag(key.code) }
        }
        .pickerStyle(.menu)
    }

    private func modifierPicker(_ modifier: VoiceModifier) -> some View {
        Picker(modifier.rawValue, selection: Binding(get: { sides[modifier] }, set: { sides[modifier] = $0 })) {
            Text("无").tag(Optional<VoiceModifier.Side>.none)
            ForEach(VoiceModifier.Side.allCases, id: \.self) { side in Text(side.rawValue).tag(Optional(side)) }
        }
        .pickerStyle(.menu)
    }
}
