# Warm session replay, Hermes v1.0.0 vs ulnclaw

From the ulnclaw root in Linux/WSL, with a clean Hermes v1.0.0 checkout and its installed Python environment:

```sh
H=/root/.hermes/hermes-agent
export PATH=/root/.cargo/bin:$PATH CARGO_TARGET_DIR=/root/target-ulnclaw
cargo build --locked --release --example session_read_bench
"$H/venv/bin/python" -B scripts/bench/session_read.py "$H" "$CARGO_TARGET_DIR/release/examples/session_read_bench"
```

The driver rejects other Hermes revisions. It creates two temporary native stores, inserts the same synthetic conversations through each public API, and removes them on exit. No model, network, or existing session DB is needed. Each session contains 16 turns (user request, assistant function call, tool result, assistant answer). Each read materializes the target session's 64 ordered, active messages. No ancestors or pagination. Assertions compare the full shared message sequence against the fixture, including call IDs, arguments and tool names, and check a missing session returns no messages.

Timed operations: Hermes `SessionDB.get_messages_as_conversation` vs Rust `SqliteSessionStore::load_messages`. One open store per implementation, 200 warm-up reads, then seven batches of 200. Units are mean microseconds per full read within each batch; reported latency is the median of those seven means. Seeding, startup, correctness checks and JSON output are outside the timers. Hermes also materializes storage IDs and timestamps; the driver excludes those fields only when checking correctness, not from the timed work. This compares the shipped replay APIs, not identical SQL or language runtime overhead. It does not measure cold starts, concurrent reads, or end-to-end resume.

## Measured result

WSL2 Ubuntu 22.04, Intel Core i7-13700K (6 guest CPUs), rustc 1.100.1, CPython 3.11.15. Rust session storage at `e09d3fd691efeab47a5392b7ca9a3f4b7560878a`; Hermes tag `v1.0.0` at `2e0157dd930767521e3f9ed1a7f61a7b59a0576d`.

| API | Seven batch means (µs/read) | Median (µs/read) |
| --- | --- | ---: |
| Hermes | 1254.41, 1235.63, 1207.18, 1160.75, 1220.44, 1151.07, 1223.72 | 1220.44 |
| Rust | 40.30, 46.37, 41.07, 41.85, 39.96, 40.06, 41.02 | 41.02 |

Both fixture checks passed. The ratio of medians was **29.75×** in Rust's favor. No retrieval change was warranted on this path. The benchmark deliberately uses assistant replies without trailing whitespace: Hermes trimmed the assistant reply's trailing space during fixture development, so these checks should not be read as byte-for-byte parity for every input.
