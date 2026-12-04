import type { Platform } from "../../types/routes";
import type { AccountsConfig, PlatformCapacityOverride } from "../../types/accounts";

export const CAPACITY_FIELDS = [
  { key: "globalMaxConcurrentRequests", label: "全局并发上限", zero: "0 表示不限制" },
  { key: "maxQueuedRequests", label: "最大排队请求数", zero: "0 表示不允许排队" },
] as const;
export type CapacityField = (typeof CAPACITY_FIELDS)[number]["key"];
export type PlatformCapacityDraft = Record<Platform, Record<CapacityField, string>>;

export function capacityDraft(accounts: Pick<AccountsConfig, "platforms">): PlatformCapacityDraft {
  const value = (platform: Platform, key: CapacityField) => {
    const n = accounts.platforms?.[platform]?.[key];
    return n == null ? "" : String(n);
  };
  return {
    claude: { globalMaxConcurrentRequests: value("claude", "globalMaxConcurrentRequests"), maxQueuedRequests: value("claude", "maxQueuedRequests") },
    gemini: { globalMaxConcurrentRequests: value("gemini", "globalMaxConcurrentRequests"), maxQueuedRequests: value("gemini", "maxQueuedRequests") },
  };
}

export function parseCapacityOverride(text: string): number | undefined {
  if (!text.trim()) return undefined;
  const value = Number(text);
  if (!Number.isInteger(value) || value < 0 || value > 100_000) throw new Error("平台容量必须是 0 到 100000 的整数，或留空继承");
  return value;
}

export function buildCapacityOverrides(draft: PlatformCapacityDraft): Partial<Record<Platform, PlatformCapacityOverride>> {
  const result: Partial<Record<Platform, PlatformCapacityOverride>> = {};
  for (const platform of ["claude", "gemini"] as const) {
    const item: PlatformCapacityOverride = {};
    for (const { key } of CAPACITY_FIELDS) {
      const value = parseCapacityOverride(draft[platform][key]);
      if (value !== undefined) item[key] = value;
    }
    if (Object.keys(item).length) result[platform] = item;
  }
  return result;
}
