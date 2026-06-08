# tokens.toml — Flat-File Contributor Token Store

## What is this file?

`tokens.toml` is the MVP flat-file token store for the control-plane. It maps
bearer tokens to Contributor handles. This is **not** the target API token
format used at runtime; it is the administrative store that the control-plane
reads at startup.

In the post-MVP architecture this will be replaced by a database-backed token
API. For now, editing this file **is** the token lifecycle: creation, rotation,
and revocation are all done by modifying the file and restarting the control-plane.

## Schema

```toml
[tokens]
"ri_live_example0001" = "alice"
"ri_live_example0002" = "bob"
```

- The file must contain a `[tokens]` table.
- **Keys** are the bearer tokens. They **must** start with the `ri_` prefix.
  The parser rejects any key that does not begin with `ri_`.
- **Values** are non-empty Contributor handles (e.g. a username). Empty or
  whitespace-only values are rejected.

## File permissions

The file contains secrets and must be stored with mode `0600`:

```bash
chmod 0600 tokens.toml
```

## Docker compose mount

The `docker-compose.yml` control-plane service mounts the file read-only:

```yaml
volumes:
  - ./tokens.toml:/app/tokens.toml:ro
```

The environment variable `IM_TOKENS_FILE=/app/tokens.toml` tells the control-plane
where to find it. Copy `tokens.toml.example` to `tokens.toml`, populate your
tokens, set permissions, and start the stack.
