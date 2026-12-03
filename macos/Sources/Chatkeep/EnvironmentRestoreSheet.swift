import ChatkeepKit
import SwiftUI

/// `claude sync restore-environments`: put the newest backup of the environments back. On
/// opening it asks the tool, without changing anything, which backup it would take, so the
/// sheet can say how old it is, or why it cannot run.
struct EnvironmentRestoreSheet: View {
    @State private var flow = WriteFlow<EnvironmentRestore>()
    @Environment(AppModel.self) private var app
    @Environment(\.dismiss) private var dismiss

    private let command = CLI.restoreEnvironments()

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack(spacing: 6) {
                Text("Restore Environments?").font(.title2.weight(.semibold))
                HelpTip(text: "Chatkeep makes a backup before every change it makes to the environments, and Restore puts the newest one back. The Claude app keeps the environments of every account in one store, with more of its own settings, so all of it goes back to the moment of the backup. Restoring once more undoes it.")
            }
            content
                .frame(maxWidth: .infinity, alignment: .leading)
            buttons
        }
        .padding(20)
        .frame(width: 460)
        .interactiveDismissDisabled(flow.isBusy)
        .onAppear { check() }
    }

    private func check() {
        flow.preview(command, with: app.runner)
    }

    /// The backup the tool takes, from the preview or the run.
    private var backup: EnvironmentRestore.Backup? {
        switch flow.stage {
        case .previewed(let response), .applied(let response): response.data?.backup
        default: nil
        }
    }

    private var sentence: String {
        let start = "Puts the environments of every account back as they were before the last change Chatkeep made"
        guard let taken = backup?.takenAt else { return start + "." }
        return start + ", on \(Format.date(taken)) (\(Format.relative(taken)))."
    }

    @ViewBuilder
    private var content: some View {
        switch flow.stage {
        case .editing, .previewing:
            VStack(alignment: .leading, spacing: 12) {
                Text(sentence).fixedSize(horizontal: false, vertical: true)
                InlineProgress(text: "Looking for the backup…")
            }
        case .previewed, .queueing, .queued:
            Text(sentence).fixedSize(horizontal: false, vertical: true)
        case .applying:
            VStack(alignment: .leading, spacing: 12) {
                Text(sentence).fixedSize(horizontal: false, vertical: true)
                InlineProgress(text: "Putting the backup back… Keep the Claude app quit until this is done.")
            }
        case .applied(let response):
            VStack(alignment: .leading, spacing: 12) {
                NoticeBanner(
                    kind: .ok,
                    title: "The environments are restored",
                    text: restoredText
                )
                ForEach(response.data?.report.warnings ?? [], id: \.self) { warning in
                    Label(warning, systemImage: "exclamationmark.triangle.fill")
                        .foregroundStyle(Theme.warning)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        case .failed(let error, _):
            VStack(alignment: .leading, spacing: 12) {
                Text(sentence).fixedSize(horizontal: false, vertical: true)
                refusal(error)
            }
        }
    }

    private var restoredText: String {
        let when = backup?.takenAt.map { "They are back as they were on \(Format.date($0)). " } ?? ""
        return when + "Restoring once more puts back what was there until now."
    }

    @ViewBuilder
    private func refusal(_ error: ChatkeepError) -> some View {
        let refusal = EnvironmentRestoreRefusal(error)
        if let words = refusal.words {
            NoticeBanner(kind: refusal == .appRunning ? .wait : .error, title: words.title, text: words.text)
        } else {
            ErrorBanner(error: error)
        }
    }

    private var buttons: some View {
        GlassGroup(spacing: 8) {
            HStack(spacing: 8) {
                if case .failed = flow.stage {
                    Button("Try Again") { check() }
                        .secondaryActionStyle()
                        .help("Ask again whether the backup can be put back")
                }
                Spacer(minLength: 0)
                if flow.isFinished {
                    Button("Done") { dismiss() }
                        .primaryActionStyle()
                        .keyboardShortcut(.defaultAction)
                } else {
                    Button("Cancel", role: .cancel) { dismiss() }
                        .secondaryActionStyle()
                        .keyboardShortcut(.cancelAction)
                        .disabled(flow.isBusy)
                    Button("Restore") {
                        flow.apply(with: app.runner) { app.dataChanged() }
                    }
                    .primaryActionStyle()
                    .disabled(flow.previewResponse == nil)
                    .keyboardShortcut(.defaultAction)
                    .help(flow.previewResponse == nil ? restoreProblem : "Restore")
                }
            }
            .controlSize(.large)
        }
    }

    /// Why Restore cannot be chosen yet.
    private var restoreProblem: String {
        switch flow.stage {
        case .failed(let error, _):
            EnvironmentRestoreRefusal(error).words?.title ?? error.message
        case .applying:
            "Putting the backup back…"
        default:
            "Looking for the backup…"
        }
    }
}
