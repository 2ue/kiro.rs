import type { ModelCapabilityItem, ModelPricing, UpsertManualModelRequest } from "../../types/models";
import type { Platform } from "../../types/routes";

export function normalizeModelKey(model: string, platform: Platform): string {
  const normalized = model.trim().toLowerCase();
  return platform === "gemini" ? normalized.replace(/^models\//, "") : normalized;
}

function dollarsPerMillion(value?: number): string {
  if (value == null || !Number.isFinite(value)) return ''
  return String(Number((value * 1_000_000).toFixed(6)))
}

function optionalNumber(value: string): number | undefined {
  const trimmed = value.trim()
  if (!trimmed) return undefined
  const parsed = Number(trimmed)
  return Number.isFinite(parsed) ? parsed : Number.NaN
}

function positiveInteger(value: string): number | undefined {
  const parsed = optionalNumber(value)
  if (parsed === undefined) return undefined
  return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : Number.NaN
}

export type ManualModelForm = {
  model: string
  listed: boolean
  displayName: string
  description: string
  maxInputTokens: string
  maxOutputTokens: string
  supportsPromptCaching: boolean
  supportedInputTypes: {
    TEXT: boolean
    IMAGE: boolean
  }
  includePricing: boolean
  inputCostPerMillion: string
  outputCostPerMillion: string
  cacheCreationInputCostPerMillion: string
  cacheCreation1hInputCostPerMillion: string
  cacheReadInputCostPerMillion: string
  tierThresholdTokens: string
  inputCostPerMillionAboveThreshold: string
  outputCostPerMillionAboveThreshold: string
  cacheReadInputCostPerMillionAboveThreshold: string
}

export const emptyManualForm = (platform: Platform): ManualModelForm => ({
  model: '',
  listed: true,
  displayName: '',
  description: '',
  maxInputTokens: platform === 'claude' ? '200000' : '',
  maxOutputTokens: platform === 'claude' ? '64000' : '',
  supportsPromptCaching: platform === 'claude',
  supportedInputTypes: {
    TEXT: true,
    IMAGE: platform === 'claude',
  },
  includePricing: false,
  inputCostPerMillion: '',
  outputCostPerMillion: '',
  cacheCreationInputCostPerMillion: '',
  cacheCreation1hInputCostPerMillion: '',
  cacheReadInputCostPerMillion: '',
  tierThresholdTokens: '',
  inputCostPerMillionAboveThreshold: '',
  outputCostPerMillionAboveThreshold: '',
  cacheReadInputCostPerMillionAboveThreshold: '',
})

export function formFromModel(platform: Platform, item?: ModelCapabilityItem, price?: ModelPricing): ManualModelForm {
  if (!item) return emptyManualForm(platform)
  return {
    model: item.model,
    listed: item.listed,
    displayName: item.displayName || item.model,
    description: item.description || '',
    maxInputTokens: item.maxInputTokens ? String(item.maxInputTokens) : '',
    maxOutputTokens: item.maxOutputTokens ? String(item.maxOutputTokens) : '',
    supportsPromptCaching: item.supportsPromptCaching ?? (platform === 'claude'),
    supportedInputTypes: {
      TEXT: item.supportedInputTypes?.some((type) => type.toUpperCase() === 'TEXT') ?? true,
      IMAGE: item.supportedInputTypes?.some((type) => type.toUpperCase() === 'IMAGE') ?? false,
    },
    includePricing: Boolean(price),
    inputCostPerMillion: dollarsPerMillion(price?.inputCostPerToken),
    outputCostPerMillion: dollarsPerMillion(price?.outputCostPerToken),
    cacheCreationInputCostPerMillion: dollarsPerMillion(price?.cacheCreationInputTokenCost),
    cacheCreation1hInputCostPerMillion: dollarsPerMillion(price?.cacheCreation1hInputTokenCost),
    cacheReadInputCostPerMillion: dollarsPerMillion(price?.cacheReadInputTokenCost),
    tierThresholdTokens: price?.tierThresholdTokens == null ? '' : String(price.tierThresholdTokens),
    inputCostPerMillionAboveThreshold: dollarsPerMillion(price?.inputCostPerTokenAboveThreshold ?? undefined),
    outputCostPerMillionAboveThreshold: dollarsPerMillion(price?.outputCostPerTokenAboveThreshold ?? undefined),
    cacheReadInputCostPerMillionAboveThreshold: dollarsPerMillion(price?.cacheReadInputTokenCostAboveThreshold ?? undefined),
  }
}

export function buildManualPayload(form: ManualModelForm, platform: Platform): UpsertManualModelRequest {
  const supportedInputTypes = Object.entries(form.supportedInputTypes)
    .filter(([, enabled]) => enabled)
    .map(([type]) => type)
  const maxInputTokens = positiveInteger(form.maxInputTokens)
  const maxOutputTokens = positiveInteger(form.maxOutputTokens)
  if (Number.isNaN(maxInputTokens) || Number.isNaN(maxOutputTokens)) {
    throw new Error('输入上限和输出上限必须是大于 0 的整数，或留空')
  }
  const model = normalizeModelKey(form.model, platform)
  if (!model) throw new Error('模型 ID 不能为空')
  const payload: UpsertManualModelRequest = {
    platform,
    model,
    listed: form.listed,
    displayName: form.displayName.trim() || undefined,
    description: form.description.trim() || undefined,
    maxInputTokens,
    maxOutputTokens,
    supportsPromptCaching: form.supportsPromptCaching,
    supportedInputTypes,
    clearPricing: !form.includePricing,
  }
  if (form.includePricing) {
    const input = optionalNumber(form.inputCostPerMillion)
    const output = optionalNumber(form.outputCostPerMillion)
    const cacheCreation = platform === 'gemini' ? 0 : optionalNumber(form.cacheCreationInputCostPerMillion)
    const cacheCreation1h = platform === 'gemini' ? 0 : optionalNumber(form.cacheCreation1hInputCostPerMillion)
    const cacheRead = optionalNumber(form.cacheReadInputCostPerMillion)
    const threshold = positiveInteger(form.tierThresholdTokens)
    const above = [form.inputCostPerMillionAboveThreshold, form.outputCostPerMillionAboveThreshold, form.cacheReadInputCostPerMillionAboveThreshold].map(optionalNumber)
    if (Number.isNaN(threshold) || (threshold === undefined && above.some((v) => v !== undefined))) {
      throw new Error('分档阈值必须是正整数；填写高档价格时必须同时填写阈值')
    }
    if (above.some((v) => v !== undefined && (!Number.isFinite(v) || v < 0))) {
      throw new Error('高档价格必须是有限的非负数字，或留空继承基础价格')
    }
    if (
      !Number.isFinite(input) ||
      !Number.isFinite(output) ||
      (input as number) < 0 ||
      (output as number) < 0 ||
      (cacheCreation !== undefined && (!Number.isFinite(cacheCreation) || cacheCreation < 0)) ||
      (cacheCreation1h !== undefined && (!Number.isFinite(cacheCreation1h) || cacheCreation1h < 0)) ||
      (cacheRead !== undefined && (!Number.isFinite(cacheRead) || cacheRead < 0))
    ) {
      throw new Error('价格必须是有效数字')
    }
    payload.pricing = {
      inputCostPerMillion: input as number,
      outputCostPerMillion: output as number,
      cacheCreationInputCostPerMillion: cacheCreation,
      cacheCreation1hInputCostPerMillion: cacheCreation1h,
      cacheReadInputCostPerMillion: cacheRead,
      tierThresholdTokens: threshold,
      inputCostPerMillionAboveThreshold: above[0],
      outputCostPerMillionAboveThreshold: above[1],
      cacheReadInputCostPerMillionAboveThreshold: above[2],
    }
  }
  return payload
}
