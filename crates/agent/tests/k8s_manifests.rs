//! Static validation for Agent Kubernetes manifests under `deploy/agent/`.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_yaml::Value;

const DEPLOY_AGENT_DIR: &str = "deploy/agent";

const EXPECTED_FILES: &[(&str, &str)] = &[
    ("deployment.yaml", "Deployment"),
    ("configmap.yaml", "ConfigMap"),
    ("secret.example.yaml", "Secret"),
    ("pvc.yaml", "PersistentVolumeClaim"),
];

const CONFIG_PATH: &str = "/etc/llm-router/agent.toml";
const TOKEN_PATH: &str = "/etc/llm-router/agent-token";
const STATE_PATH: &str = "/var/lib/llm-router-agent";

const FORBIDDEN_KINDS: &[&str] = &[
    "Service",
    "Ingress",
    "ServiceAccount",
    "Role",
    "RoleBinding",
    "HorizontalPodAutoscaler",
    "Namespace",
];

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn deploy_agent_dir() -> PathBuf {
    workspace_root().join(DEPLOY_AGENT_DIR)
}

fn load_manifest(filename: &str) -> Value {
    let path = deploy_agent_dir().join(filename);
    let contents = fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
    serde_yaml::from_str(&contents)
        .unwrap_or_else(|err| panic!("parse {}: {err}", path.display()))
}

fn kind(value: &Value) -> &str {
    value
        .get("kind")
        .and_then(Value::as_str)
        .expect("manifest kind")
}

fn api_version(value: &Value) -> &str {
    value
        .get("apiVersion")
        .and_then(Value::as_str)
        .expect("manifest apiVersion")
}

fn deployment_container(deployment: &Value) -> &Value {
    deployment
        .get("spec")
        .and_then(|spec| spec.get("template"))
        .and_then(|template| template.get("spec"))
        .and_then(|pod_spec| pod_spec.get("containers"))
        .and_then(Value::as_sequence)
        .and_then(|containers| containers.first())
        .expect("deployment container")
}

fn volume_mounts(container: &Value) -> &[Value] {
    container
        .get("volumeMounts")
        .and_then(Value::as_sequence)
        .map(Vec::as_slice)
        .expect("container volumeMounts")
}

fn find_mount<'a>(mounts: &'a [Value], mount_path: &str) -> &'a Value {
    mounts
        .iter()
        .find(|mount| mount.get("mountPath").and_then(Value::as_str) == Some(mount_path))
        .unwrap_or_else(|| panic!("missing volumeMount for {mount_path}"))
}

fn env_vars(container: &Value) -> Vec<&str> {
    container
        .get("env")
        .and_then(Value::as_sequence)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.get("name").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default()
}

fn assert_no_token_env_vars(container: &Value) {
    for name in env_vars(container) {
        let lower = name.to_ascii_lowercase();
        assert!(
            !lower.contains("token"),
            "token must not be injected via env var `{name}`"
        );
    }

    if let Some(env_from) = container.get("envFrom").and_then(Value::as_sequence) {
        assert!(
            env_from.is_empty(),
            "envFrom must not be used for token injection"
        );
    }
}

fn assert_toml_paths(config_toml: &str) {
    assert!(
        config_toml.contains(r#"agent_token_path = "/etc/llm-router/agent-token""#),
        "configmap TOML must set agent_token_path"
    );
    assert!(
        config_toml.contains(r#"agent_state_dir = "/var/lib/llm-router-agent""#),
        "configmap TOML must set agent_state_dir"
    );
}

fn list_manifest_files(dir: &Path) -> HashSet<String> {
    fs::read_dir(dir)
        .unwrap_or_else(|err| panic!("read dir {}: {err}", dir.display()))
        .map(|entry| {
            let entry = entry.expect("dir entry");
            entry.file_name().to_string_lossy().into_owned()
        })
        .collect()
}

#[test]
fn k8s_manifests() {
    let dir = deploy_agent_dir();
    assert!(dir.is_dir(), "missing {}", dir.display());

    let on_disk = list_manifest_files(&dir);
    let expected_names: HashSet<_> = EXPECTED_FILES
        .iter()
        .map(|(filename, _)| (*filename).to_string())
        .collect();
    assert_eq!(
        on_disk, expected_names,
        "deploy/agent must contain exactly the expected manifest files"
    );

    for (filename, expected_kind) in EXPECTED_FILES {
        let manifest = load_manifest(filename);
        let manifest_kind = kind(&manifest);
        assert_eq!(manifest_kind, *expected_kind, "{filename} kind mismatch");
        assert!(
            !FORBIDDEN_KINDS.contains(&manifest_kind),
            "forbidden object kind {manifest_kind} in {filename}"
        );
    }

    let deployment = load_manifest("deployment.yaml");
    assert_eq!(api_version(&deployment), "apps/v1");

    let spec = deployment.get("spec").expect("deployment spec");
    assert_eq!(spec.get("replicas").and_then(Value::as_u64), Some(1));
    assert_eq!(
        spec.get("strategy")
            .and_then(|strategy| strategy.get("type"))
            .and_then(Value::as_str),
        Some("Recreate")
    );

    let grace = spec
        .get("template")
        .and_then(|template| template.get("spec"))
        .and_then(|pod_spec| pod_spec.get("terminationGracePeriodSeconds"))
        .and_then(Value::as_u64)
        .expect("terminationGracePeriodSeconds");
    assert!(grace >= 5, "terminationGracePeriodSeconds must be at least 5");

    let container = deployment_container(&deployment);
    assert_eq!(
        container.get("command").and_then(Value::as_sequence),
        Some(&vec![Value::String("agent".into())])
    );
    assert_eq!(
        container.get("args").and_then(Value::as_sequence),
        Some(&vec![
            Value::String("start".into()),
            Value::String("--config".into()),
            Value::String(CONFIG_PATH.into()),
        ])
    );

    assert_no_token_env_vars(container);

    let mounts = volume_mounts(container);
    let config_mount = find_mount(mounts, CONFIG_PATH);
    assert_eq!(config_mount.get("readOnly").and_then(Value::as_bool), Some(true));

    let token_mount = find_mount(mounts, TOKEN_PATH);
    assert_eq!(token_mount.get("readOnly").and_then(Value::as_bool), Some(true));

    let state_mount = find_mount(mounts, STATE_PATH);
    assert_ne!(
        state_mount.get("readOnly").and_then(Value::as_bool),
        Some(true),
        "agent state mount must be writable"
    );

    let volumes = deployment
        .get("spec")
        .and_then(|spec| spec.get("template"))
        .and_then(|template| template.get("spec"))
        .and_then(|pod_spec| pod_spec.get("volumes"))
        .and_then(Value::as_sequence)
        .expect("deployment volumes");
    assert_eq!(volumes.len(), 3, "expected config, token, and state volumes");

    let configmap = load_manifest("configmap.yaml");
    assert_eq!(api_version(&configmap), "v1");
    let toml = configmap
        .get("data")
        .and_then(|data| data.get("agent.toml"))
        .and_then(Value::as_str)
        .expect("configmap agent.toml");
    assert_toml_paths(toml);

    let secret = load_manifest("secret.example.yaml");
    assert_eq!(api_version(&secret), "v1");
    let token = secret
        .get("stringData")
        .and_then(|data| data.get("agent-token"))
        .or_else(|| secret.get("data").and_then(|data| data.get("agent-token")))
        .and_then(Value::as_str)
        .expect("secret agent-token placeholder");
    assert!(
        token.contains("replace"),
        "secret example must use a placeholder token"
    );

    let pvc = load_manifest("pvc.yaml");
    assert_eq!(api_version(&pvc), "v1");
    assert_eq!(
        pvc.get("spec")
            .and_then(|spec| spec.get("accessModes"))
            .and_then(Value::as_sequence)
            .map(|modes| modes.iter().any(|mode| mode.as_str() == Some("ReadWriteOnce"))),
        Some(true)
    );
}
