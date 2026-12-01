#!/usr/bin/env node
// 模块依赖规则检查（docs/platform-refactor/02-总体方案.md 第 4 节）。
// 默认报告模式：只输出违规；加 --enforce 时有违规即失败。

import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, sep } from "node:path";

// 目标结构里每个顶层模块允许依赖的模块。未列出的旧模块（重构过渡期）只报告不判定。
const ALLOWED = {
  common: [],
  diagnostics: [],
  config: ["common"],
  platform: ["common", "config"],
  shaping: ["common", "config", "platform", "billing"],
  models: ["common", "config", "platform"],
  billing: ["common", "config", "platform", "models"],
  accounts: ["common", "config", "platform"],
  usage: ["common", "config", "billing", "platform"],
  storage: ["common", "config", "accounts", "usage", "models", "billing", "platform", "diagnostics"],
  dispatch: [
    "common", "config", "platform", "shaping", "models", "billing", "accounts", "usage",
    "storage", "diagnostics", "http_client",
  ],
  gateway: [
    "common", "config", "platform", "shaping", "models", "billing", "accounts", "usage",
    "storage", "diagnostics", "http_client", "dispatch",
  ],
  admin: [
    "common", "config", "platform", "shaping", "models", "billing", "accounts", "usage",
    "storage", "diagnostics", "http_client", "dispatch", "gateway", "migration",
  ],
  migration: ["common", "config", "accounts", "models", "billing", "storage", "platform"],
  http_client: ["common", "config"],
  ui: ["common", "config"],
};
// 适配器以中立契约实现协议规则，不依赖入口或调度层。
const ADAPTER_ALLOWED = ["common", "config", "platform"];
const ADAPTERS = ["claude", "gemini"];

const enforce = process.argv.includes("--enforce");
const root = "src";

function walk(dir, out) {
  for (const entry of readdirSync(dir)) {
    const path = join(dir, entry);
    if (statSync(path).isDirectory()) walk(path, out);
    else if (path.endsWith(".rs")) out.push(path);
  }
  return out;
}

function isTestFile(path) {
  const base = path.split(sep).pop();
  return base === "tests.rs" || base.endsWith("_tests.rs") || path.split(sep).includes("tests");
}

function stripTestModules(source) {
  // 把 `#[cfg(test)]` 标记的条目替换为等长空白（保留换行），行号不变，测试代码不参与检查。
  const chars = source.split("");
  const marker = "#[cfg(test)]";
  let i = 0;
  while (true) {
    const at = source.indexOf(marker, i);
    if (at < 0) break;
    let j = at + marker.length;
    while (j < source.length && source[j] !== "{" && source[j] !== ";") j++;
    if (source[j] === "{") {
      let depth = 0;
      for (; j < source.length; j++) {
        if (source[j] === "{") depth++;
        else if (source[j] === "}") {
          depth--;
          if (depth === 0) break;
        }
      }
    }
    for (let k = at; k <= j && k < chars.length; k++) {
      if (chars[k] !== "\n") chars[k] = " ";
    }
    i = j + 1;
  }
  return chars.join("");
}

function moduleOf(path) {
  const parts = relative(root, path).split(sep);
  const top = parts[0].replace(/\.rs$/, "");
  if (top === "platform" && parts.length > 2 && ADAPTERS.includes(parts[1])) {
    return { top, adapter: parts[1] };
  }
  return { top, adapter: null };
}

const violations = [];
for (const file of walk(root, [])) {
  if (isTestFile(file)) continue;
  const { top, adapter } = moduleOf(file);
  if (top === "main" || top === "app" || top === "bin" || top === "lib") continue;
  const allowed = adapter ? ADAPTER_ALLOWED : ALLOWED[top];
  if (!allowed) continue;
  const source = stripTestModules(readFileSync(file, "utf8"));
  const seen = new Set();
  if (top === "platform" && !adapter && file !== join(root, "platform", "registry.rs")) {
    for (const match of source.matchAll(/(?:super|self)::(claude|gemini)\b/g)) {
      const key = `${file} -> platform::${match[1]}`;
      if (!seen.has(key)) violations.push(key);
      seen.add(key);
    }
  }
  for (const match of source.matchAll(/crate::([a-z_]+)(?:::([a-z_]+))?/g)) {
    const target = match[1];
    if (target === "platform" && ADAPTERS.includes(match[2])) {
      const sameAdapter = adapter === match[2];
      const compositionRoot = file === join(root, "platform", "registry.rs");
      if (!sameAdapter && !compositionRoot) {
        const key = `${file} -> platform::${match[2]}`;
        if (!seen.has(key)) violations.push(key);
        seen.add(key);
      }
      continue;
    }
    if (target === top) continue;
    if (allowed.includes(target)) continue;
    const key = `${file} -> ${target}`;
    if (seen.has(key)) continue;
    seen.add(key);
    violations.push(key);
  }
}

violations.sort();
if (violations.length === 0) {
  console.log("Module dependency check: 0 violations.");
  process.exit(0);
}
console.log(`Module dependency check: ${violations.length} violation(s):`);
for (const v of violations) console.log(`  ${v}`);
process.exit(enforce ? 1 : 0);
