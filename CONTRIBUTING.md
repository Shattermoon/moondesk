# Contributing to MoonDesk

Thanks for contributing to MoonDesk. The project is small enough that focused pull requests, reproducible bug reports, and careful platform-specific fixes have a large impact.

MoonDesk is also unusually sensitive to regressions because it combines a local MCP server, filesystem tools, shell/process management, browser tooling, a terminal UI, multi-workspace routing, and a native-binary npm distribution path. Please prefer small, well-tested changes over broad rewrites unless the rewrite is necessary.

## Before you start

For anything beyond a tiny documentation fix:

1. Check existing issues and pull requests to avoid duplicating work.
2. Keep the change scoped to one problem or feature whenever practical.
3. Preserve existing behavior unless the PR explicitly intends to change it.
4. Add or update tests for behavior that can be tested deterministically.
5. Treat workspace isolation, process cleanup, update logic, and release code as security/reliability-sensitive areas.

Never include a real MoonDesk workspace MCP URL, ngrok authtoken, npm credential, GitHub token, local credential, or other secret in an issue, test fixture, screenshot, commit, or pull request.

## Development requirements

MoonDesk currently requires:

- Rust **1.88 or newer** (`edition = 2024`)
- Node.js **`^20.19.0 || ^22.12.0 || >=23`** for the supported npm wrapper/bootstrap runtime
- Git

For the closest match to CI, use the current stable Rust toolchain with `rustfmt` and `clippy`. CI also checks all targets on the declared Rust 1.88 MSRV and validates the npm runtime at Node 20.19.0, Node 22.12.0, Node 24, and Node 26.

Some optional integration tests require platform-specific software:

- Windows tests may require PowerShell and standard developer tools.
- Prebuilt Linux releases target x64/arm64 glibc systems with glibc 2.34 or newer. The npm bootstrap rejects musl/older-glibc hosts before download, and the release matrix rejects Linux binaries whose GLIBC symbol requirement rises above 2.34.
- Browser tests can use MoonDesk's managed Chrome for Testing runtime. On first browser use MoonDesk downloads the pinned platform artifact, verifies its exact size and SHA-256, records a verified inventory of the installed browser files, installs it atomically into MoonDesk's browser cache, and then revalidates that inventory before reuse so missing or damaged support files trigger reprovisioning.
- Managed `browser_*` control is native Rust CDP: MoonDesk owns Chromium directly, connects to its browser-level DevTools WebSocket, and starts the runtime lazily on the first browser operation rather than during host startup. The optional `user_browser_*` surface is deliberately separate: it uses the locally installed Companion extension plus Chromium's `debugger` API to lease exact tabs from the user's existing browser without turning that profile into MoonDesk's managed browser runtime.
- Running MoonDesk end-to-end through a public MCP endpoint requires ngrok configuration.

## Getting the repository running

Clone the repository and enter it:

```bash
git clone https://github.com/Shattermoon/moondesk.git
cd moondesk
```

Build a development binary:

```bash
cargo build --locked
```

Run MoonDesk from source:

```bash
cargo run --locked
```

You can also exercise the non-interactive ClippyMoon path without starting the TUI:

```bash
cargo run --locked -- clippymoon --help
cargo run --locked -- clippymoon export --seed 0000000000000042 --out ./tmp-clippymoon
```

Remove any generated test/export files before committing.

## Required validation

Before opening or updating a pull request, run the checks that apply to your change. For normal Rust changes, the expected baseline is:

```bash
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo clippy --bin moondesk --locked -- \
  -D warnings \
  -D clippy::unwrap_used \
  -D clippy::expect_used \
  -D clippy::panic \
  -D clippy::unreachable
cargo test --locked
```

On Windows, run the test suite serially to match CI's process-heavy validation:

```powershell
cargo test --locked -- --test-threads 1
```

macOS-specific changes are compiled, linted, tested serially, and release-built on both native CI architectures: Apple Silicon (`macos-15`) and Intel (`macos-15-intel`). Both also run the npm wrapper's Unix signal/descendant cleanup test, the official MCP client compatibility test, native clipboard round trips, and actual managed-Chrome lifecycle, keyboard, and screenshot tests. When you have a physical Mac available, additionally exercise Terminal.app interactively for changes involving terminal profiles, keyboard handling, colors, or TUI cell geometry; hosted runners cannot substitute for a live Terminal.app session.

If your change touches config paths, workspace bootstrap, persistence, or Windows home-directory handling, also run the explicit persistence regressions that CI keeps as a named gate:

```powershell
cargo test --locked state::tests::windows_config_home_prefers_userprofile_over_conflicting_home -- --exact --test-threads 1
cargo test --locked state::tests::legacy_config_migration_is_one_time_and_never_overwrites_canonical_state -- --exact --test-threads 1
cargo test --locked state::tests::migration_commit_never_overwrites_canonical_config_created_during_race -- --exact --test-threads 1
cargo test --locked state::tests::automatic_flush_does_not_resurrect_config_removed_while_running -- --exact --test-threads 1
cargo test --locked state::tests::automatic_flush_commit_does_not_recreate_config_removed_during_race -- --exact --test-threads 1
cargo test --locked state::tests::automatic_flush_does_not_treat_non_file_config_path_as_external_reset -- --exact --test-threads 1
cargo test --locked state::tests::missing_workspace_registry_logs_launch_directory_bootstrap -- --exact --test-threads 1
```

These tests protect the Windows upgrade/reset contract: MoonDesk-owned state uses one canonical profile location; an older conflicting `HOME` config migrates at most once without overriding canonical state; migration preserves the complete existing workspace registry (IDs, names, roots, and connector slugs); a racing canonical creation wins without deleting the legacy source; a completed migration marker prevents stale legacy state from being imported again after a later reset; deleting the live config is not undone even if an automatic save was already staged; and a fresh launch clearly records when workspace #1 was recreated from the launch directory.

If your change touches process execution, Windows environment handling, managed-browser provisioning, or the lazy browser runtime, run the relevant ignored integration smokes when your machine supports them:

```bash
cargo test --locked windows_owned_shell_does_not_share_parent_console_surface -- --ignored
cargo test --locked windows_developer_toolchain_smoke_uses_normal_host_environment -- --ignored
cargo test --locked owned_browser_runtime_is_lazy_and_recovers_after_child_exit -- --ignored --test-threads 1
cargo test --locked owned_browser_keyboard_input_and_native_shortcuts_work -- --ignored --test-threads 1
cargo test --locked windows_browser_presentation_change_requires_confirmation_and_restarts -- --ignored --test-threads 1
cargo test --locked windows_agent_can_request_visible_browser_with_restart_confirmation -- --ignored --test-threads 1
cargo test --locked windows_browser_timeout_cancels_dispatched_mutation -- --ignored --test-threads 1
cargo test --locked windows_host_browser_cli_and_mcp_keep_separate_logical_sessions -- --ignored --test-threads 1
cargo test --locked windows_shared_chromium_isolates_chat_pages_and_workspace_storage -- --ignored --test-threads 1
cargo test --locked windows_dead_browser_clears_stale_trace_lease_before_next_session -- --ignored --test-threads 1
cargo test --locked windows_vanished_trace_page_resets_runtime_before_other_session -- --ignored --test-threads 1
cargo test --locked windows_view_page_returns_native_mcp_image_content -- --ignored --test-threads 1
```

The browser smokes verify that help/configuration does not launch Chromium, the MoonDesk-owned native CDP runtime starts only on first use without a headless startup window/context, the default runtime is headless while still supporting the real rendered-pixel path, and the browser never inherits a personal profile. The shared-routing smoke proves one managed Chromium process can serve multiple workspaces while each workspace gets isolated BrowserContext storage and each MCP conversation gets its own logical tabs; same-workspace conversations share project storage without sharing active-page authority, cross-workspace cookies/storage remain isolated, popup ownership stays with the initiating conversation, and raw CDP target/page IDs cannot be used to cross session boundaries. The host-browser smoke proves `moondesk browser` uses the same Chromium and workspace BrowserContext but a separate local-CLI logical tab session. Owned-child/CDP loss is recovered with a fresh generation, stale or vanished browser-global trace ownership is cleared fail-closed before another session can proceed, a dispatched timed-out mutation cannot continue after MoonDesk returns, responsive viewport emulation works, and `view_page` exercises the actual routed page pixels. Empty-cache browser validation should exercise managed-browser download, exact size/SHA-256 verification, safe extraction, atomic publication, and first launch. Presentation changes are process-global and must never discard a live shared Chromium runtime without explicit user confirmation that all workspace contexts/conversation tabs will be lost. Do not weaken or delete environment-specific tests merely to make them run where their stated prerequisites are missing.

The Windows and both macOS CI jobs run the ignored `clipboard::tests::native_clipboard_roundtrip_preserves_text` test on disposable hosted runners. It exercises the actual `Set-Clipboard`/`Get-Clipboard` or `pbcopy`/`pbpaste` backend with Unicode, combining marks, emoji, mixed line endings, trailing whitespace, replacement text, and an empty selection. The test refuses before reading or writing the clipboard unless both `GITHUB_ACTIONS=true` and `MOONDESK_TEST_NATIVE_CLIPBOARD=1` are set. It replaces clipboard contents and must not be run against a user's desktop. This checks native text transport; interactive terminal rendering and folder-dialog behavior still require desktop validation.

## MCP connection compatibility

The host keeps its `2025-11-25` initialize/initialized protocol and stateless HTTP endpoint. Clients that probe `server/discover` receive the existing method-not-found response and can fall back to initialization. Run the official SDK fixture after server or connection-status changes:

```bash
npm ci --prefix tests/mcp-client --ignore-scripts
cargo test --locked official_mcp_sdk_legacy_clients -- --ignored --test-threads 1
```

This test starts an isolated loopback server and checks explicit legacy mode and automatic discovery fallback against actual tool calls. It uses temporary workspace data and does not contact a live MoonDesk host. The regular Rust suite also checks a single handshake, cached tool traffic, repeated initialization, workspace-scoped readiness, stateless close acknowledgements, reset-generation fencing, and setup-screen rendering. The test dependency is pinned separately from the distributed npm wrapper.

## npm wrapper and distribution checks

If you touch `npm/`, `package.json`, release scripts, update behavior, binary bootstrap logic, or related GitHub Actions, also run:

```bash
node --check .github/scripts/npm-oidc-preflight.mjs
node --check .github/scripts/pr-changelog.mjs
node --check .github/scripts/release-site.mjs
node --check .github/scripts/pr-changelog.test.mjs
node --check .github/scripts/site-changelog.mjs
node --check .github/scripts/site-changelog.test.mjs
node --check .github/scripts/verify-npm-provenance.mjs
node --check npm/moondesk.js
node --check npm/install-binary.js
node --check npm/update-manager.js
node --check .github/scripts/verify-npm-package.mjs
node --check .github/scripts/verify-managed-browser-manifest.mjs
node --test .github/scripts/pr-changelog.test.mjs .github/scripts/release-prs.test.mjs .github/scripts/site-changelog.test.mjs .github/scripts/release-site.test.mjs
node .github/scripts/site-changelog.mjs validate site/assets/changelog.json
node --test npm/install-binary.test.js npm/update-manager.test.js npm/moondesk.test.js
node .github/scripts/verify-managed-browser-manifest.mjs
node .github/scripts/verify-npm-package.mjs
```

For Windows release-verification changes, also run the deterministic scan-result regressions:

```powershell
.\.github\scripts\windows-release-security.test.ps1
```

These tests use synthetic scan results and do not invoke Defender. Windows PR CI additionally builds an optimized native binary and exercises the same actual Defender scan gate used by the release matrix.

MoonDesk intentionally does **not** use npm `preinstall`, `install`, or `postinstall` lifecycle scripts. Do not introduce one without first understanding the npm 12/default-deny installation model documented in [`docs/RELEASING.md`](docs/RELEASING.md).

The npm wrapper downloads the native release binary on first run, verifies it against the release's SHA-256 checksums, and keeps it outside `node_modules`. Changes to that path should preserve atomic installation, checksum verification, concurrency safety, and Windows update behavior.

## Release-build smoke test

For changes that affect startup, rendering/export, dependencies, platform code, packaging, or release behavior, a local release build is strongly recommended:

```bash
cargo build --release --locked
```

Then exercise the built binary's non-interactive path. On Unix-like systems:

```bash
./target/release/moondesk clippymoon --help
```

On Windows:

```powershell
.\target\release\moondesk.exe clippymoon --help
```

## Architecture and safety rules

### Workspace filesystem boundary

Dedicated file tools (`read`, `search`, `write`, `edit`, and `delete`) are workspace-confined. They reject path traversal and filesystem indirection that escapes the registered workspace root.

When changing path handling:

- preserve canonicalization/normalization behavior;
- test nonexistent descendants as well as existing paths;
- consider symlinks on Unix and junction/reparse/short-path aliases on Windows;
- do not replace filesystem-aware checks with lexical string-prefix checks;
- preserve rejection of duplicate and parent/child-overlapping workspace roots.

### Shell commands are intentionally not an OS sandbox

`run_command` and `start_command` execute the user's normal developer shell with the workspace as the working directory. They intentionally inherit the user's normal PATH, home directory, environment, credentials, SDKs, and OS permissions.

Do not describe CWD confinement as an OS sandbox. If a change intends to introduce stronger command isolation, treat that as a separate architectural/security feature and document the compatibility tradeoffs.

### Multi-workspace isolation

A single MoonDesk host can serve multiple workspace endpoints. A change in one workspace must not accidentally expose another workspace's:

- filesystem root;
- secret MCP slug;
- command jobs;
- preserved command output;
- connection/runtime state;
- normal per-workspace quotas/history.

The managed browser runtime is intentionally shared by the host and should remain clearly distinguished from workspace-local state. Keep its MCP surface stable: browser availability or runtime state must not dynamically add/remove raw DevTools tool schemas. `user_browser_*` is a different authority plane and must stay explicit, Companion-backed, exact-conversation-owned, and brokered through browser-incarnation-bound tab handles rather than reusing managed-browser page IDs or treating an extension-attached personal tab as part of a workspace BrowserContext.

### Process lifecycle

Process handling is cross-platform and easy to get subtly wrong. Changes to commands, background jobs, or the lazy browser runtime should account for:

- cancellation before spawn;
- cancellation during execution;
- timeout;
- parent exit with descendants still alive;
- bounded stdout/stderr handling;
- cleanup after errors;
- Windows process trees/Job Objects;
- Unix process groups;
- temporary directory/profile cleanup.

A test that only confirms the immediate shell process exited is not sufficient when the feature can spawn descendants.

### Secrets and logging

Workspace MCP slugs are credentials. Avoid adding logs, health responses, errors, analytics, or UI state that expose secret workspace paths unnecessarily. Tests should use synthetic values.

## Pull request guidelines

A good MoonDesk PR should:

- explain the user-visible problem or goal;
- explain the important implementation choice when it is not obvious;
- include exactly one `## Changelog` section with release-note-quality bullets, or exactly `No user-visible changelog.` for an internal-only change;
- list the validation performed;
- call out platform-specific behavior or untested environments;
- include screenshots/GIFs for meaningful TUI changes when useful;
- avoid unrelated formatting, dependency, or refactor churn;
- leave the working tree free of generated artifacts.

Draft PRs intentionally do not run the normal review CI automatically. Mark the PR ready for review when it is ready for the full checks. Ready-for-review PRs also run a lightweight metadata check that validates the `## Changelog` section, and editing the PR description reruns that check without requiring a code change.

When responding to automated review feedback, verify the finding against the current code before changing anything. Do not apply suggestions mechanically if they would regress existing behavior or conflict with the architecture above.

## Commit messages

MoonDesk uses conventional-style commit subjects. Keep commits concise and consistent with nearby history, for example:

```text
feat: add browser inspection workflow
fix: recover lazy browser sessions after disconnects
ci: add RustSec dependency audit
docs: update contribution guide
```

Common prefixes include `feat:`, `fix:`, `docs:`, `test:`, `refactor:`, `perf:`, `ci:`, and `chore:`.

Breaking conventional commits (`feat!:` / `fix!:` or a `BREAKING CHANGE:` footer) affect automatic release version selection, so use them only for genuinely breaking changes.

## Versioning and releases

Do **not** manually bump `package.json`, `Cargo.toml`, or the root MoonDesk version in `Cargo.lock` in a normal contribution. Do not create a release tag from a feature/fix PR.

MoonDesk's release pipeline runs after a PR is merged to `main`. By default, conventional commits determine the version bump:

- breaking change -> major;
- `feat:` -> minor;
- other changes -> patch.

Maintainers can explicitly override the bump by applying exactly one of:

- `release:patch`
- `release:minor`
- `release:major`

The automated release pipeline validates the merged source and the merged PR's `## Changelog`, creates a versioned candidate, writes `site/assets/changelog.json` from those changelog bullets, builds and smoke-tests all supported release targets, renders the GitHub Release notes from that validated changelog, creates/verifies release assets and checksums, publishes npm through Trusted Publishing/OIDC, verifies provenance, and performs a fresh-install bootstrap test. After the GitHub Release is verified, the release job dispatches Pages from `main` with the verified release tag and commit, preserves the main-only deployment restriction, and waits for the website changelog deployment to succeed. Do not hand-edit the site changelog on a normal feature/fix PR.

See [`docs/RELEASING.md`](docs/RELEASING.md) before modifying release automation.

## Documentation changes

Documentation should describe current behavior, not an implementation plan that has already shipped. When a feature is complete, update the README/user docs and remove obsolete planning material instead of leaving two competing sources of truth.

For command/tool documentation, keep names and argument behavior synchronized with the actual MCP schemas and tests.

## Final checklist

Before requesting review, confirm:

- [ ] The change is scoped and the reason is clear.
- [ ] New/changed behavior has appropriate tests.
- [ ] `cargo fmt --check` passes for Rust changes.
- [ ] Clippy passes with warnings denied for Rust changes.
- [ ] Relevant Rust tests pass.
- [ ] npm wrapper/package tests pass when npm/release code changed.
- [ ] Platform-specific smokes were run where applicable, or the PR states what could not be tested.
- [ ] No secrets, real workspace URLs, generated binaries, temp profiles, or export artifacts were committed.
- [ ] README/docs reflect user-visible changes.
- [ ] The PR has one valid `## Changelog` section, or exactly `No user-visible changelog.` for an internal-only change.
- [ ] Package versions were not manually bumped for a normal PR.

Thanks for helping make MoonDesk safer, more reliable, and easier to use.
