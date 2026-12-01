#!/usr/bin/env node
// 核心模块协议字面量检查（docs/platform-refactor/02-总体方案.md 第 4 节 D2）。
// 核心模块的字符串字面量里不得出现任何平台协议的字段名、事件名、请求头名。
// 默认报告模式；加 --enforce 时有违规即失败。

import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, sep } from "node:path";

const CORE_MODULES = [
  "dispatch", "shaping", "models", "billing", "usage", "storage", "admin", "gateway",
];
const LITERALS = [
  "message_start", "message_delta", "message_stop", "content_block", "text_delta",
  "thinking_delta", "input_json_delta", "anthropic-version", "anthropic-beta", "x-api-key",
  "x-goog-api-key", "cache_control", "stop_reason", "usageMetadata", "finishReason",
  "candidates", "choices", "finish_reason", "prompt_tokens", "completion_tokens",
];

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

// 提取普通字符串与原始字符串字面量（跳过注释）。
function stringLiterals(source) {
  const out = [];
  let i = 0;
  let line = 1;
  while (i < source.length) {
    const c = source[i];
    if (c === "\n") {
      line++;
      i++;
      continue;
    }
    if (c === "/" && source[i + 1] === "/") {
      while (i < source.length && source[i] !== "\n") i++;
      continue;
    }
    if (c === "/" && source[i + 1] === "*") {
      const end = source.indexOf("*/", i + 2);
      const chunk = source.slice(i, end < 0 ? source.length : end + 2);
      line += (chunk.match(/\n/g) || []).length;
      i = end < 0 ? source.length : end + 2;
      continue;
    }
    if (c === "'" ) {
      // 字符字面量或生命周期，跳过一个字符字面量的常见形式。
      const m = source.slice(i).match(/^'(\\.|[^\\'])'/);
      i += m ? m[0].length : 1;
      continue;
    }
    const raw = source.slice(i).match(/^b?r(#*)"/);
    if (raw) {
      const hashes = raw[1];
      const start = i + raw[0].length;
      const end = source.indexOf(`"${hashes}`, start);
      const body = source.slice(start, end < 0 ? source.length : end);
      out.push({ line, body });
      line += (body.match(/\n/g) || []).length;
      i = end < 0 ? source.length : end + 1 + hashes.length;
      continue;
    }
    if (c === '"' || (c === "b" && source[i + 1] === '"')) {
      let j = c === "b" ? i + 2 : i + 1;
      let body = "";
      while (j < source.length && source[j] !== '"') {
        if (source[j] === "\\") {
          body += source.slice(j, j + 2);
          j += 2;
          continue;
        }
        body += source[j];
        j++;
      }
      out.push({ line, body });
      line += (body.match(/\n/g) || []).length;
      i = j + 1;
      continue;
    }
    i++;
  }
  return out;
}

const violations = [];
for (const file of walk(root, [])) {
  if (isTestFile(file)) continue;
  const top = relative(root, file).split(sep)[0].replace(/\.rs$/, "");
  if (!CORE_MODULES.includes(top)) continue;
  const source = stripTestModules(readFileSync(file, "utf8"));
  for (const { line, body } of stringLiterals(source)) {
    for (const literal of LITERALS) {
      if (body.includes(literal)) violations.push(`${file}:${line} "${literal}"`);
    }
  }
}

violations.sort();
if (violations.length === 0) {
  console.log("Protocol literal check: 0 violations.");
  process.exit(0);
}
console.log(`Protocol literal check: ${violations.length} violation(s):`);
for (const v of violations) console.log(`  ${v}`);
process.exit(enforce ? 1 : 0);
