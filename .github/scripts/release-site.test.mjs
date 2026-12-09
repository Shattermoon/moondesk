import assert from "node:assert/strict";
import test from "node:test";
import { deploymentTitle, deployReleaseSite, isSuccessfulDeployment, verifyReleaseSite } from "./release-site.mjs";

const tag = "v1.2.3";
const sha = "a".repeat(40);
const repository = "owner/project";
const nonce = "pages-123-1";
const success = {
  databaseId: 123,
  displayTitle: "Deploy v1.2.3 @ " + sha + " (pages-123-1)",
  headBranch: "main",
  event: "workflow_dispatch",
  status: "completed",
  conclusion: "success",
  url: "https://github.com/owner/project/actions/runs/123",
};
const options = { tag, sha, repository, nonce, wait: async () => {}, attempts: 2 };

test("deployment identity includes the exact source and a bounded correlation value", () => {
  assert.equal(deploymentTitle(tag, sha, nonce), success.displayTitle);
  assert.throws(() => deploymentTitle("main", sha, nonce), /release tag/);
  assert.throws(() => deploymentTitle(tag, "main", nonce), /release commit/);
  assert.throws(() => deploymentTitle(tag, sha, "bad\nnonce"), /correlation/);
});

test("invalid input never dispatches a website", async () => {
  const calls = [];
  const run = async (args) => { calls.push(args); return "[]"; };
  for (const change of [{ tag: "v1.2.3;echo bad" }, { sha: "b".repeat(39) },
    { repository: "owner/project/extra" }, { nonce: "" }]) {
    await assert.rejects(deployReleaseSite({ ...options, ...change, run }));
  }
  assert.deepEqual(calls, []);
});

test("verification requires successful main-dispatch evidence for the exact tag and commit", () => {
  assert.equal(isSuccessfulDeployment(success, tag, sha), true);
  for (const change of [
    { displayTitle: "Deploy v1.2.4 @ " + sha + " (pages-123-1)" },
    { displayTitle: "Deploy v1.2.3 @ " + "b".repeat(40) + " (pages-123-1)" },
    { displayTitle: "Deploy v1.2.3 (pages-123-1)" },
    { headBranch: tag }, { event: "push" }, { status: "in_progress" },
    { conclusion: "failure" }, { conclusion: "cancelled" }, { conclusion: "skipped" },
  ]) {
    assert.equal(isSuccessfulDeployment({ ...success, ...change }, tag, sha), false);
  }
});

test("tag publication can reuse verified evidence using only read-only Actions access", async () => {
  const calls = [];
  const run = async (args) => { calls.push(args); return JSON.stringify([success]); };
  assert.deepEqual(await verifyReleaseSite({ tag, sha, repository, run }), success);
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0].slice(0, 2), ["run", "list"]);
  assert.equal(calls[0][calls[0].indexOf("--workflow") + 1], "pages.yml");
  assert.equal(calls[0][calls[0].indexOf("--branch") + 1], "main");
});

test("direct publication fails closed without successful deployment evidence", async () => {
  for (const deployments of [[], [{ ...success, conclusion: "failure" }],
    [{ ...success, displayTitle: "Deploy v1.2.3 @ " + "b".repeat(40) + " (n)" }]]) {
    await assert.rejects(
      verifyReleaseSite({ tag, sha, repository, run: async () => JSON.stringify(deployments) }),
      /No successful Pages deployment/,
    );
  }
});

test("deployment dispatches from main, finds its exact run, waits, and verifies completion", async () => {
  const calls = [];
  let lists = 0;
  const run = async (args, settings) => {
    calls.push({ args, settings });
    if (args[0] === "workflow") return "";
    if (args[1] === "list") return JSON.stringify(++lists === 1 ? [] : [success]);
    if (args[1] === "watch") return "";
    if (args[1] === "view") return JSON.stringify(success);
    throw new Error("Unexpected command");
  };
  assert.deepEqual(await deployReleaseSite({ ...options, run }), success);
  assert.deepEqual(calls[0].args, [
    "workflow", "run", "pages.yml", "--repo", repository, "--ref", "main",
    "-f", "release_tag=" + tag, "-f", "release_sha=" + sha,
    "-f", "dispatch_nonce=" + nonce,
  ]);
  assert.equal(lists, 2);
  const watched = calls.find((call) => call.args[1] === "watch");
  assert.equal(watched.args[2], "123");
  assert.ok(watched.args.includes("--exit-status"));
  assert.equal(watched.settings.timeoutMs, 14 * 60_000);
});

test("missing correlation stops within the bounded polling attempts", async () => {
  let lists = 0;
  const run = async (args) => {
    if (args[0] === "workflow") return "";
    if (args[1] === "list") { lists += 1; return "[]"; }
    throw new Error("Must not watch an unrelated run");
  };
  await assert.rejects(deployReleaseSite({ ...options, run }), /Timed out locating/);
  assert.equal(lists, 2);
});

test("ambiguous correlation is rejected before watching a run", async () => {
  const run = async (args) => {
    if (args[0] === "workflow") return "";
    if (args[1] === "list") return JSON.stringify([success, { ...success, databaseId: 124 }]);
    throw new Error("Must not accept ambiguous runs");
  };
  await assert.rejects(deployReleaseSite({ ...options, run }), /Ambiguous/);
});

test("failed deployment cannot be treated as successful tag publication", async () => {
  const run = async (args) => {
    if (args[0] === "workflow") return "";
    if (args[1] === "list") return JSON.stringify([success]);
    if (args[1] === "watch") throw new Error("Pages deployment failed");
    throw new Error("Must stop at the failed deployment");
  };
  await assert.rejects(deployReleaseSite({ ...options, run }), /Pages deployment failed/);
});

test("a successful watch is still checked against final source and conclusion", async () => {
  for (const change of [{ conclusion: "failure" }, { databaseId: 124 },
    { displayTitle: "Deploy v1.2.3 @ " + "b".repeat(40) + " (pages-123-1)" }]) {
    const run = async (args) => {
      if (args[0] === "workflow" || args[1] === "watch") return "";
      if (args[1] === "list") return JSON.stringify([success]);
      return JSON.stringify({ ...success, ...change });
    };
    await assert.rejects(deployReleaseSite({ ...options, run }), /did not verify successfully/);
  }
});
