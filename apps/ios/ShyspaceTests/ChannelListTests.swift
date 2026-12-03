import ShyCore
import Testing
@testable import Shyspace

struct ChannelListTests {
    private func channel(_ id: String, kind: ChannelKind, name: String = "", dmMembers: [String] = [], isMember: Bool = true) -> Channel {
        Channel(
            id: id, kind: kind, name: name, dmMembers: dmMembers, isMember: isMember, isMissingKey: false,
            canDelete: false, unread: 0, unreadMentions: 0, lastRead: nil, notify: .all
        )
    }

    @Test func channelsYoureInComeFirstThenNotesThenDirectMessages() {
        let all = [
            channel("dm", kind: .dm, dmMembers: ["bo"]),
            channel("general", kind: .public, name: "general"),
            channel("notes", kind: .notes),
            channel("secret", kind: .private, name: "secret"),
            channel("random", kind: .public, name: "random", isMember: false),
        ]

        let list = ChannelList(from: all)

        #expect(list.channels.map(\.id) == ["general", "secret"])
        #expect(list.direct.map(\.id) == ["notes", "dm"])
    }

    @Test func aDirectMessageIsNamedAfterTheOthersInIt() {
        let members = [Member.named("Bo", id: "bo1234567"), Member.named("  ", id: "cy9876543")]

        #expect(channelTitle(channel("dm", kind: .dm, dmMembers: ["bo1234567", "cy9876543"]), members: members) == "Bo, member cy9876")
        #expect(channelTitle(channel("dm", kind: .dm), members: members) == "Direct message")
        #expect(channelTitle(channel("notes", kind: .notes), members: members) == "Notes")
        #expect(channelTitle(channel("general", kind: .public, name: "general"), members: members) == "#general")
    }
}

extension Member {
    /// A member with only a name; the rest as a new member's.
    static func named(_ name: String, id: String) -> Member {
        Member(
            id: id, name: name, isBot: false, isAdmin: false, active: true, status: nil, presence: .online,
            details: ProfileDetails(title: "", pronouns: "", bio: "", email: "", phone: "", website: "", location: "", timeZone: "", workingHours: nil),
            picture: nil, safetyCode: ""
        )
    }
}
