#!/usr/bin/env node

import { spawnSync } from "node:child_process";

const tag = process.argv[2] ?? "";
// `vX.Y.Z` 是正式版本；`vX.Y.Z-<commit>` 给不走语义版本的分支打快照，commit 部分必须是本次
// tag 指向提交的前缀，避免贴错哈希。
const match = /^v(\d+\.\d+\.\d+)(?:-([0-9a-f]{7,40}))?$/.exec(tag);
if (!match) {
  console.error(
    `Release tags must use vMAJOR.MINOR.PATCH or vMAJOR.MINOR.PATCH-<commit> format; received ${JSON.stringify(tag)}.`,
  );
  process.exit(1);
}
const [, taggedVersion, taggedCommit] = match;

const metadataResult = spawnSync(
  "cargo",
  ["metadata", "--locked", "--no-deps", "--format-version", "1"],
  { encoding: "utf8" },
);
if (metadataResult.status !== 0) {
  process.stderr.write(metadataResult.stderr);
  process.exit(metadataResult.status ?? 1);
}

const metadata = JSON.parse(metadataResult.stdout);
const manifestPath = `${metadata.workspace_root}/Cargo.toml`;
const normalizePath = (value) => value.split(String.fromCharCode(92)).join("/");
const packageMetadata = metadata.packages.find(
  (candidate) => normalizePath(candidate.manifest_path) === normalizePath(manifestPath),
);
if (!packageMetadata) {
  console.error(`Cargo metadata did not contain the root package at ${manifestPath}.`);
  process.exit(1);
}

if (taggedVersion !== packageMetadata.version) {
  console.error(
    `Release tag ${tag} does not match Cargo package version ${packageMetadata.version}.`,
  );
  process.exit(1);
}

if (taggedCommit) {
  const headResult = spawnSync("git", ["rev-parse", "HEAD"], { encoding: "utf8" });
  if (headResult.status !== 0) {
    process.stderr.write(headResult.stderr);
    process.exit(headResult.status ?? 1);
  }
  const head = headResult.stdout.trim();
  if (!head.startsWith(taggedCommit)) {
    console.error(
      `Release tag ${tag} names commit ${taggedCommit}, but HEAD is ${head}.`,
    );
    process.exit(1);
  }
}

console.log(
  taggedCommit
    ? `Release tag ${tag} matches Cargo package version ${packageMetadata.version} at commit ${taggedCommit}.`
    : `Release tag ${tag} matches Cargo package version ${packageMetadata.version}.`,
);
