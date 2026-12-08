# Rustty key-to-echo baseline on the built-in Retina display

Use the built-in Retina results as the Rustty baseline. All six runs verified
the built-in display (`Monitor #41053`), and macOS reported 120 Hz in each run.
The window used a 2000 × 1360 physical pixel client area at scale 2, 124 columns,
and Menlo 13 pt, matching the earlier Dell runs.

The follow-up VSync comparison uses the same built-in display and workload.
[VSync comparison](../presentation/README.md)

| Requested spacing | Median actual spacing | Key to presentation, median | p95 | Draws per 100 keys | Keys with a stale presentation |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 30 ms | 31.05 ms | 22.69 ms | 26.92 ms | 103–106 | 14 / 300 |
| 100 ms | 101.17 ms | 23.08 ms | 26.85 ms | 100–103 | 4 / 300 |

The run medians ranged from 22.64–22.73 ms at 30 ms spacing and 22.99–23.22 ms
at 100 ms. Rustty drew and presented 618 frames across the 600 measured keys.
For 18 keys (3.0%), a frame with the preceding contents appeared before the
echo. Those keys had a median latency of 29.56 ms. The other keys had a median
of 22.71 ms.

The echo frame's paint call returned a median 1.11 ms after key receipt at
30 ms spacing and 1.25 ms at 100 ms. The median from paint return to Metal
presentation was 21.52 ms and 21.83 ms, respectively. The built-in medians
were 8.48 ms and 8.67 ms higher than the corresponding Dell medians, with
the difference appearing after paint return. The Dell measurements came
from an earlier session on the same Mac. [Dell results](../README.md)

## Setup

- Apple M4 Max on AC power, macOS 27.2.1 (`26B131`). The Dell and Sidecar
  displays also remained connected.
- Release Rustty at `59284ff8e23890c24bc90ce2c1f351056f2cc428`, Rust 1.100.0,
  wgpu 30.0.1 and Metal. Binary SHA-256
  `02598a651fe1016d535b16709330b15ef90b80cada9f8fc41dffed306a4e43dc`.
- `RUSTTY_SMOKE_KEY_LATENCY_DISPLAY=builtin` selected the internal panel.
  The test alternated 30 and 100 ms, with a fresh window and 10 warmup keys
  per run. Rustty receives synthetic AppKit keys and forwards their text to a
  raw PTY running `/bin/cat`. Timing starts in the keyboard handler and ends at
  Metal's first presentation containing the echo. Physical keyboard and panel
  scanout timing remain unmeasured.
  [Build and run instructions](../../../../../crates/rustty-app/README.md#macos-key-to-echo-benchmark)

## Samples

| Requested spacing | Run 1 | Run 2 | Run 3 |
| ---: | --- | --- | --- |
| 30 ms | [Raw JSON](30-ms-1.json) | [Raw JSON](30-ms-2.json) | [Raw JSON](30-ms-3.json) |
| 100 ms | [Raw JSON](100-ms-1.json) | [Raw JSON](100-ms-2.json) | [Raw JSON](100-ms-3.json) |
