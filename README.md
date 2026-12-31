# covsnap

Collect Istanbul coverage snapshots from a running app over HTTP. The runner decides *when* to take a snapshot; the app reads its own in-memory counters and submits them. `covsnap` acknowledges success only after the JSON file is saved. It does not instrument apps, reset or merge counters, or generate reports.

## Install

Once published, install the native CLI from npm as a development dependency. No Rust compiler or `postinstall` download is required. Leave npm's optional dependencies enabled so it can install the right binary.

```sh
npm install --save-dev @canyonjs/covsnap
npx covsnap --version
# With pnpm: pnpm add -D @canyonjs/covsnap && pnpm exec covsnap --version
```

Without Node, download the matching binary archive and verify its checksum from [GitHub Releases](https://github.com/canyon-project/covsnap/releases). The initial targets are macOS and Linux (glibc 2.35 or newer, not Alpine/musl) on x64 and arm64. Homebrew and APT repositories are not configured.

From this checkout, use a current stable Rust toolchain:

```sh
cargo install --locked --path .
```

## Take a snapshot

In the runner, start the collector before the app:

```sh
covsnap serve --listen 127.0.0.1:17345 \
  --control-listen 127.0.0.1:17346 --output-dir .canyon_output
```

Launch an instrumented app with a [compatible client](https://github.com/canyon-project/example-midscenejs-react-native/tree/feat/http-coverage-collector/coverage-client), pointing to the **device** port (`17345`). For Android over ADB, run `adb -s "$ANDROID_SERIAL" reverse tcp:17345 tcp:17345`, then have the app use `http://127.0.0.1:17345`. An iOS Simulator on the same host can use the host loopback address. Real devices need an appropriate device-reachable test setup; do not expose the collector publicly. This tool does not change an app's network policy.

From another shell, at the point in the test where you want coverage:

```sh
covsnap take --label android-home --timeout 30s
```

`take` prints the absolute saved path on stdout and exits nonzero on error. Wait for it to succeed before closing the app. The timeout is the window for the app to submit valid coverage; an accepted write is allowed to finish. `serve` logs the bound addresses on stderr and shuts down on Ctrl-C or SIGTERM. Both listeners are loopback-only. They are unauthenticated, so use them only in trusted test environments. **Only forward the device port**, never the control port. Use a separate collector and port pair per app instance in parallel tests.

## HTTP interface

Existing app clients can use the device interface unchanged:

| Listener | Method and path | Behavior |
| --- | --- | --- |
| Device | `GET /v1/commands` | Long-polls; returns `200` with `{"requestId":"…","type":"snapshot"}`, or `204` when idle. |
| Device | `POST /v1/snapshots` | Accepts `{"requestId":"…","coverage":{…}}`; `204` means saved or already saved. Unknown or expired IDs return `410`. The body limit is 16 MiB. |
| Control | `GET /healthz` | Returns `204` when ready. |
| Control | `POST /v1/take` | Accepts `{"label":"…","timeoutMs":30000}` and waits for `200` with `{"path":"…"}`. Returns `409` if busy, `504` if the app times out, `422` for invalid coverage, or `500` on a write failure. |

For a shell runner without the CLI client, call the control listener with `curl`:

```sh
curl --fail-with-body --noproxy '*' --silent --show-error \
  -H 'Content-Type: application/json' \
  --data '{"label":"ios-home","timeoutMs":30000}' \
  http://127.0.0.1:17346/v1/take
```

Snapshots contain only the original coverage object (standard Istanbul or the Canyon variant that sends counters and `buildHash` without maps). The output is cumulative if the app is not reset. For `nyc report`, use a snapshot that includes Istanbul maps; a mapless Canyon snapshot alone is not enough.

## Development

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

To check the npm packages without publishing, build for the current machine and run the offline install smoke test:

```sh
cargo build --locked --release
rust_target=$(rustc --version --verbose | grep '^host: ' | cut -d ' ' -f 2)
out=$(mktemp -d)
launcher=$(node npm/package.mjs main "$out")
native=$(node npm/package.mjs platform "$rust_target" target/release/covsnap "$out")
node npm/smoke.mjs "$launcher" "$native"
```

## Release setup

Branch pushes and pull requests run Rust checks plus an offline npm install smoke test. A tag `vX.Y.Z` builds and smoke-tests all four platform packages, publishes them before the npm launcher, and creates a GitHub Release with the standalone archives and `SHA256SUMS`.

1. Use the GitHub repository `canyon-project/covsnap` (a public repository for npm provenance). Restrict who can create `v*` tags, and configure the GitHub Actions environment **`npm`** with the release tag rules and reviewer protection appropriate for the repository.
2. For npm packages that do not yet exist, the release workflow uses the organization Actions secret **`NODE_AUTH_TOKEN`**. Ensure it is available to `canyon-project/covsnap` and holds a granular npm token with permission to create and publish packages in the `@canyonjs` scope, including bypass-2FA for non-interactive publishing. No separate environment secret is needed if the organization secret is already available.
3. After bootstrapping, configure [npm Trusted Publishing](https://docs.npmjs.com/trusted-publishers/) **on all five packages**: `@canyonjs/covsnap` and its four `-{darwin,linux}-{arm64,x64}` packages. Select **GitHub Actions**, owner `canyon-project`, repository `covsnap`, workflow filename `release.yml`, environment `npm`, with permission to publish. npm can then use OIDC; do not revoke a shared organization token that other repositories still use.
4. Keep `Cargo.toml`, `Cargo.lock`, and `npm/package.json` (including the optional dependency versions) in sync. After CI passes on the release commit, create and push the matching tag, for example `v0.1.0`. Subsequent releases use OIDC and do not require a long-lived npm token.

If publishing stops partway through, rerun **failed jobs** to reuse the original build artifacts. The npm job skips an existing version only when its registry integrity matches the original tarball.
