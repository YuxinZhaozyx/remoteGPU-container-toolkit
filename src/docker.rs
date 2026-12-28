use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use crate::{ServerAction, config::Config};

pub const CLIENT_IMAGE: &str = "ghcr.io/lupinemachines/lupine-client";
pub const SERVER_IMAGE: &str = "ghcr.io/lupinemachines/lupine-server";
pub const SERVER: &str = "lupine-server";
pub const NETWORK: &str = "lupine";
pub const VOLUME: &str = "lupine-lib";

#[derive(Default)]
pub struct Docker {
    local_socket: bool,
}

impl Docker {
    pub fn local() -> Self {
        Self { local_socket: true }
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new("docker");
        if self.local_socket {
            command
                .env_remove("DOCKER_CONTEXT")
                .args(["--host", "unix:///var/run/docker.sock"]);
        }
        command
    }

    pub fn output(&self, args: &[&str]) -> Result<String> {
        let output = self
            .command()
            .args(args)
            .output()
            .with_context(|| format!("execute docker {}", args.join(" ")))?;
        ensure!(
            output.status.success(),
            "docker {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(String::from_utf8(output.stdout)?.trim().into())
    }

    pub fn stream(&self, args: &[&str]) -> Result<()> {
        let status = self
            .command()
            .args(args)
            .status()
            .with_context(|| format!("execute docker {} {}", args[0], args[1]))?;
        ensure!(
            status.success(),
            "docker {} {} exited with {status}",
            args[0],
            args[1]
        );
        Ok(())
    }

    pub fn pull(&self, image: &str) -> Result<()> {
        self.stream(&["pull", image])
    }

    pub fn image_id(&self, image: &str) -> Result<Option<String>> {
        let ids = self.output(&["image", "ls", "--no-trunc", "--quiet", image])?;
        Ok(ids.lines().next().map(str::to_owned))
    }

    pub fn ensure_image(&self, image: &str) -> Result<String> {
        if let Some(id) = self.image_id(image)? {
            return Ok(id);
        }
        self.pull(image)?;
        self.image_id(image)?
            .with_context(|| format!("image {image} missing after pull"))
    }

    pub fn server_image_tags(&self) -> Result<Vec<String>> {
        self.image_tags(SERVER_IMAGE)
    }

    pub fn image_tags(&self, image: &str) -> Result<Vec<String>> {
        let tags = self.output(&[
            "image",
            "ls",
            "--format",
            "{{.Tag}}",
            "--filter",
            &format!("reference={image}:*"),
        ])?;
        Ok(tags
            .lines()
            .filter(|tag| *tag != "<none>")
            .map(str::to_owned)
            .collect())
    }

    pub fn ensure_network(&self) -> Result<()> {
        let list = || {
            self.output(&[
                "network",
                "ls",
                "--format",
                "{{.Name}}",
                "--filter",
                "name=^lupine$",
            ])
        };
        if list()?.lines().any(|name| name == NETWORK) {
            return Ok(());
        }
        if let Err(error) = self.output(&["network", "create", NETWORK]) {
            // A concurrent invocation may have created it.
            if !list()?.lines().any(|name| name == NETWORK) {
                return Err(error);
            }
        }
        Ok(())
    }

    fn server_container(&self) -> Result<Option<Container>> {
        let id = self.output(&[
            "container",
            "ls",
            "-aq",
            "--no-trunc",
            "--filter",
            "name=^/lupine-server$",
        ])?;
        if id.is_empty() {
            return Ok(None);
        }
        let json = self.output(&["container", "inspect", "--format", "{{json .}}", &id])?;
        Ok(Some(
            serde_json::from_str(&json).context("parse Lupine server inspection")?,
        ))
    }

    fn create_server(&self, image_id: &str) -> Result<String> {
        self.output(&["container", "create", "--name", SERVER,
            "--network", NETWORK, "--restart", "always", "--gpus", "all",
            "--publish", "14833:14833",
            "--env", "LD_LIBRARY_PATH=/usr/local/nvidia/lib:/usr/local/nvidia/lib64:/usr/local/cuda/lib64:/opt/rocm/lib",
            image_id])
    }

    fn start_server(&self, id: &str) -> Result<()> {
        self.stream(&["start", id])
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Container {
    id: String,
    image: String,
    state: ContainerState,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerState {
    running: bool,
}

pub fn server(action: ServerAction) -> Result<()> {
    let docker = Docker::default();
    if matches!(action, ServerAction::Down) {
        if let Some(container) = docker.server_container()?.filter(|c| c.state.running) {
            docker.stream(&["stop", &container.id])?;
        }
        return Ok(());
    }
    if matches!(action, ServerAction::Up)
        && let Some(container) = docker.server_container()?
    {
        if !container.state.running {
            docker.start_server(&container.id)?;
        }
        return Ok(());
    }

    let (config, _) = Config::load()?;
    let image = format!("{SERVER_IMAGE}:{}", config.tag);
    if matches!(action, ServerAction::Up) {
        let id = docker.ensure_image(&image)?;
        docker.ensure_network()?;
        return docker.start_server(&docker.create_server(&id)?);
    }

    docker.pull(&image)?;
    let image_id = docker
        .image_id(&image)?
        .context("Lupine server image missing after pull")?;
    if let Some(old) = docker
        .server_container()?
        .filter(|old| old.image != image_id)
    {
        replace_server(&docker, &old, &image_id)?;
    }
    Ok(())
}

fn replace_server(docker: &Docker, old: &Container, image: &str) -> Result<()> {
    docker.ensure_network()?;
    // Retain the old container until its replacement is ready, so failures can be rolled back.
    let backup = format!("{SERVER}-backup-{}", &old.id[..12]);
    docker.stream(&["rename", &old.id, &backup])?;
    let mut replacement = None;
    let result = (|| {
        if old.state.running {
            docker.stream(&["stop", &old.id])?;
        }
        let id = replacement.insert(docker.create_server(image)?);
        if old.state.running {
            docker.start_server(id)?;
        }
        Ok::<_, anyhow::Error>(())
    })();
    if let Err(error) = result {
        let rollback = (|| {
            if let Some(id) = replacement {
                docker.output(&["container", "rm", "-f", &id])?;
            }
            docker.output(&["rename", &old.id, SERVER])?;
            if old.state.running {
                docker.start_server(&old.id)?;
            }
            Ok::<_, anyhow::Error>(())
        })();
        if let Err(rollback) = rollback {
            bail!("{error:#}; could not restore {backup}: {rollback:#}");
        }
        return Err(error);
    }
    docker.output(&["container", "rm", &old.id])?;
    Ok(())
}

pub fn exit_code(status: std::process::ExitStatus) -> std::process::ExitCode {
    use std::process::ExitCode;
    if let Some(code) = status.code() {
        return ExitCode::from(u8::try_from(code).unwrap_or(1));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return ExitCode::from((128 + signal) as u8);
        }
    }
    ExitCode::FAILURE
}
