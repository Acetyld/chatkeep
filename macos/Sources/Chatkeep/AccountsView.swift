import ChatkeepKit
import SwiftUI

@Observable
final class AccountsModel {
    enum Tab: String, CaseIterable, Identifiable {
        case accounts
        case profiles
        case log

        var id: Self { self }

        var title: String {
            switch self {
            case .accounts: "Accounts"
            case .profiles: "Sync Profiles"
            case .log: "Sync Log"
            }
        }
    }

    let runner: ChatkeepRunner
    var tab = Tab.accounts
    var selection: Account.ID?
    let list = Loadable<AccountList>()
    let profiles = Loadable<SyncProfiles>()
    let log = Loadable<SyncLog>()
    let auto = Loadable<AutoSyncStatus>()
    /// What waits for a decision: items one account deleted while another still lists them, and
    /// environments that differ between accounts. Read for the sidebar badge too, so before this
    /// page is opened.
    let pending = Loadable<SyncPending>()
    private(set) var isSwitchingAuto = false
    /// The account whose name is being edited, and the name typed so far. Kept here so the
    /// menu bar can start it as well as the page.
    var renaming: Account?
    var newName = ""
    var actionError: ChatkeepError?

    init(runner: ChatkeepRunner) {
        self.runner = runner
    }

    func loadAll() {
        list.load(CLI.accounts(), with: runner) { $0.data }
        profiles.load(CLI.syncProfiles(), with: runner) { $0.data }
        log.load(CLI.syncLog(last: 200), with: runner) { $0.data }
        loadAuto()
        loadPending()
    }

    func loadPending() {
        pending.load(CLI.syncPending(), with: runner) { $0.data }
    }

    /// Every decision that waits, over every profile.
    var pendingCount: Int { pending.value?.count ?? 0 }

    /// What waits in one profile.
    func pendingProfile(_ profile: String) -> SyncPending.Profile? {
        pending.value?.profiles.first { $0.name == profile }
    }

    /// The deleted items that wait for a decision in one profile.
    func pending(in profile: String) -> [SyncPending.Chat] {
        pendingProfile(profile)?.chats ?? []
    }

    /// How many decisions wait in one profile: deleted items and environments that differ.
    func waitingCount(in profile: String) -> Int {
        pendingProfile(profile)?.count ?? 0
    }

    /// What waits in one profile, in words: `2 chats and 1 environment`.
    func waitingWords(in profile: String) -> String {
        SyncPending.counted(pending(in: profile), conflicts: pendingProfile(profile)?.conflicts ?? [])
    }

    /// Why what waits in a profile could not be read, if so.
    func pendingError(in profile: String) -> String? {
        pendingProfile(profile)?.error
    }

    /// Every deleted item that waits, over every profile.
    var allPending: [SyncPending.Chat] {
        (pending.value?.profiles ?? []).flatMap(\.chats)
    }

    /// Every environment that differs between accounts, over every profile.
    var allConflicts: [SyncPending.Conflict] {
        (pending.value?.profiles ?? []).flatMap(\.conflicts)
    }

    /// What waits for the desktop app over every profile, as sentences. No one decides on these.
    var waitingForApp: [String] {
        SyncPending.waitingSentences((pending.value?.profiles ?? []).flatMap(\.waiting))
    }

    /// The profiles where something waits, in the order the tool lists them.
    var profilesWithPending: [String] {
        (pending.value?.profiles ?? []).filter { $0.count > 0 }.map(\.name)
    }

    func loadAuto() {
        auto.load(CLI.syncAutoStatus(), with: runner) { $0.data }
    }

    var accounts: [Account] { list.value?.accounts ?? [] }
    var selectedAccount: Account? { accounts.first { $0.id == selection } }

    /// The best name for an `account/organization` value, as the accounts list shows it.
    func label(for member: String?) -> String {
        guard let member else { return "" }
        if let account = accounts.first(where: { $0.member == member }) { return account.label }
        // The accounts list loads with this page; the profiles know the same names.
        let members = (profiles.value?.profiles ?? []).flatMap(\.accounts)
        return members.first { $0.member == member }?.label ?? Format.shortID(member)
    }

    /// Several accounts in a sentence: `Work`, `Work and Personal`.
    func labels(for members: [String]) -> String {
        members.map { label(for: $0) }.formatted(.list(type: .and))
    }

    /// `claude sync auto on` or `off`: it writes without a preview, as at a terminal.
    func setAuto(_ on: Bool) {
        isSwitchingAuto = true
        Task {
            do throws(ChatkeepError) {
                let response = try await runner.run(CLI.autoSync(on: on))
                if let report = response.data {
                    if !report.report.warnings.isEmpty {
                        actionError = ChatkeepError(kind: .failed, message: report.report.warnings.joined(separator: "\n"))
                    }
                }
            } catch {
                actionError = error
            }
            isSwitchingAuto = false
            loadAuto()
        }
    }

    func startRenaming(_ account: Account) {
        newName = account.name ?? ""
        renaming = account
    }

    /// `claude accounts name`: an empty name removes the name.
    func rename(_ account: Account, to name: String) {
        let command = name.trimmedOrNil.map { CLI.nameAccount(account.account, name: $0) }
            ?? CLI.clearAccountName(account.account)
        Task {
            do throws(ChatkeepError) {
                _ = try await runner.run(command)
            } catch {
                actionError = error
            }
            loadAll()
        }
    }
}

struct AccountsView: View {
    @Bindable var model: AccountsModel
    @Environment(AppModel.self) private var app

    var body: some View {
        Group {
            switch model.tab {
            case .accounts: accounts
            case .profiles: profiles
            case .log: SyncLogTable(model: model)
            }
        }
        .safeAreaInset(edge: .top, spacing: 0) {
            let waiting = model.waitingForApp
            if model.pendingCount > 0 || !waiting.isEmpty {
                VStack(spacing: 8) {
                    if model.pendingCount > 0 {
                        PendingDecisionsBanner(model: model)
                    }
                    if !waiting.isEmpty {
                        WaitingForAppBanner(sentences: waiting)
                    }
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
            }
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            if let error = model.actionError ?? model.list.error ?? model.profiles.error ?? model.log.error ?? model.pending.error {
                ErrorBanner(error: error) {
                    model.actionError = nil
                    model.list.error = nil
                    model.profiles.error = nil
                    model.log.error = nil
                    model.pending.error = nil
                }
                .padding(10)
            }
        }
        .toolbar { toolbar }
        .alert("Name This Account", isPresented: Binding(get: { model.renaming != nil }, set: { if !$0 { model.renaming = nil } })) {
            TextField("Name", text: $model.newName)
            Button("Save") {
                if let account = model.renaming { model.rename(account, to: model.newName) }
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("The name shows instead of the account id, here and in the chatkeep tool. Leave it empty to remove the name.")
        }
        .task {
            if !model.list.hasLoaded { model.loadAll() }
        }
    }

    // MARK: - Accounts

    private var accounts: some View {
        Table(model.accounts, selection: $model.selection) {
            TableColumn("Account") { account in
                HStack(spacing: 6) {
                    Image(systemName: account.signedIn ? "person.crop.circle.fill.badge.checkmark" : "person.crop.circle")
                        .foregroundStyle(account.signedIn ? Theme.teal : .secondary)
                    Text(account.label)
                    if account.signedIn {
                        Pill(text: "Signed in", color: Theme.teal)
                    }
                }
            }
            .width(min: 160, ideal: 220)
            TableColumn("E-mail") { account in
                Text(account.email ?? "Not known yet").foregroundStyle(account.email == nil ? .tertiary : .secondary)
            }
            .width(min: 140, ideal: 220)
            TableColumn("Organization") { account in
                Text(Format.shortID(account.organization)).font(.callout.monospaced()).foregroundStyle(.secondary)
                    .help(account.organization)
            }
            .width(min: 80, ideal: 100)
            TableColumn("Chats") { account in
                Text(Format.count(account.chats)).monospacedDigit()
            }
            .width(60)
            TableColumn("On This Mac") { account in
                Text(Format.count(account.onDisk)).monospacedDigit().foregroundStyle(.secondary)
                    .help("Chats whose transcript is on this Mac")
            }
            .width(90)
        }
        .contextMenu(forSelectionType: Account.ID.self) { ids in
            if let account = model.accounts.first(where: { ids.contains($0.id) }) {
                Button("Name…") { startRenaming(account) }
                Button("Copy Chats to Another Account…") { app.present(.copyAccountChats(from: account)) }
                Divider()
                Button("Copy Account ID") { Reveal.copy(account.member) }
                Button("Show Chat List in Finder") { Reveal.inFinder(account.dir) }
            }
        }
        .overlay {
            if model.list.isLoading, model.accounts.isEmpty {
                LoadingView(text: "Reading accounts…")
            } else if model.list.hasLoaded, model.accounts.isEmpty {
                ContentUnavailableView(
                    "No Desktop App Accounts",
                    systemImage: "person.2",
                    description: Text("The Claude desktop app keeps no chat lists on this Mac.")
                )
            }
        }
    }

    private func startRenaming(_ account: Account) {
        model.startRenaming(account)
    }

    // MARK: - Sync profiles

    @ViewBuilder
    private var profiles: some View {
        let profiles = model.profiles.value?.profiles ?? []
        List {
            ForEach(profiles) { profile in
                Section {
                    if let problem = model.pendingError(in: profile.name) {
                        Label(problem, systemImage: "exclamationmark.triangle.fill")
                            .foregroundStyle(Theme.warning)
                            .textSelection(.enabled)
                            .help("What waits for a decision in this profile cannot be checked until this is solved")
                    }
                    ForEach(profile.accounts) { member in
                        HStack {
                            Image(systemName: member.signedIn ? "person.crop.circle.fill.badge.checkmark" : "person.crop.circle")
                                .foregroundStyle(member.signedIn ? Theme.teal : .secondary)
                            VStack(alignment: .leading, spacing: 1) {
                                Text(member.label)
                                Text(member.email ?? Format.shortID(member.member))
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            Button("Remove", systemImage: "minus.circle") {
                                app.present(.removeFromSyncProfile(name: profile.name, members: [member.member]))
                            }
                            .labelStyle(.iconOnly)
                            .buttonStyle(.borderless)
                            .help("Stop syncing this account with \(profile.name)")
                        }
                    }
                } header: {
                    HStack {
                        Text(profile.name).font(.headline)
                        Text("\(profile.accounts.count) accounts").foregroundStyle(.secondary)
                        let waiting = model.waitingCount(in: profile.name)
                        if waiting > 0 {
                            Pill(text: "\(waiting) to decide", color: Theme.warning, systemImage: "exclamationmark.triangle.fill")
                                .help("\(model.waitingWords(in: profile.name)) \(waiting == 1 ? "needs" : "need") your decision")
                        }
                        Spacer()
                        if waiting > 0 {
                            Button("Decide…") { app.present(.decideSync(profile: profile.name)) }
                                .primaryActionStyle()
                        }
                        Button("Sync Now…") { app.present(.syncNow(profile: profile.name)) }
                            .actionStyle(prominent: waiting == 0)
                        Button("Add Accounts…") { app.present(.editSyncProfile(name: profile.name, adding: true)) }
                            .secondaryActionStyle()
                        Menu("More") {
                            Button("Choose Accounts Again…") { app.present(.editSyncProfile(name: profile.name, adding: false)) }
                            Button("Remove Profile…", role: .destructive) {
                                app.present(.removeFromSyncProfile(name: profile.name, members: []))
                            }
                        }
                        .fixedSize()
                    }
                    .controlSize(.small)
                }
            }
        }
        .overlay {
            if model.profiles.isLoading, profiles.isEmpty {
                LoadingView(text: "Reading sync profiles…")
            } else if model.profiles.hasLoaded, profiles.isEmpty {
                ContentUnavailableView {
                    Label("No Sync Profiles", systemImage: "arrow.triangle.2.circlepath")
                } description: {
                    Text("A sync profile keeps the chat lists, scheduled tasks and saved environments of several accounts the same, so every account shows every chat, runs every task and can start work the same way.")
                } actions: {
                    Button("New Sync Profile…") { app.present(.editSyncProfile(name: nil, adding: false)) }
                        .primaryActionStyle()
                }
            }
        }
    }

    // MARK: - Toolbar

    @ToolbarContentBuilder
    private var toolbar: some ToolbarContent {
        ToolbarItem(placement: .principal) {
            Picker("Show", selection: $model.tab) {
                ForEach(AccountsModel.Tab.allCases) { Text($0.title).tag($0) }
            }
            .pickerStyle(.segmented)
            .fixedSize()
        }
        ToolbarItem(placement: .primaryAction) {
            AutoSyncToggle(model: model)
        }
        ToolbarGap()
        ToolbarItemGroup(placement: .primaryAction) {
            switch model.tab {
            case .accounts:
                Button("Name", systemImage: "pencil") {
                    if let account = model.selectedAccount { startRenaming(account) }
                }
                .disabled(model.selectedAccount == nil)
                .help("Give the selected account a name")
                Button("Copy Chats", systemImage: "arrow.right.doc.on.clipboard") {
                    app.present(.copyAccountChats(from: model.selectedAccount))
                }
                .help("Make one account's chats show up for another account too")
            case .profiles:
                Button("New Profile", systemImage: "plus") { app.present(.editSyncProfile(name: nil, adding: false)) }
                    .help("Choose accounts that should share their chats, scheduled tasks and saved environments")
                Button("Sync Now", systemImage: "arrow.triangle.2.circlepath") { app.present(.syncNow(profile: nil)) }
                    .disabled(model.profiles.value?.profiles.isEmpty ?? true)
                    .help("Sync every profile now")
            case .log:
                EmptyView()
            }
        }
        ToolbarGap()
        ToolbarItem(placement: .primaryAction) {
            Button("Refresh", systemImage: "arrow.clockwise") { model.loadAll() }
                .help("Read accounts, profiles and the log again")
        }
    }
}

/// The background sync, switched with `claude sync auto on` and `off`.
struct AutoSyncToggle: View {
    let model: AccountsModel

    var body: some View {
        let status = model.auto.value
        Toggle(isOn: Binding(
            get: { status?.state == .on },
            set: { model.setAuto($0) }
        )) {
            Label(title(status), systemImage: "arrow.triangle.2.circlepath.circle")
        }
        .toggleStyle(.switch)
        .disabled(status == nil || model.isSwitchingAuto)
        .help(help(status))
    }

    private func title(_ status: AutoSyncStatus?) -> String {
        switch status?.state {
        case .on: "Background sync on"
        case .stopped: "Background sync stopped"
        case .off, nil: "Background sync off"
        case .unknown(let raw): "Background sync: \(raw)"
        }
    }

    private func help(_ status: AutoSyncStatus?) -> String {
        switch status?.state {
        case .on: "Syncs the profiles whenever a chat list, task list or saved environment changes, from login on. Switch off to stop it."
        case .stopped: "Set up, but not running right now. Switch it on to start it again."
        case .off, nil: "Switch on to sync the profiles whenever a chat list, task list or saved environment changes, from login on."
        case .unknown: "This version of the app does not know this state. Switch on or off to set it."
        }
    }
}

struct SyncLogTable: View {
    let model: AccountsModel

    private struct Row: Identifiable {
        let id: Int
        let entry: SyncLog.Entry
    }

    var body: some View {
        let rows = (model.log.value?.entries ?? []).enumerated().reversed().map { Row(id: $0.offset, entry: $0.element) }
        Table(rows) {
            TableColumn("When") { row in
                Text(Format.date(row.entry.at)).foregroundStyle(.secondary)
            }
            .width(min: 110, ideal: 140)
            TableColumn("What") { row in
                Pill(text: Self.action(row.entry.action), color: Self.color(row.entry.action))
            }
            .width(80)
            TableColumn("Kind") { row in
                if let kind = row.entry.shownKind {
                    if kind == .chat {
                        Text("Chat").foregroundStyle(.secondary)
                    } else {
                        SyncKindPill(kind: kind, short: true)
                    }
                }
            }
            .width(100)
            // Chats, scheduled tasks and environments share this column, so it holds their name.
            TableColumn("Name") { row in
                Text(row.entry.title ?? row.entry.chat.map(Format.shortID) ?? "")
                    .lineLimit(1)
                    .help(row.entry.changed.isEmpty ? "" : "Changed: \(row.entry.changed.joined(separator: ", "))")
            }
            .width(min: 180, ideal: 300)
            TableColumn("Account") { row in
                Text(model.label(for: row.entry.account)).foregroundStyle(.secondary)
            }
            .width(min: 100, ideal: 160)
            TableColumn("Profile") { row in
                Text(row.entry.profile ?? "").foregroundStyle(.secondary)
            }
            .width(min: 60, ideal: 90)
            TableColumn("By") { row in
                Text(Self.source(row.entry.source)).foregroundStyle(.secondary)
            }
            .width(80)
            TableColumn("Times") { row in
                Text(row.entry.times > 1 ? "\(row.entry.times)×" : "").monospacedDigit().foregroundStyle(.secondary)
            }
            .width(50)
        }
        .overlay {
            if model.log.isLoading, rows.isEmpty {
                LoadingView(text: "Reading the sync log…")
            } else if model.log.hasLoaded, rows.isEmpty {
                ContentUnavailableView("Nothing Synced Yet", systemImage: "list.bullet.rectangle", description: Text("Every chat, scheduled task and environment a sync adds, updates or removes is listed here."))
            }
        }
    }

    static func source(_ source: SyncLog.Entry.Source) -> String {
        switch source {
        case .manual: "You"
        case .watch: "Background"
        case .unknown(let raw): raw
        }
    }

    static func action(_ action: SyncLog.Entry.Action) -> String {
        switch action {
        case .add: "Added"
        case .update: "Updated"
        case .remove: "Removed"
        case .keep: "Kept"
        case .note: "Note"
        case .unknown(let raw): raw
        }
    }

    static func color(_ action: SyncLog.Entry.Action) -> Color {
        switch action {
        case .add: .green
        case .update: Theme.teal
        case .remove: Theme.failure
        case .keep: .blue
        case .note, .unknown: .secondary
        }
    }
}

/// What waits for a decision over every profile, and the way to decide: items deleted in one
/// account and still listed in another, and environments that differ between accounts. Nothing
/// changes before that.
struct PendingDecisionsBanner: View {
    var model: AccountsModel
    @Environment(AppModel.self) private var app

    var body: some View {
        let count = model.pendingCount
        let profiles = model.profilesWithPending
        HStack(spacing: 12) {
            Image(systemName: "exclamationmark.triangle.fill")
                .foregroundStyle(Theme.warning)
                .font(.title3)
            VStack(alignment: .leading, spacing: 2) {
                Text("\(SyncPending.counted(model.allPending, conflicts: model.allConflicts)) \(count == 1 ? "needs" : "need") your decision")
                    .fontWeight(.medium)
                Text(explanation)
                    .font(.callout)
                    .foregroundStyle(.secondary)
            }
            Spacer(minLength: 0)
            if profiles.count == 1, let profile = profiles.first {
                Button("Decide…") { app.present(.decideSync(profile: profile)) }
                    .primaryActionStyle()
            } else {
                Menu("Decide…") {
                    ForEach(profiles, id: \.self) { profile in
                        Button("\(profile) (\(model.waitingCount(in: profile)))") {
                            app.present(.decideSync(profile: profile))
                        }
                    }
                }
                .fixedSize()
                .help("Choose the profile to decide for")
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .chatkeepGlass(in: RoundedRectangle(cornerRadius: 14))
    }

    /// Why they wait: deleted in one account, different in each account, or some of both.
    private var explanation: String {
        let deleted = model.allPending.count
        let differing = model.allConflicts.count
        if differing == 0 {
            let them = deleted == 1 ? "it" : "them"
            return "You deleted \(them) in one account, but another account still lists \(them). Nothing is removed until you choose."
        }
        if deleted == 0 {
            return "Each account has its own version of \(differing == 1 ? "it" : "them"). Nothing changes until you choose."
        }
        return "Some you deleted in one account while another account still lists them, and some differ between accounts. Nothing changes until you choose."
    }
}

/// Changes that are ready and wait for the Claude app: it has their list open and would write its
/// own copy back. There is nothing to decide, so it has no button.
struct WaitingForAppBanner: View {
    let sentences: [String]

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 12) {
            Image(systemName: "hourglass")
                .foregroundStyle(.secondary)
            VStack(alignment: .leading, spacing: 2) {
                ForEach(sentences, id: \.self) { sentence in
                    Text("\(sentence).")
                }
            }
            Spacer(minLength: 0)
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .chatkeepGlass(in: RoundedRectangle(cornerRadius: 14))
        .accessibilityElement(children: .combine)
    }
}

/// What a row is when it is not a chat: a scheduled task or an environment of the desktop app,
/// or a kind from a newer tool as it wrote it. A chat gets no pill.
struct SyncKindPill: View {
    let kind: SyncKind
    /// `Task` instead of `Scheduled task`, for a narrow column.
    var short = false

    var body: some View {
        switch kind {
        case .chat:
            EmptyView()
        case .task:
            Pill(text: short ? "Task" : "Scheduled task", color: .secondary, systemImage: "clock")
                .help("A scheduled task of the Claude desktop app")
        case .environment:
            Pill(text: "Environment", color: .secondary, systemImage: "slider.horizontal.3")
                .help("A saved environment of the Claude desktop app: the folders, model and effort to start work with")
        case .unknown(let raw):
            Pill(text: raw, color: .secondary)
        }
    }
}
