import { execFileSync } from "node:child_process";
import { setTimeout as sleep } from "node:timers/promises";
import { pathToFileURL } from "node:url";

const RUN_FIELDS = "databaseId,displayTitle,headBranch,event,status,conclusion,url";

function validateSource(tag, sha, repository) {
  if (!/^v[0-9]+\.[0-9]+\.[0-9]+$/.test(tag ?? "")) {
    throw new Error("Website deployment requires a vX.Y.Z release tag.");
  }
  if (!/^[0-9a-f]{40}$/.test(sha ?? "")) {
    throw new Error("Website deployment requires the exact 40-character release commit.");
  }
  if (repository !== undefined && !/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(repository)) {
    throw new Error("Website deployment requires a valid GitHub repository.");
  }
}

export function deploymentTitle(tag, sha, nonce) {
  validateSource(tag, sha);
  if (!/^[A-Za-z0-9_.-]{1,100}$/.test(nonce ?? "")) {
    throw new Error("Website deployment requires a bounded correlation identifier.");
  }
  return "Deploy " + tag + " @ " + sha + " (" + nonce + ")";
}

function matchesSource(run, tag, sha) {
  const prefix = "Deploy " + tag + " @ " + sha + " (";
  return run?.headBranch === "main" &&
    run?.event === "workflow_dispatch" &&
    typeof run?.displayTitle === "string" &&
    run.displayTitle.startsWith(prefix) &&
    run.displayTitle.length > prefix.length + 1 &&
    run.displayTitle.endsWith(")");
}

export function isSuccessfulDeployment(run, tag, sha) {
  validateSource(tag, sha);
  return matchesSource(run, tag, sha) &&
    run.status === "completed" &&
    run.conclusion === "success";
}

function github(args, { inherit = false, timeoutMs = 30_000 } = {}) {
  return execFileSync("gh", args, {
    encoding: "utf8",
    timeout: timeoutMs,
    maxBuffer: 2 * 1024 * 1024,
    stdio: ["ignore", inherit ? "inherit" : "pipe", "inherit"],
  }) ?? "";
}

async function listDeployments(repository, run) {
  const output = await run([
    "run", "list", "--repo", repository, "--workflow", "pages.yml",
    "--branch", "main", "--event", "workflow_dispatch",
    "--limit", "100", "--json", RUN_FIELDS,
  ]);
  const deployments = JSON.parse(output);
  if (!Array.isArray(deployments)) throw new Error("GitHub returned an invalid Pages run list.");
  return deployments;
}

export async function verifyReleaseSite({ tag, sha, repository, run = github }) {
  validateSource(tag, sha, repository);
  if (!repository) throw new Error("GITHUB_REPOSITORY is required.");
  const deployments = await listDeployments(repository, run);
  const verified = deployments.find((item) => isSuccessfulDeployment(item, tag, sha));
  if (!verified) {
    throw new Error(
      "No successful Pages deployment exists for " + tag + " at " + sha +
      ". Deploy pages.yml from main with this release_tag and release_sha, wait for success, then retry npm publication.",
    );
  }
  return verified;
}

export async function deployReleaseSite({
  tag, sha, nonce, repository, run = github, wait = sleep, attempts = 30,
}) {
  validateSource(tag, sha, repository);
  if (!repository) throw new Error("GITHUB_REPOSITORY is required.");
  const title = deploymentTitle(tag, sha, nonce);
  if (!Number.isInteger(attempts) || attempts < 1 || attempts > 30) {
    throw new Error("Website deployment polling must be bounded.");
  }
  await run([
    "workflow", "run", "pages.yml", "--repo", repository, "--ref", "main",
    "-f", "release_tag=" + tag, "-f", "release_sha=" + sha,
    "-f", "dispatch_nonce=" + nonce,
  ]);

  let deployment;
  for (let attempt = 0; attempt < attempts; attempt += 1) {
    const matches = (await listDeployments(repository, run))
      .filter((item) => matchesSource(item, tag, sha) && item.displayTitle === title);
    if (matches.length > 1) throw new Error("Ambiguous website deployment correlation identifier.");
    if (matches.length === 1) {
      deployment = matches[0];
      break;
    }
    if (attempt + 1 < attempts) await wait(2_000);
  }
  const runId = String(deployment?.databaseId ?? "");
  if (!/^[1-9][0-9]*$/.test(runId)) {
    throw new Error("Timed out locating the website deployment for " + tag + ".");
  }
  await run([
    "run", "watch", runId, "--repo", repository, "--exit-status", "--interval", "15",
  ], { inherit: true, timeoutMs: 14 * 60_000 });
  const completed = JSON.parse(await run([
    "run", "view", runId, "--repo", repository, "--json", RUN_FIELDS,
  ]));
  if (String(completed?.databaseId) !== runId ||
      completed?.displayTitle !== title ||
      !isSuccessfulDeployment(completed, tag, sha)) {
    throw new Error("The correlated website deployment did not verify successfully.");
  }
  return completed;
}

async function main(args) {
  const [command, tag, sha, nonce] = args;
  const repository = process.env.GITHUB_REPOSITORY;
  let deployment;
  if (command === "deploy" && args.length === 4) {
    deployment = await deployReleaseSite({ tag, sha, nonce, repository });
  } else if (command === "verify" && args.length === 3) {
    deployment = await verifyReleaseSite({ tag, sha, repository });
  } else {
    throw new Error("Usage: node .github/scripts/release-site.mjs deploy <tag> <sha> <nonce> | verify <tag> <sha>");
  }
  console.log("Verified release website: " + deployment.url);
}

const invokedPath = process.argv[1] ? pathToFileURL(process.argv[1]).href : "";
if (invokedPath === import.meta.url) {
  main(process.argv.slice(2)).catch((error) => {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  });
}
