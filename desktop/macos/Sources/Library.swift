import SwiftUI

struct Library: View {
    let model: Companion
    @State private var query = ""
    @State private var filter = 0
    @State private var selected: Set<Recording.ID> = []
    @State private var deletion: LocalTrashConfirmation?

    private var rows: [Recording] {
        let pending = Set(model.pending)
        return model.libraryRecordings.filter { item in
            switch filter {
            case 1 where !pending.contains(item.id): return false
            case 2 where model.saved[item.id] == nil: return false
            default: break
            }
            return query.isEmpty || item.filename.localizedStandardContains(query) || item.date.localizedStandardContains(query)
        }
    }
    private var remoteVersions: Set<String> { Set(model.recordings.filter(\.available).map(\.stamp)) }
    private var selection: [Recording] { rows.filter { selected.contains($0.id) } }
    private var downloads: [UInt64] {
        let versions = remoteVersions
        return SyncBook.transferIDs(rows: rows.filter { versions.contains($0.stamp) },
                                    selected: selected, pending: Set(model.pending))
    }
    private var files: [FinishedFile] { selection.compactMap { model.saved[$0.id] } }
    private var one: Recording? { selection.count == 1 ? selection.first : nil }
    private var canListen: Bool {
        guard let one, !model.working, !model.checkingAudio else { return false }
        return model.saved[one.id] != nil || (model.connected && remoteVersions.contains(one.stamp))
    }

    var body: some View {
        VStack(spacing: 0) {
            header.padding(.horizontal, 18).padding(.vertical, 12).background(.bar)
            Divider()
            if model.live && !model.transferring {
                HStack {
                    Text("本次语音输入结束后即可开始新的同步。").font(.callout)
                    Spacer()
                    Button("停止本次输入", action: model.stopSpeaking)
                }.padding(.horizontal, 18).padding(.vertical, 10)
            }
            if !model.connected, let reason = model.failure {
                HStack {
                    HelpText(reason)
                    Button("检查设备…") { model.openSettings(.device) }
                }.padding(.horizontal, 18).padding(.vertical, 10)
            }
            if model.message != nil || model.result != nil {
                Feedback(model: model).padding(.horizontal, 18).padding(.vertical, 10)
            }
            table
            Divider()
            if model.transferring {
                TransferProgress(model: model).padding(.horizontal, 18).padding(.vertical, 12)
                Divider()
            }
            if model.player.title != nil { PlayerControls(player: model.player); Divider() }
            actions.padding(.horizontal, 17).padding(.vertical, 11).background(.bar)
        }
        .frame(minWidth: 790, idealWidth: HostLayout.library.width,
               minHeight: 400, idealHeight: HostLayout.library.height)
        .onChange(of: filter) { selected.removeAll() }
        .onChange(of: query) { selected.formIntersection(rows.map(\.id)) }
        .onChange(of: model.libraryRecordings) { selected.formIntersection(rows.map(\.id)) }
        .onChange(of: model.location) { selected.removeAll(); deletion = nil }
        .onDisappear { model.stopPreview() }
        .sheet(item: $deletion) { target in
            ConfirmLocalTrash(request: target.request, valid: model.localTrashRequest(for: target.request.item) == target.request) {
                model.trashLocalCopy(confirming: target.request)
            }
        }
    }

    private var header: some View {
        let action = model.action
        let updating = Self.isUpdatingConnection(action)
        let connection = model.connected ? ChannelStatus(model: model).file : model.phase
        let status = Self.statusText(action: action, connection: connection,
                                     connected: model.connected, updated: model.lastUpdate)
        return HStack(spacing: 14) {
            VStack(alignment: .leading, spacing: 4) {
                Text("录音库").font(.title3.bold()).accessibilityAddTraits(.isHeader)
                StatusLine(text: status, color: updating ? Theme.blue : model.connected ? .green : .secondary)
            }.frame(minWidth: 112, alignment: .leading)
            Spacer(minLength: 1)
            Picker("筛选录音", selection: $filter) {
                Text("全部 \(model.libraryRecordings.count)").tag(0)
                Text("待同步 \(model.pending.count)").tag(1)
                Text("已同步 \(model.saved.count)").tag(2)
            }.labelsHidden().pickerStyle(.segmented).fixedSize()
            Spacer(minLength: 1)
            HStack(spacing: 6) {
                Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
                TextField("搜索名称或日期", text: $query).textFieldStyle(.plain)
                if !query.isEmpty {
                    Button { query = "" } label: { Image(systemName: "xmark.circle.fill").foregroundStyle(.secondary) }
                        .buttonStyle(.plain).accessibilityLabel("清空搜索")
                }
            }
            .padding(.horizontal, 9).frame(idealWidth: 172, maxWidth: 176)
            .frame(height: 28)
            .background(Theme.surface, in: RoundedRectangle(cornerRadius: 8))
            HStack(spacing: 7) {
                Button("刷新") { model.refresh() }
                    .disabled(model.working || !model.paired).keyboardShortcut("r")
                Button("同步设置") { model.openSettings(.transfer) }
            }.fixedSize()
        }
    }

    private static func isUpdatingConnection(_ action: String) -> Bool {
        action == "refresh" || action == "link"
    }

    static func statusText(action: String, connection: String, connected: Bool, updated: Date?) -> String {
        if isUpdatingConnection(action) { return "连接中" }
        guard let updated else { return connection }
        let time = updated.formatted(date: .omitted, time: .shortened)
        return connected ? "\(connection) · 更新于 \(time)" : "上次清单 · \(time)"
    }

    private var table: some View {
        Table(rows, selection: $selected) {
            TableColumn("名称") { item in
                HStack(spacing: 10) {
                    Image(systemName: "waveform").foregroundStyle(item.available ? Theme.blue : .secondary)
                    Text(item.displayName).lineLimit(1).truncationMode(.middle).help(item.filename)
                }
            }.width(min: 155, ideal: 275)
            TableColumn("录制时间") { item in
                Text(item.date).font(.callout.monospacedDigit()).lineLimit(1)
            }.width(min: 149, ideal: 166, max: 195)
            TableColumn("时长") { item in
                Text(item.duration).font(.callout.monospacedDigit())
            }.width(72)
            TableColumn("大小") { item in
                Text(item.fileSize).font(.callout.monospacedDigit())
            }.width(81)
            TableColumn("状态") { item in
                if model.saved[item.id] != nil {
                    Label("已同步", systemImage: "checkmark.circle.fill")
                        .foregroundStyle(.green).accessibilityLabel("已同步")
                } else if model.wasTrashed(item) {
                    Text("Mac 副本已移除").foregroundStyle(.secondary)
                } else if item.available {
                    Text("待同步").foregroundStyle(.secondary)
                } else {
                    Text(item.completed ? "源文件不可用" : "尚未结束").foregroundStyle(.secondary)
                }
            }.width(106)
        }
        .tableStyle(.inset(alternatesRowBackgrounds: true))
        .environment(\.defaultMinListRowHeight, 32)
        .overlay {
            if rows.isEmpty {
                if model.action == "refresh" { ProgressView("正在读取录音…") }
                else if !model.paired {
                    ContentUnavailableView {
                        Label("连接你的 E1", systemImage: "cable.connector")
                    } actions: {
                        Button("去连接 E1") { model.showGuide(at: .connect) }
                    }
                } else {
                    ContentUnavailableView(
                        model.lastUpdate == nil ? "尚未读取录音" : !query.isEmpty ? "没有匹配的录音" : filter == 1 ? "没有待同步的录音" : filter == 2 ? "还没有已同步的录音" : "录音笔中没有录音",
                        systemImage: query.isEmpty ? "waveform" : "magnifyingglass",
                        description: query.isEmpty ? nil : Text("可切换筛选条件或清空搜索关键词。")
                    )
                }
            }
        }
        .contextMenu(forSelectionType: UInt64.self) { ids in
            let candidates = rows.filter { ids.contains($0.id) }
            let versions = remoteVersions
            let available = candidates.filter { versions.contains($0.stamp) }
            let finished = candidates.compactMap { model.saved[$0.id] }
            if let item = candidates.first, candidates.count == 1 {
                Button("试听") { model.listen(item) }
                    .disabled(model.working || (finished.isEmpty && (!model.connected || !versions.contains(item.stamp))))
            }
            if !available.isEmpty {
                Button("同步并校验") { model.sync(available.map(\.id)) }.disabled(model.working || !model.connected)
            }
            if !finished.isEmpty {
                Button("在访达中显示") { model.reveal(finished) }
            }
            if let request = Self.localTrashRequest(for: candidates, in: model) {
                Button("将 Mac 副本移到废纸篓…", role: .destructive) {
                    deletion = LocalTrashConfirmation(request: request)
                }
            }
        } primaryAction: { ids in
            if ids.count == 1, let item = rows.first(where: { ids.contains($0.id) }),
               model.saved[item.id] != nil || (model.connected && remoteVersions.contains(item.stamp)) { model.listen(item) }
        }
    }

    static func localTrashRequest(for selection: [Recording], in model: Companion) -> LocalTrashRequest? {
        guard selection.count == 1, let item = selection.first else { return nil }
        return model.localTrashRequest(for: item)
    }

    private var actions: some View {
        HStack(spacing: 10) {
            Button("同步文件夹") { model.reveal() }.disabled(model.state == nil)
            Text(selected.isEmpty ? "共 \(rows.count) 条录音" : "已选 \(selection.count) 条")
                .foregroundStyle(.secondary).font(.callout)
            Spacer()
            Button {
                if let one { model.listen(one) }
            } label: { Label(model.checkingAudio ? "校验中" : "试听", systemImage: "play.fill") }
            .disabled(!canListen)
            Button("在访达中显示") { model.reveal(files) }
                .disabled(files.isEmpty || files.count != selection.count)
            let request = Self.localTrashRequest(for: selection, in: model)
            Button("移到废纸篓…") {
                if let request { deletion = LocalTrashConfirmation(request: request) }
            }.disabled(request == nil)
            if model.state?.archive.canRetry == true {
                Button("继续同步", action: model.retry).disabled(model.working)
            }
            let ids = downloads
            let count = min(ids.count, SyncBook.pendingLimit)
            Button(selected.isEmpty ? (ids.isEmpty ? "同步" : "同步 \(count) 条") : "同步所选 \(count) 条") { model.sync(ids) }
                .help(selected.isEmpty ? "同步当前列表中待同步的录音" : "同步所选录音，已有文件会重新校验")
                .disabled(ids.isEmpty || model.working || !model.connected)
                .buttonStyle(.borderedProminent)
        }
    }
}

private struct LocalTrashConfirmation: Identifiable {
    let id = UUID()
    let request: LocalTrashRequest
}

private struct ConfirmLocalTrash: View {
    let request: LocalTrashRequest
    let valid: Bool
    let perform: () -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("将 Mac 副本移到废纸篓？").font(.title3.bold())
            Text(request.item.displayName).font(.headline)
            Text("移除后不会自动重新同步。可在废纸篓恢复副本。E1 原件仍在时，也可手动重新同步。")
            if !valid { HelpText("录音或保存位置已变动。请关闭后重新选择。") }
            HStack {
                Spacer()
                Button("取消") { dismiss() }.keyboardShortcut(.cancelAction)
                Button("移到废纸篓", role: .destructive) { perform(); dismiss() }
                    .disabled(!valid)
            }
        }.padding(24).frame(width: 410, alignment: .leading)
    }
}

struct PlayerControls: View {
    let player: Audition
    var body: some View {
        HStack(spacing: 12) {
            Button(player.playing ? "暂停" : "继续播放", action: player.toggle)
            Text(player.title ?? "").font(.callout).lineLimit(1).truncationMode(.middle).frame(maxWidth: 215)
            Text(elapsed(player.seconds))
            Slider(value: Binding(get: { player.seconds }, set: player.jump), in: 0...max(0.1, player.duration))
                .accessibilityLabel("试听进度")
            Text(elapsed(player.duration))
            Button("关闭", action: player.close).accessibilityLabel("关闭试听")
        }
        .font(.callout.monospacedDigit()).padding(.horizontal, 18).padding(.vertical, 9)
    }
}
