import type { Platform, RouteConfig } from "../../types/routes.ts";
import { routePlatform } from "../routes/route-platforms.ts";
import { normalizeRoutePrefix, sortRoutes } from "../routes/route-utils.ts";

/** 接入示例用的路由前缀；某个平台没有可用路由时为 null。根路由的前缀是空串。 */
export type AccessRoutePrefixes = Record<Platform, string | null>;

/**
 * 一条路由只绑定一个平台，客户端要指向绑定了自己平台的路由：
 * 在该平台已启用的路由里优先取 `/cc`，其次按路由页的顺序取第一条。
 */
export function accessRoutePrefix(
  routes: ReadonlyArray<Pick<RouteConfig, "prefix" | "enabled" | "platform">>,
  platform: Platform,
): string | null {
  const candidates = sortRoutes(routes.filter((route) => route.enabled && routePlatform(route) === platform));
  const chosen = candidates.find((route) => normalizeRoutePrefix(route.prefix) === "/cc") ?? candidates[0];
  return chosen ? normalizeRoutePrefix(chosen.prefix) : null;
}

/** 路由列表还没读到时的默认：Claude 用内置的 `/cc`，Gemini 没有内置路由。 */
export const DEFAULT_ACCESS_PREFIXES: AccessRoutePrefixes = { claude: "/cc", gemini: null };

export function clientAccessExamples(origin: string, prefixes: AccessRoutePrefixes = DEFAULT_ACCESS_PREFIXES) {
  const base = origin.replace(/\/+$/, "");
  const claude = `${base}${prefixes.claude ?? "/<Claude 路由前缀>"}`;
  const gemini = `${base}${prefixes.gemini ?? "/<Gemini 路由前缀>"}`;
  return {
    claude: {
      auth: "x-api-key: <请求 Key> 或 Authorization: Bearer <请求 Key>",
      env: `ANTHROPIC_API_KEY=<请求 Key>\nANTHROPIC_BASE_URL=${claude}`,
      curl: `curl '${claude}/v1/models' -H 'x-api-key: <请求 Key>'`,
    },
    gemini: {
      auth: "x-goog-api-key: <请求 Key>、?key=<请求 Key> 或 Authorization: Bearer <请求 Key>",
      curl: `curl '${gemini}/v1beta/models' -H 'x-goog-api-key: <请求 Key>'`,
      generate: `${gemini}/v1beta/models/<真实模型 ID>:generateContent`,
    },
  };
}
