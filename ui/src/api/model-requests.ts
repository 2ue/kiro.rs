import type { Platform } from "../types/routes";
import type { UpsertManualModelRequest } from "../types/models";

export function modelPlatformParams(platform?: Platform) {
  return platform === undefined ? undefined : { platform };
}

export function modelManualPayload(payload: UpsertManualModelRequest, platform: Platform) {
  return { ...payload, platform };
}

export function modelAdoptPayload(models: string[], listed: boolean, platform: Platform) {
  return { models, listed, platform };
}

export function modelListedRequest(model: string, listed: boolean, platform: Platform) {
  return {
    url: `/model-capabilities/${encodeURIComponent(model)}/listed`,
    data: { listed },
    params: { platform },
  };
}

export function modelDeleteRequest(model: string, platform: Platform) {
  return {
    url: `/model-capabilities/manual/${encodeURIComponent(model)}`,
    params: { platform },
  };
}
