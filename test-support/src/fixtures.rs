use std::io::Write;
use std::path::{Path, PathBuf};

use common::published_model_name;
use tempfile::{NamedTempFile, TempDir};

pub const DEFAULT_AGENT_NAME: &str = "alice-workstation";
pub const DEFAULT_PROVIDER_NAME: &str = "ollama";
pub const DEFAULT_MODEL: &str = "llama3";
pub const SECONDARY_PROVIDER_NAME: &str = "vllm-a";
pub const SECONDARY_MODEL: &str = "llama3-70b";
pub const VALID_AGENT_TOKEN: &str =
    "llmr_agent_deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef";

/// Temp config, token, and persistent state directories for one smoke scenario.
pub struct SmokeFixtures {
    pub _root: TempDir,
    _token_file: NamedTempFile,
    _config_file: NamedTempFile,
    pub state_dir: PathBuf,
    pub token_path: PathBuf,
    pub config_path: PathBuf,
}

impl SmokeFixtures {
    pub fn new(
        controller_public_url: &str,
        controller_mesh_url: &str,
        provider_base_url: &str,
        provider_health_url: &str,
    ) -> Self {
        let root = TempDir::new().expect("temp root");
        let state_dir = root.path().join("state");
        std::fs::create_dir_all(&state_dir).expect("state dir");

        let token_file = write_token(root.path(), VALID_AGENT_TOKEN);
        let config_file = write_config(
            root.path(),
            token_file.path(),
            &state_dir,
            controller_public_url,
            controller_mesh_url,
            provider_base_url,
            provider_health_url,
        );

        let token_path = token_file.path().to_path_buf();
        let config_path = config_file.path().to_path_buf();

        Self {
            _root: root,
            _token_file: token_file,
            _config_file: config_file,
            state_dir,
            token_path,
            config_path,
        }
    }

    pub fn new_dual_provider(
        controller_public_url: &str,
        controller_mesh_url: &str,
        primary_base_url: &str,
        primary_health_url: &str,
        secondary_base_url: &str,
        secondary_health_url: &str,
    ) -> Self {
        let root = TempDir::new().expect("temp root");
        let state_dir = root.path().join("state");
        std::fs::create_dir_all(&state_dir).expect("state dir");

        let token_file = write_token(root.path(), VALID_AGENT_TOKEN);
        let config_file = write_dual_provider_config(
            root.path(),
            token_file.path(),
            &state_dir,
            controller_public_url,
            controller_mesh_url,
            primary_base_url,
            primary_health_url,
            secondary_base_url,
            secondary_health_url,
        );

        let token_path = token_file.path().to_path_buf();
        let config_path = config_file.path().to_path_buf();

        Self {
            _root: root,
            _token_file: token_file,
            _config_file: config_file,
            state_dir,
            token_path,
            config_path,
        }
    }
}

pub fn published_model(
    agent_name: &str,
    provider_name: &str,
    model: &str,
) -> String {
    published_model_name(agent_name, provider_name, model)
}

pub fn smoke_token(contents: &str) -> NamedTempFile {
    write_token(
        tempfile::tempdir().expect("temp").path(),
        contents,
    )
}

pub fn smoke_config(
    state_dir: &Path,
    token_path: &Path,
    controller_public_url: &str,
    controller_mesh_url: &str,
    provider_base_url: &str,
    provider_health_url: &str,
) -> NamedTempFile {
    write_config(
        state_dir.parent().unwrap_or(state_dir),
        token_path,
        state_dir,
        controller_public_url,
        controller_mesh_url,
        provider_base_url,
        provider_health_url,
    )
}

fn write_token(dir: &Path, contents: &str) -> NamedTempFile {
    let mut file = NamedTempFile::new_in(dir).expect("token file");
    file.write_all(contents.as_bytes()).expect("write token");
    file
}

fn write_config(
    dir: &Path,
    token_path: &Path,
    state_dir: &Path,
    controller_public_url: &str,
    controller_mesh_url: &str,
    provider_base_url: &str,
    provider_health_url: &str,
) -> NamedTempFile {
    let contents = format!(
        r#"
agent_name = "{DEFAULT_AGENT_NAME}"
agent_token_path = "{}"
agent_state_dir = "{}"

[controller]
public_url = "{controller_public_url}"
mesh_url = "{controller_mesh_url}"

[netbird]
management_url = "https://netbird.test.example"

[[provider]]
name = "{DEFAULT_PROVIDER_NAME}"
base_url = "{provider_base_url}/v1"
litellm_adapter = "openai"
models = ["{DEFAULT_MODEL}"]
health_url = "{provider_health_url}"
"#,
        token_path.display(),
        state_dir.display(),
    );
    let mut file = NamedTempFile::new_in(dir).expect("config file");
    file.write_all(contents.as_bytes()).expect("write config");
    file
}

#[allow(clippy::too_many_arguments)]
fn write_dual_provider_config(
    dir: &Path,
    token_path: &Path,
    state_dir: &Path,
    controller_public_url: &str,
    controller_mesh_url: &str,
    primary_base_url: &str,
    primary_health_url: &str,
    secondary_base_url: &str,
    secondary_health_url: &str,
) -> NamedTempFile {
    let contents = format!(
        r#"
agent_name = "{DEFAULT_AGENT_NAME}"
agent_token_path = "{}"
agent_state_dir = "{}"

[controller]
public_url = "{controller_public_url}"
mesh_url = "{controller_mesh_url}"

[netbird]
management_url = "https://netbird.test.example"

[[provider]]
name = "{DEFAULT_PROVIDER_NAME}"
base_url = "{primary_base_url}/v1"
litellm_adapter = "openai"
models = ["{DEFAULT_MODEL}"]
health_url = "{primary_health_url}"

[[provider]]
name = "{SECONDARY_PROVIDER_NAME}"
base_url = "{secondary_base_url}/v1"
litellm_adapter = "openai"
models = ["{SECONDARY_MODEL}"]
health_url = "{secondary_health_url}"
"#,
        token_path.display(),
        state_dir.display(),
    );
    let mut file = NamedTempFile::new_in(dir).expect("config file");
    file.write_all(contents.as_bytes()).expect("write config");
    file
}
