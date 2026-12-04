import { useEffect, useMemo, useRef, useState } from 'react'
import { CheckCircle2, Loader2, Play, RotateCw, XCircle } from 'lucide-react'
import { toast } from 'sonner'
import { getAccountModelCatalog, testAccount } from '@/api/accounts'
import { useQuery } from '@tanstack/react-query'
import { extractErrorMessage } from '@/lib/utils'
import {
  buildAccountTestModelOptions,
  defaultAccountTestModelForOptions,
  DEFAULT_ACCOUNT_TEST_MODEL,
  DEFAULT_TEST_PROMPT,
} from '@/lib/test-models'
import type { Account, AccountTestResponse } from '@/types/api'
import { ModalShell, Field, FieldGrid } from '@/components/patterns'
import { accountAuthTypeOptions, enumLabel } from '@/lib/enum-labels'
import { Badge, Button, Input, } from '@/components/ui'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui'

export function AccountTestModal({
  account,
  open,
  onClose,
  onDone,
}: {
  account: Account | null
  open: boolean
  onClose: () => void
  onDone: () => void
}) {
  const modelCapabilities = useQuery({queryKey:['account-model-catalog',account?.platform],queryFn:()=>getAccountModelCatalog(account!.platform),enabled:open&&account!==null})
  const [model, setModel] = useState(DEFAULT_ACCOUNT_TEST_MODEL)
  const [prompt, setPrompt] = useState(DEFAULT_TEST_PROMPT)
  const [result, setResult] = useState<AccountTestResponse | null>(null)
  const [error, setError] = useState('')
  const [running, setRunning] = useState(false)
  const userSelectedModelRef = useRef(false)

  const modelOptions = useMemo(() => {
    return buildAccountTestModelOptions(modelCapabilities.data?.models.filter(item => item.platform === account?.platform), account?.supportedModels, account?.platform)
  }, [modelCapabilities.data?.models, account?.supportedModels, account?.platform])
  const defaultModel = defaultAccountTestModelForOptions(modelOptions, account?.platform)

  const selectedModelLabel = useMemo(
    () => modelOptions.find((o) => o.id === model)?.label || model,
    [model, modelOptions]
  )

  useEffect(() => {
    if (!open) return
    setModel(defaultModel)
    setPrompt(DEFAULT_TEST_PROMPT)
    setResult(null)
    setError('')
    setRunning(false)
    userSelectedModelRef.current = false
  }, [open, account?.id])

  useEffect(() => {
    if (!open || userSelectedModelRef.current) return
    setModel(defaultModel)
  }, [open, defaultModel])

  const selectModel = (value: string) => {
    userSelectedModelRef.current = true
    setModel(value)
  }

  const run = async () => {
    if (!account) return
    const trimmedModel = model.trim()
    const trimmedPrompt = prompt.trim() || DEFAULT_TEST_PROMPT
    if (!trimmedModel) { toast.error('请选择或输入测试模型'); return }
    setRunning(true); setResult(null); setError('')
    try {
      const response = await testAccount(account.id, { model: trimmedModel, prompt: trimmedPrompt })
      setResult(response)
      if (response.ok) toast.success(response.message || '账号模型调用测试通过')
      else toast.error(response.message || '账号模型调用测试失败')
      onDone()
    } catch (err) {
      setError(extractErrorMessage(err))
    } finally {
      setRunning(false)
    }
  }

  return (
    <ModalShell
      open={open}
      title="测试账号"
      width="max-w-2xl"
      onClose={onClose}
      footer={
        <>
          <Button type="button" variant="ghost" size="sm" onClick={onClose} disabled={running}>关闭</Button>
          <Button type="button" size="sm" onClick={run} disabled={!account || running}>
            {running ? <Loader2 className="h-4 w-4 animate-spin" /> : result || error ? <RotateCw className="h-4 w-4" /> : <Play className="h-4 w-4" />}
            {result || error ? '重试' : '开始测试'}
          </Button>
        </>
      }
    >
      {account && (
        <div className="space-y-4">
          <div className="rounded-lg bg-surface-subtle p-3">
            <div className="flex flex-wrap items-center gap-2">
              <span className="font-semibold">#{account.id} {account.name}</span>
              <Badge tone="neutral">{enumLabel(accountAuthTypeOptions(account.platform), account.authType)}</Badge>
              <Badge tone={account.enabled ? 'success' : 'error'}>{account.enabled ? '启用' : '已禁用'}</Badge>
            </div>
            <div className="mt-1 break-all text-xs text-muted-foreground">{account.baseUrl}</div>
          </div>

          <FieldGrid>
            <Field label="测试模型" htmlFor="account-test-model" description="用账号支持的模型发一条最小请求，验证地址、密钥与请求头配置。">
              <Select value={model} onValueChange={selectModel} disabled={running}>
                <SelectTrigger id="account-test-model" size="sm"><SelectValue placeholder="选择测试模型" /></SelectTrigger>
                <SelectContent>
                  {modelOptions.map((option) => (
                    <SelectItem key={option.id} value={option.id}>{option.label}</SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
            <Field label="测试消息" htmlFor="account-test-prompt" description="留空则发送默认的一句话。">
              <Input id="account-test-prompt" className="h-9 text-sm" value={prompt} disabled={running} onChange={(e) => setPrompt(e.target.value)} />
            </Field>
          </FieldGrid>

          <div className="rounded-lg bg-surface-subtle p-4 font-mono text-xs">
            <div className="space-y-1 text-muted-foreground">
              <div><span className="text-info">账号：</span> #{account.id} {account.name}</div>
              <div><span className="text-info">使用模型：</span> {model}</div>
              <div><span className="text-muted-foreground">发送消息：</span> "{prompt.trim() || DEFAULT_TEST_PROMPT}"</div>
            </div>
            <div className="mt-3 pt-1">
              {running && (
                <div className="flex items-center gap-2 text-info">
                  <Loader2 className="h-4 w-4 animate-spin" />
                  正在等待账号模型响应...
                </div>
              )}
              {result && (
                <div className={result.ok ? 'space-y-2 text-success' : 'space-y-2 text-destructive'}>
                  <div>
                    {result.ok ? <CheckCircle2 className="mr-2 inline h-4 w-4" /> : <XCircle className="mr-2 inline h-4 w-4" />}
                    {result.message}
                  </div>
                  <div className="text-muted-foreground">HTTP 状态：{result.status ?? '-'}</div>
                  {result.model && <div className="text-muted-foreground">返回模型：{result.model}</div>}
                  {result.response && (
                    <div>
                      <div className="mb-1 text-warning">响应：</div>
                      <div className="whitespace-pre-wrap break-words">{result.response}</div>
                    </div>
                  )}
                </div>
              )}
              {error && (
                <div className="space-y-2 text-destructive">
                  <div><XCircle className="mr-2 inline h-4 w-4" />测试失败</div>
                  <div className="whitespace-pre-wrap break-words">{error}</div>
                </div>
              )}
              {!running && !result && !error && <div className="text-muted-foreground">等待开始测试</div>}
            </div>
          </div>

          <div className="flex flex-wrap justify-between gap-3 text-xs text-muted-foreground">
            <span>测试模型：{selectedModelLabel}</span>
            <span>提示词："{prompt.trim() || DEFAULT_TEST_PROMPT}"</span>
          </div>
        </div>
      )}
    </ModalShell>
  )
}
