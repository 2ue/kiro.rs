import { Toaster as Sonner } from 'sonner'

type ToasterProps = React.ComponentProps<typeof Sonner>

export function Toaster(props: ToasterProps) {
  return (
    <Sonner
      // 页面右上角是“保存配置”“添加账号”这类主要按钮，提示放在那里会把它们盖住几秒；放顶部中间。
      position="top-center"
      richColors
      closeButton
      toastOptions={{
        classNames: {
          toast: 'group rounded-lg bg-card text-card-foreground shadow-lg',
          description: 'text-muted-foreground',
          actionButton: 'bg-primary text-primary-foreground',
          cancelButton: 'bg-muted text-muted-foreground',
        },
      }}
      {...props}
    />
  )
}
