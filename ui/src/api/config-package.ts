export interface ConfigPackage {
  formatVersion: 1 | 2;
  exportedAt: string;
  accounts: unknown[];
  runtimeConfig: Record<string, unknown>;
  routeScenarios: unknown[];
  modelPricing: unknown[];
  manualModels: unknown[];
  requestApiKeys: unknown[];
}

const collections = ["accounts", "routeScenarios", "modelPricing", "manualModels", "requestApiKeys"] as const;
const platformCollections = ["accounts", "modelPricing", "manualModels"] as const;

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function parseConfigPackage(value: unknown): ConfigPackage {
  if (!isObject(value) || (value.formatVersion !== 1 && value.formatVersion !== 2)) throw new Error("配置包 formatVersion 必须为 1 或 2");
  if (typeof value.exportedAt !== "string" || !isObject(value.runtimeConfig) || collections.some((key) => !Array.isArray(value[key]))) throw new Error("配置包缺少必要集合或运行配置");
  for (const key of platformCollections) {
    for (const item of value[key] as unknown[]) {
      if (!isObject(item)) throw new Error(`${key} 条目必须为对象`);
      if (item.platform !== "claude" && item.platform !== "gemini" && !(value.formatVersion === 1 && !("platform" in item))) throw new Error(`${key} 条目缺少有效平台；仅 v1 缺省平台按 Claude 补齐`);
    }
  }
  return value as unknown as ConfigPackage;
}

export function configPlatformCounts(bundle: ConfigPackage) {
  const counts = {
    claude: { accounts: 0, modelPricing: 0, manualModels: 0 },
    gemini: { accounts: 0, modelPricing: 0, manualModels: 0 },
  };
  let legacyDefaults = 0;
  for (const key of platformCollections) {
    for (const value of bundle[key]) {
      const item = value as Record<string, unknown>;
      const legacy = bundle.formatVersion === 1 && !("platform" in item);
      const platform = legacy ? "claude" : item.platform;
      if (platform === "claude" || platform === "gemini") counts[platform][key]++;
      if (legacy) legacyDefaults++;
    }
  }
  return { counts, legacyDefaults };
}

export function configContainsRedacted(value: unknown): boolean {
  if (value === "<redacted>") return true;
  if (Array.isArray(value)) return value.some(configContainsRedacted);
  return isObject(value) && Object.values(value).some(configContainsRedacted);
}
