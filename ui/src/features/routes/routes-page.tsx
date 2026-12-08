import { navigationPlatform, withNavigationPlatform } from "@/lib/platform-navigation";
import { ROUTE_PLATFORMS, routeModelsEndpoint, routePlatform, routePlatformEndpoint, setRoutePlatform } from "./route-platforms";
import {
  CACHE_STRATEGY_LABELS,
  defaultStrategyForPlatform,
  PLATFORM_LABELS,
  platformWithoutCacheWrite,
  strategiesForPlatform,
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
  displayRoutePrefix,
  isBuiltinRoute,
  normalizeRoutePrefix,
  PLATFORM_ADDRESS_PREFIX,
  routeBaseUrl,
  routeClaudeCodeEnv,
  routeCustomName,
  routeEditorPath,
  routeNameError,
  routePolicySummary,
  routePrefixForPlatform,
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
  /** 路由绑定的平台没有缓存写（Gemini）。 */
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
  const platform = routePlatform(route);
  const injections = enabledInjectionCount(route, runtime);
  const features = enabledFeatureCount(route, runtime);
  return (
    <Card className={`flex h-full flex-col border border-border/70 transition hover:shadow-md ${route.enabled ? "" : "opacity-70"}`}>
      <CardHeader className="items-start gap-3 pb-3">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <CardTitle className="font-mono text-sm">{prefix}</CardTitle>
            {builtIn && <Badge size="xs" tone="secondary">内置</Badge>}
            <Badge size="xs" className="border bg-transparent text-foreground" title={`这是 ${PLATFORM_LABELS[platform]} 路由：只接 ${PLATFORM_LABELS[platform]} 协议的请求`}>{PLATFORM_LABELS[platform]}</Badge>
            {!route.enabled && <Badge size="xs" tone="warning">已停用</Badge>}
          </div>
          <CardDescription className="mt-1 flex flex-wrap items-center gap-x-2">
            <span>{routeCustomName(route) || "未命名"}</span>
            <span className="text-muted-foreground/50">·</span>
            <span>{strategyLabel(route.cachePolicy.cacheType)}</span>
            {noCacheWrite && (route.cachePolicy.cacheType ?? "current_high_cache") !== "no_cache" && (
              <Badge size="xs" tone="neutral" title={`这条路由绑定 ${PLATFORM_LABELS[platform]}：缓存写入恒为 0，计入 input`}>无缓存写</Badge>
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
              <DropdownMenuItem onSelect={() => void copyText(`${PLATFORM_LABELS[platform]} 接口地址`, routePlatformEndpoint(route.prefix, platform))}>{PLATFORM_LABELS[platform]} 接口地址</DropdownMenuItem>
              <DropdownMenuItem onSelect={() => void copyText("模型列表地址", routeModelsEndpoint(route.prefix, platform))}>模型列表地址</DropdownMenuItem>
              {platform === "claude" && (
                <DropdownMenuItem onSelect={() => void copyText("Claude Code 环境变量", routeClaudeCodeEnv(route.prefix))}>Claude Code 环境变量</DropdownMenuItem>
              )}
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
  /** 路由名：地址里平台之后的那一段；留空是平台的默认路由。 */
  name: string;
  routeName: string;
  origin: { kind: "copy" | "import"; route: string | null } | null;
  /** 路由的平台：决定地址前缀（/claude、/gemini），创建后不能改。 */
  platform: Platform;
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
    // 只有路由绑定平台的账号会承接这条路由。
    const list = (accounts.data?.accounts ?? []).filter((a) => a.platform === routePlatform(route));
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
  /** 新建流程按 路由 → 平台 → 策略 走：先定平台（只能一个），策略只从该平台绑定的里面选。 */
  const strategyFor = (platform: Platform, wanted: PromptCacheStrategyType | null): PromptCacheStrategyType =>
    wanted && strategiesForPlatform(strategyCatalog, platform).includes(wanted)
      ? wanted
      : defaultStrategyForPlatform(strategyCatalog, platform) ?? wanted ?? "current_high_cache";
  const creatorBinding = (source: RouteConfig | null): Pick<CreatorState, "platform" | "strategy"> => {
    // 复制 / 导入沿用来源的平台；空白新建跟着当前正在看的平台。
    const platform = source ? routePlatform(source) : navigationPlatform(search) ?? "claude";
    const wanted = source ? source.cachePolicy.cacheType ?? "current_high_cache" : null;
    return { platform, strategy: strategyFor(platform, wanted) };
  };
  const openCreator = (source: RouteConfig | null) =>
    setCreator({
      source,
      name: "",
      routeName: source ? `${routeCustomName(source) || displayRoutePrefix(source.prefix)} 副本` : "",
      origin: source ? { kind: "copy", route: displayRoutePrefix(source.prefix) } : null,
      ...creatorBinding(source),
    });
  /** 导入的策略进入同一条新建流程，路由名重新填写。 */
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
  const creatorPlatform: Platform = creator?.platform ?? "claude";
  /** 新路由的路由键：平台 + 路由名。空串是 Claude 的默认路由（已存在），所以下面一律与 null 比较。 */
  const creatorNameError = creator ? routeNameError(creatorPlatform, creator.name) : null;
  const normalizedNewPrefix = creator ? routePrefixForPlatform(creatorPlatform, creator.name) : null;
  const newAddress = normalizedNewPrefix === null ? null : displayRoutePrefix(normalizedNewPrefix);
  const duplicate = normalizedNewPrefix !== null && routes.some((r) => normalizeRoutePrefix(r.prefix) === normalizedNewPrefix);
  /** 平台的默认路由（不带路由名）是否已经存在：存在时路由名必填，空着只提示、不算错误。 */
  const defaultRouteTaken = routes.some((r) => normalizeRoutePrefix(r.prefix) === routePrefixForPlatform(creatorPlatform, ""));
  const creatorNameEmpty = !creator?.name.trim();
  const creatorStrategies = strategiesForPlatform(strategyCatalog, creatorPlatform);
  const creatorBindingError = creator ? strategyBindingError(strategyCatalog, creatorPlatform, creator.strategy) : null;
  const creatorNoCacheWrite = platformWithoutCacheWrite(strategyCatalog, creatorPlatform);
  /** 复制 / 导入时改选了另一个平台：来源的模型规则和账号规则是按原平台写的，不带过来。 */
  const creatorSourcePlatform = creator?.source ? routePlatform(creator.source) : null;
  const creatorPlatformChanged = creatorSourcePlatform !== null && creatorSourcePlatform !== creatorPlatform;
  const choosePlatform = (platform: Platform) => {
    if (!creator) return;
    // 换平台后原策略仍然可选就保留，否则落到新平台的默认策略。
    setCreator({ ...creator, platform, strategy: strategyFor(platform, creator.strategy) });
  };
  const create = async () => {
    if (!creator || normalizedNewPrefix === null || newAddress === null || duplicate || creatorBindingError) return;
    const base = creator.source ? structuredClone(creator.source) : emptyRoute();
    const bound = setRoutePlatform(
      creatorPlatformChanged
        ? { ...base, accountRule: { mode: "allow_all" as const, rules: [] }, modelRule: { mode: "allow_all" as const, rules: [] } }
        : base,
      creator.platform,
    );
    // 策略没换就保留来源的策略参数；换了策略（或空白新建）按新策略的模板起步。
    const sourceStrategy = creator.source ? creator.source.cachePolicy.cacheType ?? "current_high_cache" : null;
    const cachePolicy = sourceStrategy === creator.strategy ? bound.cachePolicy : { cacheType: creator.strategy };
    const next: RouteConfig = { ...bound, cachePolicy, id: 0, prefix: normalizedNewPrefix, name: creator.routeName.trim() || newAddress, enabled: true };
    try {
      const saved = await update.mutateAsync([...routes, next]);
      const created = saved.find((r) => normalizeRoutePrefix(r.prefix) === normalizedNewPrefix);
      toast.success(`路由 ${newAddress} 已创建`);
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
        <StatCard title="地址格式" value="/{平台}/{路由名}" desc="地址以平台开头：/claude、/gemini；平台的默认路由不带路由名" icon={<Link2 />} tone="info" />
        <StatCard title="命中判定阈值" value={runtime.data ? `${formatNumber(savedThreshold)} Token` : "—"} desc="用量页“缓存命中较高”的统计阈值" icon={<Info />} tone="warning" />
      </StatGrid>

      <SectionCard
        title="路由"
        description="每个入口独立配置缓存策略、提示词注入、路由功能与账号/模型规则。地址以平台开头：/claude/{路由名}、/gemini/{路由名}，平台的默认路由不带路由名；内置路由不能删除。"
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
                noCacheWrite={platformWithoutCacheWrite(strategyCatalog, routePlatform(route))}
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
            ? "缓存、注入、功能与规则都会复制；路由名需要重新填写。"
            : creator?.origin?.kind === "import"
              ? "已填入导入的缓存策略、usage 整形、提示词注入、路由功能与账号/模型规则；路由不会导入，路由名需要重新填写。创建后进入编辑页核对。"
              : "先选平台，再填路由名：地址是 /{平台}/{路由名}。创建后进入编辑页配置策略。"
        }
        footer={
          <>
            <Button variant="outline" onClick={() => setCreator(null)} disabled={update.isPending}>取消</Button>
            <Button disabled={update.isPending || normalizedNewPrefix === null || duplicate || creatorBindingError !== null} onClick={create}>
              <Plus />
              创建并编辑
            </Button>
          </>
        }
      >
        {creator && (
          <div className="space-y-5">
            <Field
              label="平台"
              htmlFor="route-create-platform"
              required
              description={
                creatorPlatformChanged
                  ? `平台与来源（${PLATFORM_LABELS[creatorSourcePlatform ?? creatorPlatform]}）不同：来源的模型规则和账号规则是按原平台写的，不会带过来，新路由先按“全部允许”创建。`
                  : "平台决定地址前缀、入口协议、返回的模型列表和可选的缓存策略；创建后不能改，换平台请新建路由。"
              }
            >
              <Select value={creator.platform} onValueChange={(value) => choosePlatform(value as Platform)}>
                <SelectTrigger id="route-create-platform"><SelectValue /></SelectTrigger>
                <SelectContent>
                  {ROUTE_PLATFORMS.map((platform) => <SelectItem key={platform.value} value={platform.value}>{platform.label}</SelectItem>)}
                </SelectContent>
              </Select>
            </Field>
            <Field
              label="路由名"
              htmlFor="route-create-name"
              required={defaultRouteTaken}
              description={
                creatorNameEmpty && duplicate
                  ? `默认路由 ${newAddress} 已存在，请填写路由名，例如 team-a：地址是 ${PLATFORM_ADDRESS_PREFIX[creatorPlatform]}/team-a`
                  : duplicate
                    ? `${newAddress} 已存在`
                    : creatorNameError ??
                      (normalizedNewPrefix !== null && newAddress !== null
                        ? `地址 ${newAddress}，请求地址 ${routePlatformEndpoint(normalizedNewPrefix, creatorPlatform, "")}`
                        : "地址是平台加路由名，例如 team-a")
              }
              error={duplicate && !creatorNameEmpty ? "地址重复" : creatorNameError ? "路由名不可用" : undefined}
            >
              <div className="flex items-stretch overflow-hidden rounded-md border border-input bg-card focus-within:ring-2 focus-within:ring-ring">
                <div className="flex items-center border-r border-input bg-muted/30 px-3 font-mono text-sm text-muted-foreground" data-testid="route-create-address-prefix">{PLATFORM_ADDRESS_PREFIX[creatorPlatform]}/</div>
                <Input
                  id="route-create-name"
                  className="min-w-0 border-0 shadow-none focus-visible:ring-0"
                  placeholder={defaultRouteTaken ? "team-a" : `team-a（留空为默认路由 ${PLATFORM_ADDRESS_PREFIX[creatorPlatform]}）`}
                  autoFocus
                  value={creator.name}
                  onChange={(e) => setCreator({ ...creator, name: e.target.value })}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") void create();
                  }}
                />
              </div>
            </Field>
            <Field label="名称" htmlFor="route-create-title" description="显示在列表与用量统计里；留空用地址">
              <Input id="route-create-title" value={creator.routeName} onChange={(e) => setCreator({ ...creator, routeName: e.target.value })} />
            </Field>
            <Field
              label="缓存策略"
              htmlFor="route-create-strategy"
              required
              description={
                creatorBindingError ??
                (creatorNoCacheWrite
                  ? `${PLATFORM_LABELS[creatorPlatform]} 没有缓存写入：写入恒为 0 并计入 input。这里只列出该平台绑定的策略。`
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
