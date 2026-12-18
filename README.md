# misc-rust

Small standalone Rust utilities. Each crate builds independently with
`cargo build --release` / `cargo test --release` inside its directory.

| Crate | What it does |
|---|---|
| [`calendar-todo-sync`](calendar-todo-sync) | Sync `- [ ]` TODO.md items carrying a `Reminder: **YYYY-MM-DD**` line to Google Calendar events with email reminders (loopback OAuth, idempotent). |
| [`cpu-table`](cpu-table) | "What's grinding the CPU?" as a Markdown table, attributing each top process to the LLM session that spawned it (or flagging orphans). |
| [`finance-fetch`](finance-fetch) | Personal-finance API fetchers (SnapTrade Vanguard/Schwab, Dhan, SimpleFIN, Teller), download sorters (Ally/Xoom), and `US-equity` Google Sheet sync. |
| [`land-overlay`](land-overlay) | Demarcate a measured strip of an FMB parcel and emit a Google Earth/My Maps KML, Leaflet preview and JSON geometry. |
