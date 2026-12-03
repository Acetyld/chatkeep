import AppKit
import ChatkeepKit
import SwiftUI

/// The sidebar: the screens of `Screen`, in their groups, with a count where something waits.
/// It is the split view's own sidebar, which floats as glass over the window on macOS 26; no
/// divider is drawn between it and the content.
///
/// Activity and Maintenance are pinned under the list, so the list's own arrow keys never reach
/// them. While the list has the keyboard, Down on its last row and Up or Down on a pinned row
/// move along `Screen.neighbor(below:)`, so every screen is reachable with the arrow keys.
struct Sidebar: View {
    @Bindable var app: AppModel
    @FocusState private var listHasFocus: Bool
    @State private var keyMonitor: Any?

    var body: some View {
        let counts = app.sidebarCounts
        List(selection: Binding(get: { app.screen }, set: { if let screen = $0 { app.screen = screen } })) {
            ForEach(Screen.Group.allCases.filter { $0 != .pinned }, id: \.self) { group in
                Section {
                    ForEach(Screen.screens(in: group)) { screen in
                        SidebarRow(screen: screen, badge: counts.badge(for: screen))
                            .tag(screen)
                    }
                } header: {
                    if let heading = group.heading {
                        Text(heading)
                    }
                }
            }
        }
        .focused($listHasFocus)
        .onAppear(perform: watchArrowKeys)
        .onDisappear {
            if let keyMonitor { NSEvent.removeMonitor(keyMonitor) }
            keyMonitor = nil
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            // Pinned at the bottom, whatever the height of the window.
            VStack(spacing: 2) {
                ForEach(Screen.screens(in: .pinned)) { screen in
                    PinnedSidebarRow(screen: screen, badge: counts.badge(for: screen), isSelected: app.screen == screen) {
                        app.screen = screen
                    }
                }
            }
            .padding(.horizontal, 10)
            .padding(.bottom, 10)
        }
    }
}

extension Sidebar {
    /// Moves across the edge between the list and the pinned rows. Inside the list the list's own
    /// arrow keys do the work.
    private func watchArrowKeys() {
        guard keyMonitor == nil else { return }
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            let below: Bool
            switch event.keyCode {
            case 125: below = true   // Down Arrow
            case 126: below = false  // Up Arrow
            default: return event
            }
            guard listHasFocus,
                  event.modifierFlags.intersection([.command, .option, .control, .shift]).isEmpty,
                  let next = app.screen.neighbor(below: below)
            else { return event }
            let pinned = Screen.screens(in: .pinned)
            guard pinned.contains(app.screen) || pinned.contains(next) else { return event }
            app.screen = next
            return nil
        }
    }
}

/// One row of the sidebar list. The tag goes on the row from outside: a modifier after it would
/// hide the tag from the list's selection.
struct SidebarRow: View {
    let screen: Screen
    let badge: SidebarBadge?

    var body: some View {
        HStack(spacing: 6) {
            Label(screen.title, systemImage: screen.systemImage)
            Spacer(minLength: 4)
            if let badge {
                SidebarBadgeView(badge: badge, isSelected: nil)
            }
        }
        .accessibilityElement(children: .combine)
    }
}

/// A row pinned under the list. It is a button that looks like a list row, selected or not.
struct PinnedSidebarRow: View {
    let screen: Screen
    let badge: SidebarBadge?
    let isSelected: Bool
    let select: () -> Void

    var body: some View {
        Button(action: select) {
            HStack(spacing: 6) {
                Label(screen.title, systemImage: screen.systemImage)
                    .foregroundStyle(isSelected ? AnyShapeStyle(.white) : AnyShapeStyle(.primary))
                Spacer(minLength: 4)
                if let badge {
                    SidebarBadgeView(badge: badge, isSelected: isSelected)
                }
            }
            .padding(.horizontal, 8)
            .frame(height: 28)
            .contentShape(Rectangle())
            .background(isSelected ? AnyShapeStyle(Color.accentColor) : AnyShapeStyle(.clear), in: RoundedRectangle(cornerRadius: 8))
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(isSelected ? [.isSelected] : [])
    }
}

/// The count after a row: orange when a decision waits, plain grey for steps left. The selected
/// row shows it in white.
struct SidebarBadgeView: View {
    let badge: SidebarBadge
    /// Whether the row is selected; `nil` takes it from the list row the badge sits in.
    let isSelected: Bool?
    @Environment(\.backgroundProminence) private var prominence

    var body: some View {
        let selected = isSelected ?? (prominence == .increased)
        let text = Text(badge.count, format: .number)
            .font(.system(size: 11, weight: .semibold))
            .monospacedDigit()
        Group {
            if selected {
                text.foregroundStyle(.white)
            } else if badge.needsDecision {
                text
                    .foregroundStyle(Theme.warning)
                    .padding(.horizontal, 7)
                    .padding(.vertical, 1)
                    .background(Theme.warning.opacity(0.14), in: Capsule())
            } else {
                text.foregroundStyle(.secondary)
            }
        }
        .accessibilityLabel(badge.spoken)
    }
}
