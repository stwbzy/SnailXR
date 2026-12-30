# snail-pairing

Pairing between a headset and a PC (`PAIRING_V1`,
[RFC-0006](../../docs/rfcs/RFC-0006-PROTOCOL-NEGOTIATION-SETTINGS-DESKTOP.md)):
SHA-256 and HMAC-SHA256, constant-time checks (`subtle`), the exact MACs of the
exchange, the state machines of both ends, and their secrets files. The same
code runs in the PC server and in the headset app. The message bytes live in
`snail-protocol`; sockets, AEAD session encryption (`snail-transport`), UI, and
policy belong to the applications.

## What it protects

It stops other devices on the LAN from connecting without permission, and on
protocol `v0.31+` ([ADR-0015](../../docs/decisions/ADR-0015-TRANSPORT-AEAD-AND-PAIRING-CRYPTO.md))
the authenticated shared secret and handshake nonces (`SessionMaterial`) are
handed to `snail-transport` to derive per-session **ChaCha20-Poly1305 AEAD**
keys (`TRANSPORT_AEAD_V1`) for both TCP control and realtime UDP/wired-TCP
traffic.

The pairing crate itself does not encrypt packets on the wire, and the
**initial 4-digit pairing exchange** remains bounded by the 4-digit code:
whoever captures that first pairing exchange can brute-force the 4-digit code
offline and obtain the secret, and a fake PC receiving `SubmitCode` can
brute-force the code too (only the proof of `Authenticated` requires the stored
secret). Perform initial pairing on a trusted LAN or over USB; legacy peers
(`<= v0.30`) without `TRANSPORT_AEAD_V1` run unencrypted after authentication.

## One connection, one exchange

```text
PC  -> headset  PairingChallenge  (right after ServerHello)
headset -> PC   PairingResponse   (Authenticate | RequestCode | SubmitCode)
PC  -> headset  PairingResult
```

After `Authenticated` or `Paired` the session continues on the same
connection; after any other status the server closes it. Typing a code takes
two connections: `RequestCode` (the PC shows the code and closes), then
`SubmitCode`.

## Server

One `PairingHost` for the whole process, shared between handshakes (for
example in a `Mutex`):

```rust,ignore
let mut host = PairingHost::new(server_id); // bytes of the server_id file

// After ServerHello, only if both hellos carried PAIRING_V1:
let issued = host.challenge(session_id, sequence, &mut SystemRandom)?;
send(Message::PairingChallenge(issued.message()))?;
let response = receive_pairing_response()?; // with a read timeout
let reply = host.respond_with_store(
    issued,
    &response,
    &config_dir.join(PAIRED_HEADSETS_FILE_NAME),
    client_name,
    Instant::now(),
    &mut SystemRandom,
)?; // on error: log it and close without a result
if let HostEvent::CodeShown { code, .. } = reply.event {
    show_to_the_user(code.as_str());
}
send(Message::PairingResult(reply.result))?;
if !reply.grants_session() {
    return close();
}
```

`respond_with_store` reads the file on every call and writes a new secret
before returning, so `pairings list|forget|reset` can edit the same file with
`PairedHeadsets::{load, entries, forget_prefix, clear, save}`. Nothing locks
the file between processes.

## Headset

```rust,ignore
let client_id = load_or_create_client_id(
    &data_dir.join(CLIENT_ID_FILE_NAME), &mut SystemRandom)?;
let path = data_dir.join(PAIRED_SERVERS_FILE_NAME);
let mut servers = PairedServers::load(&path)?;

// A server without PAIRING_V1:
if servers.requires_pairing(discovered_server_id, server_ip) {
    return refuse(); // no downgrade
}

// After PairingChallenge:
let intent = match (typed_code, servers.secret(&challenge.server_id)) {
    (Some(code), _) => HeadsetIntent::SubmitCode(code),
    (None, Some(secret)) => HeadsetIntent::Authenticate(*secret),
    (None, None) if user_asked_to_pair => HeadsetIntent::RequestCode,
    (None, None) => return offer_to_pair(),
};
let (exchange, response) = HeadsetExchange::start(
    &challenge, session_id, sequence, client_id, intent, &mut SystemRandom)?;
send(Message::PairingResponse(response))?;
match exchange.finish(&receive_pairing_result()?) {
    HeadsetOutcome::Paired { secret } => {
        servers.insert(challenge.server_id, secret, Some(server_ip));
        servers.save(&path)?; // then continue the session
    }
    HeadsetOutcome::Authenticated => {
        if servers.note_address(&challenge.server_id, server_ip) {
            servers.save(&path)?;
        }
    }
    other => return handle(other), // close the connection
}
```

Rules for the headset:

- Never send `RequestCode` from an automatic reconnection loop.
- Keep a stored secret after `NotPaired`: only offer to pair again.
- `NotPaired` after `SubmitCode` means no code was active: request a new one.
- Do not log codes, secrets or MACs. `Debug` of these types hides them.

## Limits of the code

| Rule | Value |
| --- | --- |
| Code | 4 random digits, 120 s, single use |
| Asking again while it is active | same code, same expiry, same attempts |
| Wrong codes | the third invalidates the code and locks for 60 s |
| Consecutive lockouts | double up to 15 min |
| Total wrong codes | the ninth disables pairing until the server restarts |
| Reset | a successful pairing clears the attempts, the lockouts and the total |

Wrong codes are counted across expired codes. Once pairing is disabled,
`RequestCode` and `SubmitCode` get `Locked` with `retry_after_secs` =
`PAIRING_DISABLED_RETRY_SECS` (`u16::MAX`), which a headset shows as "restart
SnailXR on the PC"; `Authenticate` keeps working
(`PairingHost::pairing_disabled`). With this cap only the 60 s and 120 s
lockouts happen between two successful pairings. The window, the lockout and
the counts live in memory, so restarting the server clears them.

## Files

Text, versioned, at most 16 entries, written atomically with mode 0600. A
missing file is empty; a damaged one is an error and is not overwritten.

| File | Where | Line |
| --- | --- | --- |
| `paired_headsets` | PC configuration directory, next to `server_id` | `headset=<client id> <secret> <name>` |
| `snailxr_pairings` | app internal directory | `server=<server id> <secret> <last IP or ->` |
| `snailxr_client_id` | app internal directory | 32 hex characters |

Secrets are stored in clear text and are not wiped from memory.
