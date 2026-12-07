import type {
  AccountRoutePolicy,
  CacheRoutePolicyPatch,
  InjectionItemOverride,
  PromptCacheStrategyType,
  ReportedUsagePathPolicy,
  RouteFeatureOverride,
} from "./api";
export type RouteRuleMode = "allow_all" | "allow_list" | "deny_list";

export interface RoutePolicy {
  routeMode: RouteRuleMode;
  routeRules: string[];
}

export interface RouteScenarioContent {
  routes: import("./routes").RouteConfig[];
  externalAccounts: AccountRoutePolicy[];
}

export interface RouteScenario {
  id: number;
  name: string;
  description?: string | null;
  content: RouteScenarioContent;
  revision: number;
  createdAt: string;
  updatedAt: string;
}

export interface RouteScenarioListResponse {
  scenarios: RouteScenario[];
  activeScenarioId?: number | null;
  activeInSync: boolean;
}

export interface RouteScenarioOptions {
  routes: string[];
  externalAccounts: RouteScenarioAccountOption[];
}

export interface SaveRouteScenarioRequest {
  name: string;
  description?: string;
  content: RouteScenarioContent;
}

export type RouteScenarioItemKind = "account" | "external_account";

export interface RouteScenarioItemKey {
  kind: RouteScenarioItemKind;
  id: number;
}

export interface RouteScenarioChange extends RouteScenarioItemKey {
  label: string;
  before: string;
  after: string;
}

export interface RouteScenarioPreview {
  changes: RouteScenarioChange[];
  unchanged: number;
  missingAccounts: RouteScenarioItemKey[];
  unknownRoutes: string[];
  uncoveredExternalRoutes: string[];
  uncoveredExternalRoutesByPlatform?: Record<Platform, string[]>;
}

export interface RouteScenarioApplyItem extends RouteScenarioItemKey {
  label: string;
  success: boolean;
  error?: string;
}

export interface RouteScenarioApplyResponse {
  total: number;
  success: number;
  failed: number;
  skipped: number;
  items: RouteScenarioApplyItem[];
}

export interface RouteScenarioAccountOption extends RoutePolicy {
  id: number;
  label: string;
}
export interface RouteRule {
  mode: RouteRuleMode;
  rules: string[];
}
export type Platform = "claude" | "gemini";
export interface RoutePlatformConfig {
  enabled?: boolean;
  /** null 与省略均继承路由 modelRule；空对象规则表示显式替换为全部允许。 */
  modelRule?: RouteRule | null;
}
export type RoutePlatforms = Partial<Record<Platform, RoutePlatformConfig>>;

export interface RouteConfig {
  /** 稳定标识；新建时为 0，由后端分配。 */
  id: number;
  prefix: string;
  name: string;
  enabled: boolean;
  cachePolicy: CacheRoutePolicyPatch;
  reportedUsage?: ReportedUsagePathPolicy | null;
  features: RouteFeatureOverride;
  promptInjection: Partial<Record<string, InjectionItemOverride>>;
  accountRule: RouteRule;
  modelRule: RouteRule;
  platforms?: RoutePlatforms;
}
/** 某个平台可以挂的缓存策略与该平台的缓存能力。 */
export interface PlatformCacheStrategies {
  platform: Platform;
  defaultStrategy: PromptCacheStrategyType | null;
  strategies: PromptCacheStrategyType[];
  capabilities: {
    cacheWrite: boolean;
    cacheWriteTtlSplit: boolean;
    explicitCacheMarker: boolean;
  };
  /** 路由参数里对这个平台不生效的那些。 */
  ignoredParameters: string[];
}
/** 平台 ↔ 缓存策略的绑定目录（`GET /cache-strategies/catalog`）。 */
export interface CacheStrategyCatalog {
  platforms: PlatformCacheStrategies[];
  strategies: Array<{ type: PromptCacheStrategyType; platforms: Platform[] }>;
}
export interface RouteEffective {
  prefix: string;
  cachePolicy: Record<string, unknown>;
  features: Record<string, unknown>;
  injections: Record<string, unknown>;
  accountRule: RouteRule;
  modelRule: RouteRule;
  platforms?: Record<
    Platform,
    {
      enabled: boolean;
      modelRule: RouteRule;
      /** 这个平台入口实际挂的缓存策略；入口没开时为 null。 */
      cacheStrategy?: PromptCacheStrategyType | null;
      cacheWrite?: boolean;
    }
  >;
  sources: Record<string, string>;
}
export interface AccountEffective {
  id: number;
  parameters: Record<string, unknown>;
  sources: Record<string, string>;
}
