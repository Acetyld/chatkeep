import ChatkeepKit
import SwiftUI

/// `claude accounts cp`: the chats one account lists show up for another account too.
struct CopyAccountChatsSheet: View {
    @State private var from: String
    /// Empty: the account the desktop app is signed in with.
    @State private var to = ""
    @State private var flow = WriteFlow<Report>()
    @Environment(AppModel.self) private var app

    init(from: Account?) {
        _from = State(initialValue: from?.member ?? "")
    }

    private var accounts: [Account] { app.accounts.accounts }

    private var command: WriteCommand<Report>? {
        guard let from = from.trimmedOrNil, from != to else { return nil }
        return CLI.copyAccountChats(from: from, to: to.trimmedOrNil)
    }

    var body: some View {
        WriteSheet(
            title: "Copy Chats to Another Account",
            summary: "",
            applyLabel: "Copy Chats",
            command: command,
            flow: flow,
            help: "Makes the chats one desktop app account lists show up for another account too. The chats stay where they are."
        ) {
            Section {
                Picker("From", selection: $from) {
                    Text("Choose an account").tag("")
                    ForEach(accounts) { account in
                        Text(Self.title(account)).tag(account.member)
                    }
                }
                Picker("To", selection: $to) {
                    Text("The signed-in account").tag("")
                    ForEach(accounts.filter { $0.member != from }) { account in
                        Text(Self.title(account)).tag(account.member)
                    }
                }
            }
        }
        .task {
            if !app.accounts.list.hasLoaded { app.accounts.loadAll() }
        }
    }

    static func title(_ account: Account) -> String {
        let email = account.email.map { " (\($0))" } ?? ""
        return "\(account.label)\(email), \(account.chats) chats" + (account.signedIn ? ", signed in" : "")
    }
}

/// `claude sync`: run one profile or every profile now.
struct SyncNowSheet: View {
    @State private var profile: String
    @State private var flow = WriteFlow<Report>()
    @Environment(AppModel.self) private var app

    init(profile: String?) {
        _profile = State(initialValue: profile ?? "")
    }

    /// The profile to decide for after this sync: the one it ran, or the first that waits.
    private var profileToDecide: String? {
        let waiting = app.accounts.profilesWithPending
        if let chosen = profile.trimmedOrNil, waiting.contains(chosen) { return chosen }
        return profile.trimmedOrNil == nil ? waiting.first : nil
    }

    var body: some View {
        WriteSheet(
            title: "Sync Now",
            summary: "",
            applyLabel: "Sync",
            command: CLI.sync(profile: profile.trimmedOrNil),
            flow: flow,
            previewAutomatically: true,
            help: "Copies chats, scheduled tasks and saved environments between the accounts of a sync profile, so each account has the same. Anything you deleted in one account waits for your decision. Environments change only while the Claude app is quit.",
            fields: {
                Section {
                    Picker("Profile", selection: $profile) {
                        Text("Every profile").tag("")
                        ForEach(app.accounts.profiles.value?.profiles ?? []) { profile in
                            Text(profile.name).tag(profile.name)
                        }
                    }
                }
            },
            extra: { _ in
                if flow.isFinished, let waiting = profileToDecide {
                    let count = app.accounts.waitingCount(in: waiting)
                    HStack(spacing: 10) {
                        Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Theme.warning)
                        Text("\(app.accounts.waitingWords(in: waiting)) in \(waiting) \(count == 1 ? "needs" : "need") your decision.")
                        Spacer(minLength: 0)
                        Button("Decide…") { app.present(.decideSync(profile: waiting)) }
                            .primaryActionStyle()
                    }
                }
            }
        )
    }
}

/// `claude sync decide`: what happens to each chat, scheduled task or environment that one
/// account deleted while another account of the profile still lists it, and which version an
/// environment gets when each account has its own.
struct SyncDecisionsSheet: View {
    enum Choice: Hashable {
        case later
        case decided(SyncDecision)
    }

    enum ConflictChoice: Hashable {
        case later
        case decided(ConflictDecision)
    }

    let profile: String
    /// What waits as it was when the sheet opened or last changed before a run, so the rows
    /// stay in place after the decisions are applied.
    @State private var chats: [SyncPending.Chat] = []
    @State private var conflicts: [SyncPending.Conflict] = []
    @State private var choices: [String: Choice] = [:]
    @State private var conflictChoices: [String: ConflictChoice] = [:]
    /// The environment whose versions show side by side, on top of this sheet.
    @State private var comparing: SyncPending.Conflict?
    @State private var flow = WriteFlow<Report>()
    @Environment(AppModel.self) private var app

    private var waiting: SyncPending.Profile? { app.accounts.pendingProfile(profile) }

    private func show(_ waiting: SyncPending.Profile?) {
        chats = waiting?.chats ?? []
        conflicts = waiting?.conflicts ?? []
    }

    /// A decision that cannot be carried out now counts as decided later, whatever was picked
    /// before the desktop app was opened.
    private func choice(for chat: SyncPending.Chat) -> Choice {
        guard let picked = choices[chat.id] else { return .later }
        if case .decided(let decision) = picked, chat.waits(for: decision) { return .later }
        return picked
    }

    /// A version cannot be given to every account while the desktop app is open, and a version
    /// may be gone since the list was read again: such a pick counts as decided later. Keeping
    /// the versions apart writes no environment, so it stays possible.
    private func choice(for conflict: SyncPending.Conflict) -> ConflictChoice {
        guard let picked = conflictChoices[conflict.id] else { return .later }
        if case .decided(.use(let account)) = picked,
           conflict.waits || !conflict.versions.contains(where: { $0.accounts.contains(account) }) {
            return .later
        }
        return picked
    }

    private var decisions: [String: SyncDecision] {
        var decisions: [String: SyncDecision] = [:]
        for chat in chats {
            if case .decided(let decision) = choice(for: chat) { decisions[chat.id] = decision }
        }
        return decisions
    }

    private var conflictDecisions: [String: ConflictDecision] {
        var decisions: [String: ConflictDecision] = [:]
        for conflict in conflicts {
            if case .decided(let decision) = choice(for: conflict) { decisions[conflict.id] = decision }
        }
        return decisions
    }

    private var command: WriteCommand<Report>? {
        decisions.isEmpty && conflictDecisions.isEmpty
            ? nil
            : CLI.decideSync(profile, decisions: decisions, conflicts: conflictDecisions)
    }

    private var applyLabel: String {
        switch decisions.count + conflictDecisions.count {
        case 0: "Apply Decisions"
        case 1: "Apply 1 Decision"
        case let count: "Apply \(count) Decisions"
        }
    }

    var body: some View {
        WriteSheet(
            title: "\(SyncPending.deletedTitle(chats, conflicts: conflicts)) in \u{201C}\(profile)\u{201D}",
            summary: "",
            applyLabel: applyLabel,
            command: command,
            flow: flow,
            help: "Choose what happens to each chat, scheduled task or environment you deleted in one account while another account still lists it."
        ) {
            if !chats.isEmpty {
                Section {
                    Self.explanation("Remove", "Goes from the other accounts too.")
                    Self.explanation("Keep", "Stays in the other accounts, not in the one you deleted it in. You are not asked again.")
                    Self.explanation("Put back", "Returns to the account you deleted it in.")
                }
            }
            // With only environments that differ there is nothing deleted to show.
            if !chats.isEmpty || conflicts.isEmpty {
                deletedSection
            }
            if !conflicts.isEmpty {
                conflictsSection
            }
        }
        .onAppear { show(waiting) }
        .onChange(of: waiting) { _, now in
            if !flow.isBusy, !flow.isFinished { show(now) }
        }
        .onChange(of: flow.isBusy) { _, busy in
            // What changed while a preview ran shows once it is done.
            if !busy, !flow.isFinished { show(waiting) }
        }
        .task {
            // The menu bar opens this sheet before the Accounts page has read the account
            // names, and every choice names the accounts it is about.
            if !app.accounts.list.hasLoaded { app.accounts.loadAll() }
        }
        .sheet(item: $comparing) { conflict in
            EnvironmentCompareSheet(conflict: conflict) { decision in
                conflictChoices[conflict.id] = .decided(decision)
            }
            .environment(app)
        }
    }

    private var deletedSection: some View {
        Section {
            if chats.isEmpty {
                Text(app.accounts.pending.hasLoaded ? "Nothing waits for a decision in this profile." : "Reading what waits…")
                    .foregroundStyle(.secondary)
            }
            ForEach(chats) { chat in
                Picker(selection: binding(for: chat)) {
                    Text("Decide later").tag(Choice.later)
                    Text("Remove from \(app.accounts.labels(for: chat.listedIn))")
                        .tag(Choice.decided(.remove))
                        .selectionDisabled(chat.waits(for: .remove))
                    Text("Keep in \(app.accounts.labels(for: chat.listedIn))").tag(Choice.decided(.keep))
                    Text("Put back in \(app.accounts.labels(for: chat.deletedIn))")
                        .tag(Choice.decided(.restore))
                        .selectionDisabled(chat.waits(for: .restore))
                } label: {
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(spacing: 6) {
                            Text(chat.title ?? chat.environment?.name ?? "Untitled").lineLimit(1)
                            if let kind = chat.kind {
                                SyncKindPill(kind: kind)
                            }
                        }
                        Text(detail(for: chat))
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        if chat.waits(for: .restore) {
                            Text("The Claude app is open. Quit it to remove or put back this environment.")
                                .font(.caption)
                                .foregroundStyle(Theme.warning)
                        } else if chat.removeWaits {
                            Text("The Claude app is open with an account that lists it. Quit the app to remove it there.")
                                .font(.caption)
                                .foregroundStyle(Theme.warning)
                        }
                    }
                }
            }
        } header: {
            HStack {
                Text("Where each one goes")
                Spacer()
                Menu("Set All To") {
                    Button("Remove") { setAll(.decided(.remove)) }
                    Button("Keep") { setAll(.decided(.keep)) }
                    Button("Put Back") { setAll(.decided(.restore)) }
                    Divider()
                    Button("Decide Later") { setAll(.later) }
                }
                .fixedSize()
            }
        } footer: {
            Text("Chats stay on this Mac either way: only the lists in the Claude app change. A removed scheduled task stops running in every account of this profile.")
        }
    }

    private var conflictsSection: some View {
        Section {
            ForEach(conflicts) { conflict in
                LabeledContent {
                    HStack(spacing: 8) {
                        Picker("What happens to \(conflict.title)", selection: binding(for: conflict)) {
                            Text("Decide later").tag(ConflictChoice.later)
                            ForEach(conflict.versions, id: \.self) { version in
                                if let account = version.accounts.first {
                                    Text("Use the one from \(app.accounts.labels(for: version.accounts))")
                                        .tag(ConflictChoice.decided(.use(account: account)))
                                        .selectionDisabled(conflict.waits)
                                }
                            }
                            Text(Self.keepApart(conflict))
                                .tag(ConflictChoice.decided(.keepApart))
                        }
                        .labelsHidden()
                        .fixedSize()
                        Button("Compare…") { comparing = conflict }
                            .help("See the versions side by side and pick one")
                            .accessibilityLabel("Compare the versions of \(conflict.title)")
                    }
                } label: {
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(spacing: 6) {
                            Text(conflict.title).lineLimit(1)
                            SyncKindPill(kind: conflict.kind)
                        }
                        if let summary = summary(of: conflict) {
                            Text(summary)
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                        if let note = conflict.alsoChangesNote {
                            Text(note)
                                .font(.caption)
                                .foregroundStyle(Theme.warning)
                        }
                        if conflict.waits {
                            Text("The Claude app is open. Quit it to choose.")
                                .font(.caption)
                                .foregroundStyle(Theme.warning)
                        }
                    }
                }
            }
        } header: {
            Text("Differs between accounts")
        } footer: {
            Text("Same name, different settings in each account. Pick the one every account should have, or keep both.")
        }
    }

    /// Where it was deleted and where it is still listed; for an environment also what it holds.
    private func detail(for chat: SyncPending.Chat) -> String {
        let places = "Deleted in \(app.accounts.labels(for: chat.deletedIn)) · still listed in \(app.accounts.labels(for: chat.listedIn))"
        guard let brief = chat.environment?.brief, !brief.isEmpty else { return places }
        return "\(places) · \(brief)"
    }

    /// `Differs in folders and model · Work used it today, Personal 3 weeks ago`.
    /// One version has nothing to differ from: the row says why it waits instead.
    private func summary(of conflict: SyncPending.Conflict) -> String? {
        if conflict.hasOneVersion { return conflict.whyItWaits }
        var parts: [String] = []
        if !conflict.differs.isEmpty { parts.append("Differs in \(conflict.differences)") }
        if let usage = usage(of: conflict) { parts.append(usage) }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }

    /// Who used which version last, the most recent first: `Work used it today, Personal 3
    /// weeks ago`. Nothing when no version was ever used.
    private func usage(of conflict: SyncPending.Conflict) -> String? {
        guard conflict.versions.contains(where: { $0.environment.lastUsed != nil }) else { return nil }
        return conflict.versions.enumerated().map { index, version in
            let who = app.accounts.labels(for: version.accounts)
            guard let used = version.environment.lastUsed else {
                return index == 0 ? "\(who) never used it" : "\(who) never"
            }
            return index == 0 ? "\(who) used it \(Format.day(used))" : "\(who) \(Format.day(used))"
        }
        .joined(separator: ", ")
    }

    /// The choice that leaves every account as it is. With one version there is no both: the
    /// accounts that list it agree, and it cannot be copied to the others.
    static func keepApart(_ conflict: SyncPending.Conflict, title: Bool = false) -> String {
        switch conflict.versions.count {
        case 2: title ? "Keep Both As They Are" : "Keep both as they are"
        case 1: title ? "Keep It As It Is" : "Keep it as it is"
        default: title ? "Keep All As They Are" : "Keep all as they are"
        }
    }

    private static func explanation(_ name: String, _ text: String) -> some View {
        LabeledContent(name) {
            Text(text).foregroundStyle(.secondary).multilineTextAlignment(.trailing)
        }
    }

    private func binding(for chat: SyncPending.Chat) -> Binding<Choice> {
        Binding(get: { choice(for: chat) }, set: { choices[chat.id] = $0 })
    }

    private func binding(for conflict: SyncPending.Conflict) -> Binding<ConflictChoice> {
        Binding(get: { choice(for: conflict) }, set: { conflictChoices[conflict.id] = $0 })
    }

    /// A row keeps its own choice when the one for all of them has to wait there.
    private func setAll(_ choice: Choice) {
        for chat in chats {
            if case .decided(let decision) = choice, chat.waits(for: decision) { continue }
            choices[chat.id] = choice
        }
    }
}

/// `claude sync set` (create or replace a profile) and `claude sync add` (add accounts to one).
struct SyncProfileSheet: View {
    let adding: Bool
    let existingName: String?
    @State private var name: String
    @State private var picked: Set<String> = []
    @State private var flow = WriteFlow<Report>()
    @Environment(AppModel.self) private var app

    init(name: String?, adding: Bool) {
        self.adding = adding
        existingName = name
        _name = State(initialValue: name ?? "")
    }

    private var profile: SyncProfiles.Profile? {
        app.accounts.profiles.value?.profiles.first { $0.name == name.trimmedOrNil }
    }

    /// Accounts to choose from. When adding, the ones already in the profile are left out.
    private var choices: [Account] {
        let inProfile = Set(profile?.accounts.map(\.member) ?? [])
        return app.accounts.accounts.filter { !adding || !inProfile.contains($0.member) }
    }

    /// A new or replaced profile needs two accounts to sync between; adding needs one.
    private var command: WriteCommand<Report>? {
        let members = choices.map(\.member).filter(picked.contains)
        guard let name = name.trimmedOrNil, members.count >= (adding ? 1 : 2) else { return nil }
        return adding
            ? CLI.addToSyncProfile(name, accounts: members)
            : CLI.setSyncProfile(name, accounts: members)
    }

    var body: some View {
        WriteSheet(
            title: adding ? "Add Accounts to \(name)" : (existingName == nil ? "New Sync Profile" : "Choose Accounts for \(name)"),
            summary: "",
            applyLabel: adding ? "Add" : (existingName == nil ? "Create" : "Save Profile"),
            command: command,
            flow: flow,
            help: adding
                ? "The accounts you pick start sharing their chats, scheduled tasks and environments with the profile."
                : "The accounts you pick get the same chats, scheduled tasks and environments."
        ) {
            if existingName == nil {
                Section {
                    TextField("Name", text: $name, prompt: Text("everything"))
                    if profile != nil {
                        Label("A profile with this name exists. Creating it again replaces its accounts.", systemImage: "exclamationmark.triangle.fill")
                            .foregroundStyle(Theme.warning)
                            .font(.callout)
                    }
                }
            }
            Section {
                if choices.isEmpty {
                    Text(adding ? "Every account is already in this profile." : "The desktop app has no accounts on this Mac.")
                        .foregroundStyle(.secondary)
                }
                ForEach(choices) { account in
                    Toggle(isOn: Binding(
                        get: { picked.contains(account.member) },
                        set: { if $0 { picked.insert(account.member) } else { picked.remove(account.member) } }
                    )) {
                        VStack(alignment: .leading, spacing: 1) {
                            Text(account.label)
                            Text([account.email, "\(account.chats) chats", account.signedIn ? "signed in" : nil].compactMap(\.self).joined(separator: ", "))
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                }
            } header: {
                HStack(spacing: 4) {
                    Text("Accounts")
                    HelpTip(text: adding
                        ? "Pick at least one. It gets the same chats, scheduled tasks and environments as the profile."
                        : "Pick at least two. They get the same chats, scheduled tasks and environments.")
                }
            }
        }
        .task {
            if !app.accounts.list.hasLoaded { app.accounts.loadAll() }
        }
        .onAppear {
            if !adding, let profile { picked = Set(profile.accounts.map(\.member)) }
        }
    }
}
