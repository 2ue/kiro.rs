import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
const repo = process.env.G6_MOCK_REPO || '<ORIGINAL_WORKTREE>';
const require = createRequire(import.meta.url);
const ts = require(`${repo}/ui/node_modules/typescript`);
export function sourceModule(relative) {
  const source = readFileSync(`${repo}/${relative}`, 'utf8');
  const { outputText } = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022, importsNotUsedAsValues: ts.ImportsNotUsedAsValues.Remove } });
  const module = { exports: {} };
  new Function('module', 'exports', 'require', outputText)(module, module.exports, (name) => { throw new Error(`Unexpected runtime dependency in source fixture: ${name}`); });
  return module.exports;
}
export const defaults = sourceModule('ui/src/lib/runtime-config-defaults.ts');
export const sourceRepo = repo;
