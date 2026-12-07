import { navigationPlatform, withNavigationPlatform } from "@/lib/platform-navigation";
import { enabledRoutePlatforms, ROUTE_PLATFORMS, routePlatformEndpoint } from "./route-platforms";
import {
  bindRouteToPlatform,
  boundWithoutCacheWrite,
  CACHE_STRATEGY_LABELS,
  defaultStrategyForPlatforms,
  platformListLabel,
  routeBoundPlatforms,
  strategiesForPlatforms,
  strategyBindingError,
} from "@/features/cache-policies/platform-strategies";
import { useUnsavedChangesGuard } from "@/hooks/use-unsaved-changes-guard";
import { useRuntimeConfig, useUpdateRuntimeConfig } from "@/hooks/use-runtime-config";
import { useAccounts } from "@/hooks/use-accounts";
import {
  EmptyState,
  ErrorState,
  Field,
  LoadingState,
  ModalShell,
  PageContainer,
  PageHeader,
  SectionCard,
  StatCard,
  StatGrid,
  useConfirm,
} from "@/components/patterns";
import {
  CONFIG_FIELD_GRID_CLASS,
  CONFIG_FIELD_GRID_STYLE,
  ConfigFieldCell,
  ConfigNumberControl,
} from "@/components/patterns/config-fields";
import {
  Badge,
  Button,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
  Input,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  Switch,
} from "@/components/ui";
import { CACHE_STRATEGIES } from "@/features/cache-policies/route-cache-editor";
import { RoutePolicyImportDialog, type ImportedRoutePolicy } from "@/features/cache-policies/route-policy-import-dialog";
import {
  buildRoutePolicyFile,
  downloadRoutePolicyFile,
  routeFromImportedPolicy,
} from "@/features/cache-policies/route-policy-transfer";
import { formatNumber } from "@/lib/format";
import { useCacheStrategyCatalog, useRoutes, useUpdateRoutes } from "@/hooks/use-routes";
import { extractErrorMessage } from "@/lib/utils";
import type { Platform, RouteConfig } from "@/types/routes";
import type { PromptCacheStrategyType, RuntimeConfig } from "@/types/api";
import { Copy, CopyPlus, Download, Edit3, Info, Link2, Plus, Route as RouteIcon, Save, Trash2, Upload } from "lucide-react";
import { useState } from "react";
import { useNavigate, useLocation } from "react-router-dom";
import { toast } from "sonner";
import {
  CUSTOM_ROUTE_PREFIX,
  displayRoutePrefix,
  isBuiltinRoute,
  normalizeCustomRoutePrefix,
  normalizeRoutePrefix,
  routeBaseUrl,
  routeClaudeCodeEnv,
  routeEditorPath,
  routePolicySummary,
  sortRoutes,
} from "./route-utils";

function strategyLabel(type?: string): string {
  return CACHE_STRATEGIES.find(([key]) => key === type)?.[1] ?? "模拟高缓存";
}

function enabledInjectionCount(route: RouteConfig, runtime?: RuntimeConfig): number {
  return Object.entries(runtime?.promptInjection.defaults ?? {}).filter(
    ([id, value]) => route.promptInjection[id]?.enabled ?? value.enabled,
  ).length;
}

function enabledFeatureCount(route: RouteConfig, runtime?: RuntimeConfig): number {
  // “返回请求模型”默认开、只影响响应，不算进请求处理功能的数量。
  const { returnRequestModel: _returnRequestModel, ...features } = { ...runtime?.routeFeatures.defaults, ...route.features }
  return Object.values(features).filter(
    (v) =>
      v !== undefined &&
      v !== null &&
      v !== false &&
      v !== "off" &&
      !(typeof v === "object" && "enabled" in v && !v.enabled),
  ).length;
}

async function copyText(label: string, value: string) {
  try {
    await navigator.clipboard.writeText(value);
    toast.success(`${label}已复制`);
  } catch (error) {
    toast.error(`复制失败: ${extractErrorMessage(error)}`);
  }
}

function RouteCard({
  route,
  runtime,
  accountCount,
  noCacheWrite,
  busy,
  onToggle,
  onEdit,
  onCopy,
  onExport,
  onDelete,
}: {
  route: RouteConfig;
  runtime?: RuntimeConfig;
  accountCount: number | "全部";
  /** 路由绑定的平台都没有缓存写（只绑 Gemini）。 */
  noCacheWrite: boolean;
  busy: boolean;
  onToggle: (enabled: boolean) => void;
  onEdit: () => void;
  onCopy: () => void;
  onExport: () => void;
  onDelete: () => void;
}) {
  const builtIn = isBuiltinRoute(route.prefix);
  const prefix = displayRoutePrefix(route.prefix);
  const baseUrl = routeBaseUrl(route.prefix);
  const injections = enabledInjectionCount(route, runtime);
  const features = enabledFeatureCount(route, runtime);
  return (
    <Card className={`flex h-full flex-col border border-border/70 transition hover:shadow-md ${route.enabled ? "" : "opacity-70"}`}>
      <CardHeader className="items-start gap-3 pb-3">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <CardTitle className="font-mono text-sm">{prefix}</CardTitle>
            {builtIn && <Badge size="xs" tone="secondary">内置</Badge>}
            {enabledRoutePlatforms(route).map(platform=><Badge key={platform} size="xs" className="border bg-transparent text-foreground">{platform==='claude'?'Claude':'Gemini'}</Badge>)}
            {!route.enabled && <Badge size="xs" tone="warning">已停用</Badge>}
          </div>
          <CardDescription className="mt-1 flex flex-wrap items-center gap-x-2">
            <span>{route.name || "未命名"}</span>
            <span className="text-muted-foreground/50">·</span>
            <span>{strategyLabel(route.cachePolicy.cacheType)}</span>
            {noCacheWrite && (route.cachePolicy.cacheType ?? "current_high_cache") !== "no_cache" && (
              <Badge size="xs" tone="neutral" title="这条路由只绑定 Gemini：缓存写入恒为 0，计入 input">无缓存写</Badge>
            )}
          </CardDescription>
        </div>
        <div className="flex shrink-0 items-center gap-1">
          <Switch checked={route.enabled} disabled={busy} onCheckedChange={onToggle} aria-label={`启用 ${prefix}`} />
          <Button variant="ghost" size="icon-xs" title="编辑" aria-label={`编辑 ${prefix}`} onClick={onEdit}><Edit3 /></Button>
          <Button variant="ghost" size="icon-xs" title="复制为新路由" aria-label={`以 ${prefix} 的配置新建路由`} onClick={onCopy}><CopyPlus /></Button>
          <Button variant="ghost" size="icon-xs" title="导出 JSON" aria-label={`导出 ${prefix} 的策略`} onClick={onExport}><Download /></Button>
          {!builtIn && (
            <Button variant="ghost" size="icon-xs" className="text-destructive hover:text-destructive" title="删除" aria-label={`删除 ${prefix}`} disabled={busy} onClick={onDelete}><Trash2 /></Button>
          )}
        </div>
      </CardHeader>
      <CardContent className="mt-auto space-y-3 pt-1">
        <div className="flex min-w-0 items-center gap-1 rounded-md border border-border/70 bg-muted/40 py-1 pl-2.5 pr-1">
          <Link2 className="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
          <span className="min-w-0 flex-1 truncate font-mono text-xs" title={baseUrl}>{baseUrl}</span>
          <Button variant="ghost" size="icon-xs" title="复制完整路由地址" aria-label={`复制 ${prefix} 的完整路由地址`} onClick={() => void copyText("路由地址", baseUrl)}>
            <Copy />
          </Button>
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button variant="ghost" size="xs" title="更多复制方式" aria-label={`${prefix} 的更多复制方式`}>更多</Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuLabel>复制接入信息</DropdownMenuLabel>
              <DropdownMenuSeparator />
              <DropdownMenuItem onSelect={() => void copyText("路由地址", baseUrl)}>Base URL</DropdownMenuItem>
              {ROUTE_PLATFORMS.map(platform=><DropdownMenuItem key={platform.value} onSelect={()=>void copyText(`${platform.label} 接口地址`,routePlatformEndpoint(route.prefix,platform.value))}>{platform.label} 接口地址</DropdownMenuItem>)}
              <DropdownMenuItem onSelect={() => void copyText("Claude Code 环境变量", routeClaudeCodeEnv(route.prefix))}>Claude Code 环境变量</DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </div>
        <div className="flex flex-wrap gap-2">
          {routePolicySummary(route.cachePolicy).map((item) => <Badge key={item} size="xs" tone="neutral">{item}</Badge>)}
          <Badge size="xs" tone="info">注入 {injections}</Badge>
          <Badge size="xs" tone="info">功能 {features}</Badge>
          <Badge size="xs" tone="info">账号 {accountCount}</Badge>
        </div>
      </CardContent>
    </Card>
  );
}

/** 新建路由弹窗：空白新建、复制已有路由或导入策略文件，三者走同一条创建流程。 */
interface CreatorState {
  source: RouteConfig | null;
  name: string;
  routeName: string;
  origin: { kind: "copy" | "import"; route: string | null } | null;
  /** 路由绑定的平台；"source" 是沿用来源路由的平台入口（来源不是恰好绑定一个平台时才有）。 */
  platform: Platform | "source";
  /** 从所选平台绑定的策略里选的缓存策略。 */
  strategy: PromptCacheStrategyType;
}

/** 后端阈值是 i32，且不能为负。 */
const MAX_HIGH_CACHE_THRESHOLD = 2_147_483_647;

export function RoutesPage() {
  const runtime = useRuntimeConfig();
  const updateRuntime = useUpdateRuntimeConfig();
  const accounts = useAccounts();
  const query = useRoutes();
  const update = useUpdateRoutes();
  const strategyCatalog = useCacheStrategyCatalog();
  const navigate = useNavigate();
  const { search } = useLocation();
  const confirm = useConfirm();
  const [creator, setCreator] = useState<CreatorState | null>(null);
  const [importOpen, setImportOpen] = useState(false);
  /** 阈值输入框的草稿；null 表示未改动，显示已保存的值。 */
  const [thresholdDraft, setThresholdDraft] = useState<number | null>(null);
  // hooks 必须在条件 return 之前调用。
  useUnsavedChangesGuard(
    thresholdDraft !== null &&
      runtime.data !== undefined &&
      thresholdDraft !== runtime.data.highCacheThreshold &&
      !updateRuntime.isPending,
    "缓存命中判定阈值还没有保存，离开后会丢失。",
  );

  const save = async (routes: RouteConfig[], message = "路由已保存") => {
    try {
      await update.mutateAsync(routes);
      toast.success(message);
    } catch (error) {
      toast.error(extractErrorMessage(error));
    }
  };

  if (query.isLoading) return <LoadingState text="加载路由..." />;
  if (query.error)
    return <ErrorState title="加载路由失败" message={extractErrorMessage(query.error)} action={<Button variant="outline" onClick={() => query.refetch()}>重试</Button>} />;

  const routes = query.data ?? [];
  const sorted = sortRoutes(routes);
  const builtinCount = routes.filter((r) => isBuiltinRoute(r.prefix)).length;
  const customCount = routes.length - builtinCount;
  const disabledCount = routes.filter((r) => !r.enabled).length;
  const describeAccountCount = (count: number | "全部") =>
    count === "全部" ? "当前所有账号都可承接这个入口。" : count > 0 ? `当前有 ${count} 个账号可承接这个入口。` : "";
  const accountCountFor = (route: RouteConfig): number | "全部" => {
    if (route.accountRule.mode === "allow_all") return "全部";
    const list = accounts.data?.accounts ?? [];
    return list.filter((a) =>
      route.accountRule.mode === "allow_list"
        ? route.accountRule.rules.includes("*") || route.accountRule.rules.includes(String(a.id))
        : !route.accountRule.rules.includes("*") && !route.accountRule.rules.includes(String(a.id)),
    ).length;
  };

  const emptyRoute = (): RouteConfig => ({
    id: 0,
    prefix: "",
    name: "",
    enabled: true,
    cachePolicy: {},
    features: {},
    promptInjection: {},
    accountRule: { mode: "allow_all", rules: [] },
    modelRule: { mode: "allow_all", rules: [] },
  });
  /** 新建流程按 路由 → 平台 → 策略 走：先定平台，策略只从该平台绑定的里面选。 */
  const creatorPlatformsOf = (platform: CreatorState["platform"], source: RouteConfig | null): Platform[] =>
    platform === "source" ? (source ? routeBoundPlatforms(source) : []) : [platform];
  const strategyFor = (platforms: Platform[], wanted: PromptCacheStrategyType | null): PromptCacheStrategyType =>
    wanted && strategiesForPlatforms(strategyCatalog, platforms).includes(wanted)
      ? wanted
      : defaultStrategyForPlatforms(strategyCatalog, platforms) ?? wanted ?? "current_high_cache";
  const creatorBinding = (source: RouteConfig | null): Pick<CreatorState, "platform" | "strategy"> => {
    const sourcePlatforms = source ? routeBoundPlatforms(source) : [];
    const platform: CreatorState["platform"] = source
      ? sourcePlatforms.length === 1
        ? sourcePlatforms[0]
        : "source"
      : navigationPlatform(search) ?? "claude";
    const wanted = source ? source.cachePolicy.cacheType ?? "current_high_cache" : null;
    return { platform, strategy: strategyFor(creatorPlatformsOf(platform, source), wanted) };
  };
  const openCreator = (source: RouteConfig | null) =>
    setCreator({
      source,
      name: "",
      routeName: source ? `${source.name || displayRoutePrefix(source.prefix)} 副本` : "",
      origin: source ? { kind: "copy", route: displayRoutePrefix(source.prefix) } : null,
      ...creatorBinding(source),
    });
  /** 导入的策略进入同一条新建流程，前缀重新填写。 */
  const openImportedCreator = (imported: ImportedRoutePolicy) => {
    setImportOpen(false);
    const source = routeFromImportedPolicy(imported.policy);
    setCreator({
      source,
      name: "",
      routeName: imported.name ?? "",
      origin: { kind: "import", route: imported.sourceRoute },
      ...creatorBinding(source),
    });
  };
  const exportRoute = (route: RouteConfig) => {
    downloadRoutePolicyFile(buildRoutePolicyFile(route));
    toast.success(`已导出 ${displayRoutePrefix(route.prefix)} 的路由策略`);
  };
  const savedThreshold = runtime.data?.highCacheThreshold ?? 0;
  const threshold = thresholdDraft ?? savedThreshold;
  const thresholdValid = Number.isInteger(threshold) && threshold >= 0 && threshold <= MAX_HIGH_CACHE_THRESHOLD;
  const saveThreshold = async () => {
    if (!thresholdValid) return;
    try {
      await updateRuntime.mutateAsync({ highCacheThreshold: threshold });
      setThresholdDraft(null);
      toast.success("缓存命中判定阈值已保存");
    } catch (error) {
      toast.error(extractErrorMessage(error));
    }
  };
  const normalizedNewPrefix = creator ? normalizeCustomRoutePrefix(creator.name) : null;
  const duplicate = normalizedNewPrefix != null && routes.some((r) => normalizeRoutePrefix(r.prefix) === normalizedNewPrefix);
  const creatorPlatforms = creator ? creatorPlatformsOf(creator.platform, creator.source) : [];
  const creatorStrategies = strategiesForPlatforms(strategyCatalog, creatorPlatforms);
  const creatorBindingError = creator ? strategyBindingError(strategyCatalog, creatorPlatforms, creator.strategy) : null;
  const creatorNoCacheWrite = boundWithoutCacheWrite(strategyCatalog, creatorPlatforms);
  const sourceBoundPlatforms = creator?.source ? routeBoundPlatforms(creator.source) : [];
  const choosePlatform = (platform: CreatorState["platform"]) => {
    if (!creator) return;
    // 换平台后原策略仍然可选就保留，否则落到新平台的默认策略。
    setCreator({ ...creator, platform, strategy: strategyFor(creatorPlatformsOf(platform, creator.source), creator.strategy) });
  };
  const create = async () => {
    if (!creator || !normalizedNewPrefix || duplicate || creatorBindingError) return;
    const base = creator.source ? structuredClone(creator.source) : emptyRoute();
    const bound = creator.platform === "source" ? base : bindRouteToPlatform(base, creator.platform);
    // 策略没换就保留来源的策略参数；换了策略（或空白新建）按新策略的模板起步。
    const sourceStrategy = creator.source ? creator.source.cachePolicy.cacheType ?? "current_high_cache" : null;
    const cachePolicy = sourceStrategy === creator.strategy ? bound.cachePolicy : { cacheType: creator.strategy };
    const next: RouteConfig = { ...bound, cachePolicy, id: 0, prefix: normalizedNewPrefix, name: creator.routeName.trim() || normalizedNewPrefix, enabled: true };
    try {
      const saved = await update.mutateAsync([...routes, next]);
      const created = saved.find((r) => normalizeRoutePrefix(r.prefix) === normalizedNewPrefix);
      toast.success(`路由 ${normalizedNewPrefix} 已创建`);
      setCreator(null);
      if (created) navigate(withNavigationPlatform(routeEditorPath(created.id), search));
    } catch (error) {
      toast.error(extractErrorMessage(error));
    }
  };

  return (
    <PageContainer>
      <PageHeader
        actions={
          <>
            <Button variant="outline" onClick={() => setImportOpen(true)}>
              <Upload />
              导入
            </Button>
            <Button onClick={() => openCreator(null)}>
              <Plus />
              新增路由
            </Button>
          </>
        }
      />

      <StatGrid min="12rem">
        <StatCard title="路由" value={routes.length} desc={`内置 ${builtinCount} · 自定义 ${customCount}`} icon={<RouteIcon />} tone="primary" />
        <StatCard title="已停用" value={disabledCount} desc={disabledCount ? "停用的入口返回 404" : "全部入口可用"} icon={<RouteIcon />} tone={disabledCount ? "warning" : "success"} />
        <StatCard title="自定义前缀" value={CUSTOM_ROUTE_PREFIX.replace(/\/$/, "")} desc="自定义路由统一挂在这个前缀下，与内置入口隔离" icon={<Link2 />} tone="info" />
        <StatCard title="命中判定阈值" value={runtime.data ? `${formatNumber(savedThreshold)} Token` : "—"} desc="用量页“缓存命中较高”的统计阈值" icon={<Info />} tone="warning" />
      </StatGrid>

      <SectionCard
        title="路由"
        description="每个入口独立配置缓存策略、提示词注入、路由功能与账号/模型规则。内置路由不能删除；自定义路由通过 /dfcache/{name} 管理。"
        icon={<RouteIcon />}
      >
        {sorted.length === 0 ? (
          <EmptyState title="暂无路由" />
        ) : (
          <div className="grid gap-4 xl:grid-cols-2">
            {sorted.map((route) => (
              <RouteCard
                key={route.id}
                route={route}
                runtime={runtime.data}
                accountCount={accountCountFor(route)}
                noCacheWrite={boundWithoutCacheWrite(strategyCatalog, routeBoundPlatforms(route))}
                busy={update.isPending}
                onToggle={async (enabled) => {
                  // 停用会让该入口立刻返回 404，先确认；启用没有破坏性，直接保存。
                  if (!enabled) {
                    const ok = await confirm({
                      title: "停用路由",
                      message: `停用 ${displayRoutePrefix(route.prefix)} 后该入口立即返回 404，使用它的客户端会失败。${describeAccountCount(accountCountFor(route))}`,
                      confirmText: "停用",
                      tone: "danger",
                    });
                    if (!ok) return;
                  }
                  save(
                    routes.map((item) => (item.id === route.id ? { ...item, enabled } : item)),
                    enabled ? `${displayRoutePrefix(route.prefix)} 已启用` : `${displayRoutePrefix(route.prefix)} 已停用`,
                  );
                }}
                onEdit={() => navigate(withNavigationPlatform(routeEditorPath(route.id), search))}
                onCopy={() => openCreator(route)}
                onExport={() => exportRoute(route)}
                onDelete={async () => {
                  if (
                    await confirm({
                      title: "删除路由",
                      message: `删除 ${displayRoutePrefix(route.prefix)} 后该入口立即返回 404，使用它的客户端会失败。`,
                      confirmText: "删除",
                      tone: "danger",
                    })
                  )
                    save(routes.filter((item) => item.id !== route.id), `路由 ${displayRoutePrefix(route.prefix)} 已删除`);
                }}
              />
            ))}
          </div>
        )}
      </SectionCard>

      <SectionCard
        title="统计展示"
        description="只影响用量页的统计口径，不改变请求处理和返回给客户端的 usage。"
        icon={<Info />}
      >
        <div className="flex flex-wrap items-end gap-x-8 gap-y-4">
          <div className={`${CONFIG_FIELD_GRID_CLASS} min-w-0 flex-1`} style={CONFIG_FIELD_GRID_STYLE}>
            <ConfigFieldCell
              id="high-cache-threshold"
              label="缓存命中判定阈值"
              description={
                thresholdValid
                  ? "单次请求的缓存读取达到这个 Token 数，用量页把它计入“缓存命中较高”。"
                  : `请输入 0 到 ${formatNumber(MAX_HIGH_CACHE_THRESHOLD)} 之间的整数。`
              }
            >
              <ConfigNumberControl
                id="high-cache-threshold"
                value={threshold}
                unit="Token"
                min={0}
                step={1}
                disabled={!runtime.data}
                onChange={setThresholdDraft}
              />
            </ConfigFieldCell>
          </div>
          <Button
            variant="outline"
            disabled={!runtime.data || updateRuntime.isPending || !thresholdValid || threshold === savedThreshold}
            title={threshold === savedThreshold ? "没有未保存的修改" : undefined}
            onClick={() => void saveThreshold()}
          >
            <Save />
            保存阈值
          </Button>
        </div>
      </SectionCard>

      {importOpen && (
        <RoutePolicyImportDialog
          accountIds={(accounts.data?.accounts ?? []).map((account) => account.id)}
          onClose={() => setImportOpen(false)}
          onImport={openImportedCreator}
        />
      )}

      <ModalShell
        open={creator !== null}
        onClose={() => setCreator(null)}
        title={
          creator?.origin?.kind === "copy"
            ? `复制路由 · 来自 ${creator.origin.route}`
            : creator?.origin?.kind === "import"
              ? `导入路由策略${creator.origin.route ? ` · 来自 ${creator.origin.route}` : ""}`
              : "新增路由"
        }
        description={
          creator?.origin?.kind === "copy"
            ? "缓存、注入、功能与规则都会复制；路由前缀需要重新填写。"
            : creator?.origin?.kind === "import"
              ? "已填入导入的缓存策略、usage 整形、提示词注入、路由功能与账号/模型规则；路由不会导入，前缀需要重新填写。创建后进入编辑页核对。"
              : "自定义路由固定挂在 /dfcache/ 下，只填后缀名。创建后进入编辑页配置策略。"
        }
        footer={
          <>
            <Button variant="outline" onClick={() => setCreator(null)} disabled={update.isPending}>取消</Button>
            <Button disabled={update.isPending || !normalizedNewPrefix || duplicate || creatorBindingError !== null} onClick={create}>
              <Plus />
              创建并编辑
            </Button>
          </>
        }
      >
        {creator && (
          <div className="space-y-5">
            <Field
              label="路由前缀"
              htmlFor="route-create-name"
              required
              description={
                duplicate
                  ? "这个前缀已存在"
                  : creator.name.trim() && !normalizedNewPrefix
                    ? "名字只允许小写字母、数字、点、下划线或短横线，不超过 64 个字符"
                    : normalizedNewPrefix
                      ? `完整前缀 ${normalizedNewPrefix}，请求地址 ${creatorPlatforms.length ? creatorPlatforms.map((platform) => routePlatformEndpoint(normalizedNewPrefix, platform, "")).join(" 、 ") : `${normalizedNewPrefix}/v1/messages`}`
                      : "固定前缀用于避开内置路由，只能填后缀名，例如 team-a"
              }
              error={duplicate ? "前缀重复" : undefined}
            >
              <div className="flex items-stretch overflow-hidden rounded-md border border-input bg-card focus-within:ring-2 focus-within:ring-ring">
                <div className="flex items-center border-r border-input bg-muted/30 px-3 font-mono text-sm text-muted-foreground">{CUSTOM_ROUTE_PREFIX}</div>
                <Input
                  id="route-create-name"
                  className="min-w-0 border-0 shadow-none focus-visible:ring-0"
                  placeholder="team-a"
                  autoFocus
                  value={creator.name}
                  onChange={(e) => setCreator({ ...creator, name: e.target.value })}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") void create();
                  }}
                />
              </div>
            </Field>
            <Field label="名称" htmlFor="route-create-title" description="显示在列表与用量统计里；留空用前缀">
              <Input id="route-create-title" value={creator.routeName} onChange={(e) => setCreator({ ...creator, routeName: e.target.value })} />
            </Field>
            <Field
              label="平台"
              htmlFor="route-create-platform"
              required
              description="路由绑定的平台决定入口协议和可选的缓存策略；创建后可以在编辑页的“平台入口”里调整。"
            >
              <Select value={creator.platform} onValueChange={(value) => choosePlatform(value as CreatorState["platform"])}>
                <SelectTrigger id="route-create-platform"><SelectValue /></SelectTrigger>
                <SelectContent>
                  {ROUTE_PLATFORMS.map((platform) => <SelectItem key={platform.value} value={platform.value}>{platform.label}</SelectItem>)}
                  {creator.source && sourceBoundPlatforms.length !== 1 && (
                    <SelectItem value="source">沿用来源的平台入口（{platformListLabel(sourceBoundPlatforms) || "没有打开平台入口"}）</SelectItem>
                  )}
                </SelectContent>
              </Select>
            </Field>
            <Field
              label="缓存策略"
              htmlFor="route-create-strategy"
              required
              description={
                creatorBindingError ??
                (creatorNoCacheWrite
                  ? `${platformListLabel(creatorPlatforms)} 没有缓存写入：写入恒为 0 并计入 input。这里只列出该平台绑定的策略。`
                  : "只列出所选平台绑定的策略；参数先沿用策略模板，创建后在编辑页调整。")
              }
              error={creatorBindingError ? "策略与平台不匹配" : undefined}
            >
              <Select value={creator.strategy} onValueChange={(value) => setCreator({ ...creator, strategy: value as PromptCacheStrategyType })}>
                <SelectTrigger id="route-create-strategy"><SelectValue /></SelectTrigger>
                <SelectContent>
                  {creatorStrategies.map((type) => (
                    <SelectItem key={type} value={type}>
                      {CACHE_STRATEGY_LABELS[type]}
                      {creatorNoCacheWrite && type !== "no_cache" ? "（无缓存写）" : ""}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
          </div>
        )}
      </ModalShell>
    </PageContainer>
  );
}
