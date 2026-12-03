import ChatkeepKit
import SwiftUI

/// The accounts of a dialog that picks several: a search over name, e-mail and organization,
/// Select All for what the search shows, and a list that scrolls inside a fixed height, so a
/// dialog stays the same size with two accounts or with dozens. The count of what is picked
/// goes next to the dialog's buttons, with `pickedCount(_:hidden:)`.
struct AccountPicker: View {
    let choices: [Account]
    @Binding var picked: Set<String>
    /// What to pick and what it does, behind the question mark after the title.
    let help: String
    /// Why there is nothing to pick, when `choices` is empty.
    let emptyText: String
    @State private var search = ""

    private static let listHeight: CGFloat = 216

    private var shown: [Account] { AccountPicking.filter(choices, search: search) }

    var body: some View {
        Section {
            searchField
            list
        } header: {
            HStack(spacing: 4) {
                Text("Accounts")
                HelpTip(text: help)
                Spacer()
                let problem = AccountPicking.selectAllProblem(shown, picked: picked, search: search)
                Button("Select All") { picked = AccountPicking.selectingAll(shown, in: picked) }
                    .buttonStyle(.borderless)
                    .disabled(problem != nil)
                    .help(problem ?? (search.trimmedOrNil == nil ? "Select every account" : "Select every account the search shows"))
            }
        }
    }

    private var searchField: some View {
        HStack(spacing: 6) {
            Image(systemName: "magnifyingglass")
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            TextField("Search accounts", text: $search, prompt: Text("Search accounts"))
                .textFieldStyle(.plain)
                .labelsHidden()
            if !search.isEmpty {
                Button("Clear the Search", systemImage: "xmark.circle.fill") { search = "" }
                    .labelStyle(.iconOnly)
                    .buttonStyle(.borderless)
                    .foregroundStyle(.secondary)
                    .help("Show every account again")
            }
        }
        .padding(.horizontal, 12)
        .frame(height: 30)
        .background(.background, in: Capsule())
        .overlay(Capsule().strokeBorder(.separator, lineWidth: 1))
        .disabled(choices.isEmpty)
        .help(choices.isEmpty ? emptyText : "Search by name, e-mail address or organization")
    }

    private var list: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0) {
                if choices.isEmpty {
                    Text(emptyText)
                        .foregroundStyle(.secondary)
                        .padding(.vertical, 8)
                } else if shown.isEmpty {
                    Text("No account matches \u{201C}\(search.trimmingCharacters(in: .whitespaces))\u{201D}.")
                        .foregroundStyle(.secondary)
                        .padding(.vertical, 8)
                }
                ForEach(shown) { account in
                    Toggle(isOn: binding(for: account)) {
                        VStack(alignment: .leading, spacing: 1) {
                            Text(account.label)
                            Text(Self.detail(account))
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .toggleStyle(.checkbox)
                    .padding(.vertical, 6)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .help(account.organization)
                }
            }
            .padding(.horizontal, 2)
        }
        .frame(height: Self.listHeight)
    }

    /// `me@work.test · 9f2c41d0`: the e-mail address and the organization, which tell two
    /// organizations of one address apart.
    static func detail(_ account: Account) -> String {
        [account.email ?? "Unknown e-mail address", Format.shortID(account.organization)].joined(separator: " · ")
    }

    private func binding(for account: Account) -> Binding<Bool> {
        Binding(
            get: { picked.contains(account.member) },
            set: { if $0 { picked.insert(account.member) } else { picked.remove(account.member) } }
        )
    }
}

extension View {
    /// `5 of 7 selected` at the bottom left of a write sheet, in line with its buttons. The
    /// sheet's own Back button takes that place after a failure, so the count hides then.
    func pickedCount(_ text: String, hidden: Bool) -> some View {
        overlay(alignment: .bottomLeading) {
            if !hidden {
                HStack(spacing: 0) {
                    Text(text)
                        .foregroundStyle(.secondary)
                        .monospacedDigit()
                    // An invisible button of the sheet's button size, so the text sits on the
                    // same line as the buttons.
                    Button(" ") {}
                        .secondaryActionStyle()
                        .controlSize(.large)
                        .hidden()
                        .accessibilityHidden(true)
                }
                .padding(.horizontal, 20)
                .padding(.vertical, 14)
                .allowsHitTesting(false)
            }
        }
    }
}
