import ChatkeepKit
import SwiftUI

/// Taking one account out of a sync profile, or removing the whole profile, while the user
/// confirms it.
struct ProfileRemoval: Identifiable, Hashable {
    let profile: String
    /// The `account/organization` to take out; `nil` removes the profile.
    let member: String?

    var id: String { "\(profile)\u{0}\(member ?? "")" }
}

@Observable
final class AccountsModel {
    let runner: ChatkeepRunner
    var selection: Account.ID?
    let list = Loadable<AccountList>()
    let profiles = Loadable<SyncProfiles>()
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
    /// The removal the user is asked to confirm.
    var removal: ProfileRemoval?
    var actionError: ChatkeepError?

    init(runner: ChatkeepRunner) {
        self.runner = runner
    }

    func loadAll() {
        loadList()
        profiles.load(CLI.syncProfiles(), with: runner) { $0.data }
        loadAuto()
        loadPending()
    }

    /// The accounts and what the Claude app has open, read again so the Claude App column and the
    /// To Do cards follow the app.
    func loadList() {
        list.load(CLI.accounts(), with: runner) { $0.data }
    }

    /// What the Claude app has open; `nil` until the list is read, and from an older tool.
    var app: AccountList.App? { list.value?.app }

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

    /// The profiles whose waiting items could not be read, with why.
    var unreadProfiles: [(name: String, error: String)] {
        (pending.value?.profiles ?? []).compactMap { profile in profile.error.map { (profile.name, $0) } }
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
    var profileList: [SyncProfiles.Profile] { profiles.value?.profiles ?? [] }

    /// The profiles an account syncs in.
    func profileNames(for member: String) -> [String] {
        profiles.value?.names(containing: member) ?? []
    }

    /// The best name for an `account/organization` value, as the accounts list shows it.
    func label(for member: String?) -> String {
        guard let member else { return "" }
        if let account = accounts.first(where: { $0.member == member }) { return account.label }
        // The accounts list loads with this page; the profiles know the same names.
        let members = profileList.flatMap(\.accounts)
        return members.first { $0.member == member }?.label ?? Format.shortID(member)
    }

    /// Several accounts in a sentence: `Work`, `Work and Personal`.
    func labels(for members: [String]) -> String {
        members.map { label(for: $0) }.formatted(.list(type: .and))
    }

    /// Several accounts in a sentence, two by name and the rest counted: `Work, Acme team and
    /// 4 more`.
    func shortLabels(for members: [String]) -> String {
        NameList.sentence(members.map { label(for: $0) })
    }

    // MARK: - Why an action cannot run now, for its tooltip; `nil` when it can

    var nameProblem: String? {
        selectedAccount == nil ? "Select an account in the list first." : nil
    }

    var copyChatsProblem: String? {
        list.hasLoaded && accounts.count < 2 ? "Copying chats needs a second account." : nil
    }

    /// Copy Chats for the account selected in the list.
    var selectedCopyChatsProblem: String? {
        copyChatsProblem ?? nameProblem
    }

    var newProfileProblem: String? {
        list.hasLoaded && accounts.count < 2 ? "A sync profile needs at least two accounts." : nil
    }

    var syncNowProblem: String? {
        guard let profiles = profiles.value else { return "Reading the sync profiles…" }
        return profiles.profiles.isEmpty ? "Make a sync profile first." : nil
    }

    func addAccountsProblem(_ profile: SyncProfiles.Profile) -> String? {
        let inProfile = Set(profile.accounts.map(\.member))
        return accounts.allSatisfy { inProfile.contains($0.member) } ? "Every account is already in this profile." : nil
    }

    func decideProblem(_ profile: String) -> String? {
        waitingCount(in: profile) == 0 ? "Nothing waits for a decision in this profile." : nil
    }

    // MARK: - Writes without a preview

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

    /// The question of the confirmation: `Remove Personal from everything?`.
    func title(of removal: ProfileRemoval) -> String {
        guard let member = removal.member else { return "Remove the Profile \u{201C}\(removal.profile)\u{201D}?" }
        return "Remove \(label(for: member)) from \(removal.profile)?"
    }

    /// What stays as it is, and what stops.
    func message(of removal: ProfileRemoval) -> String {
        guard let member = removal.member else {
            return "Its accounts stop syncing with each other. Their chats, scheduled tasks and environments stay as they are."
        }
        let others = profileList.first { $0.name == removal.profile }?.accounts.map(\.member).filter { $0 != member } ?? []
        let stays = "Its chats, scheduled tasks and environments stay as they are."
        if others.isEmpty { return stays }
        // Past two accounts a list of names is too long to read in a question.
        let following = others.count > NameList.named ? "the other \(others.count) accounts" : labels(for: others)
        return "\(stays) They stop following \(following)."
    }

    /// `claude sync rm`: only what chatkeep stores changes, so it runs once confirmed, without a
    /// preview, as at a terminal. Adding the account again undoes it.
    func remove(_ removal: ProfileRemoval, then done: @escaping @MainActor () -> Void) {
        let command = CLI.removeFromSyncProfile(removal.profile, accounts: removal.member.map { [$0] } ?? [])
        Task {
            do throws(ChatkeepError) {
                let response = try await runner.run(command.command(.apply))
                let warnings = response.results.flatMap(\.data.report.warnings)
                if !warnings.isEmpty {
                    actionError = ChatkeepError(kind: .failed, message: warnings.joined(separator: "\n"))
                }
            } catch {
                actionError = error
            }
            done()
        }
    }
}

struct AccountsView: View {
    @Bindable var model: AccountsModel
    @Environment(AppModel.self) private var app

    private static let profilesHelp = "Accounts in one profile get the same chats, scheduled tasks and environments"

    var body: some View {
        content
            .safeAreaInset(edge: .top, spacing: 0) { banners }
            .safeAreaInset(edge: .bottom, spacing: 0) {
                if let error = model.actionError ?? model.list.error ?? model.profiles.error ?? model.pending.error {
                    ErrorBanner(error: error) {
                        model.actionError = nil
                        model.list.error = nil
                        model.profiles.error = nil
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
            .alert(
                model.removal.map(model.title(of:)) ?? "",
                isPresented: Binding(get: { model.removal != nil }, set: { if !$0 { model.removal = nil } }),
                presenting: model.removal
            ) { removal in
                Button("Remove", role: .destructive) {
                    model.remove(removal) { app.dataChanged() }
                }
                Button("Cancel", role: .cancel) {}
            } message: { removal in
                Text(model.message(of: removal))
            }
            .task {
                if !model.list.hasLoaded { model.loadAll() }
            }
    }

    @ViewBuilder
    private var content: some View {
        if model.list.isLoading, model.accounts.isEmpty {
            LoadingView(text: "Reading accounts…")
        } else if model.list.hasLoaded, model.accounts.isEmpty {
            ContentUnavailableView {
                Label("No Accounts", systemImage: "person.2")
            } description: {
                Text("The Claude app has not signed in on this Mac yet. Sign in there, then come back.")
            } actions: {
                Button("Refresh") { model.loadAll() }
                    .secondaryActionStyle()
            }
        } else {
            VStack(spacing: 0) {
                accountsTable
                    .frame(height: tableHeight)
                ScrollView {
                    profilesSection
                        .padding(.horizontal, 20)
                        .padding(.vertical, 16)
                }
                .background(Color.primary.opacity(0.03))
            }
        }
    }

    /// Room for every account, up to a point; the table scrolls beyond that.
    private var tableHeight: CGFloat {
        let rows = CGFloat(max(model.accounts.count, 1))
        return min(34 + rows * 28, 280)
    }

    // MARK: - Banners

    @ViewBuilder
    private var banners: some View {
        let unread = model.unreadProfiles
        let waiting = model.waitingForApp
        let isOff = model.auto.value?.state == .off && !model.profileList.isEmpty
        if !unread.isEmpty || isOff || model.pendingCount > 0 || !waiting.isEmpty {
            BannerStack {
                ForEach(unread, id: \.name) { profile in
                    NoticeBanner(kind: .error, title: "\(profile.name) could not be read", text: profile.error)
                }
                if isOff {
                    NoticeBanner(
                        kind: .wait,
                        title: "Background sync is off",
                        text: "Nothing syncs on its own. Choose Sync Now when you want the accounts made equal."
                    )
                }
                if model.pendingCount > 0 {
                    PendingDecisionsBanner(model: model)
                }
                if !waiting.isEmpty {
                    WaitingForAppBanner(sentences: waiting)
                }
            }
        }
    }

    // MARK: - Accounts

    private var accountsTable: some View {
        Table(model.accounts, selection: $model.selection) {
            TableColumn("Account") { account in
                HStack(spacing: 6) {
                    Image(systemName: "person.crop.circle")
                        .foregroundStyle(account.signedIn ? Theme.teal : .secondary)
                        .accessibilityHidden(true)
                    Text(account.label)
                }
                .help("\(Format.count(account.chats)) chats, \(Format.count(account.onDisk)) of them on this Mac")
            }
            .width(min: 140, ideal: 200)
            TableColumn("E-mail") { account in
                Text(account.email ?? "Unknown").foregroundStyle(account.email == nil ? .tertiary : .secondary)
            }
            .width(min: 140, ideal: 200)
            TableColumn("Organization") { account in
                Text(Format.shortID(account.organization)).font(.callout.monospaced()).foregroundStyle(.secondary)
                    .help(account.organization)
            }
            .width(min: 80, ideal: 110)
            TableColumn("Syncs In") { account in
                let names = model.profileNames(for: account.member)
                if names.isEmpty {
                    Text("No profile").foregroundStyle(.tertiary)
                } else {
                    Text(names.joined(separator: ", ")).lineLimit(1).help(names.joined(separator: ", "))
                }
            }
            .width(min: 110, ideal: 170)
            TableColumn("Claude App") { account in
                let presence = ClaudeAppPresence.of(account, app: model.app)
                if presence.isHighlighted {
                    Pill(text: presence.text, color: .accentColor)
                        .help(presence.help)
                } else {
                    Text(presence.text)
                        .foregroundStyle(.secondary)
                        .help(presence.help)
                }
            }
            .width(min: 90, ideal: 130)
        }
        .contextMenu(forSelectionType: Account.ID.self) { ids in
            if let account = model.accounts.first(where: { ids.contains($0.id) }) {
                Button("Name…") { model.startRenaming(account) }
                Button(MenuTitle.make("Copy Chats to Another Account…", unavailable: model.copyChatsProblem)) {
                    app.present(.copyAccountChats(from: account))
                }
                .disabled(model.copyChatsProblem != nil)
                Divider()
                Button("Copy Account ID") { Reveal.copy(account.member) }
                Button("Show Chat List in Finder") { Reveal.inFinder(account.dir) }
            }
        }
    }

    // MARK: - Sync profiles

    private var profilesSection: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 6) {
                Text("Sync Profiles").font(.headline)
                HelpTip(text: Self.profilesHelp)
                Spacer()
                AutoSyncToggle(model: model)
                    .padding(.trailing, 8)
                Button("New Profile…") { app.present(.editSyncProfile(name: nil, adding: false)) }
                    .secondaryActionStyle()
                    .disabled(model.newProfileProblem != nil)
                    .help(model.newProfileProblem ?? "Choose accounts that should share their chats, scheduled tasks and environments")
            }
            let profiles = model.profileList
            if !profiles.isEmpty {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 340), spacing: 16, alignment: .top)], alignment: .leading, spacing: 16) {
                    ForEach(profiles) { profile in
                        ProfileCard(model: model, profile: profile)
                    }
                }
            } else if model.profiles.isLoading || !model.profiles.hasLoaded {
                InlineProgress(text: "Reading sync profiles…")
            } else if model.accounts.count < 2 {
                EmptyCard(
                    title: "Sync Needs Two Accounts",
                    systemImage: "person.2",
                    text: "Sign in to a second account in the Claude app, or switch to another organization once. It then shows up here."
                ) {
                    Button("Refresh") { model.loadAll() }
                        .secondaryActionStyle()
                }
            } else {
                EmptyCard(
                    title: "No Sync Profile",
                    systemImage: "person.2",
                    text: "Put accounts in a profile and they get the same chats, scheduled tasks and environments."
                ) {
                    Button("New Profile…") { app.present(.editSyncProfile(name: nil, adding: false)) }
                        .primaryActionStyle()
                }
            }
        }
    }

    // MARK: - Toolbar

    @ToolbarContentBuilder
    private var toolbar: some ToolbarContent {
        ToolbarItemGroup(placement: .primaryAction) {
            ToolbarIconButton("Name", systemImage: "pencil", problem: model.nameProblem) {
                if let account = model.selectedAccount { model.startRenaming(account) }
            }
            ToolbarIconButton("Copy Chats", systemImage: "doc.on.doc", problem: model.selectedCopyChatsProblem) {
                app.present(.copyAccountChats(from: model.selectedAccount))
            }
            ToolbarIconButton("Refresh", systemImage: "arrow.clockwise") { model.loadAll() }
        }
        ToolbarGap()
        ToolbarItem(placement: .primaryAction) {
            SyncNowToolbarButton(problem: model.syncNowProblem) { app.present(.syncNow(profile: nil)) }
        }
    }
}

/// One sync profile: its accounts, and what can be done with it.
struct ProfileCard: View {
    let model: AccountsModel
    let profile: SyncProfiles.Profile
    @Environment(AppModel.self) private var app

    var body: some View {
        VStack(spacing: 0) {
            header
                .padding(.horizontal, 12)
                .padding(.vertical, 10)
            if !profile.accounts.isEmpty {
                Divider()
                WrappingLayout(spacing: 6) {
                    ForEach(profile.accounts) { member in
                        MemberChip(member: member, profile: profile.name) {
                            model.removal = ProfileRemoval(profile: profile.name, member: member.member)
                        }
                    }
                }
                .padding(.horizontal, 12)
                .padding(.top, 10)
                .padding(.bottom, 12)
            }
        }
        .cardBackground()
    }

    private var header: some View {
        HStack(spacing: 10) {
            Text(profile.name).font(.headline)
            Text(profile.accounts.count == 1 ? "1 account" : "\(profile.accounts.count) accounts")
                .foregroundStyle(.secondary)
            let waiting = model.waitingCount(in: profile.name)
            if let problem = model.pendingError(in: profile.name) {
                Pill(text: "Not read", color: Theme.failure, systemImage: "exclamationmark.octagon.fill")
                    .help(problem)
            } else if waiting > 0 {
                Pill(text: "\(waiting) to decide", color: Theme.warning, systemImage: "exclamationmark.triangle.fill")
                    .help("\(model.waitingWords(in: profile.name)) \(waiting == 1 ? "needs" : "need") your decision")
            }
            Spacer(minLength: 0)
            let adding = model.addAccountsProblem(profile)
            Button("Add Accounts…") { app.present(.editSyncProfile(name: profile.name, adding: true)) }
                .secondaryActionStyle()
                .disabled(adding != nil)
                .help(adding ?? "Let more accounts share their chats, scheduled tasks and environments with \(profile.name)")
            Menu("More") {
                Button("Sync Now…") { app.present(.syncNow(profile: profile.name)) }
                let decide = model.decideProblem(profile.name)
                Button(MenuTitle.make("Decide…", unavailable: decide)) { app.present(.decideSync(profile: profile.name)) }
                    .disabled(decide != nil)
                Divider()
                Button("Choose Accounts Again…") { app.present(.editSyncProfile(name: profile.name, adding: false)) }
                Button("Remove Profile…", role: .destructive) {
                    model.removal = ProfileRemoval(profile: profile.name, member: nil)
                }
            }
            .fixedSize()
            .help("Sync, decide, choose the accounts again or remove \(profile.name)")
        }
        .controlSize(.small)
    }
}

/// One account of a sync profile as a chip: its name, and a small button that takes it out of
/// the profile once confirmed. The e-mail address is in the tooltip.
struct MemberChip: View {
    let member: SyncProfiles.Member
    let profile: String
    let remove: () -> Void

    var body: some View {
        HStack(spacing: 5) {
            Image(systemName: "person.crop.circle")
                .foregroundStyle(member.signedIn ? Theme.teal : .secondary)
                .accessibilityHidden(true)
            Text(member.label)
                .lineLimit(1)
            Button("Remove \(member.label) from \(profile)", systemImage: "xmark", action: remove)
                .labelStyle(.iconOnly)
                .buttonStyle(.borderless)
                .imageScale(.small)
                .foregroundStyle(.secondary)
                .help("Remove \(member.label) from \(profile)")
        }
        .padding(.leading, 9)
        .padding(.trailing, 7)
        .frame(height: 26)
        .background(Color.primary.opacity(0.045), in: Capsule())
        .help(member.email ?? "Unknown e-mail address")
        .accessibilityElement(children: .contain)
        .accessibilityLabel(member.email.map { "\(member.label), \($0)" } ?? member.label)
    }
}

/// The background sync, switched with `claude sync auto on` and `off`: a plain small switch in
/// the header of the sync profiles.
struct AutoSyncToggle: View {
    let model: AccountsModel

    var body: some View {
        let status = model.auto.value
        HStack(spacing: 8) {
            Text("Background sync")
                .foregroundStyle(.secondary)
            Toggle("Background sync", isOn: Binding(
                get: { status?.state == .on },
                set: { model.setAuto($0) }
            ))
            .toggleStyle(.switch)
            .controlSize(.mini)
            .labelsHidden()
            .accessibilityValue(state(status))
        }
        .disabled(status == nil || model.isSwitchingAuto)
        .help(problem(status) ?? help(status))
        .fixedSize()
    }

    /// Why the switch cannot be used now, for its tooltip; `nil` when it can.
    private func problem(_ status: AutoSyncStatus?) -> String? {
        if model.isSwitchingAuto { return "Switching background sync…" }
        if status == nil { return model.auto.error == nil ? "Reading whether background sync is on…" : "Whether background sync is on could not be read. Choose Refresh to try again." }
        return nil
    }

    /// The state in words, for VoiceOver: the switch alone cannot tell off from stopped.
    private func state(_ status: AutoSyncStatus?) -> String {
        switch status?.state {
        case .on: "On"
        case .stopped: "Stopped"
        case .off: "Off"
        case nil: "Reading"
        case .unknown(let raw): raw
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
