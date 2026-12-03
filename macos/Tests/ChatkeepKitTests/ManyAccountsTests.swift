@testable import ChatkeepKit
import Foundation
import Testing

private func account(_ label: String, email: String?, organization: String, name: String? = nil) -> Account {
    Account(
        account: "id-\(label)",
        label: label,
        name: name,
        email: email,
        organization: organization,
        member: "id-\(label)/\(organization)",
        chats: 3,
        onDisk: 2,
        signedIn: false,
        dir: "/tmp/\(label)"
    )
}

private let work = account("Work", email: "me@work.test", organization: "personal-org", name: "Work")
private let acme = account("Acme team", email: "me@work.test", organization: "acme-org", name: "Acme team")
private let personal = account("Personal", email: "me@home.test", organization: "personal-org")
private let studio = account("Studio", email: "hello@studio.test", organization: "studio-org")
private let clientA = account("Client Ä", email: nil, organization: "client-a-org")
private let everyone = [work, acme, personal, studio, clientA]

@Suite("Account picker")
struct AccountPickerTests {
    @Test("An empty search shows every account")
    func emptySearch() {
        #expect(AccountPicking.filter(everyone, search: "  ") == everyone)
    }

    @Test("The search looks at the name, the e-mail address and the organization")
    func searchFields() {
        #expect(AccountPicking.filter(everyone, search: "acme") == [acme])
        #expect(AccountPicking.filter(everyone, search: "WORK.TEST") == [work, acme])
        #expect(AccountPicking.filter(everyone, search: "studio-org") == [studio])
        #expect(AccountPicking.filter(everyone, search: "personal-org") == [work, personal])
    }

    @Test("Every word has to match, ignoring case and accents")
    func everyWord() {
        #expect(AccountPicking.filter(everyone, search: "home personal") == [personal])
        #expect(AccountPicking.filter(everyone, search: "client a") == [clientA])
        #expect(AccountPicking.filter(everyone, search: "nobody").isEmpty)
    }

    @Test("Select All adds what the search shows and keeps what it hides")
    func selectAllOnFiltered() {
        let shown = AccountPicking.filter(everyone, search: "work.test")
        let picked = AccountPicking.selectingAll(shown, in: [studio.member])
        #expect(picked == [studio.member, work.member, acme.member])
        #expect(AccountPicking.summary(picked: picked, among: everyone) == "3 of 5 selected")
    }

    @Test("Select All says why it cannot run")
    func selectAllProblem() {
        let shown = AccountPicking.filter(everyone, search: "acme")
        #expect(AccountPicking.selectAllProblem(shown, picked: [], search: "acme") == nil)
        #expect(AccountPicking.selectAllProblem(shown, picked: [acme.member], search: "acme") == "Every account in the list is already selected.")
        #expect(AccountPicking.selectAllProblem([], picked: [], search: "nobody") == "No account matches the search.")
        #expect(AccountPicking.selectAllProblem([], picked: [], search: "") == "There is no account to select.")
    }

    @Test("The count is out of every account offered, and ignores picks no longer offered")
    func summary() {
        #expect(AccountPicking.summary(picked: [], among: everyone) == "0 of 5 selected")
        #expect(AccountPicking.summary(picked: [work.member, "gone/org"], among: everyone) == "1 of 5 selected")
        #expect(AccountPicking.summary(picked: Set(everyone.map(\.member)), among: everyone) == "5 of 5 selected")
    }
}

@Suite("Names in a sentence")
struct NameListTests {
    @Test("Up to two names are all named")
    func fewNames() {
        #expect(NameList.sentence([]) == "")
        #expect(NameList.sentence(["Work"]) == "Work")
        #expect(NameList.sentence(["Work", "Acme team"]) == "Work and Acme team")
    }

    @Test("Past two names the rest is counted")
    func manyNames() {
        #expect(NameList.sentence(["Work", "Acme team", "Personal"]) == "Work, Acme team and 1 more")
        #expect(NameList.sentence(["Work", "Acme team", "Personal", "Studio", "Client A", "Client B"]) == "Work, Acme team and 4 more")
    }
}

@Suite("To Do cards that start unfolded")
struct TodoFoldingTests {
    private func todo(_ labels: [String]) -> [TodoList.Account] {
        labels.map {
            TodoList.Account(account: $0, organization: "org", member: "\($0)/org", label: $0, signedIn: false, items: [])
        }
    }

    @Test("No accounts: nothing unfolds and nothing folds")
    func none() {
        #expect(TodoFolding.initiallyUnfolded([], openAccount: nil).isEmpty)
        #expect(TodoFolding.initiallyUnfolded([], openAccount: "Work/org").isEmpty)
        #expect(!TodoFolding.folds([]))
    }

    @Test("One or two accounts: every card is unfolded, with or without an open account")
    func oneOrTwo() {
        let one = todo(["Work"])
        let two = todo(["Work", "Personal"])
        #expect(TodoFolding.initiallyUnfolded(one, openAccount: nil) == ["Work/org"])
        #expect(TodoFolding.initiallyUnfolded(one, openAccount: "Personal/org") == ["Work/org"])
        #expect(TodoFolding.initiallyUnfolded(two, openAccount: nil) == ["Work/org", "Personal/org"])
        #expect(TodoFolding.initiallyUnfolded(two, openAccount: "Personal/org") == ["Work/org", "Personal/org"])
        #expect(!TodoFolding.folds(one))
        #expect(!TodoFolding.folds(two))
    }

    @Test("Many accounts: only the first is unfolded without an open account")
    func manyWithoutOpen() {
        let many = todo(["Acme team", "Personal", "Studio", "Client A"])
        #expect(TodoFolding.folds(many))
        #expect(TodoFolding.initiallyUnfolded(many, openAccount: nil) == ["Acme team/org"])
    }

    @Test("Many accounts: the open account is unfolded when it is in the list, else the first")
    func manyWithOpen() {
        let many = todo(["Acme team", "Personal", "Studio"])
        #expect(TodoFolding.initiallyUnfolded(many, openAccount: "Studio/org") == ["Studio/org"])
        #expect(TodoFolding.initiallyUnfolded(many, openAccount: "Elsewhere/org") == ["Acme team/org"])
    }
}
