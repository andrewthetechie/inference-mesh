# Agent lifecycle defaults

Agent startup is linear: load config, authenticate with the Agent Token, enroll or reconnect NetBird, read mesh IP, request a Provider Plan, start reverse proxies on assigned ports, register successfully activated Providers, then heartbeat. Provider Plans happen after mesh join to avoid reserving activation work for Agents that cannot join the Mesh.

Default heartbeat cadence is 60 seconds. The Controller marks an Agent offline after 180 seconds without heartbeat and checks for offline Agents every 60 seconds. Provider Health runs on the same cadence as Heartbeat in MVP. Graceful shutdown sends a best-effort deregistration request with a 5 second timeout; if it fails, heartbeat timeout removes Model Availability.

Provider Registration is all-or-nothing per Provider. If LiteLLM model creation fails for any model under a Provider, the Controller rolls back any LiteLLM models created for that Provider during the attempt and marks that Provider unavailable with an error. Other Providers from the same Agent may still register.

The Controller exposes public HTTPS for operator OIDC login, Agent Token management, and Agent enrollment. Provider Plans, Registration, Heartbeats, and deregistration use the mesh-bound Controller interface after the Agent joins the Mesh. `/enroll` returns freshly minted enrollment material such as Setup Key, not deployment configuration like Controller URLs or NetBird management URL.
