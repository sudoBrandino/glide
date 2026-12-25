@testable import glide_host
import Testing

// MARK: The ordinary picture while a secure screen is up or nobody knows what is (PROTOCOL.md §10.5)

@Suite struct SecureScreenGateTests {
    @Test func aBlockedStreamDrawsNothing() {
        let g = StreamGate()
        g.openHello()
        #expect(g.acceptServerHello())
        var drawn = 0
        g.present { drawn += 1 }
        #expect(drawn == 1 && g.acceptsFrames && !g.isBlocked)
        g.setBlocked(true)
        g.present { drawn += 1 }
        #expect(drawn == 1 && !g.acceptsFrames && g.isBlocked)
        // A window that comes back to the front changes nothing about it.
        g.setVisible(false)
        g.setVisible(true)
        #expect(!g.acceptsFrames)
        g.setBlocked(false)
        g.present { drawn += 1 }
        #expect(drawn == 2)
    }

    @Test func theNextConnectionDecidesForItself() {
        let g = StreamGate()
        g.setBlocked(true)
        g.close()
        #expect(!g.isBlocked && !g.acceptsFrames)
    }
}
