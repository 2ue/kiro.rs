# Claude Pool 验收矩阵

| 用例 | 阶段 | 状态分布 | ok 率 | p95 (ms) | stall (s) | RSS MB / FD（开始→峰值→结束） | PASS/FAIL |
|---|---|---|---|---|---|---|---|
| normal | normal | `{"200": 115}` | 100% | 1176 | 0 | 73.9/42 → 73.9/59 → 37.2/52 | PASS |
| sudden_burst | baseline | `{"200": 36}` | 100% | 1610 | 0 | 36.3/52 → 72.2/150 → 42.9/89 | PASS |
| sudden_burst | burst | `{"200": 1200}` | 100% | 1787 | 0 | 36.3/52 → 72.2/150 → 42.9/89 | PASS |
| sudden_burst | after | `{"200": 48}` | 100% | 1174 | 0 | 36.3/52 → 72.2/150 → 42.9/89 | PASS |
| sustained_overload | overload | `{"200": 1058}` | 100% | 3702 | 0 | 42.8/89 → 72.4/150 → 33.9/88 | PASS |
| sustained_overload | after | `{"200": 45}` | 100% | 1328 | 0 | 42.8/89 → 72.4/150 → 33.9/88 | PASS |
| burst_with_errors_recovering | baseline | `{"200": 66}` | 100% | 1041 | 0 | 36.7/88 → 86.2/129 → 35.8/88 | PASS |
| burst_with_errors_recovering | burst_errors | `{"200": 770, "502": 5}` | 99.4% | 1861 | 0 | 36.7/88 → 86.2/129 → 35.8/88 | PASS |
| burst_with_errors_recovering | recovered | `{"200": 787}` | 100% | 1075 | 0 | 36.7/88 → 86.2/129 → 35.8/88 | PASS |
| burst_with_errors_recovering | after | `{"200": 45}` | 100% | 745 | 0 | 36.7/88 → 86.2/129 → 35.8/88 | PASS |
| heterogeneous_accounts | baseline | `{"200": 77}` | 100% | 1159 | 0 | 35.1/88 → 67.0/113 → 32.7/72 | PASS |
| heterogeneous_accounts | bad_and_slow | `{"200": 1628}` | 100% | 1119 | 0 | 35.1/88 → 67.0/113 → 32.7/72 | PASS |
| heterogeneous_accounts | plus_trickle | `{"200": 1916}` | 100% | 1267 | 0 | 35.1/88 → 67.0/113 → 32.7/72 | PASS |
| heterogeneous_accounts | after | `{"200": 126}` | 100% | 965 | 0 | 35.1/88 → 67.0/113 → 32.7/72 | PASS |
| long_streams_hold_slots | baseline | `{"200": 78}` | 100% | 1172 | 0 | 32.7/72 → 77.3/139 → 33.7/88 | PASS |
| long_streams_hold_slots | long_plus_short | `{"200": 6632}` | 100% | 1392 | 0 | 32.7/72 → 77.3/139 → 33.7/88 | PASS |
| long_streams_hold_slots | after | `{"200": 188}` | 100% | 1081 | 0 | 32.7/72 → 77.3/139 → 33.7/88 | PASS |
| mid_stream_resets | cut_streams | `{"200": 92, "stream_error": 42}` | 68.7% | 1796 | 0 | 33.7/54 → 62.3/78 → 37.2/61 | PASS |
| mid_stream_resets | after | `{"200": 66}` | 100% | 1251 | 0 | 33.7/54 → 62.3/78 → 37.2/61 | PASS |
| sudden_burst_sustained | baseline | `{"200": 42}` | 100% | 1044 | 0 | 35.8/61 → 84.8/169 → 48.9/88 | PASS |
| sudden_burst_sustained | burst | `{"200": 8690}` | 100% | 1765 | 0 | 35.8/61 → 84.8/169 → 48.9/88 | PASS |
| sudden_burst_sustained | after | `{"200": 69}` | 100% | 1027 | 0 | 35.8/61 → 84.8/169 → 48.9/88 | PASS |

总结果：**PASS**
