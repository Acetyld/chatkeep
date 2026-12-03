import Foundation
import Observation

/// `claude sync restore-environments`: the report, and the backup that is put back.
public struct EnvironmentRestore: Sendable, Hashable, Decodable, ReportPayload {
    /// The backup of the Claude app's page storage the command takes. The tool keeps the
    /// newest few, but only ever puts the newest back, and cannot list them.
    public struct Backup: Codable, Sendable, Hashable {
        /// The name of the backup's folder, such as `20261130T172634.657Z`: what `--backup`
        /// takes. Missing from an older tool.
        public var id: String?
        /// The folder of the backup.
        public var path: String
        /// When it was taken: the moment the page storage goes back to.
        public var takenAt: Date?
        /// The backup made of what was there until now. `nil` in a preview.
        public var keptPath: String?

        public init(id: String? = nil, path: String, takenAt: Date? = nil, keptPath: String? = nil) {
            self.id = id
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

/// Why `claude sync restore-environments` did not run, sorted by the stable `error.reason` the
/// tool gives next to `failed` and a sentence of its own.
public enum EnvironmentRestoreRefusal: Sendable, Hashable {
    /// The Claude app runs. The environments change only while it is quit.
    case appRunning
    /// Chatkeep has made no backup yet.
    case noBackup
    /// The Claude app keeps no environments on this Mac.
    case noEnvironments
    /// The newest backup is another one than the dry run showed. The tool's own sentence is
    /// not shown for it.
    case backupChanged
    /// The Claude app or another program has the app's stored data open.
    case storageInUse
    /// The running programs could not be read, so the tool cannot tell whether the app runs.
    case processesUnknown
    /// Anything else, a reason this app does not know, or none: the tool's own words show.
    case other

    public init(_ error: ChatkeepError) {
        self = switch error.reason {
        case "app_running": .appRunning
        case "no_backup": .noBackup
        case "no_environments": .noEnvironments
        case "backup_changed": .backupChanged
        case "storage_in_use": .storageInUse
        case "processes_unknown": .processesUnknown
        default: .other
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
        case .backupChanged:
            ("A newer backup was made in the meantime", "Look at it again before you put it back.")
        case .storageInUse:
            ("The Claude app or another program is using the app's stored data", "Quit the Claude app first.")
        case .processesUnknown:
            ("Chatkeep cannot see whether the Claude app is running, so it will not put a backup back now", "")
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

    /// Why Restore in the sheet cannot run after the preview found `backup`; `nil` when it can.
    /// Without the time the backup was made the sheet cannot say what goes back.
    public static func restoreProblem(backup: EnvironmentRestore.Backup?) -> String? {
        backup?.takenAt == nil ? "Chatkeep cannot tell when this backup was made, so it cannot say what you would go back to." : nil
    }
}

/// Restore Backup: the sheet shows the dry run of one backup, and Restore puts back exactly that
/// backup.
///
/// The first dry run names the newest backup by its id; a second dry run with `--backup ID` is
/// the preview that shows, so Restore runs exactly the previewed command with `-y`. When a newer
/// backup was made by then, the tool refuses with `backup_changed` and changes nothing: the flow
/// says so and runs the dry run again, so the sheet shows the new one.
@MainActor
@Observable
public final class EnvironmentRestoreFlow {
    public let flow = WriteFlow<EnvironmentRestore>()
    /// A newer backup was made after the one shown, and the sheet now shows that one.
    public private(set) var backupChanged = false
    /// The dry runs that find the backup are going: the sheet shows them as one step.
    public private(set) var isChecking = false

    public init() {}

    /// The backup of the preview or of the run.
    public var backup: EnvironmentRestore.Backup? {
        switch flow.stage {
        case .previewed(let response), .applied(let response): response.data?.backup
        default: nil
        }
    }

    /// Asks the tool, without changing anything, which backup it would put back, and previews
    /// putting back exactly that one.
    @discardableResult
    public func check(with runner: ChatkeepRunner) -> Task<Void, Never> {
        isChecking = true
        return Task {
            await flow.preview(CLI.restoreEnvironments(), with: runner).value
            if let id = backup?.id {
                await flow.preview(CLI.restoreEnvironments(backup: id), with: runner).value
            }
            isChecking = false
        }
    }

    /// Why Restore cannot run after the preview; `nil` when it can.
    public var restoreProblem: String? {
        guard !isChecking, case .previewed(let response) = flow.stage else { return "Looking for the backup…" }
        guard let id = response.data?.backup?.id, flow.previewed == CLI.restoreEnvironments(backup: id) else {
            return "This version of the chatkeep tool does not say which backup it would put back. Update it to restore."
        }
        return EnvironmentRestoreAvailability.restoreProblem(backup: response.data?.backup)
    }

    /// Puts back the backup the preview shows; nothing without such a preview.
    @discardableResult
    public func restore(with runner: ChatkeepRunner, then done: @escaping @MainActor () -> Void = {}) -> Task<Void, Never>? {
        guard restoreProblem == nil, let applying = flow.apply(with: runner, then: done) else { return nil }
        backupChanged = false
        return Task {
            await applying.value
            guard case .failed(let error, _) = flow.stage, EnvironmentRestoreRefusal(error) == .backupChanged else { return }
            backupChanged = true
            await check(with: runner).value
        }
    }
}
