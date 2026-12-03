import Foundation

/// Account names in a sentence when there may be dozens: the first two by name, the rest
/// counted. `Work`, `Work and Personal`, `Work, Acme team and 4 more`.
public enum NameList {
    /// How many names a sentence spells out before it counts the rest.
    public static let named = 2

    public static func sentence(_ names: [String]) -> String {
        guard names.count > named else { return Words.list(names) }
        return names.prefix(named).joined(separator: ", ") + " and \(names.count - named) more"
    }
}

/// Picking accounts in a dialog: the search over name, e-mail and organization, Select All on
/// what the search shows, and the count of what is picked.
public enum AccountPicking {
    /// Whether an account matches every word of the search, each word in its name, e-mail
    /// address or organization, ignoring case and accents. An empty search matches every account.
    public static func matches(_ account: Account, search: String) -> Bool {
        let words = search.split(whereSeparator: \.isWhitespace).map(String.init)
        guard !words.isEmpty else { return true }
        let fields = [account.label, account.name, account.email, account.organization].compactMap(\.self)
        return words.allSatisfy { word in
            fields.contains { $0.range(of: word, options: [.caseInsensitive, .diacriticInsensitive]) != nil }
        }
    }

    /// The line under an account in a picker. Ids are not shown: the e-mail address goes under a
    /// name the user gave, nothing goes under an address that is the name already, and when an
    /// unnamed account shares its address with another one, the line says to name it, since only
    /// a name tells them apart.
    public static func detail(_ account: Account, among accounts: [Account]) -> String? {
        guard let email = account.email else { return "Unknown e-mail address" }
        if account.name?.trimmingCharacters(in: .whitespaces).isEmpty == false, account.label != email {
            return email
        }
        let shared = accounts.contains { $0.member != account.member && $0.email == email && $0.name == nil }
        return shared ? "Another account has this e-mail address. Name it to tell them apart." : nil
    }

    /// The accounts the search shows, in their own order.
    public static func filter(_ accounts: [Account], search: String) -> [Account] {
        accounts.filter { matches($0, search: search) }
    }

    /// Select All: every shown account is added to what is picked, and what the search hides
    /// stays as it was.
    public static func selectingAll(_ shown: [Account], in picked: Set<String>) -> Set<String> {
        picked.union(shown.map(\.member))
    }

    /// Why Select All cannot run now, for its tooltip; `nil` when it can.
    public static func selectAllProblem(_ shown: [Account], picked: Set<String>, search: String) -> String? {
        if shown.isEmpty {
            return search.trimmingCharacters(in: .whitespaces).isEmpty
                ? "There is no account to select."
                : "No account matches the search."
        }
        return shown.allSatisfy { picked.contains($0.member) } ? "Every account in the list is already selected." : nil
    }

    /// `5 of 7 selected`: what is picked out of every account the dialog offers, whatever the
    /// search shows. A pick that is no longer offered does not count.
    public static func summary(picked: Set<String>, among choices: [Account]) -> String {
        let count = choices.count { picked.contains($0.member) }
        return "\(count) of \(choices.count) selected"
    }
}

/// Which To Do cards start unfolded. One or two accounts all show their steps; with more, one
/// card is unfolded and the others fold to a single row.
public enum TodoFolding {
    /// Up to this many accounts no card folds.
    public static let alwaysUnfolded = 2

    /// Whether the cards of these accounts can fold at all.
    public static func folds(_ accounts: [TodoList.Account]) -> Bool {
        accounts.count > alwaysUnfolded
    }

    /// The members whose card starts unfolded: every one up to two accounts, else the account
    /// the Claude app has open when it is in the list, else the first one.
    public static func initiallyUnfolded(_ accounts: [TodoList.Account], openAccount: String?) -> Set<String> {
        guard folds(accounts) else { return Set(accounts.map(\.member)) }
        if let openAccount, accounts.contains(where: { $0.member == openAccount }) {
            return [openAccount]
        }
        return accounts.first.map { [$0.member] } ?? []
    }
}
