import AppKit
import ChatkeepKit
import SwiftUI

@Observable
final class ConnectorsModel {
    enum Tab: String, CaseIterable, Identifiable {
        case connectors
        case plugins
        case todo

        var id: Self { self }

        var title: String {
            switch self {
            case .connectors: "Connectors"
            case .plugins: "Plugins"
            case .todo: "To Do in Claude"
            }
        }
    }

    let runner: ChatkeepRunner
    var tab = Tab.connectors
    var connectorSelection: Connector.ID?
    var pluginSelection: Plugin.ID?
    let connectorList = Loadable<ConnectorList>()
    let pluginList = Loadable<PluginList>()
    let connectorTodo = Loadable<TodoList>()
    let pluginTodo = Loadable<TodoList>()

    init(runner: ChatkeepRunner) {
        self.runner = runner
    }

    var hasLoaded: Bool { connectorList.hasLoaded || pluginList.hasLoaded }

    func loadAll() {
        connectorList.load(CLI.connectors(), with: runner) { $0.data }
        pluginList.load(CLI.plugins(), with: runner) { $0.data }
        connectorTodo.load(CLI.connectorsTodo(), with: runner) { $0.data }
        pluginTodo.load(CLI.pluginsTodo(), with: runner) { $0.data }
    }

    var connectors: [Connector] { connectorList.value?.connectors ?? [] }
    var plugins: [Plugin] { pluginList.value?.plugins ?? [] }
    var selectedConnector: Connector? { connectors.first { $0.id == connectorSelection } }
    var selectedPlugin: Plugin? { plugins.first { $0.id == pluginSelection } }

    /// The accounts as columns. Both lists name the same accounts; each knows its own dates.
    func accounts(for tab: Tab) -> [ConnectorAccount] {
        switch tab {
        case .plugins: pluginList.value?.accounts ?? []
        case .connectors, .todo: connectorList.value?.accounts ?? []
        }
    }

    var todo: TodoList {
        (connectorTodo.value ?? TodoList()).merging(pluginTodo.value ?? TodoList())
    }

    func label(for member: String) -> String {
        let accounts = connectorList.value?.accounts ?? pluginList.value?.accounts ?? []
        return accounts.first { $0.member == member }?.label ?? Format.shortID(member)
    }

    /// Whether the tool found no `claude` command, so nothing local can be changed.
    var claudeCommandMissing: Bool {
        guard let list = connectorList.value else { return false }
        return list.claudeCommand == nil
    }

    private static let noCommand = "The claude command was not found. Install Claude Code, or open the Code tab of the Claude app once."

    /// Why a connector cannot be made local, for a tooltip or a menu title; `nil` when it can.
    func makeLocalProblem(for connector: Connector) -> String? {
        if claudeCommandMissing { return Self.noCommand }
        return connector.canMakeLocal ? nil : (connector.makeLocalBlocked ?? "This connector cannot be made local.")
    }

    func removeLocalProblem(for connector: Connector) -> String? {
        if claudeCommandMissing { return Self.noCommand }
        return connector.canRemoveLocal ? nil : (connector.removeLocalBlocked ?? "This is not local on this Mac.")
    }

    func makeLocalProblem(for plugin: Plugin) -> String? {
        if claudeCommandMissing { return Self.noCommand }
        return plugin.canMakeLocal ? nil : (plugin.makeLocalBlocked ?? "This plugin cannot be made local.")
    }

    func removeLocalProblem(for plugin: Plugin) -> String? {
        if claudeCommandMissing { return Self.noCommand }
        return plugin.canRemoveLocal ? nil : (plugin.removeLocalBlocked ?? "This is not installed on this Mac.")
    }

    static func copyAddressProblem(for connector: Connector) -> String? {
        if connector.url == nil { return "It has no address." }
        return connector.urlMasked ? "Part of it is hidden, because it may hold a secret." : nil
    }

    private static let noSelection = "Select a connector or a plugin on its own page first."

    /// Why Make Local cannot run now, for its tooltip; `nil` when it can.
    var makeLocalProblem: String? {
        switch tab {
        case .connectors:
            guard let connector = selectedConnector else { return "Select a connector first." }
            return makeLocalProblem(for: connector)
        case .plugins:
            guard let plugin = selectedPlugin else { return "Select a plugin first." }
            return makeLocalProblem(for: plugin)
        case .todo:
            return Self.noSelection
        }
    }

    /// Why Remove Local cannot run now, for its tooltip; `nil` when it can.
    var removeLocalProblem: String? {
        switch tab {
        case .connectors:
            guard let connector = selectedConnector else { return "Select a connector first." }
            return removeLocalProblem(for: connector)
        case .plugins:
            guard let plugin = selectedPlugin else { return "Select a plugin first." }
            return removeLocalProblem(for: plugin)
        case .todo:
            return Self.noSelection
        }
    }

    /// Why there is no name or address to copy now.
    var copyNameProblem: String? {
        selectedName == nil ? "Select a connector or a plugin first." : nil
    }

    var copyAddressProblem: String? {
        switch tab {
        case .connectors:
            guard let connector = selectedConnector else { return "Select a connector first." }
            return Self.copyAddressProblem(for: connector)
        case .plugins:
            guard let plugin = selectedPlugin else { return "Select a plugin first." }
            return plugin.upstreamUrl == nil ? "It comes from no marketplace." : nil
        case .todo:
            return Self.noSelection
        }
    }

    func makeLocal(in app: AppModel) {
        guard makeLocalProblem == nil else { return }
        switch tab {
        case .connectors: if let selectedConnector { app.present(.makeConnectorLocal(selectedConnector)) }
        case .plugins: if let selectedPlugin { app.present(.makePluginLocal(selectedPlugin)) }
        case .todo: break
        }
    }

    func removeLocal(in app: AppModel) {
        guard removeLocalProblem == nil else { return }
        switch tab {
        case .connectors: if let selectedConnector { app.present(.removeLocalConnector(selectedConnector)) }
        case .plugins: if let selectedPlugin { app.present(.removeLocalPlugin(selectedPlugin)) }
        case .todo: break
        }
    }

    /// Choosing what the page shows also goes to the page.
    func show(_ tab: Tab, in app: AppModel) {
        app.screen = .connectors
        self.tab = tab
    }

    /// The name and address of what is selected, for the Copy items.
    var selectedName: String? {
        switch tab {
        case .connectors: selectedConnector?.name
        case .plugins: selectedPlugin?.title
        case .todo: nil
        }
    }

    var selectedAddress: String? {
        switch tab {
        case .connectors: selectedConnector.flatMap { $0.urlMasked ? nil : $0.url }
        case .plugins: selectedPlugin?.upstreamUrl
        case .todo: nil
        }
    }
}

struct ConnectorsView: View {
    @Bindable var model: ConnectorsModel
    @Environment(AppModel.self) private var app
    @State private var showsHelp = false

    static let pageHelp = """
    Connectors and account plugins belong to one account and are kept by Anthropic. Chatkeep cannot change them. It shows what the Claude app saved about them on this Mac: for connectors the chats of the last 14 days of each account, taken together. A dash means none of an account's recent chats had it; a question mark means its chats are too long ago to tell.

    Local means set up in Claude Code on this Mac. That works under every account in Claude Code and in the Code tab of the Claude app. Chat and Cowork do not use it.

    Make Local adds a connector or plugin there, so you sign in once for all accounts. What has to change in an account itself is listed under To Do in Claude.
    """

    var body: some View {
        Group {
            switch model.tab {
            case .connectors: connectors
            case .plugins: plugins
            case .todo: TodoInClaudeView(model: model)
            }
        }
        .safeAreaInset(edge: .top, spacing: 0) {
            if model.claudeCommandMissing {
                Label("The claude command was not found, so nothing can be made local or removed. Install Claude Code, or open the Code tab of the Claude app once.", systemImage: "exclamationmark.triangle.fill")
                    .foregroundStyle(Theme.warning)
                    .padding(12)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .chatkeepGlass(in: RoundedRectangle(cornerRadius: 14))
                    .padding(.horizontal, 10)
                    .padding(.vertical, 8)
            }
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            if let error = model.connectorList.error ?? model.pluginList.error ?? model.connectorTodo.error ?? model.pluginTodo.error {
                ErrorBanner(error: error) {
                    model.connectorList.error = nil
                    model.pluginList.error = nil
                    model.connectorTodo.error = nil
                    model.pluginTodo.error = nil
                }
                .padding(10)
            }
        }
        .toolbar { toolbar }
        .task {
            if !model.hasLoaded { model.loadAll() }
        }
    }

    // MARK: - Connectors

    private var connectors: some View {
        Table(model.connectors, selection: $model.connectorSelection) {
            TableColumn("Connector") { connector in
                HStack(spacing: 6) {
                    Text(connector.name)
                    if connector.builtIn {
                        Pill(text: "Anthropic", color: .secondary)
                            .help("Anthropic runs this connector itself. It comes with the account.")
                    }
                }
            }
            .width(min: 150, ideal: 200)
            TableColumn("Address") { connector in
                HStack(spacing: 4) {
                    if connector.urlMasked {
                        Image(systemName: "lock.fill")
                            .foregroundStyle(.secondary)
                            .help("Part of this address is hidden because it may hold a secret.")
                            .accessibilityLabel("Part of the address is hidden")
                    }
                    Text(connector.url ?? "")
                        .font(.callout.monospaced())
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .help(connector.url ?? "")
                }
            }
            .width(min: 160, ideal: 260)
            TableColumn("Local on This Mac") { connector in
                LocalServerCell(connector: connector, model: model)
            }
            .width(min: 130, ideal: 170)
            TableColumnForEach(model.accounts(for: .connectors)) { account in
                TableColumn(account.label) { (connector: Connector) in
                    PresenceMark(
                        presence: connector.presence(in: account),
                        account: account.label,
                        item: connector.name,
                        lastSeen: connector.lastSeen(in: account),
                        lastActive: account.seenAt
                    )
                }
                .width(min: 56, ideal: 92)
            }
        }
        .contextMenu(forSelectionType: Connector.ID.self) { ids in
            if let connector = model.connectors.first(where: { ids.contains($0.id) }) {
                // An item that is switched off says why in its own title: a menu shows no
                // tooltip for it.
                let make = model.makeLocalProblem(for: connector)
                let remove = model.removeLocalProblem(for: connector)
                let copy = ConnectorsModel.copyAddressProblem(for: connector)
                Button(MenuTitle.make("Make Local…", unavailable: make)) { app.present(.makeConnectorLocal(connector)) }
                    .disabled(make != nil)
                Button(MenuTitle.make("Remove Local…", unavailable: remove)) { app.present(.removeLocalConnector(connector)) }
                    .disabled(remove != nil)
                Divider()
                Button("Copy Name") { Reveal.copy(connector.name) }
                Button(MenuTitle.make("Copy Address", unavailable: copy)) {
                    if let url = connector.url { Reveal.copy(url) }
                }
                .disabled(copy != nil)
            }
        }
        .overlay {
            if model.connectorList.isLoading, model.connectors.isEmpty {
                LoadingView(text: "Reading connectors…")
            } else if model.connectorList.hasLoaded, model.connectors.isEmpty {
                ContentUnavailableView(
                    "No Connectors",
                    systemImage: "puzzlepiece.extension",
                    description: Text("No account has a connector the Claude app saved on this Mac, and no server is set up here.")
                )
            }
        }
    }

    // MARK: - Plugins

    private var plugins: some View {
        Table(model.plugins, selection: $model.pluginSelection) {
            TableColumn("Plugin") { plugin in
                HStack(spacing: 6) {
                    Text(plugin.title)
                    if plugin.isUploaded {
                        Pill(text: "Uploaded", color: .secondary)
                            .help("An account uploaded this plugin itself. It comes from no marketplace.")
                    }
                }
            }
            .width(min: 150, ideal: 200)
            TableColumn("From") { plugin in
                Text(plugin.marketplace ?? "")
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .help(plugin.upstreamUrl ?? plugin.marketplace ?? "")
            }
            .width(min: 120, ideal: 200)
            TableColumn("Local on This Mac") { plugin in
                LocalPluginCell(plugin: plugin)
            }
            .width(min: 130, ideal: 170)
            TableColumnForEach(model.accounts(for: .plugins)) { account in
                TableColumn(account.label) { (plugin: Plugin) in
                    PresenceMark(presence: plugin.presence(in: account), account: account.label, item: plugin.title)
                }
                .width(min: 56, ideal: 92)
            }
        }
        .contextMenu(forSelectionType: Plugin.ID.self) { ids in
            if let plugin = model.plugins.first(where: { ids.contains($0.id) }) {
                let make = model.makeLocalProblem(for: plugin)
                let remove = model.removeLocalProblem(for: plugin)
                let copy = plugin.upstreamUrl == nil ? "It comes from no marketplace." : nil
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
        .overlay {
            if model.pluginList.isLoading, model.plugins.isEmpty {
                LoadingView(text: "Reading plugins…")
            } else if model.pluginList.hasLoaded, model.plugins.isEmpty {
                ContentUnavailableView(
                    "No Plugins",
                    systemImage: "shippingbox",
                    description: Text("No account has a plugin the Claude app saved on this Mac, and Claude Code has none installed.")
                )
            }
        }
    }

    // MARK: - Toolbar

    @ToolbarContentBuilder
    private var toolbar: some ToolbarContent {
        ToolbarItem(placement: .principal) {
            Picker("Show", selection: $model.tab) {
                ForEach(ConnectorsModel.Tab.allCases) { Text($0.title).tag($0) }
            }
            .pickerStyle(.segmented)
            .fixedSize()
        }
        ToolbarItemGroup(placement: .primaryAction) {
            Button("Make Local", systemImage: "arrow.down.to.line") { model.makeLocal(in: app) }
                .disabled(model.makeLocalProblem != nil)
                .help(model.makeLocalProblem ?? "Add the selected one to Claude Code, for every account on this Mac")
            Button("Remove Local", systemImage: "minus.circle") { model.removeLocal(in: app) }
                .disabled(model.removeLocalProblem != nil)
                .help(model.removeLocalProblem ?? "Take the selected one out of Claude Code on this Mac")
        }
        ToolbarGap()
        ToolbarItemGroup(placement: .primaryAction) {
            Button("About This Page", systemImage: "questionmark.circle") { showsHelp.toggle() }
                .help("What this page shows, and what Local means")
                .popover(isPresented: $showsHelp, arrowEdge: .bottom) {
                    Text(Self.pageHelp)
                        .font(.callout)
                        .fixedSize(horizontal: false, vertical: true)
                        .textSelection(.enabled)
                        .padding(16)
                        .frame(width: 400, alignment: .leading)
                }
            Button("Refresh", systemImage: "arrow.clockwise") { model.loadAll() }
                .help("Read connectors, plugins and the to-do list again")
        }
    }
}

/// Whether one account has the thing of a row: a check, a dash for missing, a question mark when
/// nothing is known about the account. The words are in the tooltip and for VoiceOver.
struct PresenceMark: View {
    let presence: Presence
    let account: String
    let item: String
    /// When the account last had it in a chat, for a connector.
    var lastSeen: Date?
    /// The account's newest chat that lists connectors, when there is one.
    var lastActive: Date?

    var body: some View {
        if let symbol {
            Image(systemName: symbol)
                .foregroundStyle(color)
                .frame(maxWidth: .infinity)
                .contentShape(Rectangle())
                .help(words)
                .accessibilityLabel(words)
        }
    }

    private var symbol: String? {
        switch presence {
        case .has: "checkmark.circle.fill"
        case .missing: "minus.circle"
        case .unknown: "questionmark.circle"
        case .notApplicable: nil
        }
    }

    private var color: Color {
        switch presence {
        case .has: Theme.teal
        case .missing: Theme.warning
        case .unknown, .notApplicable: .secondary
        }
    }

    private var words: String {
        switch presence {
        case .has:
            lastSeen.map { "\(account) has \(item), last seen in a chat \(Format.day($0))" } ?? "\(account) has \(item)"
        case .missing: "\(account) does not have \(item): none of its recent chats had it"
        case .unknown:
            lastActive.map { "Not known for \(account): its last chat was \(Format.day($0)), too long ago to tell" }
                ?? "Not known for \(account): the Claude app saved no list for it on this Mac"
        case .notApplicable: ""
        }
    }
}

/// Where a connector is local, as pills, with the details in their tooltips.
struct LocalServerCell: View {
    let connector: Connector
    let model: ConnectorsModel

    var body: some View {
        HStack(spacing: 4) {
            if connector.local.isEmpty {
                Text(connector.builtIn ? "Comes with the account" : "Not local")
                    .foregroundStyle(.tertiary)
            }
            ForEach(connector.local, id: \.self) { server in
                switch server.source {
                case .claudeCode:
                    Pill(text: "Local", color: Theme.teal, systemImage: "checkmark")
                        .help("In Claude Code as \(server.name) (\(server.transport)). Ready under every account in Claude Code and in the Code tab of the Claude app.")
                case .desktopConfig:
                    Pill(text: "Desktop app", color: .secondary)
                        .help("Set up in the settings of the Claude app as \(server.name). Chat and Cowork use it under every account.")
                case .extension:
                    Pill(text: "Extension", color: .secondary)
                        .help("An extension of the Claude app: \(server.name). Chat and Cowork use it under every account.")
                case .unknown(let raw):
                    Pill(text: raw, color: .secondary)
                        .help("Set up on this Mac as \(server.name), in a place this version of the app does not know yet: \(raw).")
                }
            }
            if !connector.duplicateIn.isEmpty {
                Image(systemName: "exclamationmark.triangle.fill")
                    .foregroundStyle(Theme.warning)
                    .help(duplicateWords)
                    .accessibilityLabel(duplicateWords)
            }
        }
    }

    private var duplicateWords: String {
        let accounts = connector.duplicateIn.map { model.label(for: $0) }.formatted(.list(type: .and))
        return "Also a connector of \(accounts). Claude Code in a terminal then uses the local one only; the Code tab of the Claude app may list its tools twice. See To Do in Claude."
    }
}

struct LocalPluginCell: View {
    let plugin: Plugin

    var body: some View {
        if let local = plugin.local {
            HStack(spacing: 4) {
                Pill(text: "Local", color: Theme.teal, systemImage: "checkmark")
                    .help("Installed in Claude Code as \(local.id)\(local.version.map { ", version \($0)" } ?? ""). Ready under every account in Claude Code and in the Code tab of the Claude app.")
                if !local.enabled {
                    Pill(text: "Switched off", color: Theme.warning)
                        .help("Installed, but switched off in Claude Code. Switch it on there with /plugin.")
                }
            }
        } else {
            Text("Not local").foregroundStyle(.tertiary)
        }
    }
}

/// What to add or remove in Claude itself, per account: chatkeep cannot do it, so each line has
/// what to copy and the page to open.
struct TodoInClaudeView: View {
    let model: ConnectorsModel

    var body: some View {
        let todo = model.todo
        List {
            ForEach(todo.open) { account in
                Section {
                    ForEach(Array(account.items.enumerated()), id: \.offset) { _, item in
                        TodoRow(item: item, account: account)
                    }
                } header: {
                    HStack(spacing: 8) {
                        Text(account.label).font(.headline)
                        if account.signedIn {
                            Pill(text: "Signed in", color: Theme.teal)
                                .help("The Claude app is signed in with this account, so Open in Claude shows its settings.")
                        } else {
                            Pill(text: "Sign in first", color: Theme.warning)
                                .help("The pages open for the account that is signed in. Sign in with \(account.label) in the browser or in the Claude app first.")
                        }
                        Text("\(account.items.count) to do").foregroundStyle(.secondary)
                    }
                }
            }
            if !todo.unknownAccounts.isEmpty {
                Section {
                    Label(
                        "Not checked: \(todo.unknownAccounts.map { model.label(for: $0) }.formatted(.list(type: .and))). The Claude app saved no list for them on this Mac.",
                        systemImage: "questionmark.circle"
                    )
                    .foregroundStyle(.secondary)
                }
            }
        }
        .overlay {
            if model.connectorTodo.isLoading || model.pluginTodo.isLoading, todo.count == 0 {
                LoadingView(text: "Working out what differs…")
            } else if model.connectorTodo.hasLoaded, model.pluginTodo.hasLoaded, todo.count == 0, todo.unknownAccounts.isEmpty {
                ContentUnavailableView(
                    "Nothing to Do in Claude",
                    systemImage: "checkmark.circle",
                    description: Text("Every account has the same connectors and plugins.")
                )
            }
        }
    }
}

/// One thing to do: what and where on one line, why behind the question mark, then the buttons
/// to copy what Claude asks for and to open the page.
struct TodoRow: View {
    let item: TodoList.Item
    let account: TodoList.Account

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: item.action == .remove ? "minus.circle.fill" : "plus.circle.fill")
                .foregroundStyle(item.action == .remove ? Theme.warning : Theme.teal)
                .accessibilityHidden(true)
            Text(item.verb)
            Text(item.name).fontWeight(.semibold)
            if let url = item.url {
                Text(url)
                    .font(.callout.monospaced())
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .help(url)
            }
            HelpTip(text: "\(item.reason)\n\nWhere: \(item.steps)")
            Spacer(minLength: 8)
            Button("Copy Name") { Reveal.copy(item.name) }
                .secondaryActionStyle()
                .help("Copy \(item.name), to paste it in Claude")
            Button("Copy Address") {
                if let url = item.copyableURL { Reveal.copy(url) }
            }
            .secondaryActionStyle()
            .disabled(item.copyableURL == nil)
            .help(copyAddressHelp)
            Button("Open in Browser") {
                if let link = item.webLink { NSWorkspace.shared.open(link) }
            }
            .secondaryActionStyle()
            .disabled(item.webLink == nil)
            .help(openHelp("Opens the page on claude.ai."))
            Button("Open in Claude") {
                if let link = item.appLink { NSWorkspace.shared.open(link) }
            }
            .secondaryActionStyle()
            .disabled(item.appLink == nil)
            .help(openHelp("Opens the page in the Claude app."))
        }
        .controlSize(.small)
    }

    private var copyAddressHelp: String {
        if item.url == nil { return "There is no address to copy for this one." }
        if item.urlMasked { return "Part of this address is hidden because it may hold a secret. Copy it from the account that has it." }
        return "Copy the address, to paste it in Claude"
    }

    private func openHelp(_ what: String) -> String {
        account.signedIn ? what : "\(what) It shows the account that is signed in, so sign in with \(account.label) first."
    }
}

/// The Connectors menu: the actions of the Connectors & Plugins page.
struct ConnectorsMenu: Commands {
    let app: AppModel

    private var model: ConnectorsModel { app.connectors }
    private var isShown: Bool { app.screen == .connectors }

    /// Why an item cannot be chosen: the page is not open, or the page's own reason. The menu
    /// bar shows no tooltip for an item that is switched off, so the reason goes in its title.
    private func problem(_ onPage: String?) -> String? {
        isShown ? onPage : "Open Connectors & Plugins first."
    }

    var body: some Commands {
        CommandMenu("Connectors") {
            let make = problem(model.makeLocalProblem)
            let remove = problem(model.removeLocalProblem)
            let name = problem(model.copyNameProblem)
            let address = problem(model.copyAddressProblem)
            Button(MenuTitle.make("Make Local…", unavailable: make)) { model.makeLocal(in: app) }
                .disabled(make != nil)
            Button(MenuTitle.make("Remove Local…", unavailable: remove)) { model.removeLocal(in: app) }
                .disabled(remove != nil)
            Divider()
            Button(MenuTitle.make("Copy Name", unavailable: name)) {
                if let name = model.selectedName { Reveal.copy(name) }
            }
            .disabled(name != nil)
            Button(MenuTitle.make("Copy Address", unavailable: address)) {
                if let address = model.selectedAddress { Reveal.copy(address) }
            }
            .disabled(address != nil)
            Divider()
            Button("Show To Do in Claude") { model.show(.todo, in: app) }
            Divider()
            Button("Open Connector Settings in Browser") { NSWorkspace.shared.open(ClaudeSettingsPage.connectors.webURL) }
            Button("Open Plugin Settings in Browser") { NSWorkspace.shared.open(ClaudeSettingsPage.plugins.webURL) }
            Button("Open Connector Settings in Claude") { NSWorkspace.shared.open(ClaudeSettingsPage.connectors.appURL) }
            Button("Open Plugin Settings in Claude") { NSWorkspace.shared.open(ClaudeSettingsPage.plugins.appURL) }
        }
    }
}
