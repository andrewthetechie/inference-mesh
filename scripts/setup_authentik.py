#!/usr/bin/env python3
"""Provision Authentik objects needed by the llm-router Central Stack.

This script is intentionally stdlib-only so it can run from a clean operator
machine. It creates or updates:

- Controller OAuth2/OIDC provider and application
- NetBird OAuth2/OIDC provider and application
- NetBird Authentik service account with an app password

It prints the Ansible variables needed by the central_stack role. It does not
write secrets to the repo unless --write-vars is provided.
"""

from __future__ import annotations

import argparse
import json
import secrets
import ssl
import sys
import textwrap
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from pathlib import Path
from typing import Any


DEFAULT_CONTROLLER_DOMAIN = "cntrl.herrington.network"
DEFAULT_LITELLM_DOMAIN = "inference.herrington.network"
DEFAULT_NETBIRD_DOMAIN = "nb.herrington.network"
DEFAULT_TURN_DOMAIN = "turn.herrington.network"
DEFAULT_SCOPES = "openid profile email offline_access api"


class AuthentikError(RuntimeError):
    pass


@dataclass(frozen=True)
class FlowRefs:
    authorization: str
    invalidation: str
    device: str | None


@dataclass(frozen=True)
class ScopeMappings:
    pks: list[str]
    missing: list[str]


class AuthentikClient:
    def __init__(self, base_url: str, token: str, *, verify_tls: bool = True) -> None:
        self.base_url = base_url.rstrip("/")
        self.token = token
        self.context = None if verify_tls else ssl._create_unverified_context()

    def request(
        self,
        method: str,
        path: str,
        *,
        query: dict[str, str] | None = None,
        body: dict[str, Any] | None = None,
    ) -> Any:
        url = f"{self.base_url}{path}"
        if query:
            url += "?" + urllib.parse.urlencode(query)
        data = None
        headers = {
            "Authorization": f"Bearer {self.token}",
            "Accept": "application/json",
        }
        if body is not None:
            data = json.dumps(body).encode("utf-8")
            headers["Content-Type"] = "application/json"

        req = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, context=self.context, timeout=30) as resp:
                content = resp.read()
                if not content:
                    return None
                return json.loads(content.decode("utf-8"))
        except urllib.error.HTTPError as exc:
            detail = exc.read().decode("utf-8", errors="replace")
            raise AuthentikError(f"{method} {url} failed: HTTP {exc.code}: {detail}") from exc
        except urllib.error.URLError as exc:
            raise AuthentikError(f"{method} {url} failed: {exc.reason}") from exc

    def get(self, path: str, query: dict[str, str] | None = None) -> Any:
        return self.request("GET", path, query=query)

    def post(self, path: str, body: dict[str, Any]) -> Any:
        return self.request("POST", path, body=body)

    def patch(self, path: str, body: dict[str, Any]) -> Any:
        return self.request("PATCH", path, body=body)

    def list_endpoint(self, path: str, query: dict[str, str] | None = None) -> list[dict[str, Any]]:
        next_url: str | None = None
        params = dict(query or {})
        results: list[dict[str, Any]] = []
        while True:
            if next_url:
                parsed = urllib.parse.urlparse(next_url)
                response = self.get(parsed.path, dict(urllib.parse.parse_qsl(parsed.query)))
            else:
                response = self.get(path, params)
            if isinstance(response, list):
                results.extend(response)
                return results
            if not isinstance(response, dict):
                raise AuthentikError(f"Unexpected list response from {path}: {response!r}")
            page = response.get("results", [])
            if not isinstance(page, list):
                raise AuthentikError(f"Unexpected paginated response from {path}: {response!r}")
            results.extend(page)
            next_url = response.get("pagination", {}).get("next") or response.get("next")
            if not next_url:
                return results


def random_token(prefix: str, nbytes: int = 24) -> str:
    return f"{prefix}_{secrets.token_urlsafe(nbytes)}"


def schema_properties(schema: dict[str, Any], schema_name: str) -> dict[str, Any]:
    components = schema.get("components", {}).get("schemas", {})
    for name in (f"{schema_name}Request", schema_name):
        props = components.get(name, {}).get("properties")
        if isinstance(props, dict):
            return props
    return {}


def lookup_one(
    client: AuthentikClient,
    endpoint: str,
    *,
    key: str,
    value: str,
    extra_query: dict[str, str] | None = None,
) -> dict[str, Any] | None:
    query = dict(extra_query or {})
    query[key] = value
    candidates = client.list_endpoint(endpoint, query)
    for item in candidates:
        if str(item.get(key)) == value:
            return item
    for item in candidates:
        if str(item.get("slug")) == value or str(item.get("name")) == value:
            return item
    return None


def pick_default_flow(client: AuthentikClient, slugs: list[str]) -> str | None:
    for slug in slugs:
        flow = lookup_one(client, "/api/v3/flows/instances/", key="slug", value=slug)
        if flow:
            return str(flow["pk"])
    return None


def get_flow_refs(client: AuthentikClient) -> FlowRefs:
    authorization = pick_default_flow(
        client,
        [
            "default-provider-authorization-explicit-consent",
            "default-provider-authorization-implicit-consent",
        ],
    )
    invalidation = pick_default_flow(
        client,
        [
            "default-provider-invalidation-flow",
            "default-provider-invalidation",
        ],
    )
    device = pick_default_flow(
        client,
        [
            "default-provider-device-code",
            "default-device-code",
        ],
    )
    if not authorization:
        raise AuthentikError("Could not find a default provider authorization flow.")
    if not invalidation:
        raise AuthentikError("Could not find a default provider invalidation flow.")
    return FlowRefs(authorization=authorization, invalidation=invalidation, device=device)


def get_scope_mappings(client: AuthentikClient, scopes: list[str]) -> ScopeMappings:
    mappings = client.list_endpoint("/api/v3/propertymappings/provider/scope/")
    found: dict[str, str] = {}
    for mapping in mappings:
        scope_name = mapping.get("scope_name") or mapping.get("name")
        if scope_name:
            found[str(scope_name)] = str(mapping["pk"])
    missing = [scope for scope in scopes if scope not in found]
    return ScopeMappings(pks=[found[scope] for scope in scopes if scope in found], missing=missing)


def redirect_payload(props: dict[str, Any], urls: list[str]) -> Any:
    redirect_prop = props.get("redirect_uris", {})
    if redirect_prop.get("type") == "array":
        return [{"matching_mode": "strict", "url": url} for url in urls]
    return "\n".join(urls)


def filter_supported(props: dict[str, Any], payload: dict[str, Any]) -> dict[str, Any]:
    return {key: value for key, value in payload.items() if key in props}


def upsert_oauth_provider(
    client: AuthentikClient,
    props: dict[str, Any],
    *,
    name: str,
    client_id: str | None,
    client_secret: str | None,
    client_type: str,
    redirect_uris: list[str],
    flows: FlowRefs,
    mappings: ScopeMappings,
    device_flow: bool,
    rotate_secrets: bool,
) -> tuple[dict[str, Any], str, str | None]:
    existing = lookup_one(client, "/api/v3/providers/oauth2/", key="name", value=name)
    resolved_client_id = client_id or (str(existing.get("client_id")) if existing else random_token("llmr_oauth_id", 18))
    resolved_client_secret = client_secret
    if not existing and resolved_client_secret is None and client_type == "confidential":
        resolved_client_secret = random_token("llmr_oauth_secret", 36)
    payload = {
        "name": name,
        "authorization_flow": flows.authorization,
        "invalidation_flow": flows.invalidation,
        "property_mappings": mappings.pks,
        "client_type": client_type,
        "client_id": resolved_client_id,
        "redirect_uris": redirect_payload(props, redirect_uris),
        "include_claims_in_id_token": True,
        "issuer_mode": "per_provider",
        "sub_mode": "hashed_user_id",
        "access_code_validity": "minutes=5",
        "access_token_validity": "minutes=5",
        "refresh_token_validity": "days=30",
    }
    if resolved_client_secret is not None and (not existing or rotate_secrets):
        payload["client_secret"] = resolved_client_secret
    if device_flow and flows.device:
        for candidate in ("device_flow", "device_code_flow", "device_authorization_flow"):
            if candidate in props:
                payload[candidate] = flows.device
        for candidate in ("device_code_validity", "device_token_validity"):
            if candidate in props:
                payload[candidate] = "minutes=5"

    payload = filter_supported(props, payload)
    if existing:
        provider = client.patch(f"/api/v3/providers/oauth2/{existing['pk']}/", payload)
    else:
        provider = client.post("/api/v3/providers/oauth2/", payload)
    return provider, resolved_client_id, resolved_client_secret


def upsert_application(
    client: AuthentikClient,
    props: dict[str, Any],
    *,
    name: str,
    slug: str,
    provider_pk: str,
) -> dict[str, Any]:
    existing = lookup_one(client, "/api/v3/core/applications/", key="slug", value=slug)
    payload = filter_supported(
        props,
        {
            "name": name,
            "slug": slug,
            "provider": provider_pk,
            "open_in_new_tab": False,
            "policy_engine_mode": "any",
        },
    )
    if existing:
        return client.patch(f"/api/v3/core/applications/{existing['slug']}/", payload)
    return client.post("/api/v3/core/applications/", payload)


def upsert_service_account(
    client: AuthentikClient,
    props: dict[str, Any],
    *,
    username: str,
    name: str,
    password: str | None,
    add_admins_group: bool,
    rotate_secrets: bool,
) -> tuple[dict[str, Any], str | None]:
    existing = lookup_one(client, "/api/v3/core/users/", key="username", value=username)
    group_pks: list[str] = []
    if add_admins_group:
        group = lookup_one(client, "/api/v3/core/groups/", key="name", value="authentik Admins")
        if group:
            group_pks.append(str(group["pk"]))
        else:
            print("warning: could not find group 'authentik Admins'; service account was not added", file=sys.stderr)

    payload = filter_supported(
        props,
        {
            "username": username,
            "name": name,
            "is_active": True,
            "type": "service_account",
            "groups": group_pks,
        },
    )
    if existing:
        user = client.patch(f"/api/v3/core/users/{existing['pk']}/", payload)
    else:
        user = client.post("/api/v3/core/users/", payload)

    applied_password = password if password is not None and (not existing or rotate_secrets) else None
    if applied_password is not None:
        # Authentik exposes set_password for users, including service accounts.
        try:
            client.post(f"/api/v3/core/users/{user['pk']}/set_password/", {"password": applied_password})
        except AuthentikError as exc:
            raise AuthentikError(
                "Created/updated service account, but failed to set password. "
                "Set the app password manually in Authentik and use it for "
                "vault_netbird_idp_mgmt_extra_password. "
                f"Original error: {exc}"
            ) from exc
    return user, applied_password


def yaml_quote(value: str) -> str:
    escaped = value.replace("\\", "\\\\").replace('"', '\\"')
    return f'"{escaped}"'


def vars_yaml(values: dict[str, str]) -> str:
    lines = []
    for key, value in values.items():
        lines.append(f"{key}: {yaml_quote(value)}")
    return "\n".join(lines) + "\n"


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Create Authentik providers/applications for llm-router Controller and NetBird.",
        formatter_class=argparse.ArgumentDefaultsHelpFormatter,
    )
    parser.add_argument("--authentik-url", required=True, help="Base URL, for example https://auth.example.com")
    parser.add_argument("--token", required=True, help="Authentik API token with admin permissions")
    parser.add_argument("--controller-domain", default=DEFAULT_CONTROLLER_DOMAIN)
    parser.add_argument("--litellm-domain", default=DEFAULT_LITELLM_DOMAIN)
    parser.add_argument("--netbird-domain", default=DEFAULT_NETBIRD_DOMAIN)
    parser.add_argument("--turn-domain", default=DEFAULT_TURN_DOMAIN)
    parser.add_argument("--controller-slug", default="llm-router-controller")
    parser.add_argument("--netbird-slug", default="netbird")
    parser.add_argument("--controller-name", default="llm-router Controller")
    parser.add_argument("--netbird-name", default="NetBird")
    parser.add_argument("--netbird-service-account", default="netbird-idp-manager")
    parser.add_argument("--controller-client-id", help="Use a specific Controller OAuth client ID")
    parser.add_argument("--controller-client-secret", help="Use a specific Controller OAuth client secret")
    parser.add_argument("--netbird-client-id", help="Use a specific NetBird OAuth client ID")
    parser.add_argument("--netbird-service-password", help="Use a specific NetBird service-account password")
    parser.add_argument("--rotate-secrets", action="store_true", help="Overwrite existing secrets/passwords")
    parser.add_argument("--no-admins-group", action="store_true", help="Do not add NetBird service account to authentik Admins")
    parser.add_argument("--insecure-skip-tls-verify", action="store_true")
    parser.add_argument("--dry-run", action="store_true", help="Only print planned values; do not call mutating API endpoints")
    parser.add_argument("--write-vars", type=Path, help="Write generated Ansible variable YAML to this path")
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    client = AuthentikClient(
        args.authentik_url,
        args.token,
        verify_tls=not args.insecure_skip_tls_verify,
    )

    controller_client_id = args.controller_client_id or random_token("llmr_ctrl_id", 18)
    controller_client_secret = args.controller_client_secret or random_token("llmr_ctrl_secret", 36)
    netbird_client_id = args.netbird_client_id or random_token("llmr_nb_id", 18)
    netbird_service_password = args.netbird_service_password or random_token("llmr_nb_password", 36)

    controller_redirect = f"https://{args.controller_domain}/auth/callback"
    netbird_redirects = [
        f"https://{args.netbird_domain}/auth",
        f"https://{args.netbird_domain}/silent-auth",
        "http://localhost:53000/",
        "http://localhost:54000/",
    ]

    issuer_base = args.authentik_url.rstrip("/")
    values = {
        "controller_public_base_url": f"https://{args.controller_domain}",
        "controller_oidc_callback_url": controller_redirect,
        "controller_oidc_issuer_url": f"{issuer_base}/application/o/{args.controller_slug}/",
        "caddy_controller_domain": args.controller_domain,
        "caddy_litellm_domain": args.litellm_domain,
        "netbird_domain": args.netbird_domain,
        "netbird_auth_authority": f"{issuer_base}/application/o/{args.netbird_slug}/",
        "netbird_auth_oidc_configuration_endpoint": f"{issuer_base}/application/o/{args.netbird_slug}/.well-known/openid-configuration",
        "turn_external_host": args.turn_domain,
        "vault_controller_oidc_client_id": controller_client_id,
        "vault_controller_oidc_client_secret": controller_client_secret,
        "vault_netbird_auth_client_id": netbird_client_id,
        "vault_netbird_device_auth_client_id": netbird_client_id,
        "vault_netbird_idp_mgmt_client_id": netbird_client_id,
        "vault_netbird_idp_mgmt_extra_username": args.netbird_service_account,
        "vault_netbird_idp_mgmt_extra_password": netbird_service_password,
    }

    if args.dry_run:
        print(vars_yaml(values), end="")
        return 0

    schema = client.get("/api/v3/schema/")
    oauth_props = schema_properties(schema, "OAuth2Provider")
    app_props = schema_properties(schema, "Application")
    user_props = schema_properties(schema, "User")
    if not oauth_props:
        raise AuthentikError("Could not find OAuth2Provider schema in /api/v3/schema/.")
    if not app_props:
        raise AuthentikError("Could not find Application schema in /api/v3/schema/.")
    if not user_props:
        raise AuthentikError("Could not find User schema in /api/v3/schema/.")

    flows = get_flow_refs(client)
    scopes = DEFAULT_SCOPES.split()
    mappings = get_scope_mappings(client, scopes)
    if mappings.missing:
        print(
            "warning: missing Authentik scope mappings: " + ", ".join(mappings.missing),
            file=sys.stderr,
        )
    if not flows.device:
        print(
            "warning: no default device-code flow found; verify NetBird device flow manually in Authentik",
            file=sys.stderr,
        )

    controller_provider, controller_client_id, controller_client_secret = upsert_oauth_provider(
        client,
        oauth_props,
        name=args.controller_name,
        client_id=args.controller_client_id,
        client_secret=args.controller_client_secret or (controller_client_secret if args.rotate_secrets else None),
        client_type="confidential",
        redirect_uris=[controller_redirect],
        flows=flows,
        mappings=mappings,
        device_flow=False,
        rotate_secrets=args.rotate_secrets,
    )
    upsert_application(
        client,
        app_props,
        name=args.controller_name,
        slug=args.controller_slug,
        provider_pk=str(controller_provider["pk"]),
    )

    netbird_provider, netbird_client_id, _ = upsert_oauth_provider(
        client,
        oauth_props,
        name=args.netbird_name,
        client_id=args.netbird_client_id,
        client_secret="",
        client_type="public",
        redirect_uris=netbird_redirects,
        flows=flows,
        mappings=mappings,
        device_flow=True,
        rotate_secrets=args.rotate_secrets,
    )
    upsert_application(
        client,
        app_props,
        name=args.netbird_name,
        slug=args.netbird_slug,
        provider_pk=str(netbird_provider["pk"]),
    )
    _, applied_service_password = upsert_service_account(
        client,
        user_props,
        username=args.netbird_service_account,
        name="NetBird IdP Manager",
        password=args.netbird_service_password or netbird_service_password,
        add_admins_group=not args.no_admins_group,
        rotate_secrets=args.rotate_secrets,
    )

    values["vault_controller_oidc_client_id"] = controller_client_id
    values["vault_controller_oidc_client_secret"] = controller_client_secret or "<unchanged-existing-secret>"
    values["vault_netbird_auth_client_id"] = netbird_client_id
    values["vault_netbird_device_auth_client_id"] = netbird_client_id
    values["vault_netbird_idp_mgmt_client_id"] = netbird_client_id
    values["vault_netbird_idp_mgmt_extra_password"] = (
        applied_service_password or "<unchanged-existing-password>"
    )

    output = textwrap.dedent(
        f"""\
        Created/updated Authentik objects.

        Add these values to your Ansible group vars or vault file:

        {vars_yaml(values)}\
        """
    )
    print(output)
    if args.write_vars:
        args.write_vars.write_text(vars_yaml(values), encoding="utf-8")
        print(f"Wrote variables to {args.write_vars}")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except AuthentikError as exc:
        print(f"error: {exc}", file=sys.stderr)
        raise SystemExit(1)
