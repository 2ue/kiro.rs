import type {
  ModelCatalogAdoptResponse,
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
