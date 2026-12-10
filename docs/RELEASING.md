# MoonDesk automated releases

MoonDesk releases are built and published by `.github/workflows/release.yml`.

## Release boundary: merge first, release second

The release workflow listens to `push` events on `main` because npm Trusted Publishing currently works reliably with the GitHub `push` OIDC identity and has an upstream failure mode with `pull_request_target`.

A `push` event by itself is **not** enough to release. The first job is a read-only gate that:

1. verifies the event is a push to `refs/heads/main`;
2. verifies the checked-out SHA is the current `origin/main` head;
3. asks GitHub which pull request is associated with that exact commit;
4. requires exactly one closed PR whose `merged_at` is set, whose base is `main`, and whose `merge_commit_sha` is exactly the pushed SHA;
5. fetches that exact PR and requires one valid `## Changelog` section with release-note-quality bullets, or exactly `No user-visible changelog.` for an internal-only change;
6. reads the release bump label from that merged PR.

If a commit was pushed directly to `main`, is a release-bot version commit, or has already been superseded by a newer `main`, the gate reports `should_release=false` and every mutation/build/publish job is skipped. Opening, updating, approving, or otherwise reviewing a PR never invokes the Release workflow itself; normal code validation is handled by `.github/workflows/ci.yml`, while `.github/workflows/pr-metadata.yml` validates the PR changelog whenever a ready-for-review PR is opened, synchronized, reopened, marked ready, or its description is edited.

`release.yml` also exposes one deliberately constrained `workflow_dispatch` operation named `publish-tag`. It cannot create a version, candidate, tag, or GitHub Release. It only publishes an already-existing verified `vX.Y.Z` tag to npm, and exists so the parent merge-triggered release can publish from the tag's real GitHub ref/SHA for correct npm provenance and so the same immutable tag can be retried after a registry outage. Before npm publication, it independently requires a successful Pages deployment identified by that exact tag and commit.

GitHub does not recursively trigger normal `push` workflows for commits pushed with the repository `GITHUB_TOKEN`, and the merged-PR gate is an additional backstop if that platform behavior ever changes or a release commit is pushed by some other credential.

## Pipeline

After the merged-PR gate succeeds, the pipeline runs in this order:

1. **npm OIDC preflight** — before creating a candidate branch, tag, GitHub Release, or npm version, a minimal job with only `id-token: write` asks GitHub for an OIDC identity and exchanges it with npm's Trusted Publishing endpoint for `moondesk`. The short-lived npm token is validated and immediately discarded. If npm does not trust this workflow identity, release mutation never begins.
2. **Merged-source validation**  - formatting, Clippy, Rust tests, PR-changelog parser/tests, npm runtime tests, Worker Companion syntax/tests, metadata, and package contents are checked on the exact merged SHA.
3. **Previous-gap repair**  - before planning the newly merged PR, the workflow deploys and verifies the website for an eligible GitHub-only release missing from npm, then repairs the package by publishing the existing immutable tag.
4. **Release planning**  - a merged PR's optional release label selects patch/minor/major, otherwise conventional commits select the bump.
5. **Versioned candidate**  - `package.json`, `Cargo.toml`, the root MoonDesk entry in `Cargo.lock`, and Worker Companion `manifest.json` are versioned together, `site/assets/changelog.json` is updated from the validated PR changelog sections, and that set is committed to a temporary release-candidate branch.
6. **Five-platform matrix + companion package**  - five native platforms are built and tested while Worker Companion checks and ZIP packaging run separately. Linux GLIBC compatibility, Windows config migration/reset regressions, binary smoke tests, and artifact checks remain enforced.
7. **Refs + GitHub Release**  - `main` must still equal the original merged SHA. The workflow then advances `main` to the tested version commit, tags the release, publishes all five binaries and the Worker Companion ZIP with SHA-256 verification, and renders release notes from all validated merged PR `## Changelog` sections since the previous release tag. Published notes are checked against the rendered version before npm publication. The release then dispatches Pages from `main`, pins the tested release tag and commit, and waits for the website deployment to succeed before publishing npm.

8. **Tag-context npm publish** — after the GitHub Release is verified, the parent run internally dispatches the same `release.yml` at the immutable tag and waits. That child run has no release-creation permissions; it verifies the tag/release/assets again, requires successful Pages deployment evidence for the exact tag and commit, performs a tag-context OIDC exchange, publishes with explicit provenance, and confirms the immutable version appears in the registry.
9. **Provenance + fresh-install E2E** — the tag-context run decodes npm's published SLSA attestation and requires its source ref/commit to equal the exact `refs/tags/vX.Y.Z` and tag commit. It then installs the package with lifecycle scripts disabled, bootstraps the GitHub Release binary, compares its SHA-256 with `SHA256SUMS`, and successfully exports ClippyMoon.
10. **Cleanup** — the temporary candidate branch is removed only after the complete GitHub, website, and npm release path succeeds; failed release attempts retain the candidate so GitHub's rerun flow can reuse the exact tested commit.

## Changelog source

MoonDesk deliberately does not maintain a second root `CHANGELOG.md`. Each validated merged PR's `## Changelog` section is a canonical user-facing changelog source. A release aggregates all merged PRs included since the previous release tag so a delayed or interrupted release does not omit earlier changes. The GitHub Release body is the rendered distribution artifact generated from that source and rewritten from it during release recovery; the npm updater reads those release notes directly. The same validated PR sections are classified into Added / Improved / Fixed and written to `site/assets/changelog.json` on the version commit so the GitHub Pages changelog stays in lockstep. After the GitHub Release is verified, the release job dispatches `.github/workflows/pages.yml` from `main` with the immutable release tag and its exact tested commit (`workflow_dispatch` is the GITHUB_TOKEN-safe path; a token push or `release` event would not start another workflow). This preserves the `github-pages` environment's main-only deployment policy. Pages verifies the tag, its ancestry on `main`, the published GitHub Release, and the package version before uploading the tagged site. The parent release waits for that exact deployment run and fails if it fails. Direct edits to `site/` on `main` still deploy from the Pages workflow's `push` trigger. Every ready-for-review PR must therefore contain exactly one `## Changelog` section with at least one Markdown bullet, or exactly `No user-visible changelog.` when the change is genuinely internal-only. The lightweight PR metadata workflow validates that description as it changes, and the merge-triggered release gate validates and fingerprints the exact merged PR metadata before any release mutation. The release job refuses publication if that release-facing PR metadata changes while the matrix is building, renders the validated section into the GitHub Release together with the PR/contributor and previous-tag comparison link, then verifies GitHub stored the expected body before npm publication continues. For structured releases, the terminal updater displays only the top-level bullets inside `## Changelog`; older GitHub-generated release notes continue through the legacy normalizer so skipped-version upgrades remain backward-compatible.

## Version selection

The first release uses the version already present in both `package.json` and `Cargo.toml`.

After a release tag exists, automatic releases inspect commits since the latest `vX.Y.Z` tag:

- a conventional breaking commit (`feat!:` / `fix!:` / `BREAKING CHANGE:`) -> major;
- `feat:` -> minor;
- everything else -> patch.

A merged PR may explicitly choose the bump by carrying exactly one of these labels before merge:

- `release:patch`
- `release:minor`
- `release:major`

Conflicting bump labels fail at the read-only merge gate before OIDC, builds, or repository mutation.

`package.json`, `Cargo.toml`, the root `moondesk` entry in `Cargo.lock`, and `extensions/moondesk-worker-companion/manifest.json` stay on the same release version. The Rust binary embeds `CARGO_PKG_VERSION`, and the bundled/GitHub companion package is built from the same versioned candidate/tag rather than from an unversioned source tree.

## Interrupted-release recovery

The v0.15.1 history recovery is a one-time exception for the exact pre-existing first-parent commit sequence ending at `1cbaa18`. It is restricted to the original repository and immutable v0.15.1 tag. The following documentation PR is still audited normally, and the next merged PR must explicitly acknowledge that exact historical range and provide user-facing changelog entries for it. The recovery evidence participates in the release metadata fingerprint. Unknown commits, a changed tag, missing acknowledgement, or a non-merged PR still fail the audit. All build, asset, npm trusted-publishing and provenance checks remain mandatory; subsequent releases use normal PR history validation.

The pipeline is intentionally state-aware because Git refs, GitHub Releases, and npm cannot be updated atomically as one transaction.

If a modern MoonDesk tag already exists at the manifest version, is an ancestor of `main`, contains the lifecycle-script-free npm bootstrap, and that exact version is missing from npm, the next verified merged-PR release repairs that npm gap **before** planning the newly merged PR. The current-main repair coordinator first dispatches and verifies Pages for that exact tag and commit, including when the older tag's immutable workflow predates the website gate. It then dispatches `release.yml` with `--ref vX.Y.Z`, waits for that child run, and only continues when npm publication, provenance verification, and the fresh-install E2E all pass. Publishing from the actual tag context is important: npm provenance records GitHub's triggering ref/SHA, so merely checking out an older tag inside a newer `main` run would create misleading provenance.

Older partial tags that predate `npm/install-binary.js` are deliberately not backfilled to npm because those packages relied on lifecycle `postinstall`. A later release gets a new version instead of rewriting the old public tag or publishing an obsolete installation model.

If `main` advances while a normal release matrix is building, the older release refuses to overwrite it. The newer queued `main` push can release the combined source instead.

If a matrix build fails, no new tag, GitHub Release, or npm version is created.

If GitHub Release creation succeeds but npm later encounters a transient problem, rerunning the failed npm job is the fastest recovery. npm can acknowledge a successful publish before the registry version and provenance endpoints become queryable, so the tag-context publisher allows up to five minutes for registry-version visibility and then up to five minutes for provenance/signature visibility (roughly ten minutes of propagation waiting in the worst case) before failing. If recovery is not done before another PR merges, the next release automatically repairs the missing modern npm version first and then continues with the newly merged release. npm versions are always checked before publishing, so repair is idempotent rather than attempting to republish an immutable version.

For a direct `publish-tag` retry using this workflow, first dispatch `pages.yml` from `main` with the tag as `release_tag`, its exact commit as `release_sha`, and a unique `dispatch_nonce`; wait for success before retrying publication. The publisher uses read-only Actions access to require a successful Pages dispatch whose run identity contains both the tag and commit. A generic main-site deployment, an incomplete/failed run, or a different commit is not accepted. If no matching run is available in recent history, deploy the verified tagged site again. Older published tags retain their original immutable workflow definitions; the current-main automatic repair path performs its website gate before dispatching those older workflows.

## npm Trusted Publishing

`moondesk` is published through npm Trusted Publishing using GitHub Actions OIDC. No long-lived npm publishing token is injected into the workflow.

The npm Trusted Publisher should be configured as:

- publisher: **GitHub Actions**;
- organization/user: `Shattermoon`;
- repository: `moondesk`;
- workflow filename: `release.yml`;
- environment: blank (unless both npm and this workflow are intentionally changed to the same GitHub Environment later);
- allowed action: `npm publish`.

The release uses a GitHub-hosted runner, Node 24, a pinned npm 12 CLI, `id-token: write`, and a clean npmrc containing only the npm registry and provenance setting. It deliberately does **not** use `actions/setup-node`'s `registry-url` option in the publish job, because that option can write an empty `_authToken=${NODE_AUTH_TOKEN}` placeholder that interferes with OIDC in some npm/setup-node combinations.

The early preflight uses `.github/scripts/npm-oidc-preflight.mjs` to perform the same GitHub-OIDC -> npm token exchange that `npm publish` relies on without placing either bearer token in a child-process command line. This catches Trusted Publisher configuration failures before irreversible release mutation. The tag-context publisher repeats the same preflight after the tag exists, so the exact publishing identity is also checked before npm mutation.

Trusted Publishing automatically supports provenance; MoonDesk additionally requests `--provenance` explicitly so loss of provenance is treated as a release failure rather than silently degrading the supply-chain guarantee.

The obsolete GitHub Actions `NPM_TOKEN` secret has been removed. Any old npm access token that was used only to bootstrap publishing should also be revoked in npm account settings.

## npm 12 and native binary installation

MoonDesk no longer uses `preinstall`, `install`, or `postinstall` lifecycle scripts. npm 12 blocks dependency install scripts by default, so relying on `postinstall` would make a normal `npm install -g moondesk` incomplete unless the user explicitly approved scripts.

The npm package exposes one `moondesk` JS wrapper plus `npm/install-binary.js`, the update runtime, and the packaged browser skill. Browser scripting is part of the same CLI under `moondesk browser ...`; there is no second browser executable. On first CLI invocation it:

1. chooses the platform/architecture-specific release asset;
2. downloads `SHA256SUMS` and the matching native binary over HTTPS;
3. enforces download-size limits;
4. verifies SHA-256 before installation;
5. writes through a lock and temporary files so concurrent first launches cannot leave a partial binary;
6. stores the binary and its checksum in a versioned user cache under `~/.moondesk/npm-bin/vX.Y.Z/<platform-arch>/`;
7. records checksum/size/mtime/ctime metadata after verification so normal launches can take a fast metadata path instead of hashing the whole native executable every time; if those attributes change or metadata is missing, MoonDesk falls back to a full SHA-256 verification before launch.

Keeping the native executable outside npm's `node_modules` also avoids the common Windows failure where `npm update -g` cannot replace/delete an `.exe` that is still running from inside the package directory.

After an in-app npm update succeeds, the launcher reloads MoonDesk's package-local CommonJS modules and re-enters the newly installed wrapper **inside the existing Node process**. Do not replace this with `spawn(node, [wrapper])` followed by waiting for that child: every update performed in one terminal session would leave the previous wrapper alive as an ancestor, producing `node -> node -> ... -> moondesk` chains and unnecessary process/terminal ownership complexity. The handoff must preserve the original arguments, working directory, environment, logger, signal/exit result, and updated module code while keeping a single launcher process.

## Windows binary trust and code signing

MoonDesk's Windows release executable is currently unsigned. The published SHA-256 checksum identifies the expected native executable bytes. npm provenance identifies the npm package's source, build, and publisher, but it does not attest the separately downloaded native executable. These controls do not give Windows a durable publisher identity or transfer reputation between newly compiled executable hashes.

Every Windows release candidate is scanned by Microsoft Defender **after** the normal release smoke test and **before** it is uploaded as a build artifact. PR CI exercises the same `.github/scripts/windows-release-security.ps1` gate against an optimized Windows binary. The custom scan uses `-DisableRemediation`, which scans files even when hosted-runner paths are excluded and reports detections without automatically modifying the candidate. It does not change machine-wide Defender settings. A nonzero result, a skipped scan, or missing completion evidence fails the gate.

After successful verification, the gate records the candidate commit, SHA-256, file size, Authenticode status, available Defender engine/signature versions, and the confirmed scan result as a retained `windows-release-security` CI artifact. It also re-hashes the executable after the scan and fails if it disappears or its bytes change. This is a release gate, not a substitute for code signing: a clean scan only describes the security intelligence on that runner at that moment.

If Windows Security or another endpoint product flags a published MoonDesk executable, first verify the exact release SHA-256, update security intelligence, and submit a suspected false positive to the vendor. Do not work around a detection by disabling endpoint protection or recommending broad exclusions.

The durable distribution improvement is Authenticode signing with one consistent certificate identity. When signing is introduced, preserve these release invariants:

1. build and smoke-test the unsigned Windows candidate on the normal GitHub-hosted Windows job;
2. submit that exact build artifact to the configured trusted signing service;
3. require the returned Windows executable to have a valid Authenticode signature from the expected publisher;
4. run the Windows help/export smoke test again against the **signed** executable so the final bytes are tested before release;
5. generate `SHA256SUMS` from the **signed and smoke-tested** executable, not the pre-signing bytes;
6. publish only that signed Windows executable to the GitHub Release and npm bootstrap path;
7. keep signing credentials/identity isolated from build jobs and preserve origin verification so arbitrary binaries cannot be signed.

Microsoft Artifact Signing and SignPath's open-source signing program both support GitHub Actions integrations. Enabling either requires external identity/certificate setup and should be completed as a dedicated security change rather than adding dormant credentials or an unverified signing step to the release workflow.

## CI vs Release

`.github/workflows/ci.yml` is the review-time workflow. It runs Rust validation plus npm wrapper/installer unit tests and package checks. It never gets npm OIDC publishing permission.

`.github/workflows/release.yml` is the post-merge workflow. Its privileged capabilities are split by job:

- the merge gate is read-only;
- the npm preflight has only `contents: read` plus `id-token: write` and executes the small OIDC preflight helper from the already-merged SHA;
- the previous-gap repair coordinator has `contents: read` plus `actions: write` so it can deploy the verified website and dispatch/wait for a tag-context repair run; it has no npm OIDC identity;
- build jobs have no publishing identity and no repository write permission;
- the Git/tag/Release job has `contents: write` plus `actions: write` so it can create the immutable release and dispatch/wait for the constrained tag-context publisher, but it has no npm OIDC permission;
- the tag-context npm publisher has `id-token: write`, `contents: read`, and `actions: read` to verify the exact website deployment, with no repository, workflow, or release write permission.

This separation reduces the blast radius of any single job and prevents build/test code from sharing a runner with the npm publishing identity.
