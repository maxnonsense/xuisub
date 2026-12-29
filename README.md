# xuisub

Terminal utility that manages clients of a main [3x-ui](https://github.com/MHSanaei/3x-ui)
panel together with the servers behind its external subscriptions.

- **Add**: creates the client on all inbounds of every server in a group, then on
  the main panel, with each server attached as an external subscription. If any
  step fails, everything is rolled back.
  The new subscription URL is shown with a QR code (needs about 80x24).
- **Add clients in bulk**: the same for a typed or pasted list with one client per
  line: the tag, then an optional name. Clients are created one after another, and a
  failed one is rolled back on its own. Those not created are offered again.
- **Add subscription for existing client**: takes a client that already exists on a
  server and creates a main panel subscription for it, with the same email,
  subscription ID and name. Servers of the chosen group that lack the client get it
  too (without limits); where it exists it is left as it is, also on rollback.
- **Add subscriptions in bulk**: the same for any number of clients of one server.
  Clients that already have a subscription on main are not changed, and their link is
  shown. Nothing is saved to disk.
- **Show links of existing clients**: lists the clients of main and shows the
  subscription link and QR code of the selected one. Changes nothing, and works while
  other servers are down.
- **Delete**: removes the client from all configured servers, then from main. If a
  server fails, the client stays on main so the deletion can be repeated.

## Setup

Every panel must be 3x-ui v3.4.0 or newer, with subscriptions enabled and an
**admin** API token (Settings → Security → API Token). HTTPS panels need a
certificate trusted by this machine. With an `http://` url the token is sent
unencrypted.

```sh
cp config.example.yml config.yml   # then fill in urls, tokens and groups
cargo run --release
```

The config is read from `--config <path>`, `./config.yml` or
`~/.config/xuisub/config.yml`, in that order. Servers and groups are only defined
there. A server that is gone for good must be removed from the config, or
deletions will keep reporting it as failed.

## Keys

Arrow keys, Enter and Esc work everywhere. Vim keys work outside of text input:

| Key | Action |
|---|---|
| `j` / `k` | down / up |
| `g` / `G` | first / last |
| `Ctrl+D` / `Ctrl+U` | 10 rows down / up |
| `l` / `h` | open / back; in dialogs, move to No / Yes |
| `/` | filter the client list (Enter applies, Esc clears) |
| `Space` / `a` | in bulk selection: mark a client / all visible enabled ones |
| `Tab` | in the list of new clients: continue (Enter starts a new line) |
| `y` / `n` | answer a dialog |
| `r` / `q` | re-check servers / quit, in the menu |

## Notes

- A client's email is `<tag>-<random>`; the name is stored as its comment. Email and
  subscription ID are the same on all servers.
- Deletion only touches server clients that match both email and subscription ID, so
  clients created by hand on the servers are not removed.

## Code

`src/lib.rs` is a UI-independent library: `Config` → `Manager` with `check_servers`,
`list_clients`, `list_subscriptions`, `list_server_clients`, `plan_add`, `plan_subscription`, `add_client`,
`plan_clients`, `plan_subscriptions`, `add_subscriptions` and `delete_client`. The TUI in `src/tui` is
one front end for it. Run `add_client` and `add_subscriptions` to completion (e.g. in a
spawned task), since dropping them midway skips the rollback.
