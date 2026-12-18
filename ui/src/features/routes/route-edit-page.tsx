import { withNavigationPlatform } from "@/lib/platform-navigation";
import { RoutePlatformEditor } from "./route-platform-editor";
import { PlatformBadge } from "@/features/shared/platform-filter";
import { routePlatform, sameRouteConfig } from "./route-platforms";
import {
  Callout,
  ErrorState,
  LoadingState,
  PageContainer,
  PageHeader,
  ToolbarSearch,
  useConfirm,
} from "@/components/patterns";
import {
  Button,
  Checkbox,
  Input,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  Switch,
  Tabs,
  TabsContent,
  TabsList,
  TabsTrigger,
  Textarea,
} from "@/components/ui";
import { RouteCacheEditor } from "@/features/cache-policies/route-cache-editor";
import { RouteInjectionEditor, SettingGroup, SettingRow } from "@/features/prompt-injection/route-injection-editor";
import { InjectionPreviewPanel } from "@/features/prompt-injection/injection-preview-panel";
import { injectionPrefixChanges } from "@/features/prompt-injection/injection-rules";
import { useAccounts } from "@/hooks/use-accounts";
import { SEARCH_THRESHOLD, matchesQuery } from "@/lib/select-search";
import { mergeNames } from "@/features/shared/filter-options";
import { tabModels } from "@/features/models/model-tabs";
import { useModelCapabilities } from "@/hooks/use-models";
import { coveringWildcard, hasRule, seriesWildcards, toggleRule } from "./route-model-presets";
import { PLATFORM_LABELS, platformIgnoredParameters, strategyBindingError } from "@/features/cache-policies/platform-strategies";
import {
  useCacheStrategyCatalog,
  useRouteEffective,
  useRouteSnapshot,
  useUpdateRoutes,
} from "@/hooks/use-routes";
import {
  usePromptInjectionCatalog,
  useRuntimeConfig,
} from "@/hooks/use-runtime-config";
import { useUnsavedChangesGuard } from "@/hooks/use-unsaved-changes-guard";
import { extractErrorMessage } from "@/lib/utils";
import type { RouteConfig, RouteRule } from "@/types/routes";
import { ArrowLeft, Copy, Eye, Link2, Route as RouteIcon, Save } from "lucide-react";
import { useState } from "react";
import { isAxiosError } from "axios";
import type { RouteSnapshot } from "@/api/routes";
import { useNavigate, useParams, useSearchParams } from "react-router-dom";
import { toast } from "sonner";
import { EffectiveSheet } from "./effective-sheet";
import { RouteFeaturesEditor } from "./route-features-editor";
import {
  accountAllowsRoute,
  displayRoutePrefix,
  isBuiltinRoute,
  normalizeRoutePrefix,
  resolveRouteEditTab,
  routeBaseUrl,
  ROUTE_EDIT_TABS,
  ruleSummary,
  type RouteEditTab,
} from "./route-utils";
import { Badge } from "@/components/ui";
import { Field } from "@/components/patterns";
import { RULE_MODE_OPTIONS } from "@/lib/enum-labels";
const TAB_LABELS: Record<RouteEditTab, string> = {
  cache: "缓存与 usage",
  injection: "提示词注入",
  features: "路由功能",
  accounts: "账号规则",
  models: "模型规则",
};

export function RouteEditPage() {
  const params = useParams(),
    routeId = Number(params.id ?? 0),
    navigate = useNavigate();
  const routes = useRouteSnapshot(),
    runtime = useRuntimeConfig(),
    catalog = usePromptInjectionCatalog(),
    accounts = useAccounts(),
    update = useUpdateRoutes(),
    strategyCatalog = useCacheStrategyCatalog(),
    capabilities = useModelCapabilities("all");
  const [edit, setEdit] = useState<{ base: RouteSnapshot; draft: RouteConfig } | null>(null),
    [showEffective, setShowEffective] = useState(false),
    [accountSearch, setAccountSearch] = useState(""),
    [modelSearch, setModelSearch] = useState("");
  const confirm = useConfirm();
  // 页签跟随 ?tab=（例如注入矩阵链接到 ?tab=injection）；切换页签只替换地址，不进历史。
  const [searchParams, setSearchParams] = useSearchParams();
  const tab = resolveRouteEditTab(searchParams.get("tab"));
  const setTab = (next: string) => {const params=new URLSearchParams(searchParams);if(next==="cache")params.delete("tab");else params.set("tab",next);setSearchParams(params,{replace:true});};
  const effective = useRouteEffective(routeId, showEffective);
  // Keep the version and the route list together while background queries refresh.
  const current = edit?.draft.id === routeId ? edit : null;
  const base = current?.base ?? routes.data;
  const saved = base?.routes.find((r) => r.id === routeId);
  const draft = current?.draft ?? saved;
  const dirty = !!draft && !!saved && !sameRouteConfig(draft, saved);
  const stale = current && (
    (base?.etag && routes.data?.etag && base.etag !== routes.data.etag) ||
    (isAxiosError(update.error) && update.error.response?.status === 412)
  );
  useUnsavedChangesGuard(dirty && !update.isPending);
  const prefix = draft?.prefix ?? "";
  if (routes.isLoading || runtime.isLoading || catalog.isLoading)
    return <LoadingState />;
  if (!routes.isLoading && base && !base.routes.some((r) => r.id === routeId))
    return (
      <ErrorState
        title={`路由 #${routeId} 不存在`}
        message="可能已被删除，或链接已过期。"
        action={<Button variant="outline" onClick={() => navigate(withNavigationPlatform("/routes", searchParams))}><ArrowLeft />返回路由</Button>}
      />
    );
  if (runtime.error || catalog.error || !base || !draft || !runtime.data)
    return (
      <ErrorState
        title="路由或模板读取失败"
        action={
          <Button
            onClick={() => {
              routes.refetch();
              runtime.refetch();
              catalog.refetch();
            }}
          >
            重试
          </Button>
        }
      />
    );
  const set = <K extends keyof RouteConfig>(key: K, value: RouteConfig[K]) =>
    setEdit({ base, draft: { ...draft, [key]: value } });
  // 路由 → 平台 → 策略：路由的平台由地址前缀决定、不能改，策略必须绑定了这个平台，否则后端也会拒绝保存。
  const platform = routePlatform(draft);
  const platformLabel = PLATFORM_LABELS[platform];
  const bindingError = strategyBindingError(
    strategyCatalog,
    platform,
    draft.cachePolicy.cacheType ?? "current_high_cache",
  );
  // 路由参数里对绑定平台不生效的那些（后端目录给出）：注入整体、以及具体的路由功能。
  const ignoredParameters = platformIgnoredParameters(strategyCatalog, platform);
  const injectionIgnored = ignoredParameters.includes("injections");
  const ignoredFeatures = ignoredParameters
    .filter((field) => field.startsWith("features."))
    .map((field) => field.slice("features.".length));
  // 只有绑定平台的账号会承接这条路由。
  const platformAccounts = (accounts.data?.accounts ?? []).filter((a) => a.platform === platform);
  const selectedAccountCount = platformAccounts.filter((a) => draft.accountRule.rules.includes(String(a.id))).length;
  const visibleAccounts = platformAccounts.filter((a) => matchesQuery(`#${a.id} ${a.name} ${(a.tags ?? []).join(" ")}`, accountSearch));
  const availableAccounts = platformAccounts.filter(
    (a) =>
      a.enabled &&
      !a.autoDisabled &&
      accountAllowsRoute(a, prefix) &&
      (draft.accountRule.mode === "allow_all" ||
        (draft.accountRule.mode === "allow_list"
          ? draft.accountRule.rules.includes(String(a.id)) ||
            draft.accountRule.rules.includes("*")
          : !draft.accountRule.rules.includes(String(a.id)) &&
            !draft.accountRule.rules.includes("*"))),
  );
  // 模型规则的快捷标签：平台清单里的名字加上可用账号声明支持的，再按系列给出通配写法。
  const models = mergeNames(
    tabModels(capabilities.data, platform).map((item) => item.model),
    availableAccounts.flatMap((a) => a.supportedModels),
  );
  const modelSeries = seriesWildcards(models);
  const visibleModels = models.filter((model) => matchesQuery(model, modelSearch));
  const toggleModelRule = (value: string) => set("modelRule", { ...draft.modelRule, rules: toggleRule(draft.modelRule.rules, value) });
  /** 注入开关改动会改变这条路由写进 system 的内容，已有会话的缓存前缀会失效，先确认。 */
  const confirmInjectionChange = async (): Promise<boolean> => {
    if (!saved?.enabled || !catalog.data || !runtime.data) return true;
    const config = runtime.data.promptInjection;
    const changes = injectionPrefixChanges(
      catalog.data.items,
      { config, routes: [saved] },
      { config, routes: [draft] },
      runtime.data.compatProfile === "anthropic-strict",
    );
    if (changes.length === 0) return true;
    return confirm({
      title: "保存注入改动",
      message: `${changes.map((change) => change.name).join("、")}的开关改动会改变这条路由写进 system 的内容。这些内容计入缓存前缀，保存后这条路由上已有会话的缓存前缀会失效一次。`,
      confirmText: "保存",
    });
  };
  const reloadRoute = async () => {
    if (dirty && !(await confirm({
      title: "重新加载路由",
      message: "将放弃当前草稿，读取服务器上的最新配置。",
      confirmText: "放弃草稿并重新加载",
    }))) return;
    const result = await routes.refetch();
    if (result.error) {
      toast.error(extractErrorMessage(result.error));
      return;
    }
    setEdit((latest) => latest === current ? null : latest);
    update.reset();
  };
  const saveRoute = async () => {
    if (!(await confirmInjectionChange())) return;
    try {
      const persisted = await update.mutateAsync({
        etag: base.etag,
        routes: base.routes.map((r) => (r.id === routeId ? draft : r)),
      });
      setEdit((latest) => {
        if (latest === current) return null;
        if (!latest || latest.base !== base) return latest;
        return { ...latest, base: persisted };
      });
      toast.success("路由已保存");
    } catch (error) {
      toast.error(extractErrorMessage(error));
    }
  };
  const toggleAccount = (id: string, checked: boolean) =>
    set("accountRule", {
      ...draft.accountRule,
      rules: checked
        ? [...draft.accountRule.rules, id]
        : draft.accountRule.rules.filter((v) => v !== id),
    });
  return (
    <PageContainer>
      <PageHeader
        actions={
          <>
            <Button variant="outline" onClick={() => navigate(withNavigationPlatform("/routes", searchParams))}>
              <ArrowLeft />
              返回路由
            </Button>
            <Button variant="outline" onClick={() => setShowEffective(true)}>
              <Eye />
              查看生效配置
            </Button>
            <Button
              disabled={update.isPending || !!stale || !dirty || bindingError !== null}
              title={bindingError ?? (dirty ? undefined : "没有未保存的修改")}
              onClick={() => void saveRoute()}
            >
              <Save />
              保存
            </Button>
          </>
        }
      />
      {stale && (
        <Callout tone="warning">
          服务器上的配置已更新。请先复制要保留的修改，再重新加载。
          <Button variant="outline" size="sm" className="ml-3" onClick={() => void reloadRoute()}
            disabled={routes.isFetching || update.isPending}>
            重新加载
          </Button>
        </Callout>
      )}
      <div className="overflow-hidden rounded-xl border bg-card shadow-sm">
        <div className="flex flex-wrap items-start justify-between gap-x-6 gap-y-4 px-5 py-4">
          <div className="min-w-0 flex-1 space-y-3">
            <div className="flex flex-wrap items-center gap-2">
              <span className="flex size-9 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary">
                <RouteIcon className="size-4" />
              </span>
              <div className="min-w-0">
                <div className="flex flex-wrap items-center gap-2">
                  <h2 className="truncate font-mono text-lg font-semibold leading-6">{displayRoutePrefix(prefix)}</h2>
                  <PlatformBadge size="xs" platform={platform} />
                  {isBuiltinRoute(prefix) ? <Badge size="xs" tone="secondary">内置</Badge> : <Badge size="xs" tone="primary">自定义</Badge>}
                  {!draft.enabled && <Badge size="xs" tone="warning">已停用</Badge>}
                </div>
                <p className="text-xs text-muted-foreground">
                  {isBuiltinRoute(prefix) ? "内置入口不可删除；缓存策略、注入、功能与规则都可以在下面调整。" : "客户端把 Base URL 指向这条路由即可接入。"}
                </p>
              </div>
            </div>
            <div className="flex max-w-xl items-center gap-1 text-xs">
              <Link2 className="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
              <span className="min-w-0 flex-1 truncate font-mono" title={routeBaseUrl(prefix)}>{routeBaseUrl(prefix)}</span>
              <Button
                variant="ghost"
                size="icon-xs"
                title="复制路由地址"
                aria-label="复制路由地址"
                onClick={async () => {
                  try {
                    await navigator.clipboard.writeText(routeBaseUrl(prefix));
                    toast.success("路由地址已复制");
                  } catch (error) {
                    toast.error(extractErrorMessage(error));
                  }
                }}
              >
                <Copy />
              </Button>
            </div>
          </div>
          <div className="flex w-full flex-wrap items-center gap-5 border-t border-border/60 pt-4 sm:w-auto sm:border-t-0 sm:pt-0">
            <Field label="名称" htmlFor="route-name" description="显示在列表与用量统计里" className="w-full sm:w-64">
              <Input id="route-name" value={draft.name} placeholder={displayRoutePrefix(prefix)} onChange={(e) => set("name", e.target.value)} />
            </Field>
            <Field label="总尝试次数" htmlFor="route-attempts" description="含首次发送，受全局上限约束" className="w-full sm:w-48">
              <Select
                value={String(draft.retryMaxAttempts ?? "inherit")}
                onValueChange={(value) => set("retryMaxAttempts", value === "inherit" ? undefined : Number(value))}
              >
                <SelectTrigger id="route-attempts"><SelectValue /></SelectTrigger>
                <SelectContent>
                  <SelectItem value="inherit">继承全局（{runtime.data.inferenceUpstreamMaxAttempts}）</SelectItem>
                  {Array.from({ length: 10 }, (_, index) => index + 1).map((limit) => (
                    <SelectItem key={limit} value={String(limit)}>{limit} 次</SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
            <Field label="启用" htmlFor="route-enabled" description={draft.enabled ? "入口可用" : "入口返回 404"} className="shrink-0">
              <Switch id="route-enabled" checked={draft.enabled} onCheckedChange={(v) => set("enabled", v)} />
            </Field>
          </div>
        </div>
      </div>
      <RoutePlatformEditor value={draft} catalog={strategyCatalog} />
      <Tabs value={tab} onValueChange={setTab}>
        <TabsList>
          {ROUTE_EDIT_TABS.map((value) => (
            <TabsTrigger key={value} value={value}>
              {TAB_LABELS[value]}
            </TabsTrigger>
          ))}
        </TabsList>
        <TabsContent value="cache">
          <RouteCacheEditor
            templates={runtime.data.cachePolicy}
            platform={platform}
            catalog={strategyCatalog}
            value={{
              ...draft.cachePolicy,
              ...(draft.reportedUsage && !draft.cachePolicy.reportedUsage
                ? { reportedUsage: draft.reportedUsage }
                : {}),
            }}
            onChange={(v) => set("cachePolicy", v)}
          />
        </TabsContent>
        <TabsContent value="injection">
          {injectionIgnored && (
            <Callout tone="warning" className="mb-3">
              这条路由绑定 {platformLabel}：提示词注入不处理 {platformLabel} 请求，下面的开关可以保存，但对这条路由不生效。
            </Callout>
          )}
          <RouteInjectionEditor
            catalog={catalog.data?.items ?? []}
            config={runtime.data}
            injection={draft.promptInjection}
            onChange={(v) => set("promptInjection", v)}
          />
          <SettingGroup
            title="注入效果预览"
            desc="按已保存的配置（全局注入模板、各路由已保存的注入开关和路由功能）模拟一次请求，看最终会注入哪些提示词；本页未保存的改动保存后才会体现。预览不改配置，也不发到上游。"
          >
            <InjectionPreviewPanel
              routes={base.routes.map((r) => normalizeRoutePrefix(r.prefix))}
              initialRoute={normalizeRoutePrefix(prefix)}
              catalog={catalog.data?.items ?? []}
              draft={{ promptInjection: runtime.data.promptInjection, routeFeatures: runtime.data.routeFeatures }}
              note={dirty
                ? "本页有未保存的改动，预览不包含它们，保存后才会体现。"
                : "按已保存的配置计算；后端走和真实请求相同的注入与转换代码，不访问上游，也不会保存任何东西。"}
            />
          </SettingGroup>
        </TabsContent>
        <TabsContent value="features">
          {ignoredFeatures.length > 0 && (
            <Callout tone="warning" className="mb-3">
              这条路由绑定 {platformLabel}，以下路由功能对它不生效（可以保存，请求不会经过它们）：
              <span className="font-mono">{ignoredFeatures.join("、")}</span>。
            </Callout>
          )}
          <RouteFeaturesEditor
            value={draft.features}
            defaults={runtime.data.routeFeatures.defaults}
            onChange={(v) => set("features", v)}
          />
        </TabsContent>
        <TabsContent value="accounts">
          <SettingGroup title="账号规则" desc={`决定哪些账号可以承接这条路由。这条路由绑定 ${platformLabel}，只有 ${platformLabel} 账号会被调度；账号自身也有“接受的路由”规则，两边都放行才会被调度到。`}>
            <SettingRow
              title="规则模式"
              control={
                <Select value={draft.accountRule.mode} onValueChange={(mode) => set("accountRule", { mode: mode as RouteRule["mode"], rules: mode === "allow_all" ? [] : draft.accountRule.rules })}>
                  <SelectTrigger size="sm"><SelectValue /></SelectTrigger>
                  <SelectContent>
                    {RULE_MODE_OPTIONS.map((option) => <SelectItem key={option.value} value={option.value}>{option.label.replace("入口", "账号")}</SelectItem>)}
                  </SelectContent>
                </Select>
              }
            >
              <p className="text-xs leading-5 text-muted-foreground">{ruleSummary(draft.accountRule.mode, draft.accountRule.rules)}；可用账号 {availableAccounts.length} 个。</p>
            </SettingRow>
            {draft.accountRule.mode !== "allow_all" && (
              <div className="py-3">
                <div className="mb-2 flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
                  <span>{draft.accountRule.mode === "allow_list" ? "勾选允许承接这条路由的账号" : "勾选禁止承接这条路由的账号"}，已选 {selectedAccountCount} 个</span>
                  <div className="flex items-center gap-1">
                    {platformAccounts.length >= SEARCH_THRESHOLD && (
                      <ToolbarSearch className="w-56 flex-none" value={accountSearch} onChange={setAccountSearch} placeholder="搜索名称、ID 或标签" />
                    )}
                    {/* 搜索时“全选”只加上筛出来的这些，已经勾上的不动。 */}
                    <Button
                      size="xs"
                      variant="ghost"
                      disabled={visibleAccounts.length === 0}
                      onClick={() => set("accountRule", { ...draft.accountRule, rules: [...new Set([...(accountSearch.trim() ? draft.accountRule.rules : []), ...visibleAccounts.map((a) => String(a.id))])] })}
                    >
                      {accountSearch.trim() ? `全选筛出的 ${visibleAccounts.length} 个` : "全选"}
                    </Button>
                    <Button size="xs" variant="ghost" disabled={draft.accountRule.rules.length === 0} onClick={() => set("accountRule", { ...draft.accountRule, rules: [] })}>清空</Button>
                  </div>
                </div>
                {platformAccounts.length === 0 ? (
                  <p className="py-6 text-center text-sm text-muted-foreground">还没有 {platformLabel} 账号，先到账号页添加。</p>
                ) : (
                  <div className="max-h-[28rem] divide-y overflow-y-auto rounded-md border">
                    {visibleAccounts.length === 0 && <p className="py-6 text-center text-sm text-muted-foreground">没有匹配的账号</p>}
                    {visibleAccounts.map((a) => {
                      const checked = draft.accountRule.rules.includes(String(a.id));
                      const acceptsRoute = accountAllowsRoute(a, prefix);
                      return (
                        <label key={a.id} className="flex cursor-pointer items-center gap-3 px-3 py-2 hover:bg-muted/30">
                          <Checkbox checked={checked} onCheckedChange={(v) => toggleAccount(String(a.id), v === true)} aria-label={`选择账号 #${a.id}`} />
                          <span className="shrink-0 font-mono text-xs text-muted-foreground">#{a.id}</span>
                          <span className="min-w-0 flex-1 truncate text-sm">{a.name}</span>
                          <span className="flex shrink-0 gap-1">
                            {!a.enabled && <Badge size="xs" tone="neutral">停用</Badge>}
                            {a.autoDisabled && <Badge size="xs" tone="error">自动禁用</Badge>}
                            {!acceptsRoute && <Badge size="xs" tone="warning" title="该账号自身的路由规则不接受这条路由">账号侧不接受</Badge>}
                            {a.supportedModels.length > 0 && <Badge size="xs" tone="info">{a.supportedModels.length} 个模型</Badge>}
                          </span>
                        </label>
                      );
                    })}
                  </div>
                )}
              </div>
            )}
          </SettingGroup>
        </TabsContent>
        <TabsContent value="models">
          <SettingGroup title="模型规则" desc={`决定这条路由允许请求哪些模型，按请求里的 ${platformLabel} 模型名比对（全局映射之前的原名）；返回给客户端的模型列表也按它过滤。模型还要在 ${platformLabel} 的模型清单里、并且被某个可用账号接受才会真正可调度。`}>
            <SettingRow
              title="规则模式"
              control={
                <Select value={draft.modelRule.mode} onValueChange={(mode) => set("modelRule", { mode: mode as RouteRule["mode"], rules: mode === "allow_all" ? [] : draft.modelRule.rules })}>
                  <SelectTrigger size="sm"><SelectValue /></SelectTrigger>
                  <SelectContent>
                    {RULE_MODE_OPTIONS.map((option) => <SelectItem key={option.value} value={option.value}>{option.label.replace("入口", "模型")}</SelectItem>)}
                  </SelectContent>
                </Select>
              }
            >
              <p className="text-xs leading-5 text-muted-foreground">{ruleSummary(draft.modelRule.mode, draft.modelRule.rules.filter(Boolean))}。</p>
            </SettingRow>
            {draft.modelRule.mode !== "allow_all" && (
              <div className="grid gap-5 py-3 md:grid-cols-2">
                <div className="space-y-1.5">
                  <label className="text-sm font-medium" htmlFor="route-model-rules">模型规则</label>
                  <p className="text-xs text-muted-foreground">每行一条，名字要一模一样才算命中（带日期、-thinking 等写法都是不同的名字）；尾部写 * 按前缀匹配，例如 {platform === "gemini" ? "gemini-4-carbon 或 gemini-4-*" : "claude-sonnet-5-5 或 claude-opus-*"}。</p>
                  <Textarea
                    id="route-model-rules"
                    rows={12}
                    className="font-mono text-xs"
                    value={draft.modelRule.rules.join("\n")}
                    onChange={(e) => set("modelRule", { ...draft.modelRule, rules: e.target.value.split("\n") })}
                  />
                </div>
                <div className="space-y-3">
                  <div className="space-y-1.5">
                    <div className="text-sm font-medium">快捷添加</div>
                    <p className="text-xs text-muted-foreground">点一下加入规则，再点一下移除。</p>
                  </div>
                  {modelSeries.length > 0 && (
                    <div className="space-y-1.5">
                      <div className="text-xs text-muted-foreground">按系列：尾部的 * 表示以它前面这段开头的名字都算</div>
                      <div className="flex flex-wrap gap-1.5" role="group" aria-label="按系列添加">
                        {modelSeries.map(({ pattern, count }) => {
                          const included = hasRule(draft.modelRule.rules, pattern);
                          return (
                            <Button
                              key={pattern}
                              size="xs"
                              variant={included ? "secondary" : "outline"}
                              className="font-mono"
                              aria-pressed={included}
                              title={`下面的名字里有 ${count} 个以它开头`}
                              onClick={() => toggleModelRule(pattern)}
                            >
                              {pattern}
                            </Button>
                          );
                        })}
                      </div>
                    </div>
                  )}
                  <div className="space-y-1.5">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="text-xs text-muted-foreground">单个模型：{platformLabel} 模型清单里的，加上可用账号声明支持的</div>
                      {models.length >= SEARCH_THRESHOLD && (
                        <ToolbarSearch className="w-48 flex-none" value={modelSearch} onChange={setModelSearch} placeholder="搜索模型名" />
                      )}
                    </div>
                    {models.length === 0 ? (
                      <p className="py-6 text-center text-xs text-muted-foreground">{platformLabel} 模型清单是空的，可用账号也没有声明支持的模型；在左边直接写名字。</p>
                    ) : (
                      <div className="flex max-h-[16rem] flex-wrap content-start gap-1.5 overflow-y-auto rounded-md border p-2" role="group" aria-label="按模型添加">
                        {visibleModels.length === 0 && <p className="w-full py-4 text-center text-xs text-muted-foreground">没有匹配的模型</p>}
                        {visibleModels.map((model) => {
                          const included = hasRule(draft.modelRule.rules, model);
                          const covered = included ? null : coveringWildcard(draft.modelRule.rules, model);
                          return (
                            <Button
                              key={model}
                              size="xs"
                              variant={included ? "secondary" : "outline"}
                              className={covered ? "border-dashed font-mono text-muted-foreground" : "font-mono"}
                              aria-pressed={included}
                              title={covered ? `规则 ${covered} 已经把它算进去了` : undefined}
                              onClick={() => toggleModelRule(model)}
                            >
                              {model}
                            </Button>
                          );
                        })}
                      </div>
                    )}
                  </div>
                </div>
              </div>
            )}
          </SettingGroup>
        </TabsContent>
      </Tabs>
      <EffectiveSheet
        open={showEffective}
        onOpenChange={setShowEffective}
        title="已保存路由的生效配置"
        value={
          effective.data && {
            cachePolicy: effective.data.cachePolicy,
            features: effective.data.features,
            injections: effective.data.injections,
            accountRule: effective.data.accountRule,
            modelRule: effective.data.modelRule,
            platform: effective.data.platform,
            cacheStrategy: effective.data.cacheStrategy,
            cacheWrite: effective.data.cacheWrite,
            ignoredParameters: effective.data.ignoredParameters,
          }
        }
        sources={effective.data?.sources}
        loading={effective.isLoading}
        error={effective.error}
      />
    </PageContainer>
  );
}
