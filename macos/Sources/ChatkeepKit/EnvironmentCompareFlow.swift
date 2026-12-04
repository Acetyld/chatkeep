import Foundation
import Observation

/// The compare dialog of one environment whose accounts hold different versions: which version
/// is picked, and the run of the choice.
///
/// The pick is the version itself, not its place: the list is sorted "used last first" and read
/// again whenever the app comes to the front, so a place can point at another version. A pick
/// whose version is gone is cleared. Use This Version goes through a preview, as every change to
/// the data of the Claude app; Keep Them Apart runs at once, as it only changes what Chatkeep
/// records.
///
/// A preview belongs to everything it was taken on: every version with all its settings and
/// accounts, what differs, what else changes, whether the app waits, and the members of the
/// profile. Any reload that differs in any way makes it stale. While the cards are locked (a run
/// goes, or its failure shows) the newest reload is kept; it is taken when the dry run lands, and
/// before Try Again runs, in the same step that unlocks them. While a reload is kept no preview
/// can be applied. Every run passes the fingerprint of the conflict as shown, so the tool itself
/// refuses (`conflict_changed`) when it changed since.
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
    /// Reads again what waits, after the tool said the conflict changed since it was shown.
    public var reloadWaiting: (@MainActor () -> Void)?
    /// Set when the tool refused because the conflict changed since it was shown: nothing was
    /// changed, and the dialog shows it again.
    public private(set) var changedNotice: String?

    /// What the dialog knows: the environment and who would get a version.
    private struct Snapshot: Equatable {
        var conflict: SyncPending.Conflict?
        var members: [String]?
        var deletedIn: [String]
    }

    /// What shows now.
    private var shown = Snapshot(conflict: nil, members: nil, deletedIn: [])
    /// The newest reload that came while the cards were locked.
    private var pending: Snapshot?
    /// What the preview that shows was taken on.
    private var previewedOn: Snapshot?

    public init(profile: String, key: String) {
        self.profile = profile
        self.key = key
    }

    // MARK: - The versions

    /// Takes the environment as read now, with the `account/organization` members of the
    /// profile and the ones that deleted it. While the cards are locked the reload is kept for
    /// when they unlock.
    public func show(_ now: SyncPending.Conflict?, members: [String]? = nil, deletedIn: [String] = []) {
        let snapshot = Snapshot(conflict: now, members: members, deletedIn: deletedIn)
        if cardsLocked {
            pending = snapshot
        } else {
            take(snapshot)
        }
    }

    /// Shows `snapshot`. A pick whose version is gone or changed is cleared.
    private func take(_ snapshot: Snapshot) {
        pending = nil
        shown = snapshot
        conflict = snapshot.conflict
        guard let now = snapshot.conflict else {
            picked = nil
            return
        }
        if now.hasOneVersion {
            picked = now.versions.first
        } else if let picked, !now.versions.contains(picked) {
            self.picked = nil
        }
    }

    /// Takes the reload kept while the cards were locked, if any.
    private func takePending() {
        if let pending { take(pending) }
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
        guard wholeMember != nil else { return "Chatkeep cannot name an account of this version in full, so it cannot use this version." }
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

    /// `claude sync decide --use` for the picked version, named by an account that holds it,
    /// expecting the conflict as shown.
    public var useCommand: WriteCommand<Report>? {
        guard pickedIndex != nil, let account = wholeMember else { return nil }
        return CLI.decideSync(profile, decisions: [:], conflicts: [key: .use(account: account)], expect: expected)
    }

    /// `--expect` for the conflict as shown; nothing from an older tool without fingerprints.
    private var expected: [String: String] {
        conflict?.fingerprint.map { [key: $0] } ?? [:]
    }

    /// The preview of Use This Version that shows.
    public var preview: Response<Report>? {
        flow.previewResponse
    }

    /// The pick, or anything the preview was taken on, changed since: it has to be previewed
    /// again before it can be applied.
    public var isStale: Bool {
        flow.previewResponse != nil && (pending != nil || flow.previewed != useCommand || previewedOn != shown)
    }

    /// Runs the dry run of Use This Version for the picked version. A reload that comes while it
    /// runs is taken once it lands, and makes it stale if it differs.
    @discardableResult
    public func previewUse(with runner: ChatkeepRunner) -> Task<Void, Never>? {
        guard useProblem == nil, !flow.isBusy, let command = useCommand, let account = wholeMember else { return nil }
        ran = .use(account: account)
        return runPreview(command, with: runner)
    }

    private func runPreview(_ command: WriteCommand<Report>, with runner: ChatkeepRunner) -> Task<Void, Never> {
        previewedOn = shown
        changedNotice = nil
        // The kept reload is taken in the same step the dry run lands in.
        return flow.preview(command, with: runner) { [weak self] in
            guard let self else { return }
            if conflictChanged() { return }
            if !cardsLocked { takePending() }
        }
    }

    /// After a run: when the tool refused because the conflict changed since it was shown,
    /// nothing was changed. The preview goes, the kept reload is taken (a pick whose version
    /// changed is cleared), what waits is read again, and the notice says so.
    private func conflictChanged() -> Bool {
        guard case .failed(let error, _) = flow.stage, error.reason == "conflict_changed" else { return false }
        flow.reset()
        takePending()
        let name = conflict?.title ?? "This environment"
        changedNotice = "\(name) changed since it was shown. Look at it again before you choose."
        reloadWaiting?()
        return true
    }

    /// Stops the dry run; nothing has changed. A reload that came meanwhile is taken.
    public func stopPreview() {
        flow.stopPreview()
        if !cardsLocked { takePending() }
    }

    /// Carries out exactly the preview that shows; nothing without a fresh preview.
    @discardableResult
    public func apply(with runner: ChatkeepRunner, then done: @escaping @MainActor () -> Void = {}) -> Task<Void, Never>? {
        guard nextStep == .apply else { return nil }
        return flow.apply(with: runner) { [weak self] in
            _ = self?.conflictChanged()
            done()
        }
    }

    // MARK: - Keep Them Apart

    @discardableResult
    public func keepApart(with runner: ChatkeepRunner, then done: @escaping @MainActor () -> Void = {}) -> Task<Void, Never>? {
        guard !flow.isBusy, !flow.isFinished else { return nil }
        ran = .keepApart
        changedNotice = nil
        return flow.recordKeepApart(key, in: profile, fingerprint: conflict?.fingerprint, with: runner) { [weak self] in
            _ = self?.conflictChanged()
            done()
        }
    }

    // MARK: - After a failure

    public var isFailed: Bool {
        if case .failed = flow.stage { return true }
        return false
    }

    /// Repeats exactly what failed, on the newest list: a reload kept while the failure showed
    /// is taken first. Keep Them Apart runs again; Use This Version shows the preview of the same
    /// command again, so Apply still follows a preview. When the picked version itself is gone or
    /// changed, the pick is cleared and nothing runs until the user picks again.
    @discardableResult
    public func tryAgain(with runner: ChatkeepRunner, then done: @escaping @MainActor () -> Void = {}) -> Task<Void, Never>? {
        guard isFailed, let ran, let tried = flow.tried else { return nil }
        takePending()
        switch ran {
        case .keepApart:
            let again = CLI.decideSync(profile, decisions: [:], conflicts: [key: .keepApart], expect: expected)
            guard again == tried else {
                flow.reset()
                return nil
            }
            return keepApart(with: runner, then: done)
        case .use:
            // The same decision on the same data, or nothing: a pick or fingerprint that changed
            // is picked and previewed again by the user.
            guard useCommand == tried else {
                flow.reset()
                return nil
            }
            return runPreview(tried, with: runner)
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
            return flow.previewResponse != nil && !isStale && pending == nil ? .apply : .preview
        }
    }
}
