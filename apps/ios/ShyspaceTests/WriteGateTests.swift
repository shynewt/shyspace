import ShyCore
import Testing
@testable import Shyspace

struct WriteGateTests {
    private let grace = Member.named("Grace", id: "grace")

    private func channel(_ kind: ChannelKind = .public, dmMembers: [String] = [], isMember: Bool = true, isMissingKey: Bool = false) -> Channel {
        Channel(
            id: "c", kind: kind, name: "plans", dmMembers: dmMembers, isMember: isMember, isMissingKey: isMissingKey,
            canDelete: false, unread: 0, unreadMentions: 0, lastRead: nil, notify: .all
        )
    }

    private var graceLeft: Member {
        var left = grace
        left.active = false
        return left
    }

    @Test func aChannelYoureInIsOpenAndOneYouLeftCanOnlyBeRead() {
        #expect(writeGate(channel(), members: [grace]) == .open)
        #expect(writeGate(channel(isMember: false), members: [grace]) == .notAMember)
        #expect(writeGate(nil, members: [grace]) == .open)
    }

    @Test func aDirectMessageIsReadOnlyOnlyOnceEveryoneElseLeftTheWorkspace() {
        #expect(writeGate(channel(.dm, dmMembers: ["grace"]), members: [grace]) == .open)
        #expect(writeGate(channel(.dm, dmMembers: ["grace"]), members: [graceLeft]) == .othersLeft)
        #expect(writeGate(channel(.dm, dmMembers: ["grace", "linus"]), members: [graceLeft, .named("Linus", id: "linus")]) == .open)
    }

    @Test func aMissingKeyStillLetsYouWriteButNotBeingInTheChannelComesFirst() {
        #expect(writeGate(channel(.private, isMissingKey: true), members: [grace]) == .missingKey)
        #expect(writeGate(channel(.private, isMember: false, isMissingKey: true), members: [grace]) == .notAMember)
    }

    @Test func eachClosedGateSaysWhy() {
        #expect(writeGateNotice(.notAMember, title: "#plans") == "You're no longer in this channel. You can still read what was said while you were in it.")
        #expect(writeGateNotice(.othersLeft, title: "Grace") == "Grace left the workspace, so this conversation is read-only.")
        #expect(writeGateNotice(.missingKey, title: "#plans") == "You can't read new messages here: the owner started a new key and your device didn't get it. Ask them to remove you and add you again.")
        #expect(writeGateNotice(.open, title: "#plans") == nil)
    }
}
