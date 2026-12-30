# LAN pre-probe (0.6.21)
- New coordination capability `probe1`, optional Hello bit, no change for old clients.
- Signed-in peers on shared private /24: first heartbeat after online/ownership or changed interface IP starts one bounded background probe per device. Same physical Windows machine is excluded. The coordinator checks current ownership, presence, capabilities and advertised private addresses. No subnet scan, no public address or NAT port caching.
- Both peers run the existing signed offer + mutual TLS-bound QUIC authentication, with a 400ms transport budget and 3s overall client timeout. No remote session, capture, relay ticket or foreground UI. Disposable socket is closed. Both verified addresses are cached in coordinator memory for up to one day; a bilateral negative is used for at most 60s to skip only redundant fast-stage negotiation, not the ordinary LAN/P2P/Relay path. Unilateral or timed-out results are not used as negative evidence. No heartbeat-driven repeated probes for the same pair/network generation. IP changes, disconnect/relogin and removal invalidate both directions. Server restart naturally clears memory.
- A real Open still uses fresh ports and verifies peer identity; where the verified preferred address is still advertised it gets a 30ms head start over alternate LAN candidates. Forced relay/public still excludes direct LAN for actual sessions. Old clients and missing/expired cache retain the existing path.
- Isolated actual GUI7/MacBook test: server on loopback, signaling forwarded over existing SSH, UDP directly between 192.168.11.137 and 192.168.11.177. Both probes authenticated 27ms caller /31ms host; coordinator cache contained verified peer IPs and zero session/relay tickets. New Open selected same candidate and freshly authenticated 34ms caller /38ms host, RTT 6/3ms. These are Prepare-to-transport figures in isolated signaling, not production Open RTT or first frame. Test required no screen capture. First fixture attempt using direct private TCP timed out; second had one endpoint test exit race; final both real endpoints and coordinator passed.
- Cache tests cover account isolation, legacy peers, duplicate suppression, address changes, stale replies, expiry, negative fallback and cleanup. Same-IP Wi-Fi changes without reconnect are not reliably detectable using IPv4 enumeration; the actual authenticated session and fallback remain authoritative.

## 2026-12-31 follow-up

GUI7 and Notebook shared a private /24, but successive real 0.6.32
sessions selected LAN, P2P and LAN. The fast-LAN failure branch had
removed the ordinary fallback LAN head start. Preserve this priority
on fresh sockets even after fast-LAN failure. Limit the LAN-only
initial QUIC RTT estimate to 30ms so a lost initial packet can be
retried within the existing 400ms LAN probe budget. Explicit public
and relay modes and unrelated subnets retain their existing behavior.
Windows desktop and shared mobile net regression: 13 passed each,
including five authenticated exchanges on a real local interface.
The two-device production reconnection check remains pending.
