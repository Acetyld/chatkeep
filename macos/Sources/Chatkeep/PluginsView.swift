import ChatkeepKit
import SwiftUI

/// Which account has which plugin, with a column per account, and what is installed in Claude
/// Code on this Mac.
struct PluginsView: View {
    @Bindable var model: ConnectorsModel
    @Environment(AppModel.self) private var app

    static let pageHelp = """
    Account plugins belong to one account and are kept by Anthropic. Chatkeep cannot change them. It shows the plugin list the Claude app saved for each account on this Mac. Unknown means the app saved no list for that account.

    Local means installed in Claude Code on this Mac. That works under every account in Claude Code and in the Code tab of the Claude app. Chat and Cowork keep using the plugins of the account.

    Make Local installs a plugin there. What has to change in an account itself is listed under To Do in Claude.
    """

    var body: some View {
        content
            .safeAreaInset(edge: .top, spacing: 0) {
                if model.pluginList.hasLoaded {
                    BannerStack {
                        LocalBanners(
                            model: model,
                            noun: "plugins",
                            notInEveryAccount: model.pluginList.value?.notInEveryAccount,
                            isSame: isSame
                        )
                    }
                }
            }
            .safeAreaInset(edge: .bottom, spacing: 0) {
                if let error = model.pluginList.error {
                    ErrorBanner(error: error) { model.pluginList.error = nil }
                        .padding(10)
                }
            }
            .pageTitle("Plugins", help: Self.pageHelp)
            .toolbar { toolbar }
            .task {
                if !model.pluginList.hasLoaded { model.loadAll() }
            }
    }

    /// Every account that can be told has every plugin.
    private var isSame: Bool {
        guard let list = model.pluginList.value else { return false }
        return !list.plugins.isEmpty && list.notInEveryAccount == 0 && list.accounts.allSatisfy(\.known)
    }

    @ViewBuilder
    private var content: some View {
        if model.pluginList.isLoading, model.plugins.isEmpty {
            LoadingView(text: "Reading plugins…")
        } else if model.pluginList.hasLoaded, model.plugins.isEmpty {
            ContentUnavailableView(
                "No Plugins",
                systemImage: "puzzlepiece.extension",
                description: Text("No account has a plugin the Claude app saved on this Mac, and Claude Code has none installed.")
            )
        } else {
            table
        }
    }

    private var table: some View {
        Table(model.plugins, selection: $model.pluginSelection) {
            TableColumn("Plugin") { plugin in
                Text(plugin.title)
            }
            .width(min: 120, ideal: 180)
            TableColumn("From") { plugin in
                if plugin.isUploaded {
                    Text("Uploaded")
                        .foregroundStyle(.secondary)
                        .help("An account uploaded this plugin itself. It comes from no marketplace.")
                } else {
                    Text(plugin.marketplace ?? "")
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .help(plugin.upstreamUrl ?? plugin.marketplace ?? "")
                }
            }
            .width(min: 120, ideal: 220)
            TableColumnForEach(model.pluginList.value?.accounts ?? []) { account in
                TableColumn(account.label) { (plugin: Plugin) in
                    PresenceMark(presence: plugin.presence(in: account), account: account.label, item: plugin.title)
                }
                .width(min: 64, ideal: 92)
            }
            TableColumn("Local on This Mac") { plugin in
                LocalPluginCell(plugin: plugin)
            }
            .width(min: 120, ideal: 150)
        }
        .contextMenu(forSelectionType: Plugin.ID.self) { ids in
            if let plugin = model.plugins.first(where: { ids.contains($0.id) }) {
                let make = model.makeLocalProblem(for: plugin)
                let remove = model.removeLocalProblem(for: plugin)
                let copy = ConnectorsModel.copyAddressProblem(for: plugin)
                Button(MenuTitle.make("Make Local…", unavailable: make)) { app.present(.makePluginLocal(plugin)) }
                    .disabled(make != nil)
                Button(MenuTitle.make("Remove Local…", unavailable: remove)) { app.present(.removeLocalPlugin(plugin)) }
                    .disabled(remove != nil)
                Divider()
                Button("Copy Name") { Reveal.copy(plugin.title) }
                Button(MenuTitle.make("Copy Marketplace Address", unavailable: copy)) {
                    if let url = plugin.upstreamUrl { Reveal.copy(url) }
                }
                .disabled(copy != nil)
            }
        }
    }

    @ToolbarContentBuilder
    private var toolbar: some ToolbarContent {
        ToolbarItemGroup(placement: .primaryAction) {
            let make = model.makeLocalProblem(on: .plugins)
            let remove = model.removeLocalProblem(on: .plugins)
            let copy = model.copyAddressProblem(on: .plugins)
            Button("Make Local…") { model.makeLocal(on: .plugins, in: app) }
                .disabled(make != nil)
                .help(make.map(Self.cannotMakeLocal) ?? "Install the selected plugin in Claude Code, for every account on this Mac")
            Button("Remove Local…") { model.removeLocal(on: .plugins, in: app) }
                .disabled(remove != nil)
                .help(remove ?? "Uninstall the selected plugin from Claude Code on this Mac")
            Button("Copy Marketplace Address") {
                if let address = model.selectedAddress(on: .plugins) { Reveal.copy(address) }
            }
            .disabled(copy != nil)
            .help(copy ?? "Copy the address of the marketplace the selected plugin comes from")
        }
        ToolbarGap()
        ToolbarItem(placement: .primaryAction) {
            Button("Refresh", systemImage: "arrow.clockwise") { model.loadAll() }
                .help("Read connectors, plugins and the steps in Claude again")
        }
    }

    private static func cannotMakeLocal(_ problem: String) -> String {
        problem.hasPrefix("Select") ? problem : "This plugin cannot be made local. \(problem)"
    }
}

/// Whether a plugin is installed in Claude Code on this Mac, and switched on.
struct LocalPluginCell: View {
    let plugin: Plugin

    var body: some View {
        if let local = plugin.local {
            if local.enabled {
                Pill(text: "Installed", color: .green, systemImage: "checkmark")
                    .help("Installed in Claude Code as \(local.id)\(local.version.map { ", version \($0)" } ?? ""). Ready under every account in Claude Code and in the Code tab of the Claude app.")
            } else {
                Pill(text: "Switched off", color: .secondary)
                    .help("Installed, but switched off in Claude Code. Switch it on there with /plugin.")
            }
        } else {
            Text("Not local").foregroundStyle(.secondary)
        }
    }
}
