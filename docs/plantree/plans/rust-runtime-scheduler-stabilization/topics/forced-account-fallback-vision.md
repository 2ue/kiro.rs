# 账号目标与有序图片路由

状态：已发布 `forced-v0.0.302`，仅 forced-main；早期按支持列表自动兜底方案由[账号目标契约](forced-account-target-policy.md)取代。

账号 `forcedTargetModel` 未设置继承全局规则。图片按人工排序的视觉候选整轮切换，只有 `textOnlyModels` 明确限制图片能力；未配置能力不限。候选内继续现有账号健康、Fast、RPM、并发与租约，不按价格自动排序，也不增加隐藏识图调用。

事实和早期取舍见[调研](../../../../analysis/forced-account-fallback-vision-20261205.md)。实际目标贯穿窗口、思考、转换、缓存和usage；已有输出不跨模型重放；普通完全空回对外零计费，可信上游命中且已启用的拒答处理费优先且仅结算一次。

完整CI、18格矩阵、真实CLI Read双轮和真实Free文本/图片通过；双架构、manifest与OCI标签已核验。见[发布证据](../../../../../feature/evidence/account-target-validation-20261205/README.md)和[运行验收](../../../../../feature/evidence/account-target-runtime-20261205/README.md)。补充突发受夹具429限制未完成；Haiku5.5本轮未验证真实成功；未修改或升级17机器。
