import { getCacheStrategyCatalog, getRouteEffective, getRoutes, getRouteSnapshot, updateRoutes } from "@/api/routes";
import { FALLBACK_CACHE_STRATEGY_CATALOG } from "@/features/cache-policies/platform-strategies";
import type { CacheStrategyCatalog } from "@/types/routes";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
export function useRoutes() {
  return useQuery({ queryKey: ["routes"], queryFn: getRoutes });
}
export function useRouteEffective(id: number, enabled: boolean) {
  return useQuery({
    queryKey: ["route-effective", id],
    queryFn: () => getRouteEffective(id),
    enabled: enabled && id > 0,
  });
}
/**
 * 平台 ↔ 缓存策略的绑定目录。绑定关系写在后端代码里，运行期不变，读一次即可；
 * 还没读到（或后端没有这个接口）时用内置目录兜底，最终以保存时后端的校验为准。
 */
export function useCacheStrategyCatalog(): CacheStrategyCatalog {
  const query = useQuery({
    queryKey: ["cache-strategy-catalog"],
    queryFn: getCacheStrategyCatalog,
    staleTime: Infinity,
    retry: false,
  });
  return query.data ?? FALLBACK_CACHE_STRATEGY_CATALOG;
}
const editableRoutes = ["routes", "editable"] as const;

export function useRouteSnapshot() {
  return useQuery({ queryKey: editableRoutes, queryFn: getRouteSnapshot });
}

export function useUpdateRoutes() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: updateRoutes,
    onSuccess: async (snapshot) => {
      await client.cancelQueries({ queryKey: ["routes"] });
      client.setQueryData(editableRoutes, snapshot);
      client.setQueryData(["routes"], snapshot.routes);
      client.invalidateQueries({ queryKey: ["route-effective"] });
      client.invalidateQueries({ queryKey: ["route-scenario-options"] });
    },
  });
}
