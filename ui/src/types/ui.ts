import type { LucideIcon } from 'lucide-react'
import {
  LayoutDashboard,
  Server,
  Boxes,
  Network,
  BarChart3,
  FileClock,
  SlidersHorizontal,
  Boxes as ModelsIcon,
  ShieldCheck,
  Archive,
  Gauge,
  Zap,
  Route,
  MessageSquareText,
} from 'lucide-react'

export const CONSOLE_BASE_PATH = '/ui'

/** 四个一级任务域 */
export type DomainKey = 'overview' | 'resources' | 'analytics' | 'settings'

/** 页面 key(二级,或单页域本身) */
export type PageKey =
  | 'overview'
  | 'credentials'
  | 'inventory'
  | 'external'
  | 'externalConfig'
  | 'proxies'
  | 'screeningRecords'
  | 'usage'
  | 'externalPoolRisk'
  | 'audit'
  | 'runtime'
  | 'requestScreening'
  | 'cachePolicies'
  | 'promptInjection'
  | 'routeScenarios'
  | 'models'
  | 'security'

export interface NavPage {
  key: PageKey
  /** 相对 basename 的路径(不含 /ui) */
  path: string
  label: string
  description: string
  icon: LucideIcon
  domain: DomainKey
}

export interface NavDomain {
  key: DomainKey
  label: string
  icon: LucideIcon
  /** 域入口路径(点击域名跳转的默认页) */
  path: string
}

export const navDomains: NavDomain[] = [
  { key: 'overview', label: '总览', icon: LayoutDashboard, path: 'overview' },
  { key: 'resources', label: '资源', icon: Server, path: 'credentials' },
  { key: 'analytics', label: '分析', icon: BarChart3, path: 'usage' },
  { key: 'settings', label: '设置', icon: SlidersHorizontal, path: 'runtime' },
]

export const navPages: NavPage[] = [
  // 总览(单页域)
  { key: 'overview', path: 'overview', label: '总览', description: '实时健康与关键指标', icon: LayoutDashboard, domain: 'overview' },

  // 资源域
  { key: 'credentials', path: 'credentials', label: '账号', description: '本地账号池:筛选、批量、导入、校验', icon: Server, domain: 'resources' },
  { key: 'inventory', path: 'inventory', label: '库存', description: '保管暂不使用的账号：自动续期，不参与调度', icon: Archive, domain: 'resources' },
  { key: 'external', path: 'external-pools', label: '外部池', description: '外部账号卡片、筛选与批量管理', icon: Boxes, domain: 'resources' },
  { key: 'proxies', path: 'proxies', label: '代理', description: '网络代理资源', icon: Network, domain: 'resources' },

  // 分析域
  { key: 'usage', path: 'usage', label: '用量', description: '请求趋势与明细', icon: BarChart3, domain: 'analytics' },
  { key: 'screeningRecords', path: 'screening-records', label: '风控记录', description: '命中证据、上游信号和人工复核', icon: ShieldCheck, domain: 'analytics' },
  { key: 'externalPoolRisk', path: 'external-pool-risk', label: '外部池风控', description: '缓存与成本风险检查', icon: Gauge, domain: 'analytics' },
  { key: 'audit', path: 'audit', label: '审计', description: '关键操作记录', icon: FileClock, domain: 'analytics' },

  // 设置域
  { key: 'externalConfig', path: 'external-pools-config', label: '外部池配置', description: '外部池调度、重试、冷却与计费策略', icon: Boxes, domain: 'settings' },
  { key: 'runtime', path: 'runtime', label: '运行', description: '调度、限流、冷却、缓存、兼容', icon: SlidersHorizontal, domain: 'settings' },
  { key: 'requestScreening', path: 'request-screening', label: '请求筛查', description: '筛查范围、审核渠道、阶段与命中处置', icon: ShieldCheck, domain: 'settings' },
  { key: 'cachePolicies', path: 'cache-policies', label: '路由策略', description: '按路由管理缓存、提示词注入和功能', icon: Zap, domain: 'settings' },
  { key: 'promptInjection', path: 'prompt-injection', label: '提示词注入', description: '每段注入的默认开关、文本和预览', icon: MessageSquareText, domain: 'settings' },
  { key: 'routeScenarios', path: 'route-scenarios', label: '路由场景', description: '保存多套路由规则并一键切换', icon: Route, domain: 'settings' },
  { key: 'models', path: 'models', label: '模型', description: '模型能力与价格目录', icon: ModelsIcon, domain: 'settings' },
  { key: 'security', path: 'security', label: '安全', description: 'Admin Key、客户端接入 Key', icon: ShieldCheck, domain: 'settings' },
]

export function pagesOfDomain(domain: DomainKey): NavPage[] {
  return navPages.filter((p) => p.domain === domain)
}

export const pageMeta: Record<PageKey, { title: string; subtitle: string }> = {
  overview: { title: '总览', subtitle: '实时健康状态与关键指标一览' },
  credentials: { title: '账号', subtitle: '维护本地账号池,保持调度稳定' },
  inventory: { title: '库存', subtitle: '保管暂不使用的账号：自动续期、不参与调度，需要时推送到账号池' },
  external: { title: '外部池', subtitle: '搜索、筛选与批量管理外部账号' },
  externalConfig: { title: '外部池配置', subtitle: '统一管理外部池调度、重试、冷却与计费策略' },
  proxies: { title: '代理', subtitle: '维护网络代理资源与连通状态' },
  screeningRecords: { title: '风控记录', subtitle: '命中证据、上游信号和人工复核' },
  usage: { title: '用量', subtitle: '请求趋势、Top 维度与明细记录' },
  externalPoolRisk: { title: '外部池风控', subtitle: '检查外部池缓存分布与成本风险' },
  audit: { title: '审计', subtitle: '关键操作与变更记录' },
  runtime: { title: '运行配置', subtitle: '调度、限流、冷却、缓存与兼容策略' },
  requestScreening: { title: '请求筛查', subtitle: '筛查范围、审核渠道、阶段与命中处置' },
  cachePolicies: { title: '路由策略', subtitle: '按路由管理缓存、提示词注入和功能' },
  promptInjection: { title: '提示词注入', subtitle: '代理写进上游请求的每段提示词：默认开关、文本、关闭影响和预览' },
  routeScenarios: { title: '路由场景', subtitle: '把本地、外部和各账号的路由规则存成多套场景，一键切换' },
  models: { title: '模型', subtitle: '模型能力与价格目录,支持同步与手动维护' },
  security: { title: '安全', subtitle: 'Admin Key 与客户端接入 Key 管理' },
}
