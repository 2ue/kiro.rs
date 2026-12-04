# Gemini 受控样本

本目录52个case、192个fixture文件均为 synthetic；来源、覆盖与case路径见[index.json](index.json)。没有真实账号、真实密钥、个人信息或真实上游录制。模型ID只供测试，禁止导入生产seed。

16流式、13非流式、23错误case用于推进本地G4与mock验收；数学预期和结构自检不能替代Rust/HTTP行为。G3至少两个真实账号录制、官方目录核验与B15真实客户端仍待验。

生成/自检工具及原始静态证据见[validation](../../../docs/platform-refactor/validation/gemini-fixtures/README.md)。
