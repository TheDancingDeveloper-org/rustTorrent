## Summary

<!-- What changes, and why. Keep the pull request focused on one change. -->

## User-visible behaviour

<!-- What users, operators or API clients will notice. Write "None" for internal-only changes. -->

## Compatibility

<!-- Native HTTP API changes, WebUI API v2 compatibility responses, configuration or command-line options,
or on-disk state (session, fast resume, credentials). Write "None" if there are none. -->

## Tests

<!-- Which tests cover the change, and the output of the checks you ran. Do not present unrun checks as passing. -->

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy -p <crate> --no-default-features --features default-tls -- -D warnings`
- [ ] `cargo nextest run -p <crate> --all-targets --locked --no-default-features --features default-tls` (name the crates you ran)
- [ ] Web UI `npm test`, `npm run lint` and `npm run build`, if `crates/librtbit/webui` changed
- [ ] `make check-repo`

## GUI evidence

<!-- For a change to anything a user sees: the GUI test you added or updated, and before/after screenshots.
Write "None" if nothing visible changed, or say why no GUI test covers it. -->

## Checklist

- [ ] No credentials, tracker passkeys, private hostnames or personal paths in the diff, fixtures or logs.
- [ ] Behaviour changes have tests, including a GUI test where the change is visible.
- [ ] Docs updated where behaviour or setup changed.
