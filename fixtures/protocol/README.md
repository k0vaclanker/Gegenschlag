# Protocol fixtures

`slice1.jsonl` is the relay contract example transcript for protocol `0`.
Each JSONL line is `{"dir":"c2s"|"s2c","msg":<protocol message>}`:

- `c2s`: a request/line sent by the client to engine stdin;
- `s2c`: a response or asynchronous event emitted by engine stdout.

Values like `sessionId`, timestamps, paths, `seq` and payload counts are
illustrative; shapes/field names are the contract. See `docs/protocol.md`.
Fixture `fixtures/gsi/*.json` are synthetic GSI payloads (no real players or
secrets); the `auth` token fixture is only for local tests.
