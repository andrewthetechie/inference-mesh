# Ansible wraps the Central Stack compose project

The Ansible deployment for the Central Stack uses the repository's existing `deploy/central/docker-compose.yml`, `deploy/central/compose.netbird.yml`, and `deploy/central/Caddyfile` as the source of truth for service topology and public HTTP routing.

Ansible is responsible for host preparation, Docker installation, repository checkout, Vault-backed `.env` rendering, validation, and invoking Docker Compose through `community.docker.docker_compose_v2`. It does not generate an independent compose topology from Ansible templates.

This avoids maintaining the Caddy, Controller, LiteLLM, Postgres, Redis, NetBird, network, volume, and sidecar relationships in two places. The trade-off is that deployment changes which affect service shape must first land in the compose files before Ansible can deploy them.

Initial support targets Ubuntu 24.04 LTS on x86_64. The Controller image is built on the target host from the checked-out repository using the existing compose `build:` stanza until a release registry flow exists.

Secrets are supplied as Ansible Vault-backed variables and rendered to the target host's `.env` file with restrictive permissions. Secrets are not committed to the repository and are not embedded in compose YAML.

The repository is deployed to `/opt/llm-router`, and the environment file is rendered to `/opt/llm-router/.env`. Ansible invokes Compose from `/opt/llm-router/deploy/central` with `files: ["docker-compose.yml"]` and `env_files: ["../../.env"]`.

Docker is installed from Docker's official apt repository, including `docker-ce`, `docker-ce-cli`, `containerd.io`, and `docker-compose-plugin`, instead of relying on Ubuntu's default Docker packages.

For MVP speed, Ansible deploys the current `main` branch rather than a pinned release tag or commit. This is intentionally less repeatable than production release deployment and should be revisited when release packaging exists.

The initial playbook manages host firewall rules and Docker-published ports. Caddy is part of the Central Stack and terminates public TLS for Controller, LiteLLM, and the NetBird dashboard/management domain. TURN/STUN remains directly published because it is not HTTP traffic.

The MVP playbook does not configure backups, scheduled snapshots, retention, or off-host storage. Backup automation is deferred so the playbook stays focused on getting the MVP Central Stack running.

The Central Stack must not deploy Zitadel or CockroachDB for NetBird identity. NetBird uses the same external Authentik infrastructure model as the rest of the deployment. OIDC credentials and NetBird bootstrap credentials are operator-supplied prerequisites. The playbook validates that required values are present, but it does not create Authentik clients, NetBird API tokens, or the Controller's own NetBird Setup Key.

The base compose files must be updated to remove the existing Zitadel/CockroachDB services and Authentik-incompatible NetBird management template, rather than hiding those services with an Ansible override.

NetBird uses Authentik as its standalone primary IdP. `SETUP.md` must require the operator to create the NetBird OAuth/OIDC application in Authentik, enable the required device-code flow support, and provide the NetBird Authentik client ID plus the Authentik service-account username and app password needed by NetBird's IdP manager.

The deployment must include a `SETUP.md` that tells operators exactly what credentials, DNS names, ports, inventory values, and Ansible Vault variables they must provide before running the playbook.

The Ansible code is organized as one MVP role, `central_stack`, with a single playbook entry point. Docker installation, host checks, repository checkout, environment rendering, Compose deployment, and validation are separate task files inside that role.

The role manages UFW by default through `llm_router_manage_firewall: true`. It opens SSH, Caddy HTTP/S, and required NetBird TURN/STUN ports. It never opens the Controller mesh listener as a host port, and Controller, LiteLLM, and NetBird dashboard host bindings are localhost-only for health/debug access.

The role fails fast with explicit Ansible `assert` tasks when required variables are missing or empty. It does not render placeholder secrets or rely on Compose failures to reveal incomplete configuration.

After Compose deployment, the role runs lightweight local validation: rendered Compose config, container status, LiteLLM liveliness, Caddy listener reachability, Controller local listener reachability, NetBird management reachability where practical, and `netbird-client` running. Agent enrollment is manual acceptance testing, not part of the playbook run.
