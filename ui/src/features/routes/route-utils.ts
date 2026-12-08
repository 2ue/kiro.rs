import type { CacheRoutePolicyPatch, PromptCacheStrategyType } from "@/types/api";
import type { Platform } from "../../types/routes.ts";

/**
 * 路由键与对外地址。
 *
 * 配置里的 `prefix` 是路由键：Claude 路由是 `""`（默认）、`/cc`、`/ha`、`/na`、`/dfcache/{name}`，
 * Gemini 路由是 `/gemini`（默认）、`/gemini/{name}`。密钥的允许路由、账号的路由规则、用量统计都用路由键。
 * 客户端访问的对外地址一律以平台开头：`/claude[/{name}]`、`/gemini[/{name}]`，控制台只展示对外地址。
 * 换算规则与后端 `config::routes::public_route_prefix` / `internal_route_path` 一致。
 */

/** 内置入口，不可删除；根入口 `/v1` 用空串表示。 */
export const BUILTIN_ROUTE_PREFIXES = ["", "/cc", "/ha", "/na"] as const;
/** Claude 自定义路由的路由键前缀；对外地址里不出现（`/dfcache/team` 的地址是 `/claude/team`）。 */
export const CUSTOM_ROUTE_PREFIX = "/dfcache/";
/** 各平台对外地址的前缀。Gemini 的路由键本身就在 `/gemini` 下。 */
export const PLATFORM_ADDRESS_PREFIX: Record<Platform, string> = { claude: "/claude", gemini: "/gemini" };
/** Claude 默认路由下接口路径的第一段：`/claude/v1/...` 指默认路由，所以不能用作 Claude 路由名。 */
export const CLAUDE_ROOT_PATH_SEGMENTS: readonly string[] = ["v1", "v1beta", "api"];
/** `/gemini` 下不能用作路由名的段：`/gemini/v1beta/...` 指默认路由。 */
export const GEMINI_RESERVED_ROUTE_NAMES: readonly string[] = ["v1", "v1beta"];

export function normalizeRoutePrefix(prefix: string): string {
  const value = prefix.trim().replace(/^\/+|\/+$/g, "");
  return !value || value === "v1" ? "" : `/${value}`;
}
/** 路由所属的平台，由路由键决定：`/gemini` 下的是 Gemini 路由，其余都是 Claude 路由。 */
export function platformForRoutePrefix(prefix: string): Platform {
  const value = normalizeRoutePrefix(prefix);
  const gemini = PLATFORM_ADDRESS_PREFIX.gemini;
  return value === gemini || value.startsWith(`${gemini}/`) ? "gemini" : "claude";
}
/** 路由的对外前缀（客户端 base URL 的路径部分）：`""` → `/claude`，`/cc` → `/claude/cc`，`/dfcache/team` → `/claude/team`。 */
export function publicRoutePrefix(prefix: string): string {
  const value = normalizeRoutePrefix(prefix);
  if (platformForRoutePrefix(value) !== "claude") return value;
  const claude = PLATFORM_ADDRESS_PREFIX.claude;
  return value.startsWith(CUSTOM_ROUTE_PREFIX) ? `${claude}/${value.slice(CUSTOM_ROUTE_PREFIX.length)}` : `${claude}${value}`;
}
/** 控制台里展示路由用的写法：对外前缀。 */
export function displayRoutePrefix(prefix: string): string {
  return publicRoutePrefix(prefix);
}
/**
 * 路由自己起的名称；没填、或者只是照抄了路由键 / 地址时返回空串（没填名称时保存的就是路由键）。
 * 展示时空名称只写地址，避免出现 "/cc /claude/cc" 这样的重复。
 */
export function routeCustomName(route: { prefix: string; name?: string | null }): string {
  const name = (route.name ?? "").trim();
  const key = normalizeRoutePrefix(route.prefix);
  return name === key || name === (key || "/") || name === publicRoutePrefix(key) ? "" : name;
}
/** 账号路由规则、密钥允许路由里的一项（路由键或通配符 `*`）的展示写法。 */
export function displayRouteRule(rule: string): string {
  return rule.trim() === "*" ? "*" : publicRoutePrefix(rule);
}
/** 路由名：对外前缀里平台之后的那一段；平台的默认路由为空串。 */
export function routeNameFromPrefix(prefix: string): string {
  return publicRoutePrefix(prefix).split("/").slice(2).join("/");
}
/**
 * 对外路径 → 内部路径（路由键 + 接口路径），没有平台前缀时返回 null。用量记录里存的是内部路径，
 * 按入口筛选时要把用户输入的对外地址换算回去。
 */
export function internalRoutePath(path: string): string | null {
  const gemini = PLATFORM_ADDRESS_PREFIX.gemini;
  if (path === gemini || path.startsWith(`${gemini}/`)) return path;
  const claude = PLATFORM_ADDRESS_PREFIX.claude;
  if (path !== claude && !path.startsWith(`${claude}/`)) return null;
  const rest = path.slice(claude.length);
  const segment = rest.replace(/^\/+/, "").split("/")[0] ?? "";
  const builtin = (BUILTIN_ROUTE_PREFIXES as readonly string[]).includes(`/${segment}`);
  if (!segment || builtin || CLAUDE_ROOT_PATH_SEGMENTS.includes(segment)) return rest || "/";
  return `${CUSTOM_ROUTE_PREFIX.replace(/\/$/, "")}${rest}`;
}
/** 注入预览接口的路由写法：默认路由是 `/v1`（`/` 会被拒绝），其余为归一化前缀。 */
export function previewRoutePrefix(prefix: string): string {
  return normalizeRoutePrefix(prefix) || "/v1";
}

/** 用量里无法从入口解析出路由前缀时的键。 */
export const UNKNOWN_USAGE_ROUTE = "unknown";
/** 用量与筛选里的路由键：Claude 默认路由为 `/`，其它为归一化的路由键（与后端口径一致）。 */
export function usageRouteKey(prefix: string): string {
  return normalizeRoutePrefix(prefix) || "/";
}
/** 用量路由键的展示写法：对外前缀；`unknown` 原样返回。 */
export function displayUsageRoute(routeKey: string): string {
  return routeKey === UNKNOWN_USAGE_ROUTE ? routeKey : publicRoutePrefix(routeKey);
}
/**
 * 从入口路径推路由前缀，与后端 `usage_route_prefix_for_endpoint` 同一口径：入口固定是
 * `{前缀}/v1/...` 或 `{前缀}/v1beta/...`，取最后一个版本段之前的部分（路由名本身含 `v1` 也不会截错）；
 * 前缀为空是默认路由 `/`；空或 `unknown` 返回 `unknown`；不含版本段的路径原样返回。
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
/**
 * 用量记录里的入口（内部路径）→ 展示用的对外地址；推不出路由的入口原样返回。
 * 已经是对外地址（以平台开头）的也原样返回：内部路径不会以 `/claude` 开头，`/gemini` 下内外一致。
 */
export function publicEndpointPath(endpoint: string | null | undefined): string {
  const value = (endpoint ?? "").trim();
  if (internalRoutePath(value) !== null) return value;
  const route = routePrefixForEndpoint(value);
  if (route === UNKNOWN_USAGE_ROUTE || route === value || !value.startsWith("/")) return value;
  const key = route === "/" ? "" : route;
  return `${publicRoutePrefix(key)}${value.slice(key.length)}`;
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

/** 自定义路由名归一化：只允许 1–64 个小写字母、数字、`.`、`_`、`-`；非法返回 null。 */
export function normalizeCustomRouteName(name: string): string | null {
  const value = name.trim().replace(/^\/+|\/+$/g, "").toLowerCase();
  if (!value || value.length > 64 || !/^[a-z0-9._-]+$/.test(value)) return null;
  return value;
}
/** 新建路由时名字不能用的原因；可用时为 null。空名字表示平台的默认路由。 */
export function routeNameError(platform: Platform, name: string): string | null {
  const value = name.trim().replace(/^\/+|\/+$/g, "").toLowerCase();
  if (!value) return null;
  if (!normalizeCustomRouteName(value)) return "路由名只能由 1–64 个小写字母、数字、点、下划线或短横线组成";
  const reserved = platform === "claude" ? CLAUDE_ROOT_PATH_SEGMENTS : GEMINI_RESERVED_ROUTE_NAMES;
  if (reserved.includes(value)) return `${value} 是接口路径的一部分，不能用作路由名`;
  return null;
}
/**
 * 平台 + 路由名 → 路由键（写进配置的 `prefix`）；名字非法返回 null。空名字是平台的默认路由。
 * Claude：`""`、内置的 `/cc` `/ha` `/na`、其余 `/dfcache/{name}`；Gemini：`/gemini`、`/gemini/{name}`。
 */
export function routePrefixForPlatform(platform: Platform, name: string): string | null {
  if (routeNameError(platform, name)) return null;
  const value = name.trim().replace(/^\/+|\/+$/g, "").toLowerCase();
  if (platform === "gemini") return value ? `${PLATFORM_ADDRESS_PREFIX.gemini}/${value}` : PLATFORM_ADDRESS_PREFIX.gemini;
  if (!value) return "";
  return (BUILTIN_ROUTE_PREFIXES as readonly string[]).includes(`/${value}`) ? `/${value}` : `${CUSTOM_ROUTE_PREFIX}${value}`;
}
/** 把用户输入（名字或完整前缀）归一化成 `/dfcache/{name}`；非法返回 null。 */
export function normalizeCustomRoutePrefix(input: string): string | null {
  const trimmed = input.trim().replace(/\/+$/, "");
  const lower = (trimmed.startsWith("/") ? trimmed : `/${trimmed}`).toLowerCase();
  // 输入可以是完整前缀 /dfcache/team，也可以只是名字 team；单独一个 "dfcache" 不是名字。
  const fixed = CUSTOM_ROUTE_PREFIX.replace(/\/$/, "");
  if (lower === fixed) return null;
  const name = lower.startsWith(CUSTOM_ROUTE_PREFIX) ? lower.slice(CUSTOM_ROUTE_PREFIX.length) : lower.replace(/^\//, "");
  const normalized = normalizeCustomRouteName(name);
  return normalized ? `${CUSTOM_ROUTE_PREFIX}${normalized}` : null;
}
/** 自定义前缀去掉固定部分后的名字；内置或非法返回 null。 */
export function customRouteName(prefix: string): string | null {
  const normalized = normalizeRoutePrefix(prefix);
  return normalized.startsWith(CUSTOM_ROUTE_PREFIX) ? normalized.slice(CUSTOM_ROUTE_PREFIX.length) : null;
}

/** 路由页的顺序：内置路由在前，其余按对外前缀排（Claude 的在 Gemini 的前面，平台的默认路由排在该平台最前）。 */
export function sortRoutes<T extends { prefix: string }>(routes: T[]): T[] {
  const order: readonly string[] = BUILTIN_ROUTE_PREFIXES;
  return [...routes].sort((a, b) => {
    const ap = normalizeRoutePrefix(a.prefix),
      bp = normalizeRoutePrefix(b.prefix);
    const ai = order.indexOf(ap),
      bi = order.indexOf(bp);
    return ai >= 0 || bi >= 0
      ? (ai < 0 ? 99 : ai) - (bi < 0 ? 99 : bi)
      : publicRoutePrefix(ap).localeCompare(publicRoutePrefix(bp));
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

// ─── 接入地址：客户端的 base 是路由的对外前缀，平台开头（/claude、/claude/cc、/gemini/team）────

export function routeBasePath(prefix: string): string {
  return publicRoutePrefix(prefix);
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
  if (type === "no_cache") return ["请求不进入缓存计算"];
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
  if (type === "no_cache") return ["请求不进入缓存计算"];
  if (type === "bounded_high_cache") return [`输入上限 ${formatTokens(policy.reportedUsage?.input?.maxTokens)}`, ns];
  if (type === "current_high_cache") return [`命中读取 ${formatRatio(policy.simulation?.targetReadRatio)}`, ns];
  if (type === "prefix_tool") return [`覆盖率 ${formatRatio(policy.prefixTool?.coverageRatio)}`, `增量写入 ${policy.prefixTool?.incrementalCreateEnabled === false ? "关闭" : "开启"}`];
  if (type === "stable_segment_cache") return [`覆盖率 ${formatRatio(policy.stableSegment?.coverageRatio)}`, ns];
  return [`覆盖率 ${formatRatio(policy.prefixToolPlus?.coverageRatio)}`, `输入 ${policy.prefixToolPlus?.shaping?.input?.multiplier ?? 1}×`];
}
