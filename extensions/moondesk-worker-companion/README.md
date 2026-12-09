# MoonDesk Worker Companion (Experimental)

This unpacked Chromium extension is the browser-side transport for MoonDesk Workers V1 and the opt-in `user_browser_*` tools that control exact tabs in the user's existing Chromium browser.

It intentionally owns only a small surface:

- automatically discover and pair with the local MoonDesk companion bridge on loopback ports 47650-47654;
- keep multiple browser installations paired independently instead of making one browser take over another;
- use Chromium's `debugger` permission only for explicit `user_browser_*` control of exact eligible tabs, with per-conversation ownership, non-replayed input, navigation-invalidated page references, and an animated multicolor four-edge/four-corner glow while control is attached; MoonDesk temporarily hides only that indicator while capturing a screenshot so model-visible pixels stay clean;
- protect every HTTPS tab on `chatgpt.com` and `chat.openai.com` from all user-browser observation and interaction; if an already-controlled tab reaches either protected host, MoonDesk retires the attachment without closing the tab or turning the browser profile into MoonDesk's managed `browser_*` runtime;
- report only bounded routing presence for open ChatGPT conversations (exact conversation ID, optional exact Project ID, active/focused state);
- redeem durable managed-chat launch commands for the browser that owns the exact Core or durable worker thread;
- process up to four fresh worker launches concurrently while tracking failures independently; MoonDesk recommends 1-4 workers for normal use because higher totals can hit ChatGPT/provider rate limits, especially alongside other active conversations;
- open/recover a worker ChatGPT tab;
- publish tab closure quickly so MoonDesk can mark a running worker as `detached`/no-tab without treating browser disappearance as task completion; the same durable worker can still report/finish server-side and reattaches when its exact conversation page returns;
- create every fresh worker as an ordinary ChatGPT conversation, regardless of the Core's Project membership;
- select and read back the requested model + reasoning effort;
- insert the worker bootstrap and click Send once;
- recover restored application-owned worker drafts using a bounded account- and conversation-scoped fingerprint journal; preserve unknown drafts, user edits and attachments, and never retry an uncertain Send;
- reconcile ambiguous sends by looking for the durable task marker, never by blindly clicking Send again;
- never expose failed worker launches as delayed manual replay buttons; proven pre-Send fresh-launch failures automatically free their worker slot, while failed durable-worker wakes return that worker to idle;
- provide an explicit **Clear workers** reset for the current Core that removes idle/retired and proven pre-Send-failed MoonDesk worker history/bindings without deleting ChatGPT conversations, while refusing active or ambiguous work.

It does **not** match ChatGPT Projects, MoonDesk workspaces, connectors, or local folders by display name. Browser-Core workspace authority remains the exact workspace connector route / WorkspaceId; local Codex Workers use the installation-wide generalized Worker connector, whose one-time claim resolves the exact WorkspaceId and binds that Worker conversation durably. User-browser control is **not PC control**: it cannot operate arbitrary desktop applications or silently turn the user's personal browser profile into MoonDesk's managed browser session. It also does **not** record transcripts, spawn nested workers, mirror agent state, or use any MCP URL as a browser-extension authentication credential.

## Distribution

MoonDesk distributes the Worker Companion as an **optional** local unpacked extension. The native MoonDesk binary embeds these runtime files and synchronizes the stable `~/.moondesk/worker-companion` folder every time MoonDesk starts. Production setup enables browser Developer mode once and loads that folder with **Load unpacked**; there is no separate companion-update action after later MoonDesk upgrades. Release-version and runtime-revision checks in the local bridge handshake let an already-loaded extension self-reload once when MoonDesk has synchronized newer files, with manual Reload reserved as a recovery fallback if Chromium refuses the self-reload. Normal MoonDesk does not require the extension. GitHub Releases also include the exact checksummed `moondesk-worker-companion.zip` as a beta/recovery fallback. Distribution and onboarding requirements are tracked in [`docs/WORKER_COMPANION_DISTRIBUTION.md`](../../docs/WORKER_COMPANION_DISTRIBUTION.md).

## Local install

The steps below are for experimental/developer builds only.

1. Build/run the matching experimental MoonDesk branch.
2. Open `chrome://extensions` (or `edge://extensions`), enable Developer mode, and choose **Load unpacked**.
3. Select `extensions/moondesk-worker-companion`.
4. Open the extension popup. A direct source checkout intentionally has no MoonDesk-private bootstrap capability, so open **Advanced → Manual Repair**, copy the current **Manual repair code** from **MoonDesk Settings → Workers**, paste it once, and pair this browser. Automatic pairing is reserved for the recommended stable companion folder prepared by the running MoonDesk binary. Manual Repair is also the recovery path when an existing installation's stored credential can no longer be accepted.
5. Open the ChatGPT conversation you want to use as the Core. No Project/workspace binding step is required.
6. Open the popup and use **Refresh models** when you want to inspect available ChatGPT models and reasoning efforts. This explicit action opens a temporary background ChatGPT tab, then closes it. Browser startup, idle polling, and ordinary ChatGPT tabs never trigger model discovery. Choose a confirmed model and reasoning effort, then save the worker profile. Workers default to a limit of **2 concurrent workers per Core**; the popup's **Worker Limit** setting can save a limit from **1 to 8**. Launching and waking workers count toward the limit. Lowering it lets existing work finish and blocks new work until capacity is available; idle saved worker conversations do not consume concurrent capacity. Discovery reads ChatGPT's provider-owned picker state and supports the current effort lanes (`Instant`, `Minimal`, `Low`, `Medium`, `High`, `Extra High`, `Max`, `Ultra`, and `Pro`) when the account offers them. Existing `Extra High` profiles remain compatible with the provider's `xhigh`/`max` migration.

The user-browser CDP executor and isolated-world page helper include portions derived from the MIT-licensed Chat On Steroids project. The required copyright and MIT permission notice ships with the unpacked/release Companion as `THIRD_PARTY_NOTICES.txt`.

Workers V1 deliberately keeps fresh placement simple: every fresh worker starts as an ordinary ChatGPT conversation, even when the Core is inside a ChatGPT Project. Core Project metadata is used only for exact Core routing/diagnostics; MoonDesk never clones the Core conversation as a worker bootstrap. Later tasks for the same durable worker reuse its exact confirmed worker conversation, including legacy worker conversations that were previously created inside a Project.

Multiple Chromium browser installations can remain paired at once. Fresh workers are routed to the browser that positively observes the exact Core conversation; once a worker thread exists, reuse stays pinned to the browser that owns that exact worker thread unless a safe recovery path is established. A running worker whose tab is closed remains running with `attachmentState: detached`; MoonDesk does not automatically declare it idle from silence alone because Workers V1 does not yet carry the turn/request-level provenance needed to distinguish a late old-turn call from a new assignment safely.

### Draft recovery and validation

The Companion keeps at most 48 SHA-256 ownership receipts for seven days in its own browser-profile storage. Receipts contain an account fingerprint, a fresh-chat or exact-conversation scope, a prompt fingerprint, an ownership epoch and a timestamp, not the raw prompt. Recovery requires a matching receipt and epoch, an unchanged editor and no attachments; one recognized Markdown escape layer can be reversed for matching without collapsing whitespace. Trusted user interaction invalidates receipts for that route across tabs (conservatively across accounts in the same browser profile), with a persistent page-storage epoch as a deny-only fence against delayed revocation. The page-storage value alone never grants ownership. Unrecognized or expired drafts, legacy receipts without an epoch, and drafts whose page storage was cleared remain protected and may require manual review.

For a native Chromium regression smoke using an isolated profile and a synthetic local composer:

```powershell
node extensions/moondesk-worker-companion/prompt-insert-browser-smoke.js "C:/Program Files/Google/Chrome/Application/chrome.exe"
```

This checks browser-native insertion, restored draft replacement after navigation, attachment and foreign-draft preservation, trusted edits and one Send click. It does not replace signed-in worker lifecycle validation.

Workers remain experimental until the signed-in normal-chat connector/tool-context and multi-browser browser-E2E matrix pass.
