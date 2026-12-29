import SwiftUI
import UniformTypeIdentifiers
import UIKit

struct FileManagerView: View {
    @StateObject private var server = WiFiFileServer()
    @Environment(\.scenePhase) private var phase
    @State private var files: ManagedFiles?
    @State private var path = ""
    @State private var entries: [ManagedFiles.Entry] = []
    @State private var importing = false
    @State private var deleting: String?
    @State private var error = ""
    @State private var preview: Preview?
    @State private var confirmServer = false
    private struct Preview: Identifiable {
        let id: String
        let text: String
    }

    var body: some View {
        List {
            Section {
                Toggle("开启 Wi-Fi 文件传输", isOn: Binding(get: { server.enabled }, set: { value in
                    if value { confirmServer = true } else { server.stop(); refresh() }
                })).disabled(files == nil)
                if !server.address.isEmpty {
                    Text(server.address).font(.caption.monospaced()).textSelection(.enabled)
                    Button("复制访问链接") {
                        UIPasteboard.general.setItems([[UTType.plainText.identifier: server.address]], options: [
                            .localOnly: true, .expirationDate: Date().addingTimeInterval(300)])
                    }
                }
                if !server.status.isEmpty { Text(server.status).font(.footnote) }
            } footer: {
                Text("仅在可信局域网使用。退出此页或进入后台即停止传输。")
            }
            Section {
                if !AppGroup.hasSharedContainer { Text("未共享 App Group，当前仅显示主 App 本地文件。") }
                Text("AIPinyin/" + path).font(.callout.monospaced())
                if !path.isEmpty {
                    Button("上一级", systemImage: "arrow.up") {
                        path = path.split(separator: "/").dropLast().joined(separator: "/")
                        refresh()
                    }
                }
                Button("导入文件", systemImage: "square.and.arrow.down") { importing = true }
                if !error.isEmpty { Text(error).foregroundStyle(.red) }
            } header: { Text("当前目录") }
            ForEach(entries) { entry in
                HStack {
                    Button { open(entry) } label: {
                        Label {
                            VStack(alignment: .leading) {
                                Text(entry.name).lineLimit(2)
                                let size = ByteCountFormatter.string(fromByteCount: Int64(entry.bytes), countStyle: .file)
                                Text((entry.directory ? "" : size + " · ") + Date(timeIntervalSince1970: entry.modified).formatted())
                                    .font(.caption).foregroundStyle(.secondary)
                            }
                        } icon: { Image(systemName: entry.directory ? "folder" : "doc") }
                    }.buttonStyle(.borderless)
                    Spacer()
                    if !entry.directory, let files, let url = try? files.resolve(child(entry.name)) {
                        ShareLink(item: url) { Image(systemName: "square.and.arrow.up") }.buttonStyle(.borderless)
                    }
                }
                .swipeActions {
                    Button("删除", role: .destructive) { deleting = child(entry.name) }
                }
            }
        }
        .navigationTitle("文件管理")
        .toolbar { Button("刷新", systemImage: "arrow.clockwise") { refresh() } }
        .onAppear { refresh() }
        .onDisappear { server.stop() }
        .onChange(of: phase) { _, state in
            if state == .background { server.stop() }
            if state == .active { refresh() }
        }
        .confirmationDialog("HTTP 未加密。持有链接者可读写、删除所有文件，包括密钥、密码和个人词库。", isPresented: $confirmServer, titleVisibility: .visible) {
            Button("在可信 Wi-Fi 开启") { if let files { server.start(files) } }
        }
        .confirmationDialog("永久删除 \(deleting ?? "") 及其内容？可能影响输入法。", isPresented: Binding(
            get: { deleting != nil }, set: { if !$0 { deleting = nil } }), titleVisibility: .visible, presenting: deleting) { target in
            Button("永久删除", role: .destructive) {
                do { try files?.delete(target); refresh() } catch { self.error = error.localizedDescription }
            }
        }
        .sheet(item: $preview) { item in
            NavigationStack {
                ScrollView { Text(item.text).font(.caption.monospaced()).textSelection(.enabled).padding() }
                    .navigationTitle(item.id).navigationBarTitleDisplayMode(.inline)
                    .toolbar { Button("完成") { preview = nil } }
            }
        }
        .fileImporter(isPresented: $importing, allowedContentTypes: [.data], allowsMultipleSelection: true) { result in
            do {
                guard let files else { return }
                for url in try result.get() {
                    guard url.startAccessingSecurityScopedResource() else { throw CocoaError(.fileReadNoPermission) }
                    defer { url.stopAccessingSecurityScopedResource() }
                    let target = child(url.lastPathComponent)
                    if url.pathExtension.lowercased() == "json" {
                        try files.write(target, data: Data(contentsOf: url), replace: false)
                    } else {
                        try FileManager.default.copyItem(at: url, to: files.resolve(target, creating: true))
                    }
                }
                refresh()
            } catch { refresh(); self.error = error.localizedDescription }
        }
    }

    private func child(_ name: String) -> String { path.isEmpty ? name : path + "/" + name }
    private func refresh() {
        do {
            guard let root = AppGroup.sharedDirectory else { throw CocoaError(.fileNoSuchFile) }
            let storage = try ManagedFiles(root: root)
            files = storage
            entries = try storage.list(path)
            error = ""
        } catch { entries = []; self.error = error.localizedDescription }
    }
    private func open(_ item: ManagedFiles.Entry) {
        let target = child(item.name)
        if item.directory { path = target; refresh(); return }
        do {
            guard let files, let text = String(data: try files.read(target), encoding: .utf8) else {
                throw CocoaError(.fileReadInapplicableStringEncoding)
            }
            preview = Preview(id: item.name, text: text)
        } catch { self.error = "仅支持预览 8 MB 以内的 UTF-8 文本，请使用分享导出。" }
    }
}
