import assert from 'node:assert/strict'
import { test } from 'node:test'
import { combineInventoryPushProgress, readInventoryProgress } from '../src/lib/inventory-progress.ts'

const stream = (chunks: Uint8Array[]) => new ReadableStream<Uint8Array>({ start(controller) { for (const chunk of chunks) controller.enqueue(chunk); controller.close() } })
const bytes = (text: string) => new TextEncoder().encode(text)

test('inventory progress decodes split UTF-8 and reports counts before the final result', async () => {
  const progress = { total: 3, completed: 1, success: 1, skipped: 0, failed: 0, currentIndex: 2, phase: 'importing' }
  const raw = bytes(JSON.stringify({ type: 'progress', progress }) + '\n' + JSON.stringify({ type: 'result', result: { total: 3, message: '已完成' } }))
  const received: unknown[] = []
  const result = await readInventoryProgress(stream(Array.from(raw, byte => new Uint8Array([byte]))), value => received.push(value))
  assert.deepEqual(received, [progress])
  assert.deepEqual(result, { total: 3, message: '已完成' })
})

test('inventory errors and interrupted streams never become a successful import', async () => {
  await assert.rejects(readInventoryProgress(stream([bytes('{"type":"error","message":"组名无效"}\n')]), () => {}), /组名无效/)
  await assert.rejects(readInventoryProgress(stream([]), () => {}), /操作可能仍在服务端继续/)
  const disconnected = new ReadableStream<Uint8Array>({ start(controller) { controller.error(new TypeError('network lost')) } })
  await assert.rejects(readInventoryProgress(disconnected, () => {}), /操作可能仍在服务端继续/)
  await assert.rejects(readInventoryProgress(stream([bytes('{"type":"result","result":{}}\n{"type":"result","result":{}}\n')]), () => {}), /重复/)
})

test('progress arrives while an individual account is still running', async () => {
  let release!: () => void
  const gate = new Promise<void>(resolve => { release = resolve })
  const received: number[] = []
  const body = new ReadableStream<Uint8Array>({ async start(controller) {
    controller.enqueue(bytes('{"type":"progress","progress":{"total":2,"completed":0,"currentIndex":1,"phase":"importing"}}\n'))
    await gate
    controller.enqueue(bytes('{"type":"result","result":{"total":2}}\n')); controller.close()
  } })
  const result = readInventoryProgress(body, value => received.push(value.currentIndex!))
  await new Promise(resolve => setImmediate(resolve))
  assert.deepEqual(received, [1]); release(); assert.deepEqual(await result, { total: 2 })
})

test('push progress continues across batches without hiding failed accounts', () => {
  const previous = { completed: 20, success: 17, skipped: 1, failed: 2 }
  const combined = combineInventoryPushProgress(25, previous, {
    total: 5, completed: 2, success: 1, skipped: 0, failed: 1, currentIndex: 3, phase: 'pushing',
  })
  assert.deepEqual(combined, {
    total: 25, completed: 22, success: 18, skipped: 1, failed: 3, currentIndex: 23, phase: 'pushing',
  })
  const finished = combineInventoryPushProgress(25, previous, {
    total: 5, completed: 5, success: 4, skipped: 0, failed: 1, currentIndex: null, phase: 'pushing',
  })
  assert.equal(finished.completed, 25)
  assert.equal(finished.currentIndex, null)
  assert.equal(finished.success + finished.skipped + finished.failed, finished.completed)
})

test('parallel push progress preserves active accounts across batches and clears them on completion', () => {
  const previous = { completed: 20, success: 19, skipped: 0, failed: 1 }
  const combined = combineInventoryPushProgress(25, previous, {
    total: 5, completed: 1, success: 1, skipped: 0, failed: 0, currentIndex: 4, activeCount: 2, phase: 'pushing',
  })
  assert.equal(combined.completed, 21)
  assert.equal(combined.currentIndex, 24)
  assert.equal(combined.activeCount, 2)
  const finished = combineInventoryPushProgress(25, previous, {
    total: 5, completed: 5, success: 5, skipped: 0, failed: 0, currentIndex: null, activeCount: 0, phase: 'pushing',
  })
  assert.equal(finished.completed, 25)
  assert.equal(finished.currentIndex, null)
  assert.equal(finished.activeCount, 0)
})
