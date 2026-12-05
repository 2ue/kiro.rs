# 跨会话合并取舍

合并前本地功能提交e81b2e86，恢复tag safety/account-target-before-sync-20261205-1、safety/account-target-before-main-sync-20261205-1。当前合入origin/forced-main 50fb4c62和origin/main b94c6dcc。另checkout main cc91a9f2、forced-main50655f9e为对应已提交内容，未覆盖其未提交文档/临时证据。

- main已有的canonical模型身份、Kiro wire ID、目录与模型验证、用量响应模型、请求筛查上下文、证据序列、首输出超时与处理费完整接入forced。forced内继续保留外显模型身份和价格口径；不能把实际wire ID错误canonical后发送。
- 账号forcedTargetModel、图片有序候选、textOnlyModels以及跨实际模型重建，只在forced-main功能树实现，不回灌main。远端的全局多模型目标保留，它解决全局映射，本地账号覆盖解决不同账号不同底层，两者不替换。
- Config/lock冲突保留forced版本0.0.298，不改依赖。后续正式发布从最新forced tag另取版本。
- provider error保留forced对外身份隐藏包装，同时在内部采用main明确超时分类。筛查相关纯增字段/序列/UI采用main新实现，保留forced既有实际用户条件。两条stream测试均保留。
- 用户最新明确：拒答处理费优先于完全空回零计费。先按实际交付/普通失败计算基础usage，再执行已启用且由可信上游事件命中的一次性处理费；原始usage不变。外层处理费delivery保留远端实现，跨候选复用同一预算/费用状态，不能再次收费。
- 模型候选人工顺序；能力未配置不限，只有textOnlyModels标记文本限制。账号目录未设置不限；显式要求支持的候选才要求白名单/有效verified。缺失具体型号不允许借同族替换冒充该候选可用。
- 新合并后必须重跑canonical/wire出站、账号Fast与权限、图片候选、跨模型429、部分输出/空回、处理费和超时矩阵。合并前118项forced及23项model_filter通过不冒充合并后验证。

- 追加同步：forced-main c14d1f16（forced300）合入9b175efd，main5d552a98（main291）合入a336cb5c。权限错误携CONTENT_FILTERED仍遵守独立权限保护选项；真实连接读错保留local503与原HTTP200证据；精确content_filtered+session_cannot_continue停止本请求池重放/本地rescue，保留明确400且不自动收费。
- 跨模型流接续保留结构化error的code/source/status/tags，不能退化为普通api_error；模型重建共享request_id，保证调用方与最终usage可关联。forced的非空无Claude目录仅保守留号，实际目标仍由权限预检排除，不据此宣称能服务任意目标。
