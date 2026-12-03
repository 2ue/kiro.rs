import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { getModelAccessDiagnostics, runModelAccessDiagnostics } from '@/api/credentials'
import { extractErrorMessage } from '@/lib/utils'
import { Button } from '@/components/ui'

const comparisons: Record<string, string> = {
  same_catalog: '两个来源目录一致',
  claude_only_in_ide: '仅 IDE 目录出现 Claude：可优先检查目录来源差异',
  claude_only_in_cli: '仅 CLI 目录出现 Claude：可优先检查目录来源差异',
  different_catalogs: '两个来源目录不同',
  inconclusive: '当前证据不足，无法对比',
}
const errors: Record<string, string> = {
  protocol_error: '目录格式或分页异常', send_budget_exhausted: '分页请求达到上限',
  auth_or_access_denied: '认证或访问被拒绝', rate_limited: '上游限流', timeout: '查询超时',
  upstream_http_error: '上游返回错误', transport_or_local_error: '连接或本地辅助请求失败',
  catalog_too_large: '目录超过诊断大小上限',
}

export function ModelAccessDiagnostics({ id }: { id: number }) {
  const client = useQueryClient()
  const queryKey = ['model-access-diagnostics', id]
  const report = useQuery({ queryKey, queryFn: () => getModelAccessDiagnostics(id), retry: false })
  const run = useMutation({
    mutationFn: () => runModelAccessDiagnostics(id), retry: false,
    onSuccess: (data) => client.setQueryData(queryKey, data),
  })
  const data = report.data
  return (
    <div className="space-y-3 rounded-lg border border-border p-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="text-sm font-semibold">模型目录对比</div>
        <Button size="sm" variant="outline" disabled={run.isPending || report.isFetching}
          onClick={() => run.mutate()}>{run.isPending ? '正在对比目录…' : '查询 IDE / CLI 目录'}</Button>
      </div>
      <p className="text-xs text-muted-foreground">使用同一账号查询两个目录，不产生推理调用。目录出现模型只代表目录可见性；是否能实际调用，请使用账号测试。</p>
      {(report.error || run.error) && <p role="alert" className="text-xs text-destructive">{extractErrorMessage(run.error || report.error)}</p>}
      {!data && <p className="text-xs text-muted-foreground">{report.isLoading ? '正在读取最近报告…' : '暂无目录对比报告。'}</p>}
      {data && <>
        <div className="text-xs text-muted-foreground">{data.checkedAt} · {data.apiRegion} · Kiro {data.kiroVersion}</div>
        <p className="text-sm">{comparisons[data.comparison] || '当前证据不足，无法对比'}</p>
        {data.credentialChanged && <p className="text-xs text-warning">账号配置已变化，请重新查询；下面是历史配置的结果。</p>}
        <div className="grid gap-3 sm:grid-cols-2">
          {data.sources.map((source) => {
            const snapshot = source.current || source.lastSuccess
            const historical = !source.current && Boolean(snapshot)
            return <div key={source.source} className="space-y-2 rounded border border-border bg-muted/20 p-3 text-xs">
              <div className="font-semibold">{source.source.toUpperCase()} · {source.origin}</div>
              <div>{source.status === 'success' ? '本次完整查询成功' : source.status === 'unsupported' ? '此认证方式不支持该目录来源' : `本次查询失败：${errors[source.errorKind || ''] || '未知错误'}`}</div>
              <div className="text-muted-foreground">目录请求 {source.httpSends} 次</div>
              {snapshot && <>
                {historical && <div className="text-warning">上次成功结果 · {snapshot.checkedAt}；本次模型状态未知</div>}
                {snapshot.contextKey !== data.contextKey && <div className="text-warning">历史查询环境不同，不能作为当前权限依据</div>}
                <div>{historical ? '历史' : '本次'}目录 {snapshot.models.length} 个模型 · {snapshot.claudePresent ? '出现 Claude' : '未出现 Claude'}</div>
                <details><summary className="cursor-pointer">查看模型 ID</summary>
                  <pre className="mt-2 max-h-40 overflow-auto whitespace-pre-wrap break-all font-mono">{snapshot.models.join('\n') || '（明确的空目录）'}</pre>
                </details>
              </>}
            </div>
          })}
        </div>
      </>}
    </div>
  )
}
