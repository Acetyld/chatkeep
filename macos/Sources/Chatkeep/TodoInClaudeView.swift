import AppKit
import ChatkeepKit
import SwiftUI

/// What to add or remove in Claude itself, per account: chatkeep cannot do it, so each step has
/// what to copy and the page to open.
struct TodoInClaudeView: View {
    let model: ConnectorsModel
    @Environment(AppModel.self) private var app
    /// The cards the user folded or unfolded, by member; the rest follow `TodoFolding`.
    @State private var folding: [String: Bool] = [:]

    var body: some View {
        let todo = model.todo
        content(todo)
            .safeAreaInset(edge: .bottom, spacing: 0) {
                if let error = model.connectorTodo.error ?? model.pluginTodo.error {
                    ErrorBanner(error: error) {
                        model.connectorTodo.error = nil
                        model.pluginTodo.error = nil
                    }
                    .padding(10)
                }
            }
            .pageTitle("To Do in Claude", help: "Steps that only you can take in Claude, per account")
            .toolbar {
                ToolbarItem(placement: .primaryAction) {
                    Button("Refresh", systemImage: "arrow.clockwise") { model.loadAll() }
                        .help("Read connectors, plugins and the steps in Claude again")
                }
            }
            .task {
                if !model.hasLoadedTodo { model.loadTodo() }
                // The cards show each account's e-mail address.
                if !app.accounts.list.hasLoaded { app.accounts.loadAll() }
            }
    }

    @ViewBuilder
    private func content(_ todo: TodoList) -> some View {
        if model.isLoadingTodo, todo.count == 0 {
            LoadingView(text: "Working out what differs…")
        } else if model.hasLoadedTodo, todo.count == 0, todo.unknownAccounts.isEmpty {
            ContentUnavailableView(
                "Nothing to Do in Claude",
                systemImage: "checkmark.circle",
                description: Text("Every account has the same connectors and plugins.")
            )
        } else {
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    if todo.count > 0 {
                        NoticeBanner(
                            kind: .wait,
                            title: Self.bannerTitle(steps: todo.count, accounts: todo.open.count),
                            text: "Chatkeep cannot add a connector or plugin to an account. Each step opens the right page; in the browser the name and address of a connector are filled in, so you only click Connect."
                        )
                    }
                    let open = todo.open
                    let folds = TodoFolding.folds(open)
                    // The account the Claude app has open is not known yet: nil unfolds the first.
                    let unfolded = TodoFolding.initiallyUnfolded(open, openAccount: nil)
                    ForEach(open) { account in
                        TodoCard(
                            account: account,
                            email: email(of: account),
                            folding: folds ? Binding(
                                get: { folding[account.member] ?? unfolded.contains(account.member) },
                                set: { folding[account.member] = $0 }
                            ) : nil
                        )
                    }
                    if !todo.unknownAccounts.isEmpty {
                        let names = todo.unknownAccounts.map { model.label(for: $0) }
                        Label(
                            "Not checked: \(NameList.sentence(names)). The Claude app saved no list for them on this Mac.",
                            systemImage: "questionmark.circle"
                        )
                        .foregroundStyle(.secondary)
                        .help(names.formatted(.list(type: .and)))
                    }
                }
                .padding(.horizontal, 20)
                .padding(.vertical, 12)
            }
            .background(Color.primary.opacity(0.03))
        }
    }

    /// `4 steps are left for you in Claude`; with cards folded away it also says over how many
    /// accounts: `13 steps are left for you in Claude, in 6 accounts`.
    static func bannerTitle(steps: Int, accounts: Int) -> String {
        let title = steps == 1 ? "1 step is left for you in Claude" : "\(steps) steps are left for you in Claude"
        return accounts > TodoFolding.alwaysUnfolded ? "\(title), in \(accounts) accounts" : title
    }

    private func email(of account: TodoList.Account) -> String? {
        app.accounts.accounts.first { $0.member == account.member }?.email
    }
}

/// The steps of one account. With many accounts a card folds to its header row, and a click on
/// that row folds or unfolds it.
struct TodoCard: View {
    let account: TodoList.Account
    let email: String?
    /// Whether the card shows its steps; `nil` when it does not fold, with one or two accounts.
    var folding: Binding<Bool>?

    private var isUnfolded: Bool { folding?.wrappedValue ?? true }

    var body: some View {
        VStack(spacing: 0) {
            if let folding {
                Button {
                    withAnimation(.snappy) { folding.wrappedValue.toggle() }
                } label: {
                    header
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help(isUnfolded ? "Hide the steps of \(account.label)" : "Show the steps of \(account.label)")
                .accessibilityLabel("\(account.label), \(account.signedIn ? "Signed in" : "Switch to this account first"), \(account.items.count) to do")
                .accessibilityValue(isUnfolded ? "Unfolded" : "Folded")
                .accessibilityHint(isUnfolded ? "Hides the steps" : "Shows the steps")
            } else {
                header
            }
            if isUnfolded {
                ForEach(Array(account.items.enumerated()), id: \.offset) { _, item in
                    Divider()
                    TodoRow(item: item, account: account)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 9)
                }
            }
        }
        .cardBackground()
    }

    private var header: some View {
        HStack(spacing: 10) {
            if folding != nil {
                Image(systemName: "chevron.right")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                    .rotationEffect(.degrees(isUnfolded ? 90 : 0))
                    .frame(width: 12)
                    .accessibilityHidden(true)
            }
            Image(systemName: "person.crop.circle")
                .foregroundStyle(isUnfolded ? Theme.teal : .secondary)
                .accessibilityHidden(true)
            Text(account.label).font(.headline)
            if let email {
                Text(email).foregroundStyle(.secondary).lineLimit(1)
            }
            if account.signedIn {
                Pill(text: "Signed in", color: .accentColor)
                    .help("The Claude app is signed in with this account, so Open in Claude shows its settings.")
            } else {
                Pill(text: "Switch to this account first", color: Theme.warning, systemImage: "exclamationmark.triangle.fill")
                    .help("The pages open for the account that is signed in. Switch to \(account.label) in the Claude app or in the browser first.")
            }
            Spacer(minLength: 0)
            Text("\(account.items.count) to do").foregroundStyle(.secondary)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
    }
}

/// One step: what to do, why behind the question mark, then the buttons to copy what Claude asks
/// for and to open the page.
struct TodoRow: View {
    let item: TodoList.Item
    let account: TodoList.Account

    var body: some View {
        HStack(spacing: 12) {
            Image(systemName: item.kind == .plugin ? "puzzlepiece.extension" : "powerplug")
                .foregroundStyle(item.action == .remove ? Theme.warning : Color.accentColor)
                .frame(width: 18)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 4) {
                    Text(item.title)
                    HelpTip(text: "\(item.reason)\n\nWhere: \(item.steps)")
                }
                if let url = item.url {
                    Text(url)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .help(url)
                }
            }
            Spacer(minLength: 8)
            Button(item.copyAddressTitle) {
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
            .help(item.webLink == nil ? "This step has no page on claude.ai to open." : openHelp("Opens the page on claude.ai."))
            Button("Open in Claude") {
                if let link = item.appLink { NSWorkspace.shared.open(link) }
            }
            .primaryActionStyle()
            .disabled(item.appLink == nil)
            .help(item.appLink == nil ? "This step has no page in the Claude app to open." : openHelp("Opens the page in the Claude app."))
        }
        .controlSize(.small)
        .contextMenu {
            Button("Copy Name") { Reveal.copy(item.name) }
        }
    }

    private var copyAddressHelp: String {
        if item.url == nil { return "There is no address to copy for this one." }
        if item.urlMasked { return "Part of this address is hidden because it may hold a secret. Copy it from the account that has it." }
        return "Copy the address, to paste it in Claude"
    }

    private func openHelp(_ what: String) -> String {
        account.signedIn ? what : "\(what) It shows the account that is signed in, so switch to \(account.label) first."
    }
}
