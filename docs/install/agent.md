# Agent Install Instructions

## 1. Download the Binary

Find the latest release at [GitHub Releases](https://github.com/andrewthetechie/inference-mesh/releases).
Download the asset matching your platform:

| Platform            | Asset name                              | Tier        |
| ------------------- | --------------------------------------- | ----------- |
| x86_64 Linux        | `agent-x86_64-unknown-linux-gnu`        | First-class |
| arm64 macOS         | `agent-aarch64-apple-darwin`            | First-class |
| arm64 Linux         | `agent-aarch64-unknown-linux-gnu`       | Best-effort |
| x86_64 macOS        | `agent-x86_64-apple-darwin`             | Best-effort |

**Platform support note:** `x86_64-linux` and `arm64-macos` are first-class supported
platforms. `arm64-linux` and `x86_64-macos` are best-effort per [ADR-0002](../adr/0002-single-binary-agent-owns-netbird.md) — a binary
may not be published for these targets if their cross-compilation build fails.

## Building from Source

If a pre-built binary is not available for your platform (best-effort targets may not
have a published binary for a given release), you can build the agent natively:

### Prerequisites

- Rust 1.82+ (`rustup install stable`)
- Go 1.21+ (required for `netbird-embed`)
- GCC / build-essential (for `openssl-sys`)

### Build

```bash
cargo build --release --package agent --features netbird
```

The binary will be at `target/release/agent`.

## 2. Verify the Checksum

Each release includes a `.sha256` file alongside the binary. Verify integrity with:

```bash
sha256sum -c agent-<target>.sha256
```

Replace `<target>` with your platform target (e.g. `x86_64-unknown-linux-gnu`).
The command should output `OK`.

## 3. Configure

Copy the example configuration and set restrictive permissions:

```bash
cp agent.toml.example agent.toml
chmod 0600 agent.toml
```

Edit `agent.toml` and set the following required fields:

| Field                     | Description                                      |
| ------------------------- | ------------------------------------------------ |
| `control_plane_url`       | URL of the control-plane service.                |
| `control_plane_token`     | API token (`ri_live_…`) for agent authentication.|
| `netbird_management_url`  | URL of the NetBird management server.            |
| `host`                    | Unique hostname identifier for this agent.       |
| `[[backends]]`            | One or more backend tables with `name`, `type`, `port`, and `model`. |

See [`agent.toml.example`](../../agent.toml.example) for the full schema with examples.

## 4. Run

```bash
./agent-<target> --config agent.toml
```
