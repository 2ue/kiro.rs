import {
  adoptModelCatalog,
  deleteManualModel,
  discoverModelCatalog,
  getModelCapabilities,
  getModelPricing,
  setModelListed,
  syncModelPricing,
  upsertManualModel,
} from "@/api/models";
import type { UpsertManualModelRequest } from "@/types/models";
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
