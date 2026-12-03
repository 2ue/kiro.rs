# Claude Pool 验收矩阵

| 用例 | 阶段 | 状态分布 | ok 率 | p95 (ms) | stall (s) | RSS MB / FD（开始→峰值→结束） | PASS/FAIL |
|---|---|---|---|---|---|---|---|
| normal | normal | `{"200": 131}` | 100% | 979 | 0 | 54.8/41 → 78.1/59 → 34.2/52 | PASS |
| sudden_burst | baseline | `{"200": 45}` | 100% | 971 | 0 | 34.0/52 → 72.8/150 → 39.4/89 | PASS |
| sudden_burst | burst | `{"200": 1355}` | 100% | 1433 | 0 | 34.0/52 → 72.8/150 → 39.4/89 | PASS |
| sudden_burst | after | `{"200": 59}` | 100% | 1210 | 0 | 34.0/52 → 72.8/150 → 39.4/89 | PASS |
| sustained_overload | overload | `{"200": 883}` | 100% | 6978 | 0 | 39.2/89 → 69.0/150 → 36.3/88 | PASS |
| sustained_overload | after | `{"200": 57}` | 100% | 1389 | 0 | 39.2/89 → 69.0/150 → 36.3/88 | PASS |
| burst_with_errors_recovering | baseline | `{"200": 72}` | 100% | 775 | 0 | 36.3/88 → 68.8/129 → 33.3/88 | PASS |
| burst_with_errors_recovering | burst_errors | `{"200": 743, "502": 5}` | 99.3% | 1939 | 0 | 36.3/88 → 68.8/129 → 33.3/88 | PASS |
| burst_with_errors_recovering | recovered | `{"200": 714}` | 100% | 1395 | 0 | 36.3/88 → 68.8/129 → 33.3/88 | PASS |
| burst_with_errors_recovering | after | `{"200": 33}` | 100% | 1629 | 0 | 36.3/88 → 68.8/129 → 33.3/88 | PASS |
| burst_with_short_outage | baseline | `{"200": 60}` | 100% | 1096 | 0 | 33.3/88 → 64.9/119 → 37.7/88 | PASS |
| burst_with_short_outage | outage | `{"529": 60}` | 0% | 2845 | 0 | 33.3/88 → 64.9/119 → 37.7/88 | PASS |
| burst_with_short_outage | recovered | `{"200": 524}` | 100% | 1256 | 0 | 33.3/88 → 64.9/119 → 37.7/88 | PASS |
| burst_with_short_outage | after | `{"200": 40}` | 100% | 994 | 0 | 33.3/88 → 64.9/119 → 37.7/88 | PASS |
| burst_with_long_outage | baseline | `{"200": 60}` | 100% | 1552 | 0 | 33.7/88 → 61.7/119 → 33.1/78 | PASS |
| burst_with_long_outage | outage | `{"429": 334}` | 0% | 3373 | 0 | 33.7/88 → 61.7/119 → 33.1/78 | PASS |
| burst_with_long_outage | recovered | `{"200": 192}` | 100% | 1044 | 0 | 33.7/88 → 61.7/119 → 33.1/78 | PASS |
| single_account_failing | one_bad_account | `{"200": 306}` | 100% | 1288 | 0 | 33.1/78 → 61.3/91 → 43.5/78 | PASS |
| single_account_failing | after | `{"200": 78}` | 100% | 988 | 0 | 33.1/78 → 61.3/91 → 43.5/78 | PASS |
| connection_resets | resets | `{"200": 397, "502": 4}` | 99% | 1299 | 0 | 36.9/78 → 65.3/86 → 40.6/61 | PASS |
| connection_resets | after | `{"200": 90}` | 100% | 766 | 0 | 36.9/78 → 65.3/86 → 40.6/61 | PASS |
| long_stream_burst | long_streams | `{"200": 120}` | 100% | 6610 | 0 | 32.9/61 → 61.7/109 → 39.2/78 | PASS |
| long_stream_burst | after | `{"200": 36}` | 100% | 1677 | 0 | 32.9/61 → 61.7/109 → 39.2/78 | PASS |
| mid_stream_resets | cut_streams | `{"200": 89, "stream_error": 43}` | 67.4% | 1864 | 0 | 35.7/78 → 60.3/84 → 34.0/62 | PASS |
| mid_stream_resets | after | `{"200": 68}` | 100% | 978 | 0 | 35.7/78 → 60.3/84 → 34.0/62 | PASS |
| client_timeouts | impatient_clients | `{"client_timeout": 108}` | 0% | 1140 | 0 | 33.7/62 → 60.3/73 → 38.0/54 | PASS |
| client_timeouts | after | `{"200": 72}` | 100% | 741 | 0 | 33.7/62 → 60.3/73 → 38.0/54 | PASS |
| burst_errors_then_recover | baseline | `{"200": 42}` | 100% | 1181 | 0 | 37.8/54 → 79.9/149 → 44.4/88 | PASS |
| burst_errors_then_recover | errors | `{"502": 641}` | 0% | 3955 | 0 | 37.8/54 → 79.9/149 → 44.4/88 | PASS |
| burst_errors_then_recover | recovered | `{"200": 1596}` | 100% | 1569 | 0 | 37.8/54 → 79.9/149 → 44.4/88 | PASS |
| burst_errors_then_recover | after | `{"200": 63}` | 100% | 1093 | 0 | 37.8/54 → 79.9/149 → 44.4/88 | PASS |
| burst_errors_never_recover | baseline | `{"200": 45}` | 100% | 1481 | 0 | 44.2/88 → 74.9/149 → 47.9/88 | PASS |
| burst_errors_never_recover | errors | `{"502": 2487}` | 0% | 3763 | 0 | 44.2/88 → 74.9/149 → 47.9/88 | PASS |
| burst_errors_never_recover | after_failing | `{"502": 24}` | 0% | 3072 | 0 | 44.2/88 → 74.9/149 → 47.9/88 | PASS |
| sudden_burst_sustained | baseline | `{"200": 39}` | 100% | 1018 | 0 | 44.2/88 → 89.9/169 → 45.7/88 | PASS |
| sudden_burst_sustained | burst | `{"200": 7805}` | 100% | 1931 | 0 | 44.2/88 → 89.9/169 → 45.7/88 | PASS |
| sudden_burst_sustained | after | `{"200": 51}` | 100% | 1749 | 0 | 44.2/88 → 89.9/169 → 45.7/88 | PASS |
| heterogeneous_accounts | baseline | `{"200": 63}` | 100% | 1272 | 0 | 43.5/88 → 72.0/113 → 30.0/72 | PASS |
| heterogeneous_accounts | bad_and_slow | `{"200": 1216}` | 100% | 1828 | 0 | 43.5/88 → 72.0/113 → 30.0/72 | PASS |
| heterogeneous_accounts | plus_trickle | `{"200": 1628}` | 100% | 1633 | 0 | 43.5/88 → 72.0/113 → 30.0/72 | PASS |
| heterogeneous_accounts | after | `{"200": 96}` | 100% | 1346 | 0 | 43.5/88 → 72.0/113 → 30.0/72 | PASS |
| accounts_suspended_then_restored | baseline | `{"200": 84}` | 100% | 2847 | 0 | 29.0/55 → 71.5/89 → 30.6/68 | PASS |
| accounts_suspended_then_restored | three_suspended | `{"200": 1851}` | 100% | 1416 | 0 | 29.0/55 → 71.5/89 → 30.6/68 | PASS |
| accounts_suspended_then_restored | restored | `{"200": 1365}` | 100% | 1286 | 0 | 29.0/55 → 71.5/89 → 30.6/68 | PASS |
| accounts_suspended_then_restored | after | `{"200": 102}` | 100% | 1157 | 0 | 29.0/55 → 71.5/89 → 30.6/68 | PASS |
| steady_ok | steady:3.50877:90 | `{"200": 229}` | 100.0% | 6563 | 0 | 38.6/68 → 54.4/92 → 37.4/92 | PASS |
| steady_ok | drain | `{"200": 11}` | 100.0% | 6276 | 0 | 38.6/68 → 54.4/92 → 37.4/92 | PASS |
| spike_sub2api | steady:3.50877:45 | `{"200": 108}` | 100.0% | 6969 | 0 | 30.9/67 → 132.0/390 → 42.2/390 | PASS |
| spike_sub2api | steady:26.3158:40 | `{"200": 263, "529": 621}` | 29.8% | 26019 | 0 | 30.9/67 → 132.0/390 → 42.2/390 | PASS |
| spike_sub2api | steady:3.50877:120 | `{"200": 800, "529": 3116}` | 20.4% | 38895 | 0 | 30.9/67 → 132.0/390 → 42.2/390 | PASS |
| spike_sub2api | drain | `{"200": 9}` | 100.0% | 7165 | 0 | 30.9/67 → 132.0/390 → 42.2/390 | PASS |
| storm_5xx | steady:3.50877:30 | `{"200": 67}` | 100.0% | 6769 | 0 | 49.9/88 → 63.8/117 → 58.0/117 | PASS |
| storm_5xx | steady:3.50877:30 | `{"200": 15, "502": 56}` | 21.1% | 6888 | 0 | 49.9/88 → 63.8/117 → 58.0/117 | PASS |
| storm_5xx | steady:3.50877:60 | `{"200": 164, "502": 3}` | 98.2% | 11992 | 0 | 49.9/88 → 63.8/117 → 58.0/117 | PASS |
| storm_5xx | drain | `{"200": 9}` | 100.0% | 5767 | 0 | 49.9/88 → 63.8/117 → 58.0/117 | PASS |
| storm_429 | steady:3.50877:30 | `{"200": 68}` | 100.0% | 5704 | 0 | 50.0/77 → 78.6/197 → 49.6/197 | PASS |
| storm_429 | steady:3.50877:30 | `{"200": 5, "429": 82}` | 5.7% | 5377 | 9 | 50.0/77 → 78.6/197 → 49.6/197 | PASS |
| storm_429 | steady:3.50877:60 | `{"200": 235, "429": 6}` | 97.5% | 23546 | 0 | 50.0/77 → 78.6/197 → 49.6/197 | PASS |
| storm_429 | drain | `{"200": 16}` | 100.0% | 5731 | 0 | 50.0/77 → 78.6/197 → 49.6/197 | PASS |
| queue_overflow | steady:3.50877:20 | `{"200": 38}` | 100.0% | 5955 | 0 | 44.9/88 → 133.9/390 → 50.5/390 | PASS |
| queue_overflow | steady:52.6316:40 | `{"200": 278, "529": 11346}` | 2.4% | 10700 | 0 | 44.9/88 → 133.9/390 → 50.5/390 | PASS |
| queue_overflow | steady:3.50877:60 | `{"200": 410, "529": 18042}` | 2.2% | 13365 | 0 | 44.9/88 → 133.9/390 → 50.5/390 | PASS |
| queue_overflow | drain | `{"200": 278, "529": 3857}` | 6.7% | 9678 | 0 | 44.9/88 → 133.9/390 → 50.5/390 | PASS |

总结果：**PASS**
