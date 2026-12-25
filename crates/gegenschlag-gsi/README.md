# gegenschlag-gsi

Adapted from [`cs2-gsi`](https://github.com/ccc007ccc/cs2-gsi) (fork source
`https://github.com/k0vaclanker/cs2-gsi` @ `e8dc5b3`), licensed
**MIT OR Apache-2.0** (see `LICENSE-MIT` and `LICENSE-APACHE`).

Changes for Gegenschlag:

- unique cfg `gamestate_integration_Gegenschlag.cfg`, URI
  `http://127.0.0.1:<port>/`, minimal live-player default sections, no BOM;
- generated auth token written to cfg and validated constant-time (401/403
  rejection without state mutation or token logging); `require_auth` can be
  disabled only via explicit test/fixture configuration;
- bounded raw payload tap (`RawGsiPayload`) delivered over a bounded channel
  to avoid blocking the HTTP response on disk I/O;
- status/install/uninstall/check helpers, explicit cfg dir + Steam/CS2
  discovery fallback; never touches other service cfg files;
- model tolerates numeric strings/partial/empty payloads; event diff
  dispatcher removed (engine derives state directly from raw payloads);
- tests adapted for the above behavior.
