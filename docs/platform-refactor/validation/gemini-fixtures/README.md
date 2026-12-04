# Gemini synthetic 样本工具

工作树测试样本在[tests/fixtures/gemini](../../../../tests/fixtures/gemini/README.md)。本目录保留确定性生成器、静态检查器与原始哈希/检查结果；当前390项静态检查通过，不代表生产Rust测试通过。

两个Python工具原路径以自身目录为ROOT，安全使用方式：复制工具到新的owned临时目录，运行build_fixtures.py，再运行check_fixtures.py；将生成的fixtures/gemini与仓库逐文件SHA比较。不要直接在本目录执行生成器，避免生成第二份夹具。

真实录制仍待至少两个账号输入；不得把这些样本称为Google录制。
