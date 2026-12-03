import Foundation

/// How Claude Code talks to a server chatkeep adds.
public enum ConnectorTransport: String, Sendable, Hashable, CaseIterable {
    case http
    case sse
}

/// `claude connectors` and `claude plugins`: the overviews, the to-do lists, and the changes to
/// what is local on this Mac. Values go in `--option=value` form, so one that starts with a
/// dash is never read as a flag.
extension CLI {
    public static func connectors() -> Command<ConnectorList> {
        Command(Arguments(words: ["claude", "connectors", "ls"]), changesData: false)
    }

    public static func plugins() -> Command<PluginList> {
        Command(Arguments(words: ["claude", "plugins", "ls"]), changesData: false)
    }

    /// What to add or remove in Claude itself; one account, or every account when `nil`.
    public static func connectorsTodo(account: String? = nil) -> Command<TodoList> {
        Command(Arguments(words: ["claude", "connectors", "todo"], options: accountOption(account)), changesData: false)
    }

    public static func pluginsTodo(account: String? = nil) -> Command<TodoList> {
        Command(Arguments(words: ["claude", "plugins", "todo"], options: accountOption(account)), changesData: false)
    }

    /// Add a connector (its `key`) to Claude Code for every account on this Mac. `url` is the
    /// address the user typed, needed when the known one is partly hidden.
    public static func makeConnectorLocal(
        _ connector: String,
        name: String? = nil,
        url: String? = nil,
        transport: ConnectorTransport? = nil
    ) -> WriteCommand<ConnectorReport> {
        var options: [String] = []
        if let name, !name.isEmpty { options.append("--name=\(name)") }
        if let url, !url.isEmpty { options.append("--url=\(url)") }
        if let transport { options.append("--transport=\(transport.rawValue)") }
        return WriteCommand(arguments: Arguments(words: ["claude", "connectors", "make-local"], options: options, positionals: [connector]))
    }

    /// Remove a server from Claude Code: its local name, or the `key` of its row.
    public static func removeLocalConnector(_ name: String) -> WriteCommand<ConnectorReport> {
        WriteCommand(arguments: Arguments(words: ["claude", "connectors", "remove-local"], positionals: [name]))
    }

    /// Install a plugin (its `key`) in Claude Code for every account on this Mac.
    public static func makePluginLocal(_ plugin: String, from source: PluginSource? = nil) -> WriteCommand<PluginReport> {
        let options = source.map { ["--from=\($0.rawValue)"] } ?? []
        return WriteCommand(arguments: Arguments(words: ["claude", "plugins", "make-local"], options: options, positionals: [plugin]))
    }

    public static func removeLocalPlugin(_ plugin: String) -> WriteCommand<PluginReport> {
        WriteCommand(arguments: Arguments(words: ["claude", "plugins", "remove-local"], positionals: [plugin]))
    }

    private static func accountOption(_ account: String?) -> [String] {
        guard let account, !account.isEmpty else { return [] }
        return ["--account=\(account)"]
    }
}
