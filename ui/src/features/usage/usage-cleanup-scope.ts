import type { Platform } from '../../types/routes'
import type { UsageCleanupStatusResponse } from '../../types/usage'

function scopeLabel(platform?: Platform): string {
  return platform === 'gemini' ? 'Gemini' : platform === 'claude' ? 'Claude' : '全部平台'
}

export function cleanupTaskScope(status: Pick<UsageCleanupStatusResponse, 'platform'>, selectedPlatform?: Platform) {
  const label = scopeLabel(status.platform)
  return {
    label,
    notice: status.platform === selectedPlatform
      ? undefined
      : `此任务属于${label}，当前筛选为${scopeLabel(selectedPlatform)}；停止或继续操作作用于此任务的实际范围。`,
  }
}
