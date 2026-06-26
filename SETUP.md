# Central Stack Setup

This repository includes an MVP Ansible deployment for the llm-router Central Stack on one Ubuntu 24.04 LTS x86_64 host.

The playbook installs Docker, checks out this repository to `/opt/llm-router`, renders `/opt/llm-router/.env`, and runs the existing compose stack from `deploy/central/`.

The compose stack includes Caddy for public HTTP/S reverse proxying and automatic TLS. It does not create Authentik clients, NetBird setup keys, NetBird API tokens, or backup automation.

## Host prerequisites

- Ubuntu 24.04 LTS x86_64
- SSH access with `sudo`
- Public DNS records for the URLs you choose
- Public network path for:
  - Caddy HTTP port 80
  - Caddy HTTPS port 443
  - TURN TCP/UDP port
  - TURN relay UDP range
- DNS records for `cntrl.herrington.network`, `inference.herrington.network`, `nb.herrington.network`, and `turn.herrington.network` when using the default Herrington deployment values

## Local prerequisites

1. Install Ansible on the machine that will run the playbook.
2. Install the required collections:

```bash
ansible-galaxy collection install -r ansible/collections/requirements.yml
```

3. Copy the example inventory and variables:

```bash
cp ansible/inventory.example.yml ansible/inventory.yml
cp ansible/group_vars/central_stack.example.yml ansible/group_vars/central_stack.yml
```

4. Create a Vault file for secrets. One workable layout is:

```bash
ansible-vault create ansible/group_vars/central_stack.vault.yml
```

5. Reference the vault file from `ansible/group_vars/central_stack.yml` or keep both files in `ansible/group_vars/` so Ansible loads them automatically.

## Authentik prerequisites

You can create the required Controller and NetBird Authentik objects with:

```bash
python3 scripts/setup_authentik.py \
  --authentik-url https://authentik.example.com \
  --token <authentik-api-token>
```

The script creates or updates the Controller OAuth2/OIDC application, NetBird OAuth2/OIDC application, and NetBird service account. It prints the Ansible variables to place in your group vars or vault file.

On reruns, existing client secrets and service-account passwords are preserved by default. Use `--rotate-secrets` only when you intend to replace the values already stored in Ansible Vault.

Manual setup is also possible. Create the Controller OIDC client first:

- Create an Authentik OAuth2/OpenID application for the Controller
- Set the callback URL to `https://<controller-domain>/auth/callback`
- Record:
  - issuer URL
  - client ID
  - client secret

Create the NetBird Authentik integration next. This repo assumes NetBird standalone Authentik mode, following NetBird’s advanced Authentik guide:

- Create an Authentik OAuth2/OpenID provider/application for NetBird
- Record the NetBird client ID
- Enable the device-code flow required by NetBird clients
- Create an Authentik service account for NetBird
- Create an app password for that service account
- Add the service account to the Authentik admins group if your NetBird Authentik setup requires it
- Record:
  - OIDC configuration endpoint
  - Auth authority / issuer base URL
  - dashboard client ID
  - device-auth client ID
  - service-account username
  - service-account app password

Required NetBird scopes:

- `openid`
- `profile`
- `email`
- `offline_access`
- `api`

If your Authentik and NetBird combination still needs the PKCE workaround documented by NetBird, keep `NETBIRD_AUTH_PKCE_DISABLE_PROMPT_LOGIN=true`.

## NetBird prerequisites

Before running the playbook, decide:

- `netbird_domain`
- `turn_external_host`
- Caddy public HTTP/S ports
- TURN relay UDP range

Generate or obtain:

- NetBird management API token for the Controller
- NetBird setup key for the Controller peer
- TURN shared secret

## Secrets to generate

Generate values for:

- LiteLLM master key
- LiteLLM Postgres password
- Controller agent token pepper
- TURN shared secret

Examples:

```bash
openssl rand -hex 32
openssl rand -base64 32
```

## Configure inventory and variables

Update:

- `ansible/inventory.yml`
- `ansible/group_vars/central_stack.yml`
- `ansible/group_vars/central_stack.vault.yml`

Every `vault_*` variable consumed by the role must be non-empty.

## Run

```bash
ansible-playbook -i ansible/inventory.yml ansible/playbooks/central-stack.yml --ask-vault-pass
```

## What the playbook validates

- Ubuntu 24.04 LTS
- x86_64 architecture
- privilege escalation
- `/dev/net/tun`
- required variables and secrets
- Docker install
- compose config rendering
- container status
- LiteLLM liveliness
- Controller public listener
- Caddy HTTP/S listeners
- `netbird-management` running
- `netbird-client` running

## Out of scope

- full Agent enrollment test
- Authentik client creation
- NetBird token minting
- release pinning
- backup scheduling
