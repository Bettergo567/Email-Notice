# Diagnosing Google Token and IMAP Reconnection Failures

## What Happened

The Gmail monitor worked at first, but after running for a while it changed to a reconnecting state. The message always blamed the current network, even when the real failure could have been an expired Google authorization, a SOCKS5 proxy failure, a temporary Google server error, or an invalid response.

This delay is expected: an OAuth access token is a short-lived credential. The application can use the original token until it approaches its expiration time. Only then does the backend, which is the Rust code under `src-tauri/src`, execute the refresh request and expose a refresh-specific bug.

A second symptom appeared in the IMAP path: Gmail could remain in `Reconnecting`, while opening Gmail network settings and saving the unchanged values made it monitor again. Saving worked because it replaced the account worker and reset a connection retry delay that could previously grow to five minutes. The old worker could also finish a slow operation after replacement and publish a stale reconnecting status.

## Key Idea

OAuth 2.0, commonly described as Open Authorization 2.0, is an authorization protocol. This project uses it so Gmail users do not give their Google password to the application. Google returns two important values:

- An access token is short-lived and is sent to Gmail when the application connects.
- A refresh token is longer-lived and is used to obtain a replacement access token.

A retryable failure and a permanent failure must lead to different application states. A timeout, broken proxy, HTTP 503 response, or malformed temporary response should be retried. An `invalid_grant` response means the saved authorization is no longer accepted and the user must sign in again.

The old implementation guessed the category by searching error text for a few words. The fixed implementation uses `OAuthRefreshErrorKind`, a Rust enum. An enum is a type that permits only a defined set of named cases. This prevents an unrelated storage or parsing error from silently being labelled as a network problem.

Connection recovery also needs bounded operations and bounded retries. A TCP connection now has a 10-second connection timeout, normal socket reading and writing have 20-second timeouts, and IMAP connection retries wait at most 30 seconds. A worker registration acts like a generation identifier: only the worker currently stored for an account may publish status events.

## Commands Used

### `rg -n "Google token|refresh_access_token" src-tauri/src`

`rg` is Ripgrep, a fast text-search program. It was used to find the status message and every function involved in token refresh. The `-n` option is the short form of `--line-number`; it adds the source line number to each match.

Without `-n`, a non-interactive search can show the file and matching text:

```console
$ rg "refresh_access_token" src-tauri/src
src-tauri/src/oauth.rs:pub fn refresh_access_token(
src-tauri/src/service.rs:use crate::oauth::{refresh_access_token, GoogleTokens};
```

With `-n`, the visible line numbers make navigation precise:

```console
$ rg -n "refresh_access_token" src-tauri/src
src-tauri/src/oauth.rs:138:pub fn refresh_access_token(
src-tauri/src/service.rs:206:            let refreshed = refresh_access_token(&tokens, socks5_proxy.as_ref())?;
```

Successful output is a short list of relevant files and line numbers. A common mistake is searching for only the Chinese UI message and stopping there; always follow the function calls that create the message.

### `cargo test --no-default-features --lib`

Cargo is Rust's dependency manager and build tool. `Cargo.toml` in `src-tauri` describes the Rust package and its dependencies. The `--no-default-features` option disables the package's default `desktop` feature, and `--lib` tests only the library target. This lets the platform-independent backend tests run in a Linux environment that does not have the desktop D-Bus development packages. D-Bus is a Linux message system used by desktop applications. `pkg-config` is a separate host tool that tells a compiler where native system libraries are installed; its name has no useful long-form flag expansion.

Without these options, Cargo tries to build desktop integrations and stops before the project tests:

```console
$ cargo test
error: failed to run custom build command for `libdbus-sys v0.2.7`
pkg_config failed: the pkg-config command could not be found
```

With both options, the backend library tests run:

```console
$ cargo test --no-default-features --lib
running 33 tests
test result: ok. 33 passed; 0 failed
```

`--no-default-features` changes which optional integrations are compiled. `--lib` changes which project target is tested. A common mistake is treating this as proof that the complete desktop application was linked; it verifies the shared backend logic, not the host's missing desktop libraries.

### `npm run test:all`

NPM is the Node Package Manager. The root `package.json` file defines reusable scripts for the React frontend and Rust backend. The `test:all` script runs frontend tests, a TypeScript production build, Rust formatting and lint checks, and Rust library tests.

```console
$ npm run test:all
Test Files  1 passed (1)
Tests  13 passed (13)
test result: ok. 33 passed; 0 failed
```

There are no command-line flags in this command. Successful output must include both the frontend result and the Rust result; reading only the first `passed` line can hide a later failure.

### `cargo check --all-targets`

`cargo check` type-checks Rust code without producing the final executable. The `--all-targets` option asks Cargo to check the library, executable, tests, and other declared targets.

Without the option, the default desktop target still reaches the missing host dependency:

```console
$ cargo check
error: failed to run custom build command for `libdbus-sys v0.2.7`
pkg_config failed: the pkg-config command could not be found
```

With `--all-targets`, this environment reaches the same dependency before it can check the additional targets:

```console
$ cargo check --all-targets
error: failed to run custom build command for `libdbus-sys v0.2.7`
pkg_config failed: the pkg-config command could not be found
```

The identical visible result is important: it is an environment limitation, not evidence of a new Rust error. On a configured desktop build machine, `--all-targets` provides broader coverage than plain `cargo check`.

## Code Walkthrough

### `src-tauri/src/error.rs`

This file defines the backend error types. The new `OAuthRefreshErrorKind` separates network errors, temporary service errors, authorization failures, and invalid responses. Its `is_retryable` method keeps the retry policy next to the error category instead of scattering string comparisons through the worker.

Avoid adding tokens or request bodies to error values. Errors can reach the interface or logs.

### `src-tauri/src/oauth.rs`

This file sends HTTP requests to Google's token service. HTTP means Hypertext Transfer Protocol, the request-response protocol used by web services. SOCKS5 means version 5 of the SOCKS proxy protocol; it can carry the connection through a local proxy. The refresh path now maps connection failures and Google HTTP responses into structured error kinds.

The tests start a tiny local HTTP server. It behaves like Google's endpoint but uses obviously fake credentials. This makes success, HTTP 400, HTTP 503, unreachable-server, and malformed-response cases deterministic and safe for continuous integration, commonly shortened to CI.

### `src-tauri/src/worker.rs`

The worker is the long-running backend loop for one email account. Retryable refresh failures keep the account in `Reconnecting` and use the existing exponential backoff. Exponential backoff means each repeated attempt waits longer, up to a limit, so a broken service is not flooded with requests. IMAP means Internet Message Access Protocol; this is the protocol the worker uses to watch the mailbox after it has a valid token.

An authorization failure changes the account to `NeedsReauth`. An unrelated local configuration failure changes it to `Error`. The interface receives a safe detail such as the HTTP status or configured SOCKS5 endpoint.

IMAP failures use a separate retry delay from token failures. The IMAP delay is capped at 30 seconds and the status includes both a sanitized reason and the next retry time. Status writes check the worker registry while holding its lock, so a replaced worker cannot overwrite the new worker's state.

### `src-tauri/src/providers.rs`

This file implements the IMAP connection. TCP means Transmission Control Protocol, the reliable network connection beneath TLS and IMAP. TLS means Transport Layer Security, which encrypts the connection.

The direct and SOCKS5 paths now use explicit timeouts. The SOCKS5 handshake is implemented on top of the already time-bounded TCP stream, so connecting to the local proxy, negotiating the target hostname, performing TLS, and reading IMAP data cannot wait indefinitely. Errors add the failing stage without including credentials.

### `src/App.tsx`, `src/lib/api.ts`, and `src-tauri/src/app.rs`

The React frontend is the interface rendered in the desktop window. An API command is the named operation it invokes in the Rust backend. Reconnecting Gmail cards now provide an `Immediately reconnect` action that calls a dedicated backend command. It replaces the worker without rewriting network settings.

### `docs/manual-acceptance.md`

Automated tests use fake services, so the manual checklist includes a 70-minute Gmail run. That duration crosses the normal access-token lifetime and exercises the real Google, proxy, keychain, and IMAP integration. It also checks automatic recovery within 30 seconds and the separate immediate-reconnect action.

In real projects, teams use both layers: deterministic CI tests for every commit and a smaller manual or staging test against the real provider before release.

## Debug Notes

### Symptom

After a longer run, Gmail displayed a reconnect message that always claimed the current network could not refresh the Google token. In another case, an IMAP connection failure remained visible until the user resaved unchanged Gmail network settings.

### Root Cause

The access-token expiration correctly activated the refresh path. The first defect was that the worker discarded the original error and treated nearly every error not containing one of four strings as a network failure. Existing tests checked only a SOCKS5 handshake and a few strings; they did not execute a complete refresh request and response.

The IMAP worker also discarded connection details, allowed retry delay to grow to five minutes, and had no independent reconnect action. Its TCP and SOCKS5 operations did not apply explicit timeouts. Replacing a worker did not stop an old in-flight operation from publishing one last stale status.

### Investigation Path

1. Search for the exact interface message.
2. Follow `run_worker` into `resolve_credential` and then `refresh_access_token`.
3. Confirm that expiration is checked before refresh and that the configured Gmail proxy is passed to the HTTP client.
4. Review tests and identify the missing end-to-end refresh cases.
5. Replace string guessing with structured error kinds.
6. Add local token-server tests and run the complete project test script.
7. Trace the network-settings save command and confirm that its successful side effect was worker replacement.
8. Add bounded TCP and SOCKS5 operations, cap IMAP retry delay, and guard status events by current worker registration.
9. Add an explicit reconnect command and interface action.

### Fix

The refresh layer owns refresh-error classification. The worker consumes that classification and selects the correct state. User-visible details contain diagnostic categories, proxy host and port, HTTP status, and Google error code, but never request form fields or token values.

The IMAP layer now bounds connection and input/output operations, preserves sanitized failure stages, retries within 30 seconds, and rejects status updates from replaced workers. Users can request an immediate reconnect without pretending to change the network configuration.

### Verification

- Frontend: 13 tests passed.
- Rust backend: 33 tests passed.
- TypeScript and Vite production build passed.
- Rust formatting and Clippy lint checks passed with warnings treated as errors.
- Full desktop target checking could not finish in this Linux environment because `pkg-config` and the DBus development package are absent.
- A real 70-minute Gmail run remains a manual release check because it requires a real Google account and local network setup.

### Next Time Checklist

- Note how long the application ran before the symptom appeared.
- Determine whether the failure begins near credential expiration.
- Preserve the original error category without exposing secrets.
- Separate retryable failures from user-action failures.
- Test success, rejection, temporary failure, malformed data, and no connection.
- Verify direct and proxy routes independently.
- Bound connection, read, and write operations with explicit timeouts.
- Ensure a replaced background worker cannot publish stale state.
- Run fake-service tests first, then a real-provider acceptance test.

## Common Mistakes

- Do not print OAuth tokens, client secrets, passwords, or complete request forms.
- Do not classify failures by translated display text.
- Do not assume a working IMAP connection proves the Google HTTPS token endpoint is reachable.
- Do not use a settings-save action as the only way to restart a background worker.
- Do not let old and replacement workers publish status without a generation check.
- Do not make a permanent authorization failure retry forever.
- Do not derive `Debug` for a token container merely to make a test assertion convenient; a failed assertion could print the secrets.
- Do not treat platform-independent tests as a substitute for a desktop build on the release operating system.

## Mini Example

The core decision can be understood as this simplified pseudocode:

```text
if refresh result is a new token:
    save it and continue monitoring
else if failure is network, HTTP 503, or invalid temporary response:
    show a specific reconnect reason and retry with backoff
else if failure is invalid_grant:
    ask the user to sign in again
else:
    show a local application error
```

This pattern is useful for any integration with a short-lived credential, not only Gmail.
