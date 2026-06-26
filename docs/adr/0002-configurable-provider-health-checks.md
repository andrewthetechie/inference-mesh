# Configurable Provider health checks

Provider Health is determined by an optional, operator-configured absolute health URL per Provider, not by assuming a universal `/health` endpoint across Ollama, vLLM, llama.cpp, and OpenAI/Anthropic-compatible servers. When a health URL is configured, a successful HTTP response within the timeout marks that Provider healthy; when no health URL is configured, the Provider is considered healthy after its mesh reverse proxy binds, and request failures or LiteLLM health checks are the only downstream signal.

This avoids baking a false health-check convention into the Agent while still allowing operators to get Controller-driven model removal for Providers that expose a reliable health endpoint.

If a health URL is configured but unhealthy at startup, the Agent may still activate the reverse proxy and Registration reports the Provider as unhealthy. The Controller keeps the Provider state and assigned mesh port, but does not create LiteLLM models until health passes.
