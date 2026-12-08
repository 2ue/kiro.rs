import { getAccessKeys } from '@/api/security'
import { tabModels } from '@/features/models/model-tabs'
import { useModelCapabilities } from '@/hooks/use-models'
import { useUsageOverviewRankings } from '@/hooks/use-usage'
import type { Platform } from '@/types/routes'
import { useQuery } from '@tanstack/react-query'
import { useMemo } from 'react'
import { endpointFilterNames, modelFilterNames, requestKeyOptions, type FilterOption } from './filter-options.ts'

const SEEN_RANGE = { timezone: 'Asia/Shanghai', range: 'last30d', topN: 50 } as const

/**
 * 用量类页面筛选下拉的选项：
 * - 模型：模型清单 + 最近 30 天用量里出现过的；
 * - 入口路径：最近 30 天用量里出现过的；
 * - 请求渠道：配置里的调用 Key（要名称，所以读 Key 列表）+ 最近 30 天出现过的。
 * Key 列表里带密钥明文，`withKeys` 为真时才去取——只在筛选项真的显示出来时取。
 * 取不到的那一类返回空列表，下拉仍然可以直接输入。
 */
export function useUsageFilterOptions(platform: Platform | undefined, withKeys: boolean): { models: string[]; endpoints: string[]; keys: FilterOption[] } {
  const capabilities = useModelCapabilities('all')
  const rankings = useUsageOverviewRankings({ ...SEEN_RANGE, platform }, false)
  const keys = useQuery({ queryKey: ['access-keys'], queryFn: getAccessKeys, enabled: withKeys })
  return useMemo(
    () => ({
      models: modelFilterNames(
        tabModels(capabilities.data, platform ?? 'all').map((item) => item.model),
        (rankings.data?.topModels ?? []).map((row) => row.key),
      ),
      endpoints: endpointFilterNames((rankings.data?.topPaths ?? []).map((row) => row.key)),
      keys: requestKeyOptions(keys.data?.requestApiKeys ?? [], (rankings.data?.topKeys ?? []).map((row) => row.key)),
    }),
    [capabilities.data, rankings.data, keys.data, platform],
  )
}
