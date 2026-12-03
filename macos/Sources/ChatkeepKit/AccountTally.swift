import Foundation

/// How one account holds a row of a table: a chat, a connector, a plugin.
public enum AccountMark: Sendable, Hashable {
    case has
    case missing
    /// It holds another version (an environment).
    case differs
    /// Its list cannot be read, or is too old to tell.
    case unknown
    /// A state this version of the app does not know, as the tool wrote it. Counted as not
    /// known.
    case other(String)
}

/// One account of a row: its name, and how it holds the row; `nil` when the row is not for this
/// account (it belongs to other accounts only, or to none).
public struct AccountEntry: Sendable, Hashable {
    public var name: String
    public var mark: AccountMark?

    public init(_ name: String, _ mark: AccountMark?) {
        self.name = name
        self.mark = mark
    }
}

/// The Accounts column: the accounts of a row counted, so it stays one column whatever the
/// number of accounts.
public enum AccountTally: Sendable, Hashable {
    /// The row is for no account: a server on this Mac.
    case none
    /// Every account has it.
    case all(Int)
    /// Some accounts lack it: how many have it, of how many, and which lack it.
    case missing(have: Int, of: Int, lacking: [String])
    /// Nobody lacks it, but for some accounts it cannot be told.
    case unknown(have: Int, of: Int, unknown: [String])
    /// An environment the accounts hold in other versions; the number of versions when known.
    case differs(versions: Int?)
    /// It is for some accounts only.
    case onlyIn([String])

    public init(_ entries: [AccountEntry], versions: Int? = nil) {
        let live = entries.filter { $0.mark != nil }
        guard !live.isEmpty else {
            self = .none
            return
        }
        if live.contains(where: { $0.mark == .differs }) {
            self = .differs(versions: versions)
            return
        }
        if live.count < entries.count {
            self = .onlyIn(live.map(\.name))
            return
        }
        let missing = live.filter { $0.mark == .missing }.map(\.name)
        let unknown = live.filter {
            if case .other = $0.mark { return true }
            return $0.mark == .unknown
        }.map(\.name)
        let have = live.count - missing.count - unknown.count
        if !missing.isEmpty {
            self = .missing(have: have, of: live.count, lacking: missing)
        } else if !unknown.isEmpty {
            self = .unknown(have: have, of: live.count, unknown: unknown)
        } else {
            self = .all(live.count)
        }
    }

    /// The count in a chip: `6 of 7`, `Differs`. Nothing for a row every account has, or that
    /// is for some accounts only.
    public var chip: String? {
        switch self {
        case .missing(let have, let of, _), .unknown(let have, let of, _): "\(have) of \(of)"
        case .differs: "Differs"
        case .none, .all, .onlyIn: nil
        }
    }

    /// The words after the chip: `All 7`, `not in Personal, Studio, +1`, `3 versions`.
    public var detail: String {
        switch self {
        case .none: ""
        case .all(let count): "All \(count)"
        case .missing(_, _, let lacking): "not in \(AccountNames.short(lacking))"
        case .unknown(_, _, let unknown): "unknown: \(AccountNames.short(unknown))"
        case .differs(let versions): versions.map { "\($0) versions" } ?? ""
        case .onlyIn(let names): "Only in \(AccountNames.short(names))"
        }
    }

    /// The whole cell in words, for VoiceOver and the tooltip.
    public var spoken: String {
        switch self {
        case .none: "Belongs to no account"
        case .all(let count): count == 1 ? "The one account has it" : "All \(count) accounts have it"
        case .missing(let have, let of, let lacking):
            "\(have) of \(of) accounts have it. Not in \(AccountNames.sentence(lacking))"
        case .unknown(let have, let of, let unknown):
            "\(have) of \(of) accounts have it. Not known for \(AccountNames.sentence(unknown))"
        case .differs(let versions):
            versions.map { "The accounts hold \($0) versions of it" } ?? "The accounts hold other versions of it"
        case .onlyIn(let names): "Only in \(AccountNames.sentence(names))"
        }
    }
}

/// Account names in a short text: at most two by name, then the rest counted, so a sentence
/// stays readable with dozens of accounts.
public enum AccountNames {
    /// For a chip: `Personal`, `Personal, Studio`, `Personal, Studio, +3`.
    public static func short(_ names: [String]) -> String {
        guard names.count > 2 else { return names.joined(separator: ", ") }
        return "\(names[0]), \(names[1]), +\(names.count - 2)"
    }

    /// For a sentence: `Personal`, `Personal and Studio`, `Personal, Studio and 3 more`.
    public static func sentence(_ names: [String]) -> String {
        switch names.count {
        case 0: return ""
        case 1: return names[0]
        case 2: return "\(names[0]) and \(names[1])"
        default: return "\(names[0]), \(names[1]) and \(names.count - 2) more"
        }
    }
}
