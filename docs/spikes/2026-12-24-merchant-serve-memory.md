# Spike: memory of `merchant serve` with bodies that never end

Question: with the default caps, how much memory does the process hold when clients send bodies and never finish
them?

Status: **answered** for one machine and a debug build: 83 to 144 MiB for the whole process, against 64 MiB of
body budget.

## Measured on 2026-12-24

Taken during the review of the proxy and copied here from those runs. They were **not measured again** for this
record.

- Build: `merchant`, Rust dev profile (debug, unoptimized), on Linux 6.18 under WSL2. No release build was measured.
- Configuration: every cap and timeout at its default (`max_connections = 512`, `max_in_flight = 64`), and a
  `POST` route with a body limit of 1 MiB, so a body budget of 64 MiB. Fake facilitator and upstream on
  `127.0.0.1`.
- Method: 511 connections each send the head of a `POST` to that route and part of a 1 MiB body, then stop.
  While they are all held, the resident size of the process (`VmRSS` in `/proc/<pid>/status`) is read, within
  seconds and before `body_timeout_ms` ends the bodies.

The runs were made on the branch before it was rebased. The table names the commits it has now, whose crates and
`Cargo.lock` are the same as those that ran.

| Run | Commit | Sent on each connection | Resident size |
|---|---|---|---|
| 1 | `5a2476a` | all but the last byte, with `Content-Length` or as one chunk | 90 to 144 MiB (11 MiB idle) |
| 2 | `5a2476a` | all but the last byte | 115.6 MiB over the idle size |
| 3 | `1aeced7` | all but the last byte | 83.4 MiB |
| 3 | `1aeced7` | the first 528 KiB | 135.3 MiB |

The largest figure is 2.3 times the body budget. In run 3, bodies sent about half way held more memory than
bodies sent nearly whole.

## Not shown

- A release build, another allocator, or a system other than the one above.
- A route limit or a `max_in_flight` other than the defaults above.
- Answers that buyers have not taken yet, which come on top: up to 10 MiB each.
