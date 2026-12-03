import Foundation

/// `claude sync restore-environments`: the report, and the backup that is put back.
public struct EnvironmentRestore: Sendable, Hashable, Decodable, ReportPayload {
    /// The backup of the Claude app's page storage the command takes. The tool keeps the
    /// newest few, but only ever puts the newest back, and cannot list them.
    public struct Backup: Codable, Sendable, Hashable {
        /// The folder of the backup.
        public var path: String
        /// When it was taken: the moment the page storage goes back to.
        public var takenAt: Date?
        /// The backup made of what was there until now. `nil` in a preview.
        public var keptPath: String?

        public init(path: String, takenAt: Date? = nil, keptPath: String? = nil) {
            self.path = path
            self.takenAt = takenAt
            self.keptPath = keptPath
        }
    }

    public var report: Report
    public var backup: Backup?

    private enum CodingKeys: String, CodingKey {
        case backup
    }

    public init(from decoder: any Decoder) throws {
        report = try Report(from: decoder)
        backup = try decoder.container(keyedBy: CodingKeys.self).decodeIfPresent(Backup.self, forKey: .backup)
    }
}

/// Why `claude sync restore-environments` did not run, sorted from its message: the tool answers
/// each of these with `failed` and a sentence of its own.
public enum EnvironmentRestoreRefusal: Sendable, Hashable {
    /// The Claude app runs. The environments change only while it is quit.
    case appRunning
    /// Chatkeep has made no backup yet.
    case noBackup
    /// The Claude app keeps no environments on this Mac.
    case noEnvironments
    /// Anything else: the tool's own words show.
    case other

    public init(_ error: ChatkeepError) {
        let message = error.message
        if message.hasPrefix("The Claude desktop app is running") {
            self = .appRunning
        } else if message.hasPrefix("There is no backup") {
            self = .noBackup
        } else if message.hasPrefix("The Claude desktop app has no saved environments") {
            self = .noEnvironments
        } else {
            self = .other
        }
    }

    /// A title and a sentence in plain words; `nil` for `other`, where the tool's message shows.
    public var words: (title: String, text: String)? {
        switch self {
        case .appRunning:
            ("Quit the Claude app first", "Environments change only while the Claude app is quit.")
        case .noBackup:
            ("There is no backup yet", "Chatkeep makes one before every change it makes to the environments, and it has not changed them yet.")
        case .noEnvironments:
            ("There is nothing to restore", "The Claude app keeps no environments on this Mac.")
        case .other:
            nil
        }
    }
}

/// Whether Restore Backup on the Environments screen can be used.
public enum EnvironmentRestoreAvailability {
    /// Why it cannot be used right now; `nil` when it can. `app` is what `claude accounts ls`
    /// says the Claude app has open, `nil` before it was read or from an older tool: the sheet
    /// then finds out itself.
    public static func problem(app: AccountList.App?) -> String? {
        guard app?.running == true else { return nil }
        return "Quit the Claude app first. Environments can only be restored while it is quit."
    }
}
