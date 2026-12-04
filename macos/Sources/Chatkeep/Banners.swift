import ChatkeepKit
import SwiftUI

/// What a notice is about, which sets its symbol and color.
enum NoticeKind {
    /// Something waits for the user's decision.
    case decide
    /// Something waits, and nobody has to act now.
    case wait
    /// All is well.
    case ok
    /// Something could not be read or done.
    case error

    var symbol: String {
        switch self {
        case .decide: "exclamationmark.triangle.fill"
        case .wait: "pause.circle"
        case .ok: "checkmark.circle.fill"
        case .error: "exclamationmark.octagon.fill"
        }
    }

    var color: Color {
        switch self {
        case .decide: Theme.warning
        case .wait: .secondary
        case .ok: .green
        case .error: Theme.failure
        }
    }
}

/// A floating notice at the top of a screen: what is going on, why, and the one action that
/// helps, if there is one.
struct NoticeBanner<Action: View>: View {
    typealias Kind = NoticeKind

    let kind: Kind
    let title: String
    let text: String
    @ViewBuilder var action: () -> Action

    var body: some View {
        // A slim strip of glass, tinted in the color of its kind: the title and its sentence on one line where
        // they fit, two at most, so a notice never pushes the list far down.
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: kind.symbol)
                .foregroundStyle(kind.color)
                .accessibilityHidden(true)
            (Text(title).fontWeight(.semibold) + Text(text.isEmpty ? "" : "  \(text)").foregroundStyle(.secondary))
                .lineLimit(2)
                .help(text.isEmpty ? title : "\(title)\n\(text)")
            Spacer(minLength: 8)
            action()
                .controlSize(.small)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 7)
        .frame(maxWidth: .infinity, alignment: .leading)
        .chatkeepGlass(in: RoundedRectangle(cornerRadius: 12), tint: kind == .wait ? nil : kind.color.opacity(0.14))
    }
}

/// The content of a notice without its glass, for a notice inside a dialog's form, where the
/// form's own section is the card. An empty `text` leaves the second line out.
struct NoticeRow<Action: View>: View {
    let kind: NoticeKind
    let title: String
    let text: String
    @ViewBuilder var action: () -> Action

    var body: some View {
        HStack(spacing: 12) {
            Image(systemName: kind.symbol)
                .foregroundStyle(kind.color)
                .font(.title3)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                    .fontWeight(.semibold)
                if !text.isEmpty {
                    Text(text)
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                }
            }
            Spacer(minLength: 0)
            action()
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

extension NoticeRow where Action == EmptyView {
    init(kind: NoticeKind, title: String, text: String) {
        self.init(kind: kind, title: title, text: text) { EmptyView() }
    }
}

extension NoticeBanner where Action == EmptyView {
    init(kind: Kind, title: String, text: String) {
        self.init(kind: kind, title: title, text: text) { EmptyView() }
    }
}

/// An error of a read or an action as a notice at the top of a screen: the tool's message, what
/// to do about it, Try Again when reading again helps, and a button to hide it.
/// A hint that holds a command line is left out.
struct ErrorNotice: View {
    let error: ChatkeepError
    /// The name of the retry button: Try Again when it repeats what failed, Refresh when it
    /// only reads the lists again.
    var retryTitle = "Try Again"
    var retry: (() -> Void)?
    var dismiss: (() -> Void)?

    var body: some View {
        NoticeBanner(kind: .error, title: error.message, text: error.plainHint ?? "") {
            HStack(spacing: 8) {
                if let retry {
                    Button(retryTitle, action: retry)
                        .secondaryActionStyle()
                        .help("Read it again")
                }
                if let dismiss {
                    Button("Dismiss", systemImage: "xmark", action: dismiss)
                        .labelStyle(.iconOnly)
                        .buttonStyle(.borderless)
                        .help("Hide this message")
                }
            }
        }
    }
}

/// The banners of a screen, stacked above its content.
struct BannerStack<Content: View>: View {
    @ViewBuilder var content: () -> Content

    var body: some View {
        VStack(spacing: 6) {
            content()
        }
        .padding(.horizontal, 12)
        .padding(.top, 6)
        .padding(.bottom, 8)
    }
}

/// The explanation of a screen behind a question mark in the toolbar, next to the window's own
/// title, so no line of help stands under it. The title itself stays the window's: taking it out
/// of the toolbar made the toolbar collapse and pushed the tools of the screen to the wrong end.
struct PageHelp: ToolbarContent {
    let title: String
    let help: String

    var body: some ToolbarContent {
        if #available(macOS 26, *) {
            ToolbarItem(placement: .navigation) { tip }
                .sharedBackgroundVisibility(.hidden)
        } else {
            ToolbarItem(placement: .navigation) { tip }
        }
    }

    private var tip: some View {
        HelpTip(text: help)
            .accessibilityLabel("About \(title)")
            .padding(.leading, TitleInset.width)
    }
}

/// How far the head of a screen (its title, or the question mark before it) stands in from the
/// sidebar, so it is in line with the first column of the table and the text of the notices.
enum TitleInset {
    static let width: CGFloat = 8
}

/// Room before the window's own title on a screen that has no question mark.
struct TitleInsetItem: ToolbarContent {
    var body: some ToolbarContent {
        if #available(macOS 26, *) {
            ToolbarItem(placement: .navigation) { Color.clear.frame(width: TitleInset.width, height: 1) }
                .sharedBackgroundVisibility(.hidden)
        } else {
            ToolbarItem(placement: .navigation) { Color.clear.frame(width: TitleInset.width, height: 1) }
        }
    }
}

extension View {
    /// Adds the question mark that explains the screen to its toolbar.
    func pageTitle(_ title: String, help: String) -> some View {
        toolbar { PageHelp(title: title, help: help) }
    }
}

/// An empty state inside a card, for a part of a screen that has nothing yet.
struct EmptyCard<Actions: View>: View {
    let title: String
    let systemImage: String
    let text: String
    @ViewBuilder var actions: () -> Actions

    var body: some View {
        ContentUnavailableView {
            Label(title, systemImage: systemImage)
        } description: {
            Text(text)
        } actions: {
            actions()
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 12)
        .cardBackground()
    }
}

extension View {
    /// The white card of a list of things, such as a sync profile or the steps of an account.
    func cardBackground() -> some View {
        background(.background, in: RoundedRectangle(cornerRadius: 14))
            .overlay(RoundedRectangle(cornerRadius: 14).strokeBorder(.separator.opacity(0.6), lineWidth: 0.5))
            .shadow(color: .black.opacity(0.05), radius: 8, y: 3)
    }
}
