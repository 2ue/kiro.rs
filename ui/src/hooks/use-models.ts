import {
  addCatalogModels,
  adoptModelCatalog,
  clearModelCatalog,
  deleteManualModel,
  discoverModelCatalog,
  getBuiltinModels,
  getModelCapabilities,
  getModelPricing,
  removeCatalogModels,
  restoreBuiltinModels,
  setModelListed,
  syncCatalogWithAccounts,
  syncModelPricing,
  upsertManualModel,
} from "@/api/models";
import type { ModelCatalogAddItem, UpsertManualModelRequest } from "@/types/models";
import type { Platform } from "@/types/routes";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

export function useModelPricing(refetchInterval: number | false = 60000, platform: Platform | "all" = "claude") {
  return useQuery({
    queryKey: ["model-pricing", platform],
    queryFn: () => getModelPricing(platform === "all" ? undefined : platform),
    refetchInterval,
  });
}

export function useSyncModelPricing(platform?: Platform) {
  const client = useQueryClient();
  return useMutation({
    mutationFn: (_: void) => syncModelPricing(platform),
    onSuccess: () => client.invalidateQueries({ queryKey: ["model-pricing"] }),
  });
}

export function useModelCapabilities(platform: Platform | "all" = "claude") {
  return useQuery({
    queryKey: ["model-capabilities", platform],
    queryFn: () => getModelCapabilities(platform === "all" ? undefined : platform),
    refetchInterval: 60000,
  });
}

export function useUpsertManualModel() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: (payload: UpsertManualModelRequest) => upsertManualModel(payload),
    onSuccess: () => {
      client.invalidateQueries({ queryKey: ["model-capabilities"] });
      client.invalidateQueries({ queryKey: ["model-pricing"] });
    },
  });
}

export function useDeleteManualModel() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: ({ model, platform }: { model: string; platform: Platform }) => deleteManualModel(model, platform),
    onSuccess: () => {
      client.invalidateQueries({ queryKey: ["model-capabilities"] });
      client.invalidateQueries({ queryKey: ["model-pricing"] });
    },
  });
}

export function useSetModelListed() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: ({ model, listed, platform }: { model: string; listed: boolean; platform: Platform }) => setModelListed(model, listed, platform),
    onSuccess: () => client.invalidateQueries({ queryKey: ["model-capabilities"] }),
  });
}

export function useDiscoverModelCatalog() {
  return useMutation({ mutationFn: (platform: Platform) => discoverModelCatalog(platform) });
}

export function useAdoptModelCatalog() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: ({ models, listed, platform }: { models: string[]; listed?: boolean; platform: Platform }) => adoptModelCatalog(models, listed, platform),
    onSuccess: () => {
      client.invalidateQueries({ queryKey: ["model-capabilities"] });
      client.invalidateQueries({ queryKey: ["model-pricing"] });
    },
  });
}

/** 内置模型表随版本固定，不需要轮询。 */
export function useBuiltinModels() {
  return useQuery({
    queryKey: ["model-capabilities-builtin"],
    queryFn: getBuiltinModels,
    staleTime: Infinity,
  });
}

/** 清单改动后，清单和价格（删除模型会带走手动价格）都要重新取。 */
function useCatalogChangeInvalidation() {
  const client = useQueryClient();
  return () => {
    client.invalidateQueries({ queryKey: ["model-capabilities"] });
    client.invalidateQueries({ queryKey: ["model-pricing"] });
  };
}

export function useRestoreBuiltinModels() {
  const invalidate = useCatalogChangeInvalidation();
  return useMutation({ mutationFn: (platform: Platform) => restoreBuiltinModels(platform), onSuccess: invalidate });
}

export function useClearModelCatalog() {
  const invalidate = useCatalogChangeInvalidation();
  return useMutation({ mutationFn: (platform: Platform) => clearModelCatalog(platform), onSuccess: invalidate });
}

export function useAddCatalogModels() {
  const invalidate = useCatalogChangeInvalidation();
  return useMutation({
    mutationFn: ({ platform, models, listed }: { platform: Platform; models: ModelCatalogAddItem[]; listed?: boolean }) =>
      addCatalogModels(platform, models, listed),
    onSuccess: invalidate,
  });
}

export function useRemoveCatalogModels() {
  const invalidate = useCatalogChangeInvalidation();
  return useMutation({
    mutationFn: ({ platform, models }: { platform: Platform; models: string[] }) => removeCatalogModels(platform, models),
    onSuccess: invalidate,
  });
}

/** 预览不改清单；写入成功后才需要重新取清单。 */
export function useSyncCatalogWithAccounts() {
  const invalidate = useCatalogChangeInvalidation();
  return useMutation({
    mutationFn: ({ platform, apply, models }: { platform: Platform; apply?: boolean; models?: string[] }) =>
      syncCatalogWithAccounts(platform, { apply, models }),
    onSuccess: (result) => {
      if (result.applied) invalidate();
    },
  });
}
