import type { CacheRoutePolicyPatch, PromptCacheStrategyType } from "@/types/api";
import type { Platform } from "../../types/routes.ts";

/**
 * 路由键就是客户端访问的地址前缀，一律以平台开头：`/claude`（Claude 的默认路由）、`/claude/{name}`、
 * `/gemini`（Gemini 的默认路由）、`/gemini/{name}`。配置里的 `prefix`、密钥的允许路由、账号的路由规则、
 * 用量统计的路由键都是这个写法，控制台直接展示，不做换算。规则与后端 `config::routes` 一致。
 */

/** 内置路由（Claude 的默认路由与三条预设路由），不可删除。 */
export const BUILTIN_ROUTE_PREFIXES = ["/claude", "/claude/cc", "/claude/ha", "/claude/na"] as const;
/** 各平台的地址前缀，也就是该平台默认路由的路由键。 */
export const PLATFORM_ADDRESS_PREFIX: Record<Platform, string> = { claude: "/claude", gemini: "/gemini" };
/** 不能用作路由名的段：默认路由下接口路径的第一段（`/claude/v1/...`、`/gemini/v1beta/...`、`/claude/api/hello`）。 */
export const RESERVED_ROUTE_NAMES: readonly string[] = ["v1", "v1beta", "api"];

/** 去掉首尾空白与多余的斜杠，补上开头的 `/`；空输入返回空串（不是有效的路由键）。 */
export function normalizeRoutePrefix(prefix: string): string {
  const value = prefix.trim().replace(/^\/+|\/+$/g, "");
  return value ? `/${value}` : "";
}
/** 路由键（或入口路径）所属的平台：第一段是哪个平台就归哪个；不以平台开头时返回 null。 */
export function platformForRoutePrefix(prefix: string): Platform | null {
  const value = normalizeRoutePrefix(prefix);
  for (const platform of Object.keys(PLATFORM_ADDRESS_PREFIX) as Platform[]) {
    const base = PLATFORM_ADDRESS_PREFIX[platform];
    if (value === base || value.startsWith(`${base}/`)) return platform;
  }
  return null;
}
/** 控制台里展示路由用的写法：归一化后的路由键，也就是地址前缀。 */
export function displayRoutePrefix(prefix: string): string {
  return normalizeRoutePrefix(prefix);
}
/**
 * 路由自己起的名称；没填、或者只是照抄了路由键时返回空串（没填名称时保存的就是路由键）。
 * 展示时空名称只写地址，避免出现 "/claude/cc /claude/cc" 这样的重复。
 */
export function routeCustomName(route: { prefix: string; name?: string | null }): string {
  const name = (route.name ?? "").trim();
  return name === normalizeRoutePrefix(route.prefix) ? "" : name;
}
/** 账号路由规则、密钥允许路由里的一项（路由键或通配符 `*`）的展示写法。 */
export function displayRouteRule(rule: string): string {
  return rule.trim() === "*" ? "*" : normalizeRoutePrefix(rule);
}
/** 路由名：路由键里平台之后的那一段；平台的默认路由为空串。 */
export function routeNameFromPrefix(prefix: string): string {
  return normalizeRoutePrefix(prefix).split("/").slice(2).join("/");
}

/** 用量里无法从入口解析出路由键时的键。 */
export const UNKNOWN_USAGE_ROUTE = "unknown";
/**
 * 从入口路径推路由键，与后端 `usage_route_prefix_for_endpoint` 同一口径：入口是 `{路由键}/v1/...` 或
 * `{路由键}/v1beta/...`，取最后一个版本段之前的部分；版本段之前为空时返回 `/`（没有平台前缀的历史记录）；
 * 空或 `unknown` 返回 `unknown`；不含版本段的路径原样返回。
 */
export function routePrefixForEndpoint(endpoint: string | null | undefined): string {
  const value = (endpoint ?? "").trim();
  if (!value || value === UNKNOWN_USAGE_ROUTE) return UNKNOWN_USAGE_ROUTE;
  const index = Math.max(
    value.lastIndexOf("/v1/"),
    value.lastIndexOf("/v1beta/"),
    value.endsWith("/v1") ? value.length - 3 : -1,
    value.endsWith("/v1beta") ? value.length - 7 : -1,
  );
  if (index < 0) return value;
  const prefix = value.slice(0, index).replace(/\/+$/, "");
  return prefix || "/";
}
/** 路由编辑页的页签。 */
export const ROUTE_EDIT_TABS = ["cache", "injection", "features", "accounts", "models"] as const;
export type RouteEditTab = (typeof ROUTE_EDIT_TABS)[number];
/** main 的旧页签名：behavior 是“提示词与功能”，按注入页签打开。 */
const ROUTE_EDIT_TAB_ALIASES: Record<string, RouteEditTab> = { behavior: "injection" };

/** `?tab=` 的取值归一化；不认识的值回到缓存页签。 */
export function resolveRouteEditTab(value: string | null | undefined): RouteEditTab {
  const key = (value ?? "").trim().toLowerCase();
  if ((ROUTE_EDIT_TABS as readonly string[]).includes(key)) return key as RouteEditTab;
  return ROUTE_EDIT_TAB_ALIASES[key] ?? "cache";
}

/** 编辑页地址只放 id，前缀不进 URL；可带页签直达。 */
export function routeEditorPath(id: number, tab?: RouteEditTab): string {
  return tab && tab !== "cache" ? `/routes/${id}?tab=${tab}` : `/routes/${id}`;
}
export function isBuiltinRoute(prefix: string): boolean {
  return (BUILTIN_ROUTE_PREFIXES as readonly string[]).includes(normalizeRoutePrefix(prefix));
}

/** 路由名归一化：只允许 1–64 个小写字母、数字、`.`、`_`、`-`；非法返回 null。 */
function normalizeRouteName(name: string): string | null {
  const value = name.trim().replace(/^\/+|\/+$/g, "").toLowerCase();
  if (!value || value.length > 64 || value === "." || value === ".." || !/^[a-z0-9._-]+$/.test(value)) return null;
  return value;
}
/** 新建路由时名字不能用的原因；可用时为 null。空名字表示平台的默认路由。两个平台的规则相同。 */
export function routeNameError(name: string): string | null {
  const value = name.trim().replace(/^\/+|\/+$/g, "").toLowerCase();
  if (!value) return null;
  if (!normalizeRouteName(value)) return "路由名只能由 1–64 个小写字母、数字、点、下划线或短横线组成";
  if (RESERVED_ROUTE_NAMES.includes(value)) return `${value} 是接口路径的一部分，不能用作路由名`;
  return null;
}
/** 平台 + 路由名 → 路由键（写进配置的 `prefix`）：`/{平台}/{名字}`，空名字是平台的默认路由 `/{平台}`；名字非法返回 null。 */
export function routePrefixForPlatform(platform: Platform, name: string): string | null {
  if (routeNameError(name)) return null;
  const value = name.trim().replace(/^\/+|\/+$/g, "").toLowerCase();
  const base = PLATFORM_ADDRESS_PREFIX[platform];
  return value ? `${base}/${value}` : base;
}

/** 路由页的顺序：内置路由在前，其余按路由键排（Claude 的在 Gemini 的前面，平台的默认路由排在该平台最前）。 */
export function sortRoutes<T extends { prefix: string }>(routes: T[]): T[] {
  const order: readonly string[] = BUILTIN_ROUTE_PREFIXES;
  return [...routes].sort((a, b) => {
    const ap = normalizeRoutePrefix(a.prefix),
      bp = normalizeRoutePrefix(b.prefix);
    const ai = order.indexOf(ap),
      bi = order.indexOf(bp);
    return ai >= 0 || bi >= 0 ? (ai < 0 ? 99 : ai) - (bi < 0 ? 99 : bi) : ap.localeCompare(bp);
  });
}
export function ruleSummary(
  mode: "allow_all" | "allow_list" | "deny_list",
  rules: string[],
): string {
  if (mode === "allow_all") return "全部";
  if (mode === "allow_list")
    return rules.length ? `仅允许 ${rules.length} 项` : "不允许任何项";
  return rules.length ? `排除 ${rules.length} 项` : "全部";
}

export function accountAllowsRoute(
  account: {
    routeMode: "allow_all" | "allow_list" | "deny_list";
    routeRules: string[];
  },
  prefix: string,
): boolean {
  const rules = account.routeRules ?? [];
  const normalized = normalizeRoutePrefix(prefix);
  const hit = rules.some((rule) => normalizeRoutePrefix(rule) === normalized || rule === "*");
  if (account.routeMode === "allow_list") return hit;
  if (account.routeMode === "deny_list") return !hit;
  return true;
}

// ─── 接入地址：客户端的 base 就是路由键，平台开头（/claude、/claude/cc、/gemini/team）────

export function routeBasePath(prefix: string): string {
  return normalizeRoutePrefix(prefix);
}
export function currentOrigin(): string {
  return typeof window === "undefined" ? "" : window.location.origin;
}
export function routeBaseUrl(prefix: string, origin = currentOrigin()): string {
  return `${origin.replace(/\/+$/, "")}${routeBasePath(prefix)}`;
}
export function routeClaudeCodeEnv(prefix: string, origin = currentOrigin()): string {
  return `ANTHROPIC_BASE_URL=${routeBaseUrl(prefix, origin)}\nANTHROPIC_API_KEY=<请求 Key>`;
}

// ─── 策略摘要（卡片徽章，文案沿用 main）──────────────────────────────────────────

function formatRatio(value?: number): string {
  return value == null ? "—" : `${Math.round(value * 100)}%`;
}
function formatTokens(value?: number): string {
  if (value == null || value === 0) return "不限制";
  if (value >= 1_000_000) return `${(value / 1_000_000).toFixed(1)}M`;
  if (value >= 1000) return `${Math.round(value / 1000)}K`;
  return String(value);
}

/** 模板卡上的三条要点。 */
export function templateHighlights(type: PromptCacheStrategyType, policy: CacheRoutePolicyPatch): string[] {
  if (type === "no_cache") return ["请求剥掉 cache_control，上游不缓存"];
  if (type === "passthrough") return ["请求原样透传，用量不整形"];
  if (type === "bounded_high_cache") {
    return [
      `命中读取 ${formatRatio(policy.simulation?.targetReadRatio)}`,
      `输入上限 ${formatTokens(policy.reportedUsage?.input?.maxTokens)}`,
      `计费下限 ${policy.hitShaping?.enabled ? `${policy.hitShaping.minCostRatio ?? 1}×` : "关闭"}`,
    ];
  }
  if (type === "current_high_cache") {
    return [
      `命中读取 ${formatRatio(policy.simulation?.targetReadRatio)}`,
      `输入放大 ${policy.simulation?.tokenScale ?? 1}×`,
      `写入间隔 ${policy.creationControl?.minCreationIntervalSecs ?? 0}s`,
    ];
  }
  if (type === "prefix_tool") {
    return [
      `覆盖率 ${formatRatio(policy.prefixTool?.coverageRatio)}`,
      `增量写入 ${policy.prefixTool?.incrementalCreateEnabled === false ? "关闭" : "开启"}`,
      `稳定前缀 ${policy.prefixTool?.cacheCurrentUserStablePrefix ? "开启" : "关闭"}`,
    ];
  }
  if (type === "stable_segment_cache") {
    return [
      `覆盖率 ${formatRatio(policy.stableSegment?.coverageRatio)}`,
      `最小片段 ${formatTokens(policy.stableSegment?.minSegmentTokens)}`,
      `工具 / 系统 / 历史 ${[
        policy.stableSegment?.includeTools,
        policy.stableSegment?.includeSystem,
        policy.stableSegment?.includeHistory,
      ].filter(Boolean).length}/3`,
    ];
  }
  const plus = policy.prefixToolPlus;
  return [
    `覆盖率 ${formatRatio(plus?.coverageRatio)}`,
    `输入 ${plus?.shaping?.input?.multiplier ?? 1}× · 输出 ${plus?.shaping?.output?.multiplier ?? 1}×`,
    `小请求 ${plus?.smallRequest?.enabled ? `${formatTokens(plus.smallRequest.maxInputTokens)} 内` : "关闭"}`,
  ];
}

/** 路由卡上的两条要点。 */
export function routePolicySummary(policy: CacheRoutePolicyPatch): string[] {
  const type = policy.cacheType ?? "current_high_cache";
  const ns = `路径空间 ${policy.routeNamespace ? "独立" : "共享"}`;
  if (type === "no_cache") return ["请求剥掉 cache_control，上游不缓存"];
  if (type === "passthrough") return ["请求原样透传，用量不整形"];
  if (type === "bounded_high_cache") return [`输入上限 ${formatTokens(policy.reportedUsage?.input?.maxTokens)}`, ns];
  if (type === "current_high_cache") return [`命中读取 ${formatRatio(policy.simulation?.targetReadRatio)}`, ns];
  if (type === "prefix_tool") return [`覆盖率 ${formatRatio(policy.prefixTool?.coverageRatio)}`, `增量写入 ${policy.prefixTool?.incrementalCreateEnabled === false ? "关闭" : "开启"}`];
  if (type === "stable_segment_cache") return [`覆盖率 ${formatRatio(policy.stableSegment?.coverageRatio)}`, ns];
  return [`覆盖率 ${formatRatio(policy.prefixToolPlus?.coverageRatio)}`, `输入 ${policy.prefixToolPlus?.shaping?.input?.multiplier ?? 1}×`];
}
