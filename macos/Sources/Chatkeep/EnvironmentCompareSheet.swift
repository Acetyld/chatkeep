import ChatkeepKit
import SwiftUI

/// One environment that differs between accounts, every version side by side, to pick the one
/// every account should have. Nothing is written here: the choice goes back to the decision
/// sheet, which carries it out with its other decisions.
struct EnvironmentCompareSheet: View {
    let conflict: SyncPending.Conflict
    /// Sets the choice for this environment in the decision sheet.
    let choose: (ConflictDecision) -> Void
    /// The version the main button uses.
    @State private var selected: Int
    @Environment(AppModel.self) private var app
    @Environment(\.dismiss) private var dismiss

    init(conflict: SyncPending.Conflict, choose: @escaping (ConflictDecision) -> Void) {
        self.conflict = conflict
        self.choose = choose
        _selected = State(initialValue: Self.usedLast(conflict.versions) ?? 0)
    }

    private var versions: [SyncPending.Conflict.Version] { conflict.versions }

    private var selectedVersion: SyncPending.Conflict.Version? {
        versions.indices.contains(selected) ? versions[selected] : nil
    }

    /// Room for every version next to the others.
    private var minWidth: CGFloat {
        CGFloat(max(560, versions.count * 250 + 40))
    }

    var body: some View {
        VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 4) {
                Text("\u{201C}\(conflict.title)\u{201D} differs between accounts").font(.title2.weight(.semibold))
                Text("An environment is a saved way to start work in the Claude app: folders, model and effort. Pick the one every account should have.")
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding([.horizontal, .top], 20)
            .padding(.bottom, 4)

            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    HStack(alignment: .top, spacing: 12) {
                        ForEach(versions.indices, id: \.self) { index in
                            column(index)
                        }
                    }
                    VStack(alignment: .leading, spacing: 6) {
                        if conflict.waits {
                            Label("The Claude app is open. Quit it to choose.", systemImage: "exclamationmark.triangle.fill")
                                .foregroundStyle(Theme.warning)
                        }
                        Text(agreement)
                        Text("Model and effort belong to the folder in the Claude app: every environment on that folder gets them.")
                        // Also for a setting a newer tool names and this app has no row for.
                        if conflict.differs.contains(where: { $0 == .other || !$0.isKnown }) {
                            Text("The versions also differ in a setting not shown here.")
                        }
                    }
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                }
                .padding(20)
            }
            .frame(maxHeight: .infinity)

            buttons
                .padding(.horizontal, 20)
                .padding(.vertical, 14)
        }
        .frame(minWidth: minWidth, idealWidth: max(minWidth, 680), maxWidth: .infinity, minHeight: 360, idealHeight: 540, maxHeight: .infinity)
    }

    // MARK: - Columns

    /// One version: who has it, when it was used, and its settings. A click picks it.
    private func column(_ index: Int) -> some View {
        let isSelected = index == selected
        return Button {
            selected = index
        } label: {
            VStack(alignment: .leading, spacing: 0) {
                header(index)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 9)
                ForEach(rows) { row in
                    Divider()
                    cell(row, in: index)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 7)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 12))
            .overlay {
                RoundedRectangle(cornerRadius: 12)
                    .strokeBorder(isSelected ? Color.accentColor : Color(nsColor: .separatorColor), lineWidth: isSelected ? 2 : 1)
            }
            .contentShape(RoundedRectangle(cornerRadius: 12))
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(isSelected ? .isSelected : [])
        .accessibilityHint("Picks this version")
        .help("Pick this version")
    }

    /// The accounts with this version and when it was used, on one line when there is room.
    private func header(_ index: Int) -> some View {
        let version = versions[index]
        let names = HStack(spacing: 8) {
            Text(app.accounts.labels(for: version.accounts))
                .fontWeight(.semibold)
                .lineLimit(1)
            if index == Self.usedLast(versions) {
                Pill(text: "Used last", color: Theme.teal, systemImage: "checkmark")
            }
        }
        let used = Text(Self.used(version.environment.lastUsed))
            .font(.caption)
            .foregroundStyle(.secondary)
        return ViewThatFits(in: .horizontal) {
            HStack(spacing: 8) {
                names
                Spacer(minLength: 8)
                used
            }
            VStack(alignment: .leading, spacing: 3) {
                names
                used
            }
        }
    }

    /// One setting of one version. A setting that differs is set apart, as warnings are.
    private func cell(_ row: Row, in index: Int) -> some View {
        let lines = row.values[index]
        let height = row.values.map(\.count).max() ?? 1
        let differs = conflict.differs.contains(row.field)
        return HStack(alignment: .firstTextBaseline, spacing: 10) {
            Text(row.label)
                .foregroundStyle(.secondary)
                .frame(width: 96, alignment: .leading)
            VStack(alignment: .leading, spacing: 2) {
                // Every column gets as many lines as the longest value of the row, so the rows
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
            .fontWeight(differs ? .semibold : .regular)
            .foregroundStyle(differs ? Theme.warning : .primary)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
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
    private var rows: [Row] {
        let summaries = versions.map(\.environment)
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

    // MARK: - Below the columns

    /// Why chatkeep cannot pick a version by itself.
    private var agreement: String {
        guard conflict.agreedBefore else {
            return "chatkeep has not synced it before, so it cannot tell which one you changed."
        }
        let accounts = versions.reduce(0) { $0 + $1.accounts.count }
        return accounts == 2
            ? "Both accounts changed it since the last sync."
            : "The accounts changed it in different ways since the last sync."
    }

    private var buttons: some View {
        GlassGroup(spacing: 8) {
            HStack(spacing: 8) {
                Spacer(minLength: 0)
                Button("Cancel", role: .cancel) { dismiss() }
                    .secondaryActionStyle()
                    .keyboardShortcut(.cancelAction)
                Button(versions.count == 2 ? "Keep Both As They Are" : "Keep All As They Are") {
                    choose(.keepApart)
                    dismiss()
                }
                .secondaryActionStyle()
                .help("Each account keeps its own version")
                Button("Use the One from \(selectedVersion.map { app.accounts.labels(for: $0.accounts) } ?? "")") {
                    if let account = selectedVersion?.accounts.first {
                        choose(.use(account: account))
                    }
                    dismiss()
                }
                .primaryActionStyle()
                .keyboardShortcut(.defaultAction)
                // While the desktop app is open it would write its own list back over the version.
                .disabled(conflict.waits || selectedVersion?.accounts.first == nil)
                .help(conflict.waits
                    ? "The Claude app is open. Quit it to choose."
                    : "Every account of the profile gets this version once you apply the decisions")
            }
            .controlSize(.large)
        }
    }

    // MARK: - When it was used

    /// The version used after every other, if one was.
    private static func usedLast(_ versions: [SyncPending.Conflict.Version]) -> Int? {
        let times = versions.map(\.environment.lastUsed)
        guard let latest = times.compactMap(\.self).max(), times.count(where: { $0 == latest }) == 1 else { return nil }
        return times.firstIndex(of: latest)
    }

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
