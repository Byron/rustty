# Rustty key-to-echo latency on the 120 Hz Dell

Use the built-in Retina measurements as the baseline for follow-up runs.
[Built-in baseline](builtin/README.md)

Rustty's median key-to-presentation latency was 14.21 ms at 30 ms spacing
and 14.42 ms at 100 ms spacing. Rustty drew and presented 627 frames across
600 measured keys. For 27 keys (4.5%), a frame with the preceding terminal
contents reached the display before the echo.

| Requested spacing | Median actual spacing | Key to presentation, median | p95 | Draws per 100 keys | Keys with a stale presentation |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 30 ms | 31.06 ms | 14.21 ms | 17.71 ms | 100–107 | 9 / 300 |
| 100 ms | 101.14 ms | 14.42 ms | 19.14 ms | 103–110 | 18 / 300 |

Each cadence pools three 100-key runs. The run medians ranged from
13.40–14.45 ms at 30 ms and 14.16–14.76 ms at 100 ms. Median latency was
24.25 ms across keys with a stale frame and 14.03 ms across the other keys.
The longest sample took 87.54 ms, with 70.34 ms between key receipt and the
event loop observing its PTY echo.

The echo frame's paint call returned after a median 1.12 ms at 30 ms spacing
and 1.31 ms at 100 ms spacing, measured from keyboard receipt. The median
from paint return to Metal presentation was 13.00 ms and 13.23 ms,
respectively. That interval covers GPU work and display scheduling together.
The stale redraw is a candidate for reducing tail latency. A paired redraw
change would measure its effect, and GPU completion timing would help
attribute the larger interval after paint return.

Ghostty used 100 keys per run at the same two cadences on an M1 Pro's built-in
120 Hz display. Its patch reduced draws from 182 to 100 at 30 ms and from 192
to 100 at 100 ms. That test used a different machine and display.
[Ghostty commit](https://github.com/ghostty-org/ghostty/commit/97864985058847105758b625b1b405c03c978a13)

## Setup

- Apple M4 Max on AC power, macOS 27.2.1 (`26B131`), primary Dell U2725QE
  (`Monitor #17259`) at a reported 120 Hz.
- Release Rustty at `82c5873073f20b85d54034e3ee71dbca30f7fd7d` with Rust
  1.100.0, wgpu 30.0.1 and Metal. Binary SHA-256
  `7c3801037953a975f65f06a06b815e8a5ecf9bfe10de735f1b33a67ff3d6f468`.
- 2000 × 1360 physical pixel client area at scale 2, 124 columns, Menlo
  13 pt, default redraw scheduling and a disposable raw PTY running `/bin/cat`.
- The benchmark alternated 30 and 100 ms, opening a fresh process and giving
  it ten warmup keys each time. It delivered AppKit key events directly to
  its own inactive window. Timing starts with Rustty's keyboard handler and
  ends at Metal's timestamp for the first drawable carrying the echo.
  Physical key and panel scanout timing remain unmeasured.

[Build and run instructions](../../../../crates/rustty-app/README.md#macos-key-to-echo-benchmark)

## Samples

| Requested spacing | Run 1 | Run 2 | Run 3 |
| ---: | --- | --- | --- |
| 30 ms | [Raw JSON](30-ms-1.json) | [Raw JSON](30-ms-2.json) | [Raw JSON](30-ms-3.json) |
| 100 ms | [Raw JSON](100-ms-1.json) | [Raw JSON](100-ms-2.json) | [Raw JSON](100-ms-3.json) |

The six measured runs retained every key. A locked-screen preflight with
zero Metal presentations and a subsequent probe verification preceded the
measured runs.
