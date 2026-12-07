#!/usr/bin/env python3
"""把 config.attribution.overrides.json 合并进现有配置，产出一份归因纯净档。

用法:
    python scripts/make_attribution_config.py --base config.json --out config.attribution.json
    ./target/release/kiro-rs --config config.attribution.json
"""

import argparse
import copy
import json
import sys

if sys.platform == "win32":
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")

DEFAULT_OVERRIDES = "config.attribution.overrides.json"


def deep_merge(target: dict, override: dict) -> dict:
    for key, value in override.items():
        if key.startswith("_"):
            continue
        if value == {}:
            target[key] = {}
        elif isinstance(value, dict) and isinstance(target.get(key), dict):
            deep_merge(target[key], value)
        else:
            target[key] = copy.deepcopy(value)
    return target


def main() -> None:
    parser = argparse.ArgumentParser(description="生成 kiro-rs 归因纯净配置")
    parser.add_argument("--base", required=True, help="现有 config.json")
    parser.add_argument("--overrides", default=DEFAULT_OVERRIDES, help="覆盖文件")
    parser.add_argument("--out", default="config.attribution.json", help="输出文件")
    args = parser.parse_args()

    with open(args.base, encoding="utf-8") as handle:
        base = json.load(handle)
    with open(args.overrides, encoding="utf-8") as handle:
        overrides = json.load(handle)

    merged = deep_merge(base, overrides)
    with open(args.out, "w", encoding="utf-8") as handle:
        json.dump(merged, handle, ensure_ascii=False, indent=2)

    print(f"已写出 {args.out}")
    print("生效的归因相关设置:")
    for key in (
        "payloadGuardEnabled",
        "modelMapping",
        "routeFeatures",
        "promptInjection",
    ):
        print(f"  {key}: {json.dumps(merged.get(key), ensure_ascii=False)}")


if __name__ == "__main__":
    main()
