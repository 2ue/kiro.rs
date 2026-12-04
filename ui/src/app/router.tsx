import { navigationSearch } from '@/lib/platform-navigation'
import { LoadingState } from '@/components/patterns'
import { AppShell } from '@/layouts/app-shell'
import { CONSOLE_BASE_PATH } from '@/types/ui'
import * as React from 'react'
import { createBrowserRouter,Navigate,RouterProvider,useLocation } from 'react-router-dom'
import { AuthGate,useAuth } from './auth-gate'

// 路由级懒加载:每个页面单独成 chunk,首屏只加载当前页
const OverviewPage = React.lazy(() =>
  import('@/features/overview/overview-page').then((m) => ({ default: m.OverviewPage }))
)
const AccountsPage = React.lazy(() =>
  import('@/features/accounts/accounts-page').then((m) => ({ default: m.AccountsPage }))
)
const UsagePage = React.lazy(() =>
  import('@/features/usage/usage-page').then((m) => ({ default: m.UsagePage }))
)
const AccountRiskPage = React.lazy(() =>
  import('@/features/account-risk/account-risk-page').then((m) => ({ default: m.AccountRiskPage }))
)
const AuditPage = React.lazy(() =>
  import('@/features/audit/audit-page').then((m) => ({ default: m.AuditPage }))
)
const RuntimePage = React.lazy(() =>
  import('@/features/runtime/runtime-page').then((m) => ({ default: m.RuntimePage }))
)
const RoutesPage = React.lazy(() => import('@/features/routes/routes-page').then(m => ({default:m.RoutesPage})))
const RouteEditPage = React.lazy(() => import('@/features/routes/route-edit-page').then(m => ({default:m.RouteEditPage})))
const PolicyTemplatesPage = React.lazy(() => import('@/features/policy-templates/policy-templates-page').then(m => ({default:m.PolicyTemplatesPage})))
const ConfigTransferPage = React.lazy(() => import('@/features/config-transfer/config-transfer-page').then(m => ({default:m.ConfigTransferPage})))
const RouteScenariosPage = React.lazy(() =>
  import('@/features/route-scenarios/route-scenarios-page').then((m) => ({ default: m.RouteScenariosPage }))
)
const ModelsPage = React.lazy(() =>
  import('@/features/models/models-page').then((m) => ({ default: m.ModelsPage }))
)
const SecurityPage = React.lazy(() =>
  import('@/features/security/security-page').then((m) => ({ default: m.SecurityPage }))
)

function ShellWithAuth() {
  const { logout } = useAuth()
  return <AppShell onLogout={logout} />
}

/** 懒加载页面的加载兜底 */
function Lazy({ children }: { children: React.ReactNode }) {
  return (
    <React.Suspense fallback={<LoadingState text="加载页面..." />}>{children}</React.Suspense>
  )
}

function PlatformOverviewRedirect() {
  const { search } = useLocation()
  return <Navigate to={{ pathname: '/overview', search: navigationSearch(search) }} replace />
}

const router = createBrowserRouter(
  [
    {
      path: '/',
      element: (
        <AuthGate>
          <ShellWithAuth />
        </AuthGate>
      ),
      children: [
        { index: true, element: <PlatformOverviewRedirect /> },
        // 总览
        { path: 'overview', element: <Lazy><OverviewPage /></Lazy> },
        // 资源域
        { path: 'accounts', element: <Lazy><AccountsPage /></Lazy> },
        // 分析域
        { path: 'usage', element: <Lazy><UsagePage /></Lazy> },
        { path: 'account-risk', element: <Lazy><AccountRiskPage /></Lazy> },
        { path: 'audit', element: <Lazy><AuditPage /></Lazy> },
        // 设置域
        { path: 'runtime', element: <Lazy><RuntimePage /></Lazy> },
        { path: 'routes', element: <Lazy><RoutesPage /></Lazy> },
        { path: 'routes/:id', element: <Lazy><RouteEditPage /></Lazy> },
        { path: 'policy-templates', element: <Lazy><PolicyTemplatesPage /></Lazy> },
        { path: 'settings/transfer', element: <Lazy><ConfigTransferPage /></Lazy> },
        { path: 'route-scenarios', element: <Lazy><RouteScenariosPage /></Lazy> },
        { path: 'models', element: <Lazy><ModelsPage /></Lazy> },
        { path: 'security', element: <Lazy><SecurityPage /></Lazy> },

        { path: '*', element: <PlatformOverviewRedirect /> },
      ],
    },
  ],
  { basename: CONSOLE_BASE_PATH }
)

export function AppRouter() {
  return <RouterProvider router={router} />
}
