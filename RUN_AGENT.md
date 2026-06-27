# Running The Agent

This project currently runs the production agent on the Ubuntu host
`andrew@10.10.0.32`, not on the Mac mini at `10.10.0.17`.

The Mac mini can still keep a checkout for development, but it should not run the
agent in production. macOS local-network privacy restrictions can prevent the
agent process from dialing LAN inference providers even when `curl` and
`python3` can reach them from a shell.

## Current Production Host

Production agent host:

```sh
andrew@10.10.0.32
```

Repo checkout:

```sh
/home/andrew/Documents/code/inference-mesh
```

Service:

```sh
llm-router-agent.service
```

Agent config:

```sh
/etc/llm-router/agent.toml
```

Agent token:

```sh
/etc/llm-router/agent-token
```

Agent state:

```sh
/var/lib/llm-router-agent
```

Do not delete `agent_state_dir` during normal restarts. It contains persisted
NetBird peer identity and allows the agent to reconnect without re-enrollment.

## Current Published Models

The active agent name is:

```text
andrew-ai
```

LiteLLM should publish these model names:

```text
andrew-ai/spark/Qwen3627B
andrew-ai/spark/Qwen3635B
andrew-ai/strix/Qwable-3.6-25b
andrew-ai/strix/Qwen3627B
andrew-ai/strix/Qwen3635B
andrew-ai/strix/Qwopus3.6-26B-coder
```

The old Mac agent name `mac17` should not appear in LiteLLM's active model list.

## Provider Endpoints

The agent forwards two LAN providers:

```text
spark -> http://10.10.0.30:8000/v1
strix -> http://10.10.0.29:8080/v1
```

Health URLs:

```text
spark -> http://10.10.0.30:8000/v1/models
strix -> http://10.10.0.29:8080/v1/models
```

Provider reachability from the agent host should return HTTP 200:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=8 andrew@10.10.0.32 \
  'curl -i --max-time 5 http://10.10.0.30:8000/v1/models | sed -n "1,8p"'

ssh -o BatchMode=yes -o ConnectTimeout=8 andrew@10.10.0.32 \
  'curl -i --max-time 5 http://10.10.0.29:8080/v1/models | sed -n "1,8p"'
```

## Build Prerequisites

The agent build uses Rust and the `netbird-embed` Go FFI library.

On `10.10.0.32`, Rust was installed under the `andrew` user with `rustup`.
Go was installed user-locally at:

```sh
/home/andrew/opt/go
```

Use Go 1.25.x for this build. Go 1.26 failed while building the `gvisor`
dependency used by `netbird-embed`.

Current known-good Go install:

```sh
/home/andrew/opt/go/bin/go version
```

Expected shape:

```text
go version go1.25.x linux/amd64
```

If Go needs to be installed again:

```sh
mkdir -p /home/andrew/opt /home/andrew/.cache/llm-router-downloads
cd /home/andrew/.cache/llm-router-downloads
curl -fL https://go.dev/dl/go1.25.11.linux-amd64.tar.gz -o go1.25.11.linux-amd64.tar.gz
rm -rf /home/andrew/opt/go
tar -C /home/andrew/opt -xzf go1.25.11.linux-amd64.tar.gz
/home/andrew/opt/go/bin/go version
```

## Build The Agent On Ubuntu

```sh
ssh -o BatchMode=yes -o ConnectTimeout=8 andrew@10.10.0.32
cd /home/andrew/Documents/code/inference-mesh
PATH=/home/andrew/.cargo/bin:/home/andrew/opt/go/bin:$PATH \
  cargo build --release --features embed-netbird -p agent
```

The build outputs:

```sh
target/release/agent
target/release/build/netbird-embed-*/out/libnetbird_embed.so
```

The agent binary dynamically links `libnetbird_embed.so`, so install both.

## Install The Built Agent

```sh
cd /home/andrew/Documents/code/inference-mesh

sudo install -d -o root -g root -m 0755 /usr/local/bin /usr/local/lib/llm-router
sudo install -o root -g root -m 0755 target/release/agent /usr/local/bin/llm-router-agent
sudo install -o root -g root -m 0755 \
  target/release/build/netbird-embed-*/out/libnetbird_embed.so \
  /usr/local/lib/llm-router/libnetbird_embed.so

LD_LIBRARY_PATH=/usr/local/lib/llm-router /usr/local/bin/llm-router-agent --help
```

## Agent Config

Create directories:

```sh
sudo install -d -o root -g andrew -m 0750 /etc/llm-router
sudo install -d -o andrew -g andrew -m 0750 /var/lib/llm-router-agent
```

Create `/etc/llm-router/agent.toml`:

```toml
agent_name = "andrew-ai"
agent_token_path = "/etc/llm-router/agent-token"
agent_state_dir = "/var/lib/llm-router-agent"

[controller]
public_url = "https://cntrl.herrington.network"
mesh_url = "http://107.174.156.240:9443"

[netbird]
management_url = "https://nb.herrington.network"

[[provider]]
name = "strix"
base_url = "http://10.10.0.29:8080/v1"
health_url = "http://10.10.0.29:8080/v1/models"
litellm_adapter = "openai"
api_key = "sk-local"
models = ["Qwopus3.6-26B-coder", "Qwable-3.6-25b", "Qwen3627B", "Qwen3635B"]

[[provider]]
name = "spark"
base_url = "http://10.10.0.30:8000/v1"
health_url = "http://10.10.0.30:8000/v1/models"
litellm_adapter = "openai"
api_key = "sk-local"
models = ["Qwen3627B", "Qwen3635B"]
```

Secure it:

```sh
sudo chown root:andrew /etc/llm-router/agent.toml
sudo chmod 0640 /etc/llm-router/agent.toml
```

## Agent Token

Agent tokens are bound to the agent name. A token created for `mac17` will not
work for `andrew-ai`.

Normal path:

```sh
agent auth <operator-login>
agent auth token create andrew-ai
```

Then place the returned token at:

```sh
/etc/llm-router/agent-token
```

Secure it:

```sh
sudo chown root:andrew /etc/llm-router/agent-token
sudo chmod 0640 /etc/llm-router/agent-token
```

During the 2026-06-27 recovery, the previous operator session was expired, so a
fresh token was minted directly in the controller DB using the controller's
`CONTROLLER_AGENT_TOKEN_PEPPER`. Do that only as an emergency admin path; prefer
the CLI flow above.

## Systemd Service

Create `/etc/systemd/system/llm-router-agent.service`:

```ini
[Unit]
Description=LLM Router Agent
Wants=network-online.target
After=network-online.target

[Service]
Type=simple
User=andrew
Group=andrew
WorkingDirectory=/home/andrew/Documents/code/inference-mesh
Environment=LD_LIBRARY_PATH=/usr/local/lib/llm-router
ExecStart=/usr/local/bin/llm-router-agent start --config /etc/llm-router/agent.toml
Restart=always
RestartSec=5
KillSignal=SIGTERM
TimeoutStopSec=30
LimitNOFILE=1048576

[Install]
WantedBy=multi-user.target
```

Enable and start:

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now llm-router-agent.service
```

Inspect:

```sh
sudo systemctl status llm-router-agent.service --no-pager --full
sudo journalctl -u llm-router-agent.service -f
```

Restart:

```sh
sudo systemctl restart llm-router-agent.service
```

Stop:

```sh
sudo systemctl stop llm-router-agent.service
```

## Stop The Old Mac Agent

The Mac agent should stay stopped while `andrew-ai` is active.

```sh
ssh -o BatchMode=yes -o ConnectTimeout=8 andrew@10.10.0.17 \
  'pid=$(cat /tmp/llm-router-agent.pid 2>/dev/null || true); \
   if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then kill -TERM "$pid"; fi'
```

If the Mac agent is no longer needed in LiteLLM, deregister it:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=8 andrew@10.10.0.17 \
  'TOKEN=$(cat /Users/andrew/.config/llm-router/agent-token); \
   curl -sS -o /tmp/llm-router-deregister.out -w "%{http_code}" \
     -H "authorization: Bearer ${TOKEN}" \
     -H "content-type: application/json" \
     -d "{\"agent_name\":\"mac17\"}" \
     http://107.174.156.240:9443/deregister; \
   rm -f /tmp/llm-router-deregister.out'
```

Expected response:

```text
204
```

## Verification

Check the Ubuntu service:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=8 andrew@10.10.0.32 \
  'sudo systemctl is-active llm-router-agent.service'
```

Expected:

```text
active
```

Check controller DB state from the central host:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=8 root@107.174.156.240 "python3 - <<'PY'
import sqlite3,json
con=sqlite3.connect('/var/lib/docker/volumes/central_controller_sqlite/_data/controller.db')
con.row_factory=sqlite3.Row
queries={
  'providers': '''
    select a.agent_name,p.name,p.assigned_mesh_port,p.runtime_status,p.health_status,
           p.mesh_ip,p.activation_error,p.last_registered_at,p.last_heartbeat_at
    from providers p join agents a on a.id=p.agent_id
    order by a.agent_name,p.name
  ''',
  'litellm_models': 'select published_model_name from litellm_models order by published_model_name'
}
print(json.dumps({k:[dict(r) for r in con.execute(v)] for k,v in queries.items()}, indent=2))
PY"
```

Expected current active provider state:

```text
andrew-ai spark active healthy mesh_ip=100.115.160.21 port=20000
andrew-ai strix active healthy mesh_ip=100.115.160.21 port=20001
mac17 spark inactive
mac17 strix inactive
```

Check NetBird peer status:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=8 root@107.174.156.240 \
  'docker exec central-netbird-client-1 netbird status -d'
```

Expected:

```text
andrew-ai-dev.netbird.selfhosted
NetBird IP: 100.115.160.21
Status: Connected
```

Check mesh proxy traffic from the central NetBird client:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=8 root@107.174.156.240 \
  'docker exec central-netbird-client-1 sh -c "wget -q -T 8 -O /tmp/spark.models http://100.115.160.21:20000/v1/models && wget -q -T 8 -O /tmp/strix.models http://100.115.160.21:20001/v1/models && wc -c /tmp/spark.models /tmp/strix.models"'
```

Expected: nonzero byte counts for both files.

Check LiteLLM's public model list from the central host:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=8 root@107.174.156.240 \
  'KEY=$(docker inspect central-controller-1 --format "{{range .Config.Env}}{{println .}}{{end}}" | awk -F= "/^CONTROLLER_LITELLM_ADMIN_KEY=/ {print \$2; exit}"); \
   curl -sS -H "Authorization: Bearer ${KEY}" http://127.0.0.1:4000/v1/models'
```

Expected: only `andrew-ai/...` models for this agent, no `mac17/...` active
models.

## Known Benign Warnings

These appeared during the successful Ubuntu startup:

```text
couldn't load wireguard module, error: couldn't load dependency module libcurve25519 for wireguard
failed to dial via quic: lookup udp/443/relay: unknown port
failed to create native firewall: create firewall: no firewall manager found. Proceeding with userspace
ICE Agent is not initialized yet
```

The agent still came up through userspace networking and WebSocket relay, and
mesh proxy traffic worked. Treat these as non-fatal unless the peer does not
become connected or the proxy checks fail.

## macOS Notes

On 2026-06-27 the Mac agent could heartbeat and register but failed to proxy
traffic to the LAN providers. The agent log showed:

```text
reverse proxy dial 10.10.0.29:8080 failed: dial tcp 10.10.0.29:8080: connect: no route to host
reverse proxy dial 10.10.0.30:8000 failed: dial tcp 10.10.0.30:8000: connect: no route to host
```

At the same time, ordinary shell probes from the Mac succeeded:

```sh
curl http://10.10.0.29:8080/v1/models
curl http://10.10.0.30:8000/v1/models
```

That points at a macOS process/privacy/local-network restriction or runtime
networking issue, not broken providers. Moving the agent to Ubuntu avoided that
class of failure.
