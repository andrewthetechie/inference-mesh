# Ansible Central Stack Deployment Plan

## Status

Planned. This document captures the agreed MVP deployment design for installing the llm-router Central Stack with Ansible and Docker Compose.

Related decision record: [ADR 0010](../adr/0010-ansible-wraps-central-compose.md).

## Goal

Create an Ansible deployment for one Ubuntu 24.04 LTS x86_64 host running the Central Stack:

- Controller
- Controller NetBird client sidecar
- Self-hosted NetBird management, signal, dashboard, and TURN/STUN services
- Caddy TLS reverse proxy
- LiteLLM
- LiteLLM Postgres
- LiteLLM Redis

The operator-facing term is **Central Stack**, not "head server".

## Non-goals

- No Kubernetes deployment for the Central Stack.
- No backup automation, retention policy, scheduled snapshots, or off-host storage.
- No Authentik client creation from Ansible.
- No NetBird setup-key or API-token minting from Ansible.
- No production release pinning; MVP deploys current `main`.
- No full Agent enrollment test during playbook execution.

## Core Decisions

- Use the existing Docker Compose project as the service topology source of truth.
- Invoke Compose with `community.docker.docker_compose_v2`.
- Install Docker from Docker's official apt repository, including the Compose v2 plugin.
- Deploy the repo to `/opt/llm-router`.
- Render `/opt/llm-router/.env` from Ansible Vault-backed variables with mode `0600`.
- Build the Controller image on the target host through the existing compose `build:` stanza.
- Include Caddy in the compose stack for public TLS termination and reverse proxying.
- Manage UFW by default with `llm_router_manage_firewall: true`.
- Fail fast with Ansible assertions when required variables are missing.
- Run lightweight post-deploy local health checks only.

## Required Repository Changes Before Ansible

The current NetBird compose file still deploys Zitadel and CockroachDB. That conflicts with the desired deployment, where Authentik is external infrastructure and the Central Stack must not deploy an IdP.

Required compose changes:

- Remove `zitadel_db` from `deploy/central/compose.netbird.yml`.
- Remove `zitadel` from `deploy/central/compose.netbird.yml`.
- Remove `central_netbird_zitadel_data` volume.
- Remove `ZITADEL_*` variables from `.env.example`.
- Update `deploy/central/netbird/management.json.tmpl` for standalone Authentik-backed NetBird.
- Update `netbird-management` dependencies so it no longer depends on `zitadel`.
- Update `netbird-dashboard` auth environment to use external Authentik.
- Update `deploy/central/validate.sh` to assert Zitadel is absent.
- Update `docs/operations.md` wording that currently references NetBird/Zitadel state.

Required Authentik-backed NetBird inputs:

- Authentik issuer or OIDC configuration endpoint for NetBird.
- NetBird Authentik OAuth/OIDC client ID.
- NetBird device-auth client ID, if different from the dashboard client.
- Authentik service-account username for NetBird's IdP manager.
- Authentik service-account app password for NetBird's IdP manager.
- Required scopes: `openid profile email offline_access api`.
- PKCE prompt-login disable flag if required by the NetBird/Authentik integration.

Reference: NetBird documents standalone Authentik setup as the advanced path for replacing the embedded IdP: https://docs.netbird.io/selfhosted/identity-providers/advanced/authentik

## Planned Ansible Scaffold

Create the following structure:

```text
ansible/
  collections/requirements.yml
  inventory.example.yml
  group_vars/
    central_stack.example.yml
  playbooks/
    central-stack.yml
  roles/
    central_stack/
      defaults/main.yml
      handlers/main.yml
      tasks/
        main.yml
        preflight.yml
        docker.yml
        firewall.yml
        checkout.yml
        env.yml
        compose.yml
        validate.yml
      templates/
        env.j2
SETUP.md
```

Use one MVP role, `central_stack`. Do not split into separate Docker, NetBird, LiteLLM, and Controller roles yet.

## Collections

`ansible/collections/requirements.yml` should include:

```yaml
collections:
  - name: community.docker
  - name: community.general
```

`community.docker.docker_compose_v2` requires the Docker CLI with the Compose plugin. The module supports `project_src`, `files`, `env_files`, `build`, `pull`, and `state`; `env_files` paths are relative to `project_src`.

Reference: https://docs.ansible.com/projects/ansible/latest/collections/community/docker/docker_compose_v2_module.html

## Inventory Shape

`ansible/inventory.example.yml`:

```yaml
all:
  children:
    central_stack:
      hosts:
        llm-router-central:
          ansible_host: 203.0.113.10
          ansible_user: ubuntu
          ansible_become: true
```

## Variable Model

Non-secret defaults:

```yaml
llm_router_deploy_dir: /opt/llm-router
llm_router_repo_url: https://github.com/OWNER/llm-router.git
llm_router_git_version: main
llm_router_compose_project_name: central
llm_router_manage_firewall: true
llm_router_ssh_port: 22

caddy_controller_domain: cntrl.herrington.network
caddy_litellm_domain: inference.herrington.network
caddy_http_port: 80
caddy_https_port: 443
controller_public_host_port: 8443
controller_public_host_bind_address: 127.0.0.1
litellm_host_port: 4000
litellm_host_bind_address: 127.0.0.1
litellm_public_base_url: https://inference.herrington.network
litellm_sso_authorization_endpoint: https://authentik.example.com/application/o/authorize/
litellm_sso_token_endpoint: https://authentik.example.com/application/o/token/
litellm_sso_userinfo_endpoint: https://authentik.example.com/application/o/userinfo/
litellm_sso_scope: openid profile email litellm_role
litellm_sso_user_role_attribute: litellm_role
litellm_sso_logout_url: https://authentik.example.com/application/o/litellm/end-session/
litellm_auto_redirect_ui_login_to_sso: true
netbird_dashboard_enabled: false
netbird_dashboard_bind_address: 127.0.0.1
netbird_dashboard_port: 5000
turn_port: 3478
turn_relay_udp_range_start: 49152
turn_relay_udp_range_end: 65535
```

Operator-provided public URLs and domains:

```yaml
controller_public_base_url: https://cntrl.herrington.network
controller_oidc_callback_url: https://cntrl.herrington.network/auth/callback
controller_oidc_issuer_url: https://authentik.example.com/application/o/llm-router/
netbird_domain: nb.herrington.network
netbird_auth_oidc_configuration_endpoint: https://authentik.example.com/application/o/netbird/.well-known/openid-configuration
turn_external_host: turn.herrington.network
```

Vault-backed secrets:

```yaml
vault_litellm_master_key: ""
vault_litellm_postgres_password: ""
vault_litellm_sso_client_id: ""
vault_litellm_sso_client_secret: ""
vault_controller_oidc_client_id: ""
vault_controller_oidc_client_secret: ""
vault_controller_agent_token_pepper: ""
vault_controller_netbird_management_token: ""
vault_controller_netbird_setup_key: ""
vault_netbird_auth_client_id: ""
vault_netbird_device_auth_client_id: ""
vault_netbird_idp_mgmt_client_id: ""
vault_netbird_idp_mgmt_extra_username: ""
vault_netbird_idp_mgmt_extra_password: ""
vault_turn_shared_secret: ""
```

Names can be tightened during implementation, but every secret must be asserted non-empty before rendering `.env`.

## Rendered `.env`

`ansible/roles/central_stack/templates/env.j2` should render all values consumed by `deploy/central/docker-compose.yml` and `deploy/central/compose.netbird.yml`.

The rendered file path is:

```text
/opt/llm-router/.env
```

Permissions:

```text
owner: root
group: root
mode: 0600
```

The template must not contain placeholder secret defaults. Missing secrets should fail during `preflight.yml`.

## Role Task Plan

`preflight.yml`:

- Assert Ubuntu 24.04 LTS.
- Assert x86_64 architecture.
- Assert Ansible is running with privilege escalation.
- Assert `/dev/net/tun` exists or can be created before NetBird starts.
- Assert all required non-secret and Vault-backed variables are non-empty.
- Assert `llm_router_git_version == "main"` for MVP unless explicitly changed later.

`docker.yml`:

- Install apt prerequisites.
- Add Docker's official apt keyring.
- Add Docker's official Ubuntu apt repository.
- Install `docker-ce`, `docker-ce-cli`, `containerd.io`, and `docker-compose-plugin`.
- Enable and start `docker`.

Reference: https://docs.docker.com/engine/install/ubuntu/

`firewall.yml`:

- Install and enable UFW when `llm_router_manage_firewall` is true.
- Allow SSH on `llm_router_ssh_port`.
- Allow `caddy_http_port`.
- Allow `caddy_https_port`.
- Allow `turn_port` for TCP and UDP.
- Allow `turn_relay_udp_range_start:turn_relay_udp_range_end/udp`.
- Do not allow the Controller mesh port, Controller local host port, LiteLLM local host port, or NetBird dashboard local host port.

`checkout.yml`:

- Create `/opt/llm-router`.
- Check out `llm_router_repo_url` at `main`.
- Avoid force-resetting local changes unless an explicit variable is added later.

`env.yml`:

- Render `/opt/llm-router/.env`.
- Use `no_log: true` for secret-bearing tasks.
- Notify a compose restart/recreate handler when `.env` changes.

`compose.yml`:

- Run static compose validation before starting if Docker is installed.
- Invoke:

```yaml
- name: Deploy Central Stack
  community.docker.docker_compose_v2:
    project_src: "{{ llm_router_deploy_dir }}/deploy/central"
    files:
      - docker-compose.yml
    env_files:
      - ../../.env
    project_name: "{{ llm_router_compose_project_name }}"
    state: present
    pull: missing
    build: always
    remove_orphans: true
```

The `env_files` path is relative to `project_src`.

`validate.yml`:

- Run `docker compose --env-file ../../.env -f docker-compose.yml config` from `/opt/llm-router/deploy/central`.
- Run `docker compose ps`.
- Check LiteLLM liveliness on `http://127.0.0.1:{{ litellm_host_port }}/health/liveliness`.
- Check Caddy HTTP/S listeners on `caddy_http_port` and `caddy_https_port`.
- Check Controller local listener on `http://127.0.0.1:{{ controller_public_host_port }}` or its concrete health endpoint once implemented.
- Verify `netbird-management` is running.
- Verify `netbird-client` is running.
- Do not attempt Agent enrollment.

## `SETUP.md` Contract

`SETUP.md` must tell the operator how to prepare everything the playbook will not create.

Required host preparation:

- Ubuntu 24.04 LTS x86_64 host.
- SSH access with sudo.
- DNS records for Controller, LiteLLM, NetBird, Authentik, and TURN as appropriate.
- Public firewall/NAT path for Caddy HTTP/S and TURN/STUN ports.
- Public DNS pointing at the host so Caddy can issue certificates for the configured domains.

Required local Ansible preparation:

- Install Ansible.
- Install collections from `ansible/collections/requirements.yml`.
- Copy `ansible/inventory.example.yml`.
- Copy `ansible/group_vars/central_stack.example.yml`.
- Create an Ansible Vault file for secrets.
- Run:

```bash
ansible-playbook -i ansible/inventory.yml ansible/playbooks/central-stack.yml --ask-vault-pass
```

Required Authentik preparation:

- Create a Controller OIDC application/client.
- Configure the Controller callback URL.
- Record Controller client ID, client secret, and issuer URL.
- Create a NetBird OAuth/OIDC application/client following NetBird's standalone Authentik setup.
- Enable or configure the device-code flow required by NetBird clients.
- Create the Authentik service account/app password needed by NetBird's IdP manager.
- Record NetBird client IDs and service-account credentials.

Required NetBird preparation:

- Decide the external NetBird dashboard/management domain.
- Decide TURN/STUN host and exposed ports.
- Provide the Controller's own NetBird Setup Key.
- Provide the NetBird management API token used by the Controller.

Required generated secrets:

- LiteLLM master key.
- LiteLLM Postgres password.
- Controller Agent Token pepper.
- TURN shared secret.

## Implementation Order

1. Update NetBird compose/template files to remove Zitadel and use external Authentik.
2. Update `.env.example` for the new Authentik-backed NetBird variables.
3. Update `deploy/central/validate.sh`.
4. Add `SETUP.md`.
5. Add Ansible collection requirements, inventory example, group vars example, playbook, role defaults, tasks, handlers, and env template.
6. Run static compose validation locally with `.env.example`.
7. Run syntax checks for the Ansible playbook.
8. Test against a fresh Ubuntu 24.04 host.

## Risks And Follow-ups

- Caddy certificate issuance requires public DNS and externally reachable ports 80 and 443.
- NetBird/Authentik standalone setup is more complex than the old Zitadel quickstart. `SETUP.md` must be explicit enough that missing Authentik device-flow/service-account configuration is caught before deployment.
- LiteLLM native SSO is configured through Authentik generic OIDC. Verify first-login role mapping after deploying because LiteLLM persists the initial user role in its database.
- Deploying current `main` is intentionally non-repeatable. Pinning tags or image digests should be added before production use.
- `build: always` is simple for MVP but slower. A registry-pull release path should replace target-host builds later.
- Redis remains ephemeral by design for MVP.
- Backup automation is intentionally absent.
