# Claude Pool 验收矩阵

| 用例 | 阶段 | 状态分布 | ok 率 | p95 (ms) | stall (s) | RSS MB / FD（开始→峰值→结束） | PASS/FAIL |
|---|---|---|---|---|---|---|---|
| normal | normal | `{"200": 162}` | 100% | 501 | 0 | 51.1/42 → 78.1/59 → 39.5/52 | PASS |
| sudden_burst | baseline | `{"200": 37}` | 100% | 1055 | 0 | 39.1/52 → 73.3/150 → 43.5/89 | PASS |
| sudden_burst | burst | `{"200": 1038}` | 100% | 1547 | 0 | 39.1/52 → 73.3/150 → 43.5/89 | PASS |
| sudden_burst | after | `{"200": 69}` | 100% | 426 | 0 | 39.1/52 → 73.3/150 → 43.5/89 | PASS |
| sustained_overload | overload | `{"200": 986}` | 100% | 4694 | 0 | 43.8/89 → 77.2/150 → 55.8/88 | PASS |
| sustained_overload | after | `{"200": 69}` | 100% | 478 | 0 | 43.8/89 → 77.2/150 → 55.8/88 | PASS |
| burst_with_errors_recovering | baseline | `{"200": 85}` | 100% | 443 | 0 | 55.3/88 → 93.3/129 → 46.3/88 | PASS |
| burst_with_errors_recovering | burst_errors | `{"200": 894, "502": 7}` | 99.2% | 1976 | 0 | 55.3/88 → 93.3/129 → 46.3/88 | PASS |
| burst_with_errors_recovering | recovered | `{"200": 1060}` | 100% | 543 | 0 | 55.3/88 → 93.3/129 → 46.3/88 | PASS |
| burst_with_errors_recovering | after | `{"200": 54}` | 100% | 492 | 0 | 55.3/88 → 93.3/129 → 46.3/88 | PASS |
| burst_with_short_outage | baseline | `{"200": 90}` | 100% | 385 | 0 | 42.8/88 → 84.9/119 → 59.4/88 | PASS |
| burst_with_short_outage | outage | `{"529": 60}` | 0% | 2507 | 0 | 42.8/88 → 84.9/119 → 59.4/88 | PASS |
| burst_with_short_outage | recovered | `{"200": 867}` | 100% | 436 | 0 | 42.8/88 → 84.9/119 → 59.4/88 | PASS |
| burst_with_short_outage | after | `{"200": 57}` | 100% | 371 | 0 | 42.8/88 → 84.9/119 → 59.4/88 | PASS |
| burst_with_long_outage | baseline | `{"200": 95}` | 100% | 393 | 0 | 59.3/88 → 74.1/119 → 45.6/88 | PASS |
| burst_with_long_outage | outage | `{"429": 390}` | 0% | 2691 | 0 | 59.3/88 → 74.1/119 → 45.6/88 | PASS |
| burst_with_long_outage | recovered | `{"200": 273}` | 100% | 389 | 0 | 59.3/88 → 74.1/119 → 45.6/88 | PASS |
| single_account_failing | one_bad_account | `{"200": 513}` | 100% | 444 | 0 | 45.6/88 → 74.0/101 → 35.0/78 | PASS |
| single_account_failing | after | `{"200": 108}` | 100% | 410 | 0 | 45.6/88 → 74.0/101 → 35.0/78 | PASS |
| connection_resets | resets | `{"200": 562, "502": 7}` | 98.8% | 907 | 0 | 35.0/78 → 77.3/91 → 55.2/61 | PASS |
| connection_resets | after | `{"200": 113}` | 100% | 360 | 0 | 35.0/78 → 77.3/91 → 55.2/61 | PASS |
| long_stream_burst | long_streams | `{"200": 120}` | 100% | 6538 | 0 | 53.8/61 → 66.4/109 → 37.3/78 | PASS |
| long_stream_burst | after | `{"200": 48}` | 100% | 611 | 0 | 53.8/61 → 66.4/109 → 37.3/78 | PASS |
| mid_stream_resets | cut_streams | `{"200": 112, "stream_error": 48}` | 70% | 1417 | 0 | 37.2/78 → 64.5/89 → 42.0/61 | PASS |
| mid_stream_resets | after | `{"200": 90}` | 100% | 439 | 0 | 37.2/78 → 64.5/89 → 42.0/61 | PASS |
| client_timeouts | impatient_clients | `{"client_timeout": 120}` | 0% | 839 | 0 | 42.0/61 → 63.5/73 → 48.3/54 | PASS |
| client_timeouts | after | `{"200": 84}` | 100% | 441 | 0 | 42.0/61 → 63.5/73 → 48.3/54 | PASS |
| burst_errors_then_recover | baseline | `{"200": 54}` | 100% | 524 | 0 | 46.8/54 → 90.8/149 → 49.4/88 | PASS |
| burst_errors_then_recover | errors | `{"502": 688}` | 0% | 3466 | 0 | 46.8/54 → 90.8/149 → 49.4/88 | PASS |
| burst_errors_then_recover | recovered | `{"200": 2193}` | 100% | 997 | 0 | 46.8/54 → 90.8/149 → 49.4/88 | PASS |
| burst_errors_then_recover | after | `{"200": 78}` | 100% | 666 | 0 | 46.8/54 → 90.8/149 → 49.4/88 | PASS |
| burst_errors_never_recover | baseline | `{"200": 51}` | 100% | 581 | 0 | 49.5/88 → 85.1/149 → 63.8/88 | PASS |
| burst_errors_never_recover | errors | `{"502": 2375}` | 0% | 5726 | 0 | 49.5/88 → 85.1/149 → 63.8/88 | PASS |
| burst_errors_never_recover | after_failing | `{"502": 27}` | 0% | 2628 | 0 | 49.5/88 → 85.1/149 → 63.8/88 | PASS |
| sudden_burst_sustained | baseline | `{"200": 54}` | 100% | 402 | 0 | 63.4/88 → 112.8/169 → 53.6/88 | PASS |
| sudden_burst_sustained | burst | `{"200": 8905}` | 100% | 1739 | 0 | 63.4/88 → 112.8/169 → 53.6/88 | PASS |
| sudden_burst_sustained | after | `{"200": 60}` | 100% | 1414 | 0 | 63.4/88 → 112.8/169 → 53.6/88 | PASS |
| heterogeneous_accounts | baseline | `{"200": 72}` | 100% | 1150 | 0 | 52.1/88 → 88.7/113 → 35.4/72 | PASS |
| heterogeneous_accounts | bad_and_slow | `{"200": 1578}` | 100% | 1365 | 0 | 52.1/88 → 88.7/113 → 35.4/72 | PASS |
| heterogeneous_accounts | plus_trickle | `{"200": 1806}` | 100% | 1785 | 0 | 52.1/88 → 88.7/113 → 35.4/72 | PASS |
| heterogeneous_accounts | after | `{"200": 102}` | 100% | 1462 | 0 | 52.1/88 → 88.7/113 → 35.4/72 | PASS |
| accounts_suspended_then_restored | baseline | `{"200": 120}` | 100% | 2323 | 0 | 35.4/72 → 81.9/90 → 53.0/68 | PASS |
| accounts_suspended_then_restored | three_suspended | `{"200": 2174}` | 100% | 1268 | 0 | 35.4/72 → 81.9/90 → 53.0/68 | PASS |
| accounts_suspended_then_restored | restored | `{"200": 1392}` | 100% | 1447 | 0 | 35.4/72 → 81.9/90 → 53.0/68 | PASS |
| accounts_suspended_then_restored | after | `{"200": 66}` | 100% | 2265 | 0 | 35.4/72 → 81.9/90 → 53.0/68 | PASS |
| long_streams_hold_slots | baseline | `{"200": 57}` | 100% | 1909 | 0 | 46.5/68 → 90.9/139 → 42.2/88 | PASS |
| long_streams_hold_slots | long_plus_short | `{"200": 5444}` | 100% | 1926 | 0 | 46.5/68 → 90.9/139 → 42.2/88 | PASS |
| long_streams_hold_slots | after | `{"200": 162}` | 100% | 1219 | 0 | 46.5/68 → 90.9/139 → 42.2/88 | PASS |
| long_stream_sessions | sessions | `{"200": 600}` | 100% | 31849 | 0 | 39.2/88 → 65.1/90 → 35.1/64 | PASS |
| mixed_chaos_soak | chaos_1 | `{"200": 1367, "502": 6}` | 99.6% | 3015 | 0 | 35.0/64 → 84.8/130 → 34.7/54 | PASS |
| mixed_chaos_soak | chaos_2 | `{"200": 1439, "429": 10}` | 99.3% | 2995 | 0 | 35.0/64 → 84.8/130 → 34.7/54 | PASS |
| mixed_chaos_soak | chaos_3 | `{"200": 1541, "502": 14}` | 99.1% | 2090 | 0 | 35.0/64 → 84.8/130 → 34.7/54 | PASS |
| mixed_chaos_soak | chaos_4 | `{"200": 1276, "stream_error": 535}` | 70.5% | 1842 | 0 | 35.0/64 → 84.8/130 → 34.7/54 | PASS |
| mixed_chaos_soak | chaos_5 | `{"200": 864}` | 100% | 31724 | 0 | 35.0/64 → 84.8/130 → 34.7/54 | PASS |
| mixed_chaos_soak | chaos_6 | `{"200": 600}` | 100% | 4194 | 0 | 35.0/64 → 84.8/130 → 34.7/54 | PASS |
| mixed_chaos_soak | chaos_7 | `{"200": 1416, "502": 10}` | 99.3% | 2981 | 0 | 35.0/64 → 84.8/130 → 34.7/54 | PASS |
| mixed_chaos_soak | chaos_8 | `{"200": 1259, "429": 8}` | 99.4% | 3414 | 0 | 35.0/64 → 84.8/130 → 34.7/54 | PASS |
| mixed_chaos_soak | chaos_9 | `{"200": 1581, "502": 10}` | 99.4% | 2285 | 0 | 35.0/64 → 84.8/130 → 34.7/54 | PASS |
| mixed_chaos_soak | recovered | `{"200": 859}` | 100% | 861 | 0 | 35.0/64 → 84.8/130 → 34.7/54 | PASS |
| everything_at_once | baseline | `{"200": 108}` | 100% | 441 | 0 | 34.7/54 → 69.3/130 → 35.4/51 | PASS |
| everything_at_once | storm | `{"200": 2165, "502": 21, "stream_error": 82}` | 95.5% | 42639 | 0 | 34.7/54 → 69.3/130 → 35.4/51 | PASS |
| everything_at_once | recovered | `{"200": 864}` | 100% | 644 | 0 | 34.7/54 → 69.3/130 → 35.4/51 | PASS |
| mixed_platform_isolation | — | `{"ok": 0, "rejected": 0}` | 0% | None | 0 | 35.4/51 → 54.3/54 → 54.3/54 | FAIL |

- **mixed_platform_isolation**: TimeoutError: The operation was aborted due to timeout
| steady_ok | steady:3.50877:90 | `{"200": 268}` | 100.0% | 5346 | 0 | 54.7/51 → 65.8/83 → 53.7/83 | PASS |
| steady_ok | drain | `{"200": 9}` | 100.0% | 6367 | 0 | 54.7/51 → 65.8/83 → 53.7/83 | PASS |
| spike_sub2api | steady:3.50877:45 | `{"200": 122}` | 100.0% | 5473 | 0 | 45.0/63 → 137.2/388 → 64.9/387 | PASS |
| spike_sub2api | steady:26.3158:40 | `{"200": 343, "529": 8696}` | 3.8% | 34270 | 0 | 45.0/63 → 137.2/388 → 64.9/387 | PASS |
| spike_sub2api | steady:3.50877:120 | `{"200": 780, "529": 6740}` | 10.4% | 62798 | 0 | 45.0/63 → 137.2/388 → 64.9/387 | PASS |
| spike_sub2api | drain | `{"200": 12}` | 100.0% | 5301 | 0 | 45.0/63 → 137.2/388 → 64.9/387 | PASS |
| storm_5xx | steady:3.50877:30 | `{"200": 82}` | 100.0% | 5870 | 0 | 75.4/85 → 80.1/103 → 47.9/103 | PASS |
| storm_5xx | steady:3.50877:30 | `{"200": 6, "502": 79}` | 7.1% | 5302 | 0 | 75.4/85 → 80.1/103 → 47.9/103 | PASS |
| storm_5xx | steady:3.50877:60 | `{"200": 196}` | 100.0% | 10652 | 0 | 75.4/85 → 80.1/103 → 47.9/103 | PASS |
| storm_5xx | drain | `{"200": 14}` | 100.0% | 5216 | 0 | 75.4/85 → 80.1/103 → 47.9/103 | PASS |
| storm_429 | steady:3.50877:30 | `{"200": 82}` | 100.0% | 5370 | 0 | 45.5/72 → 79.6/198 → 43.8/197 | PASS |
| storm_429 | steady:3.50877:30 | `{"200": 5, "429": 97}` | 4.9% | 5077 | 13 | 45.5/72 → 79.6/198 → 43.8/197 | PASS |
| storm_429 | steady:3.50877:60 | `{"200": 255}` | 100.0% | 26726 | 0 | 45.5/72 → 79.6/198 → 43.8/197 | PASS |
| storm_429 | drain | `{"200": 14}` | 100.0% | 5457 | 0 | 45.5/72 → 79.6/198 → 43.8/197 | PASS |
| queue_overflow | steady:3.50877:20 | `{"200": 46}` | 100.0% | 5325 | 0 | 39.6/83 → 129.5/391 → 115.6/387 | FAIL |
| queue_overflow | steady:52.6316:40 | `{"200": 250, "529": 6584}` | 3.7% | 23711 | 0 | 39.6/83 → 129.5/391 → 115.6/387 | FAIL |
| queue_overflow | steady:3.50877:60 | `{"200": 352, "529": 6298}` | 5.3% | 28422 | 0 | 39.6/83 → 129.5/391 → 115.6/387 | FAIL |
| queue_overflow | drain | `{"200": 627, "529": 17794}` | 3.4% | 39486 | 0 | 39.6/83 → 129.5/391 → 115.6/387 | FAIL |

- **queue_overflow**: drain left inFlightTotal=39 queuedRequests=8

- **queue_overflow**: 266 requests still open after the drain

- **queue_overflow**: queue still not empty at the end
| sustained_sub2api | steady:3.50877:30 | `{"200": 75}` | 100.0% | 5390 | 0 | 36.0/45 → 143.0/388 → 82.8/387 | PASS |
| sustained_sub2api | steady:24.5614:180 | `{"200": 1504, "529": 24610}` | 5.8% | 63627 | 0 | 36.0/45 → 143.0/388 → 82.8/387 | PASS |
| sustained_sub2api | steady:3.50877:120 | `{"200": 1070, "529": 68752}` | 1.5% | 64511 | 0 | 36.0/45 → 143.0/388 → 82.8/387 | PASS |
| sustained_sub2api | drain | `{"200": 11}` | 100.0% | 5306 | 0 | 36.0/45 → 143.0/388 → 82.8/387 | PASS |
| long_spike | steady:0.526316:60 | `{"200": 7}` | 100.0% | 44565 | 0 | 76.0/85 → 76.0/195 → 44.4/191 | PASS |
| long_spike | steady:2.63158:40 | `{"200": 17}` | 100.0% | 45137 | 0 | 76.0/85 → 76.0/195 → 44.4/191 | PASS |
| long_spike | steady:0.526316:150 | `{"200": 122, "529": 42}` | 74.4% | 104500 | 0 | 76.0/85 → 76.0/195 → 44.4/191 | PASS |
| long_spike | drain | `{"200": 28}` | 100.0% | 104276 | 0 | 76.0/85 → 76.0/195 → 44.4/191 | PASS |
| square_sub2api | square:2.63158:21.0526:20:160 | `{"200": 1052, "529": 2073}` | 33.7% | 62198 | 0 | 40.6/82 → 117.8/387 → 52.0/387 | FAIL |
| square_sub2api | steady:2.63158:60 | `{"200": 454, "529": 2668}` | 14.5% | 64698 | 0 | 40.6/82 → 117.8/387 → 52.0/387 | FAIL |
| square_sub2api | drain | `{"200": 44}` | 100.0% | 61404 | 0 | 40.6/82 → 117.8/387 → 52.0/387 | FAIL |

- **square_sub2api**: queue still not empty at the end
| storm_reset | steady:3.50877:30 | `{"200": 64}` | 100.0% | 5436 | 0 | 60.2/85 → 68.8/105 → 40.5/92 | PASS |
| storm_reset | steady:3.50877:30 | `{"200": 7, "502": 59}` | 10.6% | 5335 | 0 | 60.2/85 → 68.8/105 → 40.5/92 | PASS |
| storm_reset | steady:3.50877:60 | `{"200": 150, "502": 7}` | 95.5% | 9867 | 0 | 60.2/85 → 68.8/105 → 40.5/92 | PASS |
| storm_reset | drain | `{"200": 14}` | 100.0% | 5802 | 0 | 60.2/85 → 68.8/105 → 40.5/92 | PASS |
| storm_midstream | steady:3.50877:30 | `{"200": 70}` | 100.0% | 9723 | 0 | 32.2/64 → 61.5/106 → 40.1/100 | PASS |
| storm_midstream | steady:3.50877:30 | `{"200": 48, "stream_error": 22}` | 68.6% | 5922 | 0 | 32.2/64 → 61.5/106 → 40.1/100 | PASS |
| storm_midstream | steady:3.50877:60 | `{"200": 153}` | 100.0% | 6414 | 0 | 32.2/64 → 61.5/106 → 40.1/100 | PASS |
| storm_midstream | drain | `{"200": 10}` | 100.0% | 5317 | 0 | 32.2/64 → 61.5/106 → 40.1/100 | PASS |
| spike_with_errors | steady:3.50877:30 | `{"200": 52}` | 100.0% | 6249 | 0 | 40.8/62 → 110.6/388 → 47.0/386 | FAIL |
| spike_with_errors | steady:26.3158:40 | `{"200": 250, "502": 12, "529": 485}` | 33.5% | 33421 | 0 | 40.8/62 → 110.6/388 → 47.0/386 | FAIL |
| spike_with_errors | steady:3.50877:90 | `{"200": 743, "502": 10, "529": 2844}` | 20.7% | 64411 | 0 | 40.8/62 → 110.6/388 → 47.0/386 | FAIL |
| spike_with_errors | drain | `{"200": 69}` | 100.0% | 44928 | 0 | 40.8/62 → 110.6/388 → 47.0/386 | FAIL |

- **spike_with_errors**: queue still not empty at the end
| slow_wave | steady:3.50877:30 | `{"200": 74}` | 100.0% | 9267 | 0 | 37.0/84 → 93.1/265 → 48.5/265 | PASS |
| slow_wave | steady:3.50877:60 | `{"200": 47}` | 100.0% | 41431 | 4 | 37.0/84 → 93.1/265 → 48.5/265 | PASS |
| slow_wave | steady:3.50877:90 | `{"200": 383, "529": 22}` | 94.6% | 63825 | 0 | 37.0/84 → 93.1/265 → 48.5/265 | PASS |
| slow_wave | drain | `{"200": 11}` | 100.0% | 5770 | 0 | 37.0/84 → 93.1/265 → 48.5/265 | PASS |
| slow_accounts_spike | steady:3.50877:30 | `{"200": 55}` | 100.0% | 5910 | 0 | 50.1/85 → 132.2/388 → 100.3/388 | PASS |
| slow_accounts_spike | steady:17.5439:40 | `{"200": 206, "529": 521}` | 28.3% | 35611 | 0 | 50.1/85 → 132.2/388 → 100.3/388 | PASS |
| slow_accounts_spike | steady:3.50877:60 | `{"200": 391, "529": 2335}` | 14.3% | 64702 | 0 | 50.1/85 → 132.2/388 → 100.3/388 | PASS |
| slow_accounts_spike | drain | `{"200": 36}` | 100.0% | 63960 | 0 | 50.1/85 → 132.2/388 → 100.3/388 | PASS |
| spike_impatient | steady:3.50877:20 | `{"200": 38}` | 100.0% | 5373 | 0 | 81.7/86 → 113.9/337 → 57.6/178 | PASS |
| spike_impatient | steady:26.3158:40 | `{"200": 294, "529": 64, "client_timeout": 350}` | 41.5% | 13044 | 0 | 81.7/86 → 113.9/337 → 57.6/178 | PASS |
| spike_impatient | steady:3.50877:60 | `{"200": 215, "client_timeout": 146}` | 59.6% | 13430 | 0 | 81.7/86 → 113.9/337 → 57.6/178 | PASS |
| spike_impatient | drain | `{"200": 10}` | 100.0% | 5856 | 0 | 81.7/86 → 113.9/337 → 57.6/178 | PASS |
| long_overload | steady:15.7895:240 | `{"200": 1831, "529": 34788}` | 5.0% | 64734 | 0 | 54.3/80 → 135.5/388 → 60.1/388 | PASS |
| long_overload | steady:1.75439:90 | `{"200": 445, "529": 2611}` | 14.6% | 63519 | 0 | 54.3/80 → 135.5/388 → 60.1/388 | PASS |
| long_overload | drain | `{"200": 3}` | 100.0% | 5186 | 0 | 54.3/80 → 135.5/388 → 60.1/388 | PASS |
| pool_hang | steady:2.45614:60 | `{"200": 95}` | 100.0% | 37578 | 0 | 61.1/86 → 71.0/105 → 48.4/79 | PASS |
| pool_hang | steady:2.45614:200 | `{"200": 365}` | 100.0% | 36515 | 0 | 61.1/86 → 71.0/105 → 48.4/79 | PASS |
| pool_hang | drain | `{"200": 13}` | 100.0% | 5468 | 0 | 61.1/86 → 71.0/105 → 48.4/79 | PASS |
| pool_trickle | steady:1.33333:60 | `{"200": 21}` | 100.0% | 4760 | 0 | 43.5/58 → 56.6/132 → 41.1/99 | PASS |
| pool_trickle | steady:0.666667:120 | `{"200": 53, "stream_error": 27}` | 66.2% | 17149 | 0 | 43.5/58 → 56.6/132 → 41.1/99 | PASS |
| pool_trickle | drain | `{"200": 1}` | 100.0% | 3874 | 0 | 43.5/58 → 56.6/132 → 41.1/99 | PASS |

总结果：**FAIL**
