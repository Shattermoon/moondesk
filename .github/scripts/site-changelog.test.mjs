import assert from "node:assert/strict";
import test from "node:test";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

import {
  buildSiteChangelogEntry,
  classifyBullet,
  headlineFromPrTitle,
  parseChangelogBullets,
  summaryFromBullets,
  upsertSiteChangelog,
  validateSiteChangelog,
} from "./site-changelog.mjs";

const script = fileURLToPath(new URL("./site-changelog.mjs", import.meta.url));

const pr = (number, title, bullets) => ({
  number,
  title,
  body: `## Changelog\n\n${bullets}`,
});

test("classifies added, fixed, and remaining bullets as improved", () => {
  assert.equal(classifyBullet("Added a local Codex bridge."), "added");
  assert.equal(classifyBullet("New browser inspection workflow"), "added");
  assert.equal(classifyBullet("Fixed Windows config persistence."), "fixed");
  assert.equal(classifyBullet("The README is easier to scan."), "improved");
});

test("parses markdown bullets and strips links", () => {
  assert.deepEqual(
    parseChangelogBullets("- Fixed [startup](https://example.test).\n- Improved `recovery`.\nNo user-visible changelog."),
    ["Fixed startup.", "Improved recovery."],
  );
  assert.deepEqual(parseChangelogBullets("No user-visible changelog."), []);
});

test("ignores fenced sample bullets and keeps continuation lines", () => {
  assert.deepEqual(
    parseChangelogBullets("- Fixed startup.\n\n```text\n- sample output\n```\n- Improved recovery.\n  Existing sessions must reconnect."),
    ["Fixed startup.", "Improved recovery. Existing sessions must reconnect."],
  );
});

test("builds a site entry from validated PR changelogs", () => {
  const entry = buildSiteChangelogEntry({
    tag: "v0.17.0",
    date: "2026-12-08",
    repository: "Shattermoon/moondesk",
    prs: [
      pr(80, "feat: add local handoffs", "- Added manual session handoffs.\n- Improved resume checks."),
      { ...pr(81, "chore: tests", ""), body: "## Changelog\n\nNo user-visible changelog." },
      pr(82, "fix: persist config on Windows", "- Fixed Windows config persistence retry loops."),
    ],
  });
  assert.equal(entry.tag, "v0.17.0");
  assert.equal(entry.date, "2026-12-08");
  assert.equal(entry.url, "https://github.com/Shattermoon/moondesk/releases/tag/v0.17.0");
  assert.equal(entry.headline, "Add local handoffs.");
  assert.match(entry.summary, /Added manual session handoffs/);
  assert.deepEqual(entry.added, [{ t: "Added manual session handoffs.", pr: 80 }]);
  assert.deepEqual(entry.improved, [{ t: "Improved resume checks.", pr: 80 }]);
  assert.deepEqual(entry.fixed, [{ t: "Fixed Windows config persistence retry loops.", pr: 82 }]);
  assert.deepEqual(entry.prs, [80, 81, 82]);
});

test("internal-only releases do not create a site entry", () => {
  const entry = buildSiteChangelogEntry({
    tag: "v0.17.1",
    date: "2026-12-08",
    repository: "Shattermoon/moondesk",
    prs: [{ number: 90, title: "chore: ci", body: "## Changelog\n\nNo user-visible changelog." }],
  });
  assert.equal(entry, null);
});

test("upsert replaces the same tag and keeps newest first", () => {
  const first = buildSiteChangelogEntry({
    tag: "v0.16.1",
    date: "2026-11-29",
    repository: "Shattermoon/moondesk",
    prs: [pr(77, "fix: workers", "- Fixed worker launches.")],
  });
  const second = buildSiteChangelogEntry({
    tag: "v0.17.0",
    date: "2026-12-08",
    repository: "Shattermoon/moondesk",
    prs: [pr(80, "feat: handoffs", "- Added manual session handoffs.")],
  });
  const updated = buildSiteChangelogEntry({
    tag: "v0.17.0",
    date: "2026-12-08",
    repository: "Shattermoon/moondesk",
    prs: [pr(80, "feat: handoffs", "- Added manual session handoffs.\n- Fixed a resume edge case.")],
  });
  const next = upsertSiteChangelog(upsertSiteChangelog([first], second), updated);
  assert.deepEqual(next.map((item) => item.tag), ["v0.17.0", "v0.16.1"]);
  assert.equal(next[0].fixed.length, 1);
});

test("validate rejects a malformed site changelog", () => {
  assert.throws(() => validateSiteChangelog({}), /JSON array/);
  assert.throws(
    () => validateSiteChangelog([{ tag: "0.1.0", date: "2026-01-01", url: "https://x", headline: "A.", summary: "B.", added: [], improved: [], fixed: [], prs: [1] }]),
    /Invalid site changelog tag/,
  );
});

test("headline and summary helpers stay short and readable", () => {
  assert.equal(headlineFromPrTitle("fix: restore reliable worker launches"), "Restore reliable worker launches.");
  assert.equal(summaryFromBullets(["Added one thing.", "Fixed another thing."]), "Added one thing. Fixed another thing.");
});

test("CLI upsert writes JSON and validate accepts the committed changelog", () => {
  const dir = mkdtempSync(join(tmpdir(), "md-site-changelog-"));
  const batchPath = join(dir, "batch.json");
  const outPath = join(dir, "changelog.json");
  writeFileSync(batchPath, JSON.stringify({
    prs: [pr(80, "feat: add handoffs", "- Added manual session handoffs.")],
  }), "utf8");
  const upsert = spawnSync(process.execPath, [script, "upsert", batchPath, "v0.17.0", "2026-12-08", "Shattermoon/moondesk", outPath], { encoding: "utf8" });
  assert.equal(upsert.status, 0, upsert.stderr);
  const written = JSON.parse(readFileSync(outPath, "utf8"));
  assert.equal(written[0].tag, "v0.17.0");
  const committed = fileURLToPath(new URL("../../site/assets/changelog.json", import.meta.url));
  const validate = spawnSync(process.execPath, [script, "validate", committed], { encoding: "utf8" });
  assert.equal(validate.status, 0, validate.stderr);
  assert.match(validate.stdout, /Validated site changelog/);
});
