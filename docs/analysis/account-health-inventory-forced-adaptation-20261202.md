# forced-main 账号健康与库存适配

从forced-v0.0.282/1618eed4独立工作树合入main候选e93e4db1（0.0.276）；冲突只涉及Cargo独立版本号，业务代码自动合并后逐项审查。版本独立递增forced0.0.283，主分支客户展示模型与实际调度模型合同保留。

- report_refusal在原始metadata阶段、每attempt恢复之前执行，forced身份输出过滤不参与账号资格判断；仍对真实served model目录复核，不能拿客户display alias判断无Claude。
- account health新增目录TTL、进程/跨实例单飞和CAS复核，不删除forced模型inventory/手工价格能力；NoClaudeModels独立禁用理由不被旧TooManyFailures自愈。管理员启用与清verified目录改为一次原子credentials/runtime CAS，避免storage_revision不同步。
- forced分支的人工模型目录编辑、supportedModels/display模型解析仍保留；模型目录schema遇未知namespace或分页结构异常停止自动禁用，保留正常目录读取路径。
- 库存列表/总数/分组/筛选/导出隐藏已成功推池项，原ledger保留以支撑移回与幂等；该功能不依赖forced模型映射。UI运行设置同时保留ForcedModelMappingSection和账号保护入口。

未启动本地Cargo，全量交远端full gate；本文件仅静态适配记录，运行、镜像架构/digest/latest在最终总发布报告补录。
