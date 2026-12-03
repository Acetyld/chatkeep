import ChatkeepKit
import SwiftUI

/// One environment that differs between accounts, every version side by side. Pick a version
/// and Use This Version gives it to every account, or Keep Them Apart leaves each account its
/// own; either runs `claude sync decide` at once.
struct EnvironmentCompareSheet: View {
    let profile: String
    /// `env:NAME`, as `claude sync pending` lists the environment.
    let key: String
    /// The environment as it was when the sheet opened or last changed before a run, so the
    /// versions stay in place after the choice is carried out.
    @State private var conflict: SyncPending.Conflict?
    /// The version Use This Version gives every account.
    @State private var picked: Int?
    /// What ran last, for the text while it runs, the result, and Try Again.
    @State private var ran: ConflictDecision?
    /// The accounts that were to get the version when it ran.
    @State private var receivedBy: [String] = []
    @State private var flow = WriteFlow<Report>()
    @Environment(AppModel.self) private var app
    @Environment(\.dismiss) private var dismiss

    static let help = "An environment is a saved way to start work in the Claude app: folders, model and effort. Pick the version every account gets, or keep them apart."

    private var current: SyncPending.Conflict? {
        app.accounts.pendingProfile(profile)?.conflicts.first { $0.key == key }
    }

    private func show(_ now: SyncPending.Conflict?) {
        conflict = now
        guard let now else { picked = nil; return }
        if now.hasOneVersion {
            picked = 0
        } else if let index = picked, !now.versions.indices.contains(index) {
            picked = nil
        }
    }

    private var isFailed: Bool {
        if case .failed = flow.stage { return true }
        return false
    }

    /// Room for two or three versions next to each other; more scroll sideways.
    private var width: CGFloat {
        switch conflict?.versions.count ?? 2 {
        case ...1: 620
        case 2: 760
        default: 980
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 6) {
                    Text(title).font(.title2.weight(.semibold))
                    HelpTip(text: Self.help)
                }
                if !flow.isBusy, !flow.isFinished, let line = conflict?.agreementLine {
                    Text(line)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding([.horizontal, .top], 20)
            .padding(.bottom, 4)

            ScrollView {
                content
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(20)
            }
            .frame(maxHeight: .infinity)

            buttons
                .padding(.horizontal, 20)
                .padding(.vertical, 14)
        }
        .frame(minWidth: width, idealWidth: width, maxWidth: .infinity, minHeight: 380, idealHeight: 600, maxHeight: .infinity)
        .interactiveDismissDisabled(flow.isBusy)
        .onAppear { show(current) }
        .onChange(of: current) { _, now in
            if !flow.isBusy, !flow.isFinished { show(now) }
        }
        .task {
            // The chips name the accounts, and the count of accounts that get a version needs
            // the members of the profile.
            if !app.accounts.list.hasLoaded { app.accounts.loadAll() }
        }
    }

    // MARK: - Title and content

    private var title: String {
        guard let conflict else { return "Compare Environment" }
        guard case .applied(let response) = flow.stage, let ran else { return conflict.compareDialogTitle }
        switch ran {
        case .use:
            return response.results.allSatisfy(\.data.report.warnings.isEmpty)
                ? "\(conflict.title) Is the Same Everywhere"
                : "Version Chosen for \(conflict.title)"
        case .keepApart:
            return conflict.hasOneVersion ? "\(conflict.title) Stays Out of Those Accounts" : "\(conflict.title) Is Kept Apart"
        }
    }

    @ViewBuilder
    private var content: some View {
        if let conflict {
            switch flow.stage {
            case .applying, .previewing, .queueing:
                InlineProgress(text: runningText(conflict))
            case .applied(let response):
                applied(response, conflict: conflict)
            case .failed(let error, _):
                VStack(alignment: .leading, spacing: 14) {
                    ErrorBanner(error: error)
                    versions(conflict)
                }
            case .editing, .previewed, .queued:
                VStack(alignment: .leading, spacing: 14) {
                    versions(conflict)
                    if let alsoTitle = conflict.alsoChangesTitle, conflict.hasOneVersion || picked != nil {
                        NoticeBanner(kind: .decide, title: alsoTitle, text: conflict.alsoChangesText)
                    }
                    // Also for a setting a newer tool names and this app has no row for.
                    if !conflict.hasOneVersion, conflict.differs.contains(where: { $0 == .other || !$0.isKnown }) {
                        Text("The versions also differ in a setting not shown here.")
                            .foregroundStyle(.secondary)
                    }
                }
            }
        } else {
            Text(app.accounts.pending.hasLoaded
                ? "This environment no longer differs between the accounts of \(profile)."
                : "Reading what waits\u{2026}")
                .foregroundStyle(.secondary)
        }
    }

    private func runningText(_ conflict: SyncPending.Conflict) -> String {
        switch ran {
        case .use:
            switch receivedBy.count {
            case 0: return "Using this version\u{2026}"
            case 1: return "Giving 1 account this version\u{2026}"
            case let count: return "Giving \(count) accounts this version\u{2026}"
            }
        case .keepApart, nil:
            return conflict.hasOneVersion ? "Keeping it out of those accounts\u{2026}" : "Keeping the versions apart\u{2026}"
        }
    }

    /// What was done, and what the report warns about.
    private func applied(_ response: Response<Report>, conflict: SyncPending.Conflict) -> some View {
        let warnings = response.results.flatMap(\.data.report.warnings)
        return VStack(alignment: .leading, spacing: 10) {
            switch ran {
            case .use(let account):
                let holders = conflict.versions.first { $0.accounts.contains(account) }?.accounts ?? [account]
                let names = app.accounts.shortLabels(for: holders)
                if warnings.isEmpty {
                    NoticeBanner(
                        kind: .ok,
                        title: receivedBy.isEmpty
                            ? "Every account has the version of \(names)"
                            : "\(receivedBy.count == 1 ? "1 account" : "\(receivedBy.count) accounts") got the version of \(names)",
                        text: "A backup from before this change is kept. Restore Backup puts it back."
                    )
                } else {
                    NoticeBanner(kind: .ok, title: "You chose the version of \(names)", text: "")
                }
            case .keepApart:
                NoticeBanner(
                    kind: .ok,
                    title: conflict.hasOneVersion ? "It stays out of the accounts that do not have it" : "Every account keeps its own version",
                    text: conflict.hasOneVersion
                        ? "You are asked again only when it changes."
                        : "You are asked again only when one of the versions changes."
                )
            case nil:
                EmptyView()
            }
            ForEach(Array(warnings.enumerated()), id: \.offset) { _, line in
                let notice = WarningNotice.split(line)
                NoticeBanner(kind: .wait, title: notice.title, text: notice.text)
            }
        }
    }

    // MARK: - Versions

    /// Two or three versions share the width; more scroll sideways.
    @ViewBuilder
    private func versions(_ conflict: SyncPending.Conflict) -> some View {
        if conflict.versions.count <= 3 {
            HStack(alignment: .top, spacing: 14) {
                ForEach(conflict.versions.indices, id: \.self) { index in
                    card(index, of: conflict)
                        .frame(maxWidth: conflict.hasOneVersion ? 420 : .infinity, alignment: .leading)
                }
            }
        } else {
            ScrollView(.horizontal) {
                HStack(alignment: .top, spacing: 14) {
                    ForEach(conflict.versions.indices, id: \.self) { index in
                        card(index, of: conflict).frame(width: 300)
                    }
                }
                .padding(4)
            }
        }
    }

    /// One version: the accounts that hold it, when it was used, and its settings, the ones
    /// that differ marked. A click picks it.
    private func card(_ index: Int, of conflict: SyncPending.Conflict) -> some View {
        let version = conflict.versions[index]
        let isPicked = picked == index
        return Button {
            picked = index
        } label: {
            VStack(alignment: .leading, spacing: 8) {
                HStack(alignment: .top, spacing: 8) {
                    tick(isPicked)
                    WrappingLayout(spacing: 5, lineSpacing: 5) {
                        ForEach(version.accounts, id: \.self) { member in
                            AccountChip(name: app.accounts.label(for: member), isPicked: isPicked)
                        }
                    }
                }
                Text(Self.used(version.environment.lastUsed))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                VStack(alignment: .leading, spacing: 1) {
                    ForEach(rows(conflict)) { row in
                        cell(row, in: index, of: conflict)
                    }
                }
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 14))
            .overlay {
                RoundedRectangle(cornerRadius: 14)
                    .strokeBorder(isPicked ? Color.accentColor : Color(nsColor: .separatorColor), lineWidth: isPicked ? 2 : 1)
            }
            .contentShape(RoundedRectangle(cornerRadius: 14))
        }
        .buttonStyle(.plain)
        .disabled(flow.isBusy || flow.isFinished)
        .accessibilityAddTraits(isPicked ? .isSelected : [])
        .accessibilityLabel("The version of \(app.accounts.shortLabels(for: version.accounts))")
        .accessibilityHint("Picks this version")
        .help(isPicked ? "This version is picked" : "Pick this version")
    }

    private func tick(_ isPicked: Bool) -> some View {
        ZStack {
            if isPicked {
                Circle().fill(Color.accentColor)
                Image(systemName: "checkmark")
                    .font(.system(size: 9, weight: .bold))
                    .foregroundStyle(.white)
            } else {
                Circle().strokeBorder(Color.primary.opacity(0.28), lineWidth: 1.5)
            }
        }
        .frame(width: 18, height: 18)
        .accessibilityHidden(true)
    }

    /// One setting of one version. A setting that differs is marked, as warnings are.
    private func cell(_ row: Row, in index: Int, of conflict: SyncPending.Conflict) -> some View {
        let lines = row.values[index]
        let height = row.values.map(\.count).max() ?? 1
        // With one version there is nothing next to it to differ from, but `differs` names the
        // settings that stand in the way in the other accounts.
        let differs = conflict.differs.contains(row.field)
        return HStack(alignment: .firstTextBaseline, spacing: 10) {
            Text(row.label)
                .foregroundStyle(.secondary)
                .frame(width: 96, alignment: .leading)
            VStack(alignment: .leading, spacing: 2) {
                // Every card gets as many lines as the longest value of the row, so the rows
                // stay level side by side.
                ForEach(0..<height, id: \.self) { line in
                    if line < lines.count {
                        Text(lines[line])
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .help(lines[line])
                    } else {
                        Text(" ").accessibilityHidden(true)
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .padding(.horizontal, 6)
        .padding(.vertical, 4)
        .background(differs ? Theme.warning.opacity(0.13) : .clear, in: RoundedRectangle(cornerRadius: 6))
        .accessibilityElement(children: .combine)
        .accessibilityValue(differs ? "Differs" : "")
    }

    // MARK: - Rows

    /// A setting and its value in each version, one line per entry.
    private struct Row: Identifiable {
        let label: String
        let field: EnvironmentSummary.Field
        let values: [[String]]

        var id: String { label }
    }

    /// The settings to compare. Folder settings and fast mode show when any version has them;
    /// where it runs and the name only when they differ.
    private func rows(_ conflict: SyncPending.Conflict) -> [Row] {
        let summaries = conflict.versions.map(\.environment)
        let differs = Set(conflict.differs)
        var rows = [
            Row(label: "Folder", field: .cwd, values: summaries.map { [$0.cwd.map(Format.path) ?? "None"] }),
            Row(label: "Also opens", field: .folders, values: summaries.map { $0.folders.isEmpty ? ["None"] : $0.folders.map(Format.path) }),
        ]
        if differs.contains(.folderSettings) || summaries.contains(where: { !$0.folderSettings.isEmpty }) {
            rows.append(Row(label: "Folder settings", field: .folderSettings, values: summaries.map(Self.folderSettings)))
        }
        rows.append(Row(label: "Model", field: .model, values: summaries.map { [$0.model.map(EnvironmentSummary.modelName) ?? "Default"] }))
        rows.append(Row(label: "Effort", field: .effort, values: summaries.map { [$0.effort.map(EnvironmentSummary.effortName) ?? "Default"] }))
        rows.append(Row(label: "Worktree", field: .worktree, values: summaries.map { [Self.onOff($0.worktree)] }))
        if differs.contains(.fastMode) || summaries.contains(where: { $0.fastMode != nil }) {
            rows.append(Row(label: "Fast mode", field: .fastMode, values: summaries.map { [Self.onOff($0.fastMode)] }))
        }
        if differs.contains(.target) {
            rows.append(Row(label: "Runs on", field: .target, values: summaries.map { [$0.target ?? "Default"] }))
        }
        if differs.contains(.name) {
            rows.append(Row(label: "Name", field: .name, values: summaries.map { [$0.name] }))
        }
        return rows
    }

    /// `~/projects/api: worktree on, from main`, one line per folder.
    private static func folderSettings(_ summary: EnvironmentSummary) -> [String] {
        guard !summary.folderSettings.isEmpty else { return ["None"] }
        return summary.folderSettings.sorted { $0.key < $1.key }.map { path, setting in
            var parts: [String] = []
            if let worktree = setting.worktree { parts.append(worktree ? "worktree on" : "worktree off") }
            if let branch = setting.branch { parts.append("from \(branch)") }
            return "\(Format.path(path)): \(parts.isEmpty ? "default" : parts.joined(separator: ", "))"
        }
    }

    /// A switch the app may leave to its own default.
    private static func onOff(_ value: Bool?) -> String {
        switch value {
        case true?: "On"
        case false?: "Off"
        case nil: "Default"
        }
    }

    // MARK: - Buttons

    /// The `account/organization` members that get the picked version.
    private func receivers(of index: Int, in conflict: SyncPending.Conflict) -> [String] {
        let members = app.accounts.profiles.value?.profiles.first { $0.name == profile }?.accounts.map(\.member)
        let deleted = app.accounts.pendingProfile(profile)?.chats.first { $0.chat == conflict.key }?.deletedIn ?? []
        return conflict.receivers(of: index, profileMembers: members, deletedIn: deleted)
    }

    private func run(_ decision: ConflictDecision, in conflict: SyncPending.Conflict) {
        ran = decision
        if case .use = decision, let picked {
            receivedBy = receivers(of: picked, in: conflict)
        }
        flow.apply(CLI.decideSync(profile, decisions: [:], conflicts: [conflict.key: decision]), with: app.runner) {
            app.dataChanged()
        }
    }

    /// The version to use: any account that holds the picked one names it.
    private func useDecision(_ conflict: SyncPending.Conflict) -> ConflictDecision? {
        guard let picked, conflict.versions.indices.contains(picked), let account = conflict.versions[picked].accounts.first else { return nil }
        return .use(account: account)
    }

    @ViewBuilder
    private var buttons: some View {
        GlassGroup(spacing: 8) {
            HStack(spacing: 8) {
                if let conflict, !flow.isBusy, !flow.isFinished, !isFailed, !conflict.waits, let picked,
                   let line = SyncPending.Conflict.receiversLine(receivers(of: picked, in: conflict).count) {
                    Text(line)
                        .foregroundStyle(.secondary)
                        .monospacedDigit()
                        .lineLimit(1)
                }
                Spacer(minLength: 0)
                if flow.isFinished || conflict == nil {
                    if case .use = ran, flow.isFinished {
                        Button("Show in Activity") {
                            app.screen = .activity
                            dismiss()
                        }
                        .secondaryActionStyle()
                        .help("See every change of the sync in Activity")
                    }
                    Button("Done") { dismiss() }
                        .primaryActionStyle()
                        .keyboardShortcut(.defaultAction)
                } else if let conflict {
                    choiceButtons(conflict)
                }
            }
            .controlSize(.large)
        }
    }

    @ViewBuilder
    private func choiceButtons(_ conflict: SyncPending.Conflict) -> some View {
        let useProblem = conflict.useProblem(picked: picked)
        Button("Cancel", role: .cancel) { dismiss() }
            .secondaryActionStyle()
            .keyboardShortcut(.cancelAction)
            .disabled(flow.isBusy)
        if isFailed, let ran {
            // Try Again runs what failed; the other choice stays next to it.
            if case .keepApart = ran {
                useButton(conflict, problem: useProblem, prominent: false)
            } else {
                keepApartButton(conflict)
            }
            Button("Try Again") {
                if case .use = ran, let use = useDecision(conflict) {
                    run(use, in: conflict)
                } else {
                    run(ran, in: conflict)
                }
            }
            .primaryActionStyle()
            .keyboardShortcut(.defaultAction)
            .disabled(ran != .keepApart && useProblem != nil)
            .help(ran != .keepApart ? useProblem ?? "Use the picked version again" : "Keep them apart again")
        } else {
            keepApartButton(conflict)
            useButton(conflict, problem: useProblem, prominent: true)
        }
    }

    private func keepApartButton(_ conflict: SyncPending.Conflict) -> some View {
        Button(conflict.keepApartTitle) { run(.keepApart, in: conflict) }
            .secondaryActionStyle()
            .disabled(flow.isBusy)
            .help(conflict.hasOneVersion
                ? "The accounts that do not have it go on without it. You are asked again when it changes."
                : "Each account keeps its own version. You are asked again when one of them changes.")
    }

    private func useButton(_ conflict: SyncPending.Conflict, problem: String?, prominent: Bool) -> some View {
        Button("Use This Version") {
            if let use = useDecision(conflict) { run(use, in: conflict) }
        }
        .actionStyle(prominent: prominent && problem == nil)
        .keyboardShortcut(prominent && problem == nil ? .defaultAction : nil)
        .disabled(problem != nil || flow.isBusy)
        .help(problem ?? "Every account of \(profile) gets this version")
    }

    // MARK: - When it was used

    /// `Used today at 09:12`, `Used yesterday at 18:40`, `Used 3 weeks ago`, or `Never used`.
    private static func used(_ date: Date?) -> String {
        guard let date else { return "Never used" }
        let calendar = Calendar.current
        guard calendar.isDateInToday(date) || calendar.isDateInYesterday(date) else {
            return "Used \(Format.day(date))"
        }
        return "Used \(Format.day(date)) at \(date.formatted(date: .omitted, time: .shortened))"
    }
}

/// An account as a small chip on a version: green on the picked one.
private struct AccountChip: View {
    let name: String
    let isPicked: Bool

    var body: some View {
        Text(name)
            .font(.caption.weight(.medium))
            .lineLimit(1)
            .padding(.horizontal, 8)
            .padding(.vertical, 2)
            .foregroundStyle(isPicked ? Color.green : Color.secondary)
            .background((isPicked ? Color.green : Color.secondary).opacity(0.14), in: Capsule())
            .help(name)
    }
}
