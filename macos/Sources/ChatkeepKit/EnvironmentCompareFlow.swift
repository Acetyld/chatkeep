import Foundation
import Observation

/// The compare dialog of one environment whose accounts hold different versions: which version
/// is picked, and the run of the choice.
///
/// The pick is the version itself, not its place: the list is sorted "used last first" and read
/// again whenever the app comes to the front, so a place can point at another version. A pick
/// whose version is gone is cleared. Use This Version goes through a preview, as every change to
/// the data of the Claude app; Keep Them Apart runs at once, as it only changes what Chatkeep
/// records. After a failure the cards stay as they were until the user starts over.
@MainActor
@Observable
public final class EnvironmentCompareFlow {
    /// The next step, which is also what Return does.
    public enum Step: Sendable, Hashable {
        /// Show what Use This Version would change. Nothing changes yet.
        case preview
        /// Carry out the preview that shows.
        case apply
        /// Repeat what failed.
        case tryAgain
        /// Close the dialog.
        case done
        /// Nothing can run now: a run is going, or nothing is picked.
        case none
    }

    public let profile: String
    /// `env:NAME`, as `claude sync pending` lists the environment.
    public let key: String
    /// The environment as it shows: as it was when the dialog opened, or last read before a run,
    /// so the versions stay in place while the choice runs and after.
    public private(set) var conflict: SyncPending.Conflict?
    /// The version Use This Version gives every account.
    public private(set) var picked: SyncPending.Conflict.Version?
    /// The choice that ran last: for the text while it runs, the result, and Try Again.
    public private(set) var ran: ConflictDecision?
    public let flow = WriteFlow<Report>()

    public init(profile: String, key: String) {
        self.profile = profile
        self.key = key
    }

    // MARK: - The versions

    /// Takes the environment as read now. While a run goes, after it, and while its failure
    /// shows, the dialog keeps what it showed.
    public func show(_ now: SyncPending.Conflict?) {
        guard !cardsLocked else { return }
        conflict = now
        guard let now else {
            picked = nil
            return
        }
        if now.hasOneVersion {
            picked = now.versions.first
        } else if let picked, !now.versions.contains(picked) {
            self.picked = nil
        }
    }

    /// The cards cannot be clicked while a run goes, once it is done, and while a failure shows.
    public var cardsLocked: Bool {
        flow.isBusy || flow.isFinished || isFailed
    }

    public func pick(_ version: SyncPending.Conflict.Version) {
        guard !cardsLocked, conflict?.versions.contains(version) == true else { return }
        picked = version
    }

    /// Where the picked version is in the list now.
    public var pickedIndex: Int? {
        guard let picked else { return nil }
        return conflict?.versions.firstIndex(of: picked)
    }

    // MARK: - Use This Version

    /// Why Use This Version cannot run, for its tooltip; `nil` when it can.
    public var useProblem: String? {
        guard let conflict else { return "This environment no longer differs between the accounts of \(profile)." }
        if let problem = conflict.useProblem(picked: pickedIndex) { return problem }
        guard wholeMember != nil else { return "Chatkeep cannot name an account of this version in full. Choose Refresh and try again." }
        return nil
    }

    /// An account that holds the picked version, as a whole `account/organization`: `sync
    /// decide --exact` takes nothing shorter.
    private var wholeMember: String? {
        picked?.accounts.first { member in
            let parts = member.split(separator: "/", omittingEmptySubsequences: false)
            return parts.count == 2 && parts.allSatisfy { !$0.isEmpty }
        }
    }

    /// `claude sync decide --use` for the picked version, named by an account that holds it.
    public var useCommand: WriteCommand<Report>? {
        guard pickedIndex != nil, let account = wholeMember else { return nil }
        return CLI.decideSync(profile, decisions: [:], conflicts: [key: .use(account: account)])
    }

    /// The preview of Use This Version that shows.
    public var preview: Response<Report>? {
        flow.previewResponse
    }

    /// The pick changed since the preview: it has to be previewed again before it can be applied.
    public var isStale: Bool {
        flow.previewResponse != nil && flow.previewed != useCommand
    }

    /// Runs the dry run of Use This Version for the picked version.
    @discardableResult
    public func previewUse(with runner: ChatkeepRunner) -> Task<Void, Never>? {
        guard useProblem == nil, !flow.isBusy, let command = useCommand, let account = wholeMember else { return nil }
        ran = .use(account: account)
        return flow.preview(command, with: runner)
    }

    /// Carries out exactly the preview that shows; nothing without a fresh preview.
    @discardableResult
    public func apply(with runner: ChatkeepRunner, then done: @escaping @MainActor () -> Void = {}) -> Task<Void, Never>? {
        guard nextStep == .apply else { return nil }
        return flow.apply(with: runner, then: done)
    }

    // MARK: - Keep Them Apart

    @discardableResult
    public func keepApart(with runner: ChatkeepRunner, then done: @escaping @MainActor () -> Void = {}) -> Task<Void, Never>? {
        guard !flow.isBusy, !flow.isFinished else { return nil }
        ran = .keepApart
        return flow.recordKeepApart(key, in: profile, with: runner, then: done)
    }

    // MARK: - After a failure

    public var isFailed: Bool {
        if case .failed = flow.stage { return true }
        return false
    }

    /// Repeats exactly what failed: Keep Them Apart runs again; Use This Version shows the
    /// preview of the same command again, so Apply still follows a preview.
    @discardableResult
    public func tryAgain(with runner: ChatkeepRunner, then done: @escaping @MainActor () -> Void = {}) -> Task<Void, Never>? {
        guard isFailed, let ran, let tried = flow.tried else { return nil }
        switch ran {
        case .keepApart:
            return flow.recordKeepApart(key, in: profile, with: runner, then: done)
        case .use:
            return flow.preview(tried, with: runner)
        }
    }

    // MARK: - The next step

    public var nextStep: Step {
        switch flow.stage {
        case .previewing, .applying, .queueing:
            return .none
        case .applied, .queued:
            return .done
        case .failed:
            return .tryAgain
        case .editing, .previewed:
            guard conflict != nil else { return .done }
            guard useProblem == nil else { return .none }
            return flow.previewResponse != nil && !isStale ? .apply : .preview
        }
    }
}
