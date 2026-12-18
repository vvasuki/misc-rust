# finance-fetch

Reusable Rust CLI for personal-finance APIs, statement download filing, and
syncing SnapTrade holdings to a Google Sheet.

## Build & test

```bash
cargo test --release
cargo clippy --release -- -D warnings
cargo build --release
```

## Configuration

Pass `--config PATH` (or set `$FINANCE_FETCH_CONFIG`, default
`~/.config/finance-fetch/config.toml`) for SnapTrade/Google/Sheets/download
paths and account-to-row mappings. Keep private config and tokens outside git
(or in a private vault repo).

## Subcommands

- `snaptrade [--config PATH] [--tokens-toml PATH] [--out DIR] [--update-sheet] [--dry-run]`
  - Reads `[snaptrade]` (`client_id`, `key`) from `tokens.toml` (or `SNAPTRADE_CLIENT_ID` / `SNAPTRADE_CONSUMER_KEY`).
  - Signs requests with SnapTrade Personal HMAC-SHA256 (`Signature` header) and fetches `/authorizations`, `/accounts/all`, `/accounts/{id}/balances/v2`, `/accounts/{id}/positions/all`.
  - Masks account numbers on stdout; writes timestamped `snaptrade-<UTC>.json` to `--out`.
  - With `--update-sheet`, inserts new-year columns `B:E` idempotently if absent (preserving prior years + summary) and updates account tab dates/refs in the configured Google Sheet.
- `sync-us-equity --input <snaptrade.json> [--config PATH] [--google-tokens PATH] [--spreadsheet-id ID] [--dry-run]`
  - Replay or dry-run sheet sync from an existing SnapTrade JSON snapshot.
- `dhan [--credentials-file PATH] [--out DIR] [--auth-check] [--generate-token] [--pin PIN] [--totp TOTP]`
  - DhanHQ v2 (`api.dhan.co/v2` + `auth.dhan.co`), storing credentials `0600` in `~/.config/money/dhan.env`.
- `simplefin [--env-file PATH] [--setup-token TOK] [--claim-only] [--out DIR]`
  - SimpleFIN Bridge (`~/.config/money/simplefin.env`, `0600`).
- `teller [--env-file PATH] [--access-token TOK] [--out DIR] [--transactions]`
  - Teller API (`api.teller.io`, `~/.config/money/teller.env`, `0600`).
- `sort-downloads --provider ally|xoom [--config PATH] [--out-dir DIR] [FILES...]`
  - Moves downloaded statement PDFs/CSVs into the configured target dir with `YYYY_MM_*` naming.
