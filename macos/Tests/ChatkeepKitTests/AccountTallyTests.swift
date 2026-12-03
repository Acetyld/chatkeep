@testable import ChatkeepKit
import Testing

/// The Accounts column: one column that counts, whatever the number of accounts.
struct AccountTallyTests {
    private static let people = ["Work", "Acme team", "Personal", "Studio", "Client A", "Client B", "Side project"]

    private func entries(_ marks: [AccountMark?]) -> [AccountEntry] {
        zip(Self.people, marks).map { AccountEntry($0, $1) }
    }

    @Test func everyAccountHasIt() {
        let tally = AccountTally(entries(Array(repeating: .has, count: 7)))
        #expect(tally == .all(7))
        #expect(tally.chip == nil)
        #expect(tally.detail == "All 7")
        #expect(tally.spoken == "All 7 accounts have it")
    }

    @Test func someLackItNamingTwoAndCountingTheRest() {
        let one = AccountTally(entries([.has, .has, .missing, .has, .has, .has, .has]))
        #expect(one.chip == "6 of 7")
        #expect(one.detail == "not in Personal")

        let four = AccountTally(entries([.has, .missing, .missing, .has, .missing, .missing, .has]))
        #expect(four == .missing(have: 3, of: 7, lacking: ["Acme team", "Personal", "Client A", "Client B"]))
        #expect(four.chip == "3 of 7")
        #expect(four.detail == "not in Acme team, Personal, +2")
        #expect(four.spoken == "3 of 7 accounts have it. Not in Acme team, Personal and 2 more")

        // An account that cannot be told does not count as having it.
        let mixed = AccountTally(entries([.has, .missing, .unknown, .has, .has, .has, .has]))
        #expect(mixed.chip == "5 of 7")
        #expect(mixed.detail == "not in Acme team")
    }

    @Test func anEnvironmentThatDiffers() {
        let tally = AccountTally(entries([.has, .differs, .differs, .has, .has, .has, .has]), versions: 3)
        #expect(tally.chip == "Differs")
        #expect(tally.detail == "3 versions")
        #expect(AccountTally(entries([.has, .differs]), versions: nil).detail == "")
    }

    @Test func anAccountThatCannotBeTold() {
        let tally = AccountTally(entries([.has, .has, .unknown, .has, .has, .has, .has]))
        #expect(tally == .unknown(have: 6, of: 7, unknown: ["Personal"]))
        #expect(tally.chip == "6 of 7")
        #expect(tally.detail == "unknown: Personal")
        // A state from a newer tool counts as not known.
        let other = AccountTally(entries([.has, .other("archived"), .has]))
        #expect(other.detail == "unknown: Acme team")
    }

    @Test func aRowForSomeAccountsOnly() {
        let tally = AccountTally(entries([.has, nil, nil, .has, nil, nil, nil]))
        #expect(tally == .onlyIn(["Work", "Studio"]))
        #expect(tally.chip == nil)
        #expect(tally.detail == "Only in Work, Studio")
        #expect(AccountTally(entries([.has, .has, .has, nil, nil, nil, nil])).detail == "Only in Work, Acme team, +1")
        // A server on this Mac belongs to no account.
        #expect(AccountTally(entries(Array(repeating: nil, count: 7))) == AccountTally.none)
        #expect(AccountTally.none.detail == "")
    }

    @Test func namesInASentence() {
        #expect(AccountNames.sentence([]) == "")
        #expect(AccountNames.sentence(["Work"]) == "Work")
        #expect(AccountNames.sentence(["Work", "Studio"]) == "Work and Studio")
        #expect(AccountNames.sentence(["Work", "Studio", "Personal", "Client A"]) == "Work, Studio and 2 more")
        #expect(AccountNames.short(["Work", "Studio", "Personal"]) == "Work, Studio, +1")
    }

    /// A sync item: an account that runs the app's own import of a task does not hold the task.
    @Test func aSyncItemCountsTheMembersOfItsProfile() throws {
        let items = try #require(try Fixture.decode("claude-sync-items", as: SyncItems.self).data)
        let work = items.profiles[0]
        func tally(_ item: SyncItems.Item) -> AccountTally {
            AccountTally(item.entries(members: work.accounts) { String($0.prefix(4)) })
        }
        let mail = try #require(work.tasks.first { $0.key == "task:mail" })
        #expect(tally(mail) == .missing(have: 1, of: 2, lacking: ["5d2c"]))
        let imported = try #require(work.tasks.first { $0.key == "task:mail-imported" })
        #expect(tally(imported) == .onlyIn(["31aa"]))
        let api = try #require(work.environments.first)
        #expect(tally(api) == .differs(versions: nil))
        let retries = try #require(work.chats.first { $0.title == "Webhook retries" })
        #expect(tally(retries) == .unknown(have: 1, of: 2, unknown: ["5d2c"]))
        let tokens = try #require(work.chats.first { $0.title == "Design tokens audit" })
        #expect(tally(tokens) == .all(2))
    }
}
