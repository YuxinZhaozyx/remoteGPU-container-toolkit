use std::{
    ffi::OsString,
    fs, io,
    path::Path,
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::{
    config::{Config, write_atomic},
    docker::{self, CLIENT_IMAGE, Docker, NETWORK, VOLUME},
};

const BINARY: &str = "/usr/bin/remotegpu-ctk";
const DAEMON_CONFIG: &str = "/etc/docker/daemon.json";

pub fn init() -> Result<()> {
    ensure!(cfg!(target_os = "linux"), "client init requires Linux");
    crate::runtime::runc_path()?;
    let daemon_path = Path::new(DAEMON_CONFIG);
    let daemon_config = match fs::read(daemon_path) {
        Ok(bytes) => serde_json::from_slice(&bytes).context("invalid Docker daemon.json")?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => json!({}),
        Err(error) => return Err(error).context("read Docker daemon.json"),
    };
    let mut bytes = serde_json::to_vec_pretty(&register_runtime(daemon_config)?)?;
    bytes.push(b'\n');

    let current_exe = std::env::current_exe()?;
    let binary_path = Path::new(BINARY);
    let already_installed = current_exe == binary_path;
    if !already_installed {
        write_atomic(binary_path, &fs::read(&current_exe)?, 0o755)?;
    }
    fs::create_dir_all(daemon_path.parent().expect("absolute daemon config path"))?;
    write_atomic(daemon_path, &bytes, daemon_mode(daemon_path)?)?;

    if already_installed {
        println!("remotegpu-ctk is installed at {BINARY}.");
    } else {
        println!(
            "Copied remotegpu-ctk to {BINARY}. You can delete {}.",
            current_exe.display()
        );
    }
    println!(
        "Reload Docker (sudo systemctl reload docker) and run sudo remotegpu-ctk client update."
    );
    println!("Start containers with docker run --runtime remotegpu IMAGE COMMAND.");
    Ok(())
}

fn daemon_mode(path: &Path) -> Result<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match fs::metadata(path) {
            Ok(metadata) => Ok(metadata.permissions().mode()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0o644),
            Err(error) => Err(error).context("read Docker daemon.json permissions"),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(0o644)
    }
}

fn register_runtime(mut config: Value) -> Result<Value> {
    let object = config
        .as_object_mut()
        .context("daemon.json must contain a JSON object")?;
    let runtimes = object.entry("runtimes").or_insert_with(|| json!({}));
    runtimes
        .as_object_mut()
        .context("daemon.json runtimes must be a JSON object")?
        .insert(
            "remotegpu".into(),
            json!({"path": BINARY, "runtimeArgs": ["runtime"]}),
        );
    Ok(config)
}

// Export under a versioned directory and publish it with a single symlink rename.
// Existing containers keep their original bind mounts while a new export is copied.
const EXPORT: &str = r#"
umask 022
cd /export
if [ ! -d "$1" ]; then
    stage=$(mktemp -d .stage.XXXXXXXX)
    trap 'rm -rf -- "$stage"' EXIT
    mkdir "$stage/bin"
    cp -rL /opt/lupine/lib "$stage/lib"
    cp -L /usr/lib/x86_64-linux-gnu/libssl.so* /usr/lib/x86_64-linux-gnu/libcrypto.so* /usr/lib/x86_64-linux-gnu/libnghttp2.so* "$stage/lib/"
    cp /usr/bin/nvidia-smi "$stage/bin/nvidia-smi"
    test -r "$stage/lib/libcuda.so.1"
    chmod 755 "$stage"
    if ! mv -T "$stage" "$1"; then
        test -d "$1"
    fi
fi
linkdir=$(mktemp -d .link.XXXXXXXX)
trap 'rm -rf -- "${stage:-}" "$linkdir"' EXIT
ln -s "$1" "$linkdir/current"
mv -Tf "$linkdir/current" current
"#;

pub fn update() -> Result<()> {
    let docker = Docker::default();
    let (config, _) = Config::load()?;
    let image = format!("{CLIENT_IMAGE}:{}", config.tag);
    docker.pull(&image)?;
    let id = docker
        .image_id(&image)?
        .context("Lupine client image missing after pull")?;
    let digest = id
        .strip_prefix("sha256:")
        .context("unexpected Docker image ID")?;
    ensure!(
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid Docker image digest"
    );
    docker.ensure_network()?;
    docker.output(&["volume", "create", VOLUME])?;
    docker.stream(&[
        "run",
        "--rm",
        "--network",
        "none",
        "--runtime",
        "runc",
        "--mount",
        "type=volume,src=lupine-lib,dst=/export,volume-nocopy",
        "--entrypoint",
        "/bin/sh",
        &id,
        "-ec",
        EXPORT,
        "export-lupine",
        &format!("export.{digest}"),
    ])?;
    println!("Lupine libraries are ready in the {VOLUME} volume.");
    Ok(())
}

pub fn nvidia_smi(args: Vec<OsString>) -> Result<ExitCode> {
    let docker = Docker::default();
    let (mut config, exists) = Config::load()?;
    if !exists {
        config.add_local_default(&docker)?;
    }
    let endpoints = config.endpoints()?;
    let image = docker.ensure_image(&format!("{CLIENT_IMAGE}:{}", config.tag))?;
    docker.ensure_network()?;
    let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let status = docker
        .command()
        .args([
            "run",
            "--rm",
            "--runtime",
            "runc",
            "--network",
            NETWORK,
            "--name",
            &format!("lupine-client-{time}"),
            "--env",
            &format!("LUPINE_SERVER={endpoints}"),
            "--entrypoint",
            "/usr/bin/nvidia-smi",
            &image,
        ])
        .args(args)
        .status()
        .context("run Lupine nvidia-smi")?;
    Ok(docker::exit_code(status))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_existing_docker_settings_when_registering_runtime() {
        let original = json!({"data-root": "/storage", "runtimes": {"nvidia": {"path": "nvidia-container-runtime"}}});
        let configured = register_runtime(original.clone()).unwrap();
        assert_eq!(configured["data-root"], original["data-root"]);
        assert_eq!(
            configured["runtimes"]["nvidia"],
            original["runtimes"]["nvidia"]
        );
        assert_eq!(
            configured["runtimes"]["remotegpu"],
            json!({
                "path": "/usr/bin/remotegpu-ctk", "runtimeArgs": ["runtime"]
            })
        );
    }
}
