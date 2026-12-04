# G6控制台本地验收

实施仅在独立worktree。账号、路由、模型、运行、安全、配置迁移、总览、用量、风控、审计与导航均显式携带平台；账号的单编辑、快速修改、批量编辑和导入共用按平台的模型目录，并保留自定义与发现值。Gemini恢复文案为首输出前换号，缓存写量与写价恒0，零读价/分档零值保持。

后端合同审阅又修复了隐藏manual模型编辑后重新列出、清理任务实际平台不可见两项缺陷。补齐可选byPlatform、coverage/detail metadata和精确的历史覆盖409类型；普通409不误报为覆盖不足。浏览器进一步发现清理方式卡片继承Button固定高度/不换行导致文字重叠，已改为自适应高度、纵向排列和正常换行。

## 验证

最终Node219/219、0失败、0跳过；tsc+Vite生产构建通过。构建仍有既有大chunk提示，未改阈值掩盖。此前13个页面1280×900与四种模型编辑入口已实际检查，原synthetic截图保留在worktree的 `target/platform-refactor-validation/g6-evidence/`。

最终三项补证使用已安装Playwright与官方Chrome独立无界面进程，访问真实ui/dist和loopback synthetic mock，截图1280×900，全部通过：

- 隐藏Gemini模型改显示名后POST仍为listed=false，读回继续隐藏；200k分档与高档读价0保留。
- Gemini筛选下显示持久Claude清理任务，明确实际任务范围；前次实际resume发送原jobId并保持Claude，最终截图为该任务24/24完成态。三方式卡片高度约76.6px，文字无溢出/重叠。
- Gemini历史覆盖不足时返回精确409并显示明确错误，不展示伪完整零统计；页面宽1280且scrollWidth1280，无横向溢出。

最终页面consoleErrors为空。独立测试Chrome与mock均结束，测试profile已移除，未操作其他浏览器窗口。Chrome DevTools导航/新页面工具连续无返回、CUA不可用的失败保留；没有把工具失败冒称产品失败或跳过最后目视核查。

最终截图、行为JSON、源码合同审阅和测试/构建日志见[证据](g6-evidence-20261205/README.md)。全部浏览器数据为合成数据，不替代G5真实后端或G7真实客户端验收。
