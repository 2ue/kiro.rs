// 模型清单维护用到的纯计算：快捷添加的候选、与内置表求交集、映射规则和清单 / 名单对不上的提示。
// 模型名一律按“比对形式”处理，和后端一致：去首尾空格、转小写，Gemini 另去掉 `models/` 前缀；除此之外不做任何改写。
import type { Platform } from '../../types/routes.ts'

export interface NamedModel {
  model: string
}

/** 模型名的比对形式。 */
export function normalizeModelId(model: string, platform: Platform): string {
  const value = model.trim().toLowerCase()
  if (platform === 'gemini' && value.startsWith('models/')) return value.slice('models/'.length)
  return value
}

function idSet(models: ReadonlyArray<string>, platform: Platform): Set<string> {
  return new Set(models.map((model) => normalizeModelId(model, platform)).filter(Boolean))
}

function names(models: ReadonlyArray<NamedModel>): string[] {
  return models.map((item) => item.model)
}

/** 清单为空：该平台不限制模型。 */
export function admitsAnyModel(catalog: ReadonlyArray<unknown>): boolean {
  return catalog.length === 0
}

/** 内置表里有、清单里还没有的模型，按内置表的顺序。 */
export function missingBuiltinModels(
  builtin: ReadonlyArray<NamedModel>,
  catalog: ReadonlyArray<NamedModel>,
  platform: Platform,
): string[] {
  const present = idSet(names(catalog), platform)
  return names(builtin)
    .map((model) => normalizeModelId(model, platform))
    .filter((model) => model && !present.has(model))
}

/** 清单里有、内置表里没有的模型（手动加的、从来源同步的）。恢复内置时会被移除。 */
export function customModels(
  builtin: ReadonlyArray<NamedModel>,
  catalog: ReadonlyArray<NamedModel>,
  platform: Platform,
): string[] {
  const official = idSet(names(builtin), platform)
  return names(catalog)
    .map((model) => normalizeModelId(model, platform))
    .filter((model) => model && !official.has(model))
}

export interface QuickAddItem {
  model: string
  /** 能力信息（上下限、输入类型）照抄这个模型；没有就只加名字。 */
  inheritFrom?: string
}

const DATE_SUFFIX = /-\d{8}$/

/**
 * 带日期与不带日期的互补写法。网关不会在两种写法之间自动转换，客户端用哪种写法请求，清单里就得有哪种。
 * - 清单里带日期的名字：给出去掉日期的写法；
 * - 清单里不带日期的名字：给出内置表里已知的带日期写法。
 * 已在清单里的不再给出。
 */
export function datedCounterparts(
  catalog: ReadonlyArray<NamedModel>,
  builtin: ReadonlyArray<NamedModel>,
  platform: Platform,
): QuickAddItem[] {
  const present = idSet(names(catalog), platform)
  const official = [...idSet(names(builtin), platform)]
  const seen = new Set<string>()
  const out: QuickAddItem[] = []
  const push = (model: string, inheritFrom: string) => {
    if (!model || present.has(model) || seen.has(model)) return
    seen.add(model)
    out.push({ model, inheritFrom })
  }
  for (const model of present) {
    if (DATE_SUFFIX.test(model)) {
      push(model.replace(DATE_SUFFIX, ''), model)
    } else {
      for (const dated of official) {
        if (dated.startsWith(`${model}-`) && DATE_SUFFIX.test(dated) && dated.replace(DATE_SUFFIX, '') === model) {
          push(dated, model)
        }
      }
    }
  }
  return out.sort((a, b) => a.model.localeCompare(b.model))
}

/**
 * `-thinking` 写法：清单里每个不带后缀的 Claude 模型各给出一个带后缀的名字。
 * 带后缀的名字原样发给上游，由上游自己解释；网关不会把它换成不带后缀的模型。
 */
export function thinkingVariants(catalog: ReadonlyArray<NamedModel>, platform: Platform): QuickAddItem[] {
  if (platform !== 'claude') return []
  const present = idSet(names(catalog), platform)
  const out: QuickAddItem[] = []
  for (const model of present) {
    if (!model.startsWith('claude-') || model.endsWith('-thinking') || model.includes('[')) continue
    const variant = `${model}-thinking`
    if (!present.has(variant)) out.push({ model: variant, inheritFrom: model })
  }
  return out.sort((a, b) => a.model.localeCompare(b.model))
}

export interface QuickAddGroup {
  key: 'builtin' | 'dated' | 'thinking'
  title: string
  hint: string
  items: QuickAddItem[]
}

/** 快捷添加弹层里的几组候选；没有候选的组不返回。 */
export function quickAddGroups(
  platform: Platform,
  builtin: ReadonlyArray<NamedModel>,
  catalog: ReadonlyArray<NamedModel>,
): QuickAddGroup[] {
  const groups: QuickAddGroup[] = [
    {
      key: 'builtin',
      title: '内置模型',
      hint: '内置表里有、清单里还没有的官方模型。',
      items: missingBuiltinModels(builtin, catalog, platform).map((model) => ({ model })),
    },
    {
      key: 'dated',
      title: '带日期 / 不带日期写法',
      hint: '两种写法是两个名字，不会自动互换；客户端用哪种写法请求，清单里就要有哪种。',
      items: datedCounterparts(catalog, builtin, platform),
    },
    {
      key: 'thinking',
      title: '-thinking 写法',
      hint: '带后缀的名字原样发给上游，由上游自己处理；账号也要能接这个名字（名单里有，或写了映射规则）。',
      items: thinkingVariants(catalog, platform),
    },
  ]
  return groups.filter((group) => group.items.length > 0)
}

/** 把手动输入的一串名字（空格、逗号、分号、换行分隔）拆成去重后的比对形式。 */
export function parseModelNames(text: string, platform: Platform): string[] {
  const seen = new Set<string>()
  const out: string[] = []
  for (const part of text.split(/[\s,，;；]+/)) {
    const model = normalizeModelId(part, platform)
    if (!model || seen.has(model)) continue
    seen.add(model)
    out.push(model)
  }
  return out
}

/** 模型名能否加入清单：小写字母、数字和 - _ . : [ ] / @，不超过 160 个字符。 */
export function isValidModelName(model: string): boolean {
  return model.length > 0 && model.length <= 160 && /^[a-z0-9\-_.:\[\]/@]+$/.test(model)
}

/** 上游报出的模型与内置表的交集，按内置表的顺序。上游自己起的名字不在结果里。 */
export function intersectWithBuiltin(
  upstream: ReadonlyArray<string>,
  builtin: ReadonlyArray<NamedModel>,
  platform: Platform,
): string[] {
  const reported = idSet(upstream, platform)
  const seen = new Set<string>()
  const out: string[] = []
  for (const model of names(builtin).map((item) => normalizeModelId(item, platform))) {
    if (model && reported.has(model) && !seen.has(model)) {
      seen.add(model)
      out.push(model)
    }
  }
  return out
}

export interface MappingRuleLike {
  source: string
  target: string
  enabled?: boolean
}

/**
 * 账号白名单非空时，映射目标不在白名单里的规则。
 * 账号能否承接看的是“发给上游的名字”在不在名单里：这些规则映射后的请求，这个账号接不了。
 */
export function mappingTargetsOutsideAllowlist(
  rules: ReadonlyArray<MappingRuleLike>,
  supportedModels: ReadonlyArray<string>,
  mode: 'allowlist' | 'denylist',
  platform: Platform,
): MappingRuleLike[] {
  if (mode !== 'allowlist') return []
  const allowed = idSet(supportedModels, platform)
  if (allowed.size === 0) return []
  return rules.filter((rule) => {
    if (rule.enabled === false) return false
    const target = normalizeModelId(rule.target, platform)
    return Boolean(target) && !allowed.has(target)
  })
}

/**
 * 映射规则的来源名里，不在平台清单里的那些（清单为空时没有这个问题）。
 * 清单按请求里的原名放行：来源名不在清单里，请求在映射之前就被拒绝，规则用不上。
 */
export function mappingSourcesOutsideCatalog(
  rules: ReadonlyArray<MappingRuleLike>,
  catalog: ReadonlyArray<NamedModel>,
  platform: Platform,
): string[] {
  if (admitsAnyModel(catalog)) return []
  const present = idSet(names(catalog), platform)
  const seen = new Set<string>()
  const out: string[] = []
  for (const rule of rules) {
    if (rule.enabled === false) continue
    const source = normalizeModelId(rule.source, platform)
    if (!source || present.has(source) || seen.has(source)) continue
    seen.add(source)
    out.push(source)
  }
  return out
}

/**
 * 全局映射规则不分平台：来源名只要在某个平台的清单里（或那个平台的清单为空），这条规则在那个平台就用得上。
 * 返回在所有平台都用不上的来源名。
 */
export function globalMappingSourcesOutsideEveryCatalog(
  rules: ReadonlyArray<MappingRuleLike>,
  catalogs: ReadonlyArray<{ platform: Platform; models: ReadonlyArray<NamedModel> }>,
): string[] {
  if (catalogs.length === 0) return []
  const perPlatform = catalogs.map(({ platform, models }) => new Set(mappingSourcesOutsideCatalog(rules, models, platform)))
  const [first, ...rest] = perPlatform
  return [...first].filter((source) => rest.every((outside) => outside.has(source)))
}
