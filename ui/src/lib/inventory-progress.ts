export interface InventoryProgress {
  total: number
  completed: number
  success: number
  skipped: number
  failed: number
  currentIndex?: number | null
  activeCount?: number
  phase: 'importing' | 'moving' | 'checking' | 'pushing'
}

export function combineInventoryPushProgress(
  total: number,
  previous: Pick<InventoryProgress, 'completed' | 'success' | 'skipped' | 'failed'>,
  current: InventoryProgress,
): InventoryProgress {
  return {
    total,
    completed: previous.completed + current.completed,
    success: previous.success + current.success,
    skipped: previous.skipped + current.skipped,
    failed: previous.failed + current.failed,
    currentIndex: current.currentIndex == null ? null : previous.completed + current.currentIndex,
    ...(current.activeCount !== undefined ? { activeCount: current.activeCount } : {}),
    phase: 'pushing',
  }
}

type ProgressEvent<T> =
  | { type: 'progress'; progress: InventoryProgress }
  | { type: 'result'; result: T }
  | { type: 'error'; message: string }

/** Incremental UTF-8/NDJSON decoding; a closed connection is never an implicit success. */
export async function readInventoryProgress<T>(
  body: ReadableStream<Uint8Array>,
  onProgress: (progress: InventoryProgress) => void,
): Promise<T> {
  const reader = body.getReader()
  const decoder = new TextDecoder()
  let pending = ''
  let result: T | undefined
  let finished = false
  const consume = (line: string) => {
    if (!line.trim()) return
    if (finished) throw new Error('库存操作返回了重复的最终结果')
    const event = JSON.parse(line) as ProgressEvent<T>
    if (event.type === 'progress') onProgress(event.progress)
    else if (event.type === 'result') { result = event.result; finished = true }
    else if (event.type === 'error') throw new Error(event.message)
    else throw new Error('无法识别库存操作进度')
  }
  try {
    for (;;) {
      const { value, done } = await reader.read().catch(() => {
        throw new Error('进度连接中断，操作可能仍在服务端继续。请刷新库存核对结果后再重试。')
      })
      pending += decoder.decode(value, { stream: !done })
      let newline: number
      while ((newline = pending.indexOf('\n')) >= 0) {
        consume(pending.slice(0, newline))
        pending = pending.slice(newline + 1)
      }
      if (pending.length > 1_000_000) throw new Error('库存操作进度数据过长')
      if (done) break
    }
    consume(pending)
    if (!finished) throw new Error('进度连接中断，操作可能仍在服务端继续。请刷新库存核对结果后再重试。')
    return result as T
  } catch (error) {
    await reader.cancel().catch(() => {})
    throw error
  } finally {
    reader.releaseLock()
  }
}
