# Rustty display synchronization and key-to-echo latency

On the 120 Hz built-in Retina display, `window-vsync = false` reduced median
key-to-presentation latency by 18.5–18.7 ms. The comparison used one release
binary and varied its startup VSync setting. Three 100-key runs contributed
to each cell, for 1,200 measured keys.

| Requested spacing | Median, VSync on | Median, VSync off | p95, VSync on | p95, VSync off |
| ---: | ---: | ---: | ---: | ---: |
| 30 ms | 22.67 ms | 3.97 ms | 27.00 ms | 6.79 ms |
| 100 ms | 22.66 ms | 4.19 ms | 30.63 ms | 7.43 ms |

Paint returned 1.07–1.32 ms after key receipt at the median across the four
groups. The median wait from paint return to presentation fell from
21.35–21.57 ms to 2.83–2.89 ms. Every key had a presented echo frame. One
drawable acquired with VSync disabled was skipped by Metal.

## Screening experiments

Each prototype ran 100 measured keys at 30 ms on the same panel. Each report
verified the Metal layer's display-sync, transaction, and drawable settings.
The two VSync-on control medians were 21.40 ms and 21.59 ms. [Screening data](screening.json)

| Change to the disposable benchmark | Median | p95 |
| --- | ---: | ---: |
| Draw on echo only | 21.16 ms | 25.19 ms |
| Two Metal drawables | 22.88 ms | 26.98 ms |
| Present with a Core Animation transaction | 23.44 ms | 27.20 ms |
| Present with a transaction and flush | 21.67 ms | 25.51 ms |
| Flush alone | 22.12 ms | 28.68 ms |
| Disable Metal display synchronization | 3.75 ms | 9.29 ms |

The echo-only prototype also bypassed the normal blink reset. It produced
zero stale presentations in that run. A separate synchronized trace recorded
Metal's presentation command buffer completing a median 1.46 ms after key
receipt, followed by another 21.24 ms until the drawable was presented.
The trace measures that presentation buffer. Individual render-buffer GPU
timings remain unmeasured. [Presentation command trace](present-command.json)

The screening binary used commit `71a89a584` with the archived experiment
patch and had SHA-256
`23987efcff803339c103f1b6d30048c4e69b8d1135e02fc8d79ce4e2dca9e603`.
[Experiment patch](probe.patch.gz)

## Matched comparison setup

- Apple M4 Max, macOS 27.2.1, built-in Retina display (`Monitor #41053`) at a
  reported 120 Hz. The Dell and Sidecar displays remained connected.
- Release Rustty at `e43b8fe06a1ef8993344afae6d9c86d51b7800c9`, Rust 1.100.0, wgpu 30.0.1 and Metal.
  Binary SHA-256
  `eb37e5133e877c318d845ac296afbd2b6754e3d974e7fc31777412b6c530d9fa`.
- The built-in baseline's 2000 × 1360 physical pixel window at scale 2 and
  Menlo 13 pt. Each process had 10 warmup keys. The benchmark alternated VSync
  modes at each cadence and reversed the order for the second repetition.
- Timing runs from Rustty's synthetic key event handler to Metal's first
  presentation containing the raw PTY echo. The report checks Metal's
  effective display synchronization for each run. Physical scanout, visible
  tearing, and sustained rendering power remain unmeasured.
  [Build and run instructions](../../../../../crates/rustty-app/README.md#macos-key-to-echo-benchmark)

## Validation

- All 157 app tests and 82 configuration tests passed. The Windows ARM64 app
  check passed.
- The one-pane native cursor test passed with VSync off, including retained
  blinking, cursor retirement, synchronized output, capture, and warm tab
  switches.
- The 12-pane test reached the same Quad Peek native progress assertion in the
  original binary and in both VSync modes. The cursor checks preceding that
  assertion completed in all three runs. [Cursor test reports](cursor-checks.json)

## Samples

| Spacing | VSync on | VSync off |
| ---: | --- | --- |
| 30 ms | [1](on/30-ms-1.json), [2](on/30-ms-2.json), [3](on/30-ms-3.json) | [1](off/30-ms-1.json), [2](off/30-ms-2.json), [3](off/30-ms-3.json) |
| 100 ms | [1](on/100-ms-1.json), [2](on/100-ms-2.json), [3](on/100-ms-3.json) | [1](off/100-ms-1.json), [2](off/100-ms-2.json), [3](off/100-ms-3.json) |
