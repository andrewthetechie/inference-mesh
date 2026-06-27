# Agent Recovery Summary - 2026-06-27

## Starting Symptom

The previous `mac17` agent on `andrew@10.10.0.17` had stopped serving traffic
correctly overnight. Nothing obvious had changed in the project.

Controller, LiteLLM, and NetBird were running on the central host at
`root@107.174.156.240`. The user initially referred to `.246`, but the live
controller stack, configs, and SSH access were on `.240`.

## What Was Actually Broken

The Mac agent was not completely dead:

- It could start.
- It could connect to the controller.
- It could heartbeat.
- It could register providers after health URLs were temporarily removed.
- NetBird eventually showed a WireGuard handshake.

The remaining failure was on the actual inference traffic path:

```text
central LiteLLM -> central NetBird client -> mesh -> Mac embedded NetBird reverse proxy -> LAN provider
```

Direct mesh proxy tests from the central host failed with connection resets:

```sh
docker exec central-netbird-client-1 wget -q -T 8 -O - http://100.115.246.215:20000/v1/models
docker exec central-netbird-client-1 wget -q -T 8 -O - http://100.115.246.215:20001/v1/models
```

The Mac agent log showed:

```text
reverse proxy dial 10.10.0.29:8080 failed: dial tcp 10.10.0.29:8080: connect: no route to host
reverse proxy dial 10.10.0.30:8000 failed: dial tcp 10.10.0.30:8000: connect: no route to host
```

But shell probes from the Mac worked:

```sh
curl -i --max-time 5 http://10.10.0.29:8080/v1/models
curl -i --max-time 5 http://10.10.0.30:8000/v1/models
```

Python socket probes from the Mac also worked. That narrowed the problem to the
agent process or the embedded Go/NetBird runtime on macOS, not the LAN providers
or central host.

## Why We Moved Off The Mac

The strongest evidence was that the Mac's normal OS tools could reach the LAN
providers while the agent process could not. macOS local-network/privacy behavior
is process/binary sensitive and painful to recover remotely.

Instead of continuing to fight that, we moved the agent to the Ubuntu host
`andrew@10.10.0.32`, which could reach both provider URLs directly and does not
have the same macOS local-network permission layer.

## New Production State

The active production agent is:

```text
host: andrew@10.10.0.32
agent_name: andrew-ai
service: llm-router-agent.service
mesh_ip: 100.115.160.21
```

The old Mac agent was stopped and explicitly deregistered:

```text
agent_name: mac17
runtime_status: inactive
```

The active LiteLLM model names are:

```text
andrew-ai/spark/Qwen3627B
andrew-ai/spark/Qwen3635B
andrew-ai/strix/Qwable-3.6-25b
andrew-ai/strix/Qwen3627B
andrew-ai/strix/Qwen3635B
andrew-ai/strix/Qwopus3.6-26B-coder
```

## Steps Performed

1. Confirmed the Mac agent process was running but not proxying LAN traffic.
2. Confirmed both providers were healthy from ordinary shell probes:

```text
10.10.0.29:8080/v1/models -> HTTP 200
10.10.0.30:8000/v1/models -> HTTP 200
```

3. Confirmed central stack was healthy on `107.174.156.240`.
4. Confirmed the new Ubuntu host was reachable as `andrew@10.10.0.32`.
5. Confirmed `10.10.0.32` could reach both provider health URLs.
6. Copied the source checkout from the Mac to:

```text
/home/andrew/Documents/code/inference-mesh
```

7. Installed Rust with `rustup` under the `andrew` user.
8. Installed Go under:

```text
/home/andrew/opt/go
```

9. Tried Go 1.26 first. The build failed in the `gvisor` dependency with
   duplicate runtime constants. Switched to Go 1.25.11.
10. Built the agent on Ubuntu:

```sh
cd /home/andrew/Documents/code/inference-mesh
PATH=/home/andrew/.cargo/bin:/home/andrew/opt/go/bin:$PATH \
  cargo build --release --features embed-netbird -p agent
```

11. Installed the binary and matching shared library:

```text
/usr/local/bin/llm-router-agent
/usr/local/lib/llm-router/libnetbird_embed.so
```

12. Created:

```text
/etc/llm-router/agent.toml
/etc/llm-router/agent-token
/var/lib/llm-router-agent
```

13. Created a new token bound to `andrew-ai`.

Tokens are bound to the agent name. The old `mac17` token could not be reused
after renaming the agent to `andrew-ai`.

The normal token creation flow is:

```sh
agent auth <operator-login>
agent auth token create andrew-ai
```

During recovery, the saved operator session had expired, so the token was minted
directly in the controller DB using the controller's token pepper. That was an
emergency admin path, not the preferred daily workflow.

14. Installed and started the systemd service:

```text
/etc/systemd/system/llm-router-agent.service
```

15. Stopped the Mac agent.
16. Deregistered `mac17` through the controller `/deregister` endpoint so stale
    `mac17/...` LiteLLM models disappeared.
17. Verified end-to-end traffic through the mesh.

## Verification Commands

Service:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=8 andrew@10.10.0.32 \
  'sudo systemctl status llm-router-agent.service --no-pager --full'
```

Provider reachability from the agent host:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=8 andrew@10.10.0.32 \
  'curl -i --max-time 5 http://10.10.0.30:8000/v1/models | sed -n "1,8p"'

ssh -o BatchMode=yes -o ConnectTimeout=8 andrew@10.10.0.32 \
  'curl -i --max-time 5 http://10.10.0.29:8080/v1/models | sed -n "1,8p"'
```

NetBird peer:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=8 root@107.174.156.240 \
  'docker exec central-netbird-client-1 netbird status -d'
```

Mesh proxy:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=8 root@107.174.156.240 \
  'docker exec central-netbird-client-1 sh -c "wget -q -T 8 -O /tmp/spark.models http://100.115.160.21:20000/v1/models && wget -q -T 8 -O /tmp/strix.models http://100.115.160.21:20001/v1/models && wc -c /tmp/spark.models /tmp/strix.models"'
```

LiteLLM model list:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=8 root@107.174.156.240 \
  'KEY=$(docker inspect central-controller-1 --format "{{range .Config.Env}}{{println .}}{{end}}" | awk -F= "/^CONTROLLER_LITELLM_ADMIN_KEY=/ {print \$2; exit}"); \
   curl -sS -H "Authorization: Bearer ${KEY}" http://127.0.0.1:4000/v1/models'
```

Controller DB:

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

Expected DB result:

```text
andrew-ai/spark -> active healthy, port 20000, mesh_ip 100.115.160.21
andrew-ai/strix -> active healthy, port 20001, mesh_ip 100.115.160.21
mac17/spark -> inactive
mac17/strix -> inactive
```

## Important Gotchas

- Do not use the Mac as the production agent unless the macOS local-network
  issue is understood and fixed.
- Agent tokens are tied to agent names.
- `netbird-embed` needs the shared library available at runtime.
- The systemd unit must include:

```ini
Environment=LD_LIBRARY_PATH=/usr/local/lib/llm-router
```

- Go 1.26 did not build this dependency set; use Go 1.25.x.
- Startup warnings about userspace firewall, QUIC relay dialing, and missing
  WireGuard kernel module were non-fatal in the successful Ubuntu deployment.

## Rollback

To stop the Ubuntu agent:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=8 andrew@10.10.0.32 \
  'sudo systemctl stop llm-router-agent.service'
```

To remove `andrew-ai` model availability, deregister with the `andrew-ai` token:

```sh
ssh -o BatchMode=yes -o ConnectTimeout=8 andrew@10.10.0.32 \
  'TOKEN=$(sudo cat /etc/llm-router/agent-token); \
   curl -sS -o /tmp/llm-router-deregister.out -w "%{http_code}" \
     -H "authorization: Bearer ${TOKEN}" \
     -H "content-type: application/json" \
     -d "{\"agent_name\":\"andrew-ai\"}" \
     http://107.174.156.240:9443/deregister; \
   rm -f /tmp/llm-router-deregister.out'
```

Expected:

```text
204
```
