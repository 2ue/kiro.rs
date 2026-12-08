import type {
  ModelCatalogAccountSyncResponse,
  ModelCatalogAddItem,
  ModelCatalogAdoptResponse,
  ModelCatalogBuiltinResponse,
  ModelCatalogChangeResponse,
  ModelCatalogDiscoverResponse,
  ManualModelResponse,
  ModelCapabilitiesStatus,
  ModelPricingStatus,
  UpsertManualModelRequest,
} from "@/types/api";
import type { Platform } from "@/types/routes";
import { api } from "./http";
import {
  modelAdoptPayload,
  modelDeleteRequest,
  modelListedRequest,
  modelManualPayload,
  modelPlatformParams,
} from "./model-requests";

export async function getModelPricing(platform?: Platform): Promise<ModelPricingStatus> {
  const { data } = await api.get<ModelPricingStatus>("/model-pricing", { params: modelPlatformParams(platform) });
  return data;
}

export async function syncModelPricing(platform?: Platform): Promise<ModelPricingStatus> {
  const { data } = await api.post<ModelPricingStatus>("/model-pricing/sync", undefined, { params: modelPlatformParams(platform) });
  return data;
}

export async function getModelCapabilities(platform?: Platform): Promise<ModelCapabilitiesStatus> {
  const { data } = await api.get<ModelCapabilitiesStatus>("/model-capabilities", { params: modelPlatformParams(platform) });
  return data;
}

export async function upsertManualModel(payload: UpsertManualModelRequest): Promise<ManualModelResponse> {
  const { data } = await api.post<ManualModelResponse>("/model-capabilities/manual", modelManualPayload(payload, payload.platform ?? "claude"));
  return data;
}

export async function deleteManualModel(model: string, platform: Platform = "claude"): Promise<ManualModelResponse> {
  const { url, params } = modelDeleteRequest(model, platform);
  const { data } = await api.delete<ManualModelResponse>(url, { params });
  return data;
}

export async function setModelListed(model: string, listed: boolean, platform: Platform = "claude") {
  const { url, data, params } = modelListedRequest(model, listed, platform);
  return (await api.patch(url, data, { params })).data;
}

export async function discoverModelCatalog(platform: Platform = "claude"): Promise<ModelCatalogDiscoverResponse> {
  const { data } = await api.post<ModelCatalogDiscoverResponse>("/model-capabilities/discover", undefined, { params: { platform } });
  return data;
}

export async function adoptModelCatalog(models: string[], listed = true, platform: Platform = "claude"): Promise<ModelCatalogAdoptResponse> {
  const { data } = await api.post<ModelCatalogAdoptResponse>("/model-capabilities/adopt", modelAdoptPayload(models, listed, platform));
  return data;
}

/** 各平台的内置模型表。 */
export async function getBuiltinModels(): Promise<ModelCatalogBuiltinResponse> {
  const { data } = await api.get<ModelCatalogBuiltinResponse>("/model-capabilities/builtin");
  return data;
}

/** 清单换成内置模型表；不在内置表里的条目移除。 */
export async function restoreBuiltinModels(platform: Platform): Promise<ModelCatalogChangeResponse> {
  const { data } = await api.post<ModelCatalogChangeResponse>("/model-capabilities/restore-builtin", undefined, { params: { platform } });
  return data;
}

/** 清空清单；之后该平台不限制模型。 */
export async function clearModelCatalog(platform: Platform): Promise<ModelCatalogChangeResponse> {
  const { data } = await api.post<ModelCatalogChangeResponse>("/model-capabilities/clear", undefined, { params: { platform } });
  return data;
}

/** 批量加入清单；已在清单里的跳过。 */
export async function addCatalogModels(platform: Platform, models: ModelCatalogAddItem[], listed = true): Promise<ModelCatalogChangeResponse> {
  const { data } = await api.post<ModelCatalogChangeResponse>("/model-capabilities/batch-add", { platform, models, listed });
  return data;
}

/** 从清单里删除模型，不区分来源。 */
export async function removeCatalogModels(platform: Platform, models: string[]): Promise<ModelCatalogChangeResponse> {
  const { data } = await api.post<ModelCatalogChangeResponse>("/model-capabilities/remove", { platform, models });
  return data;
}

/** 同步号池上游模型：不带 apply 只探测并返回预览；apply 为 true 时把 models 写进清单。 */
export async function syncCatalogWithAccounts(
  platform: Platform,
  options: { apply?: boolean; models?: string[] } = {},
): Promise<ModelCatalogAccountSyncResponse> {
  const { data } = await api.post<ModelCatalogAccountSyncResponse>("/model-capabilities/sync-accounts", { platform, ...options });
  return data;
}
