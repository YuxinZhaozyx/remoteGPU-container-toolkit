use std::{
    ffi::{OsStr, OsString},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::{
    config::{Config, write_atomic},
    docker::{Docker, NETWORK, VOLUME},
};

mod network;

const LIB: &str = "/opt/lupine/lib";
const CUDA: &str = "/opt/lupine/lib/libcuda.so.1";

pub fn runc_path() -> Result<&'static Path> {
    ["/usr/bin/runc", "/usr/local/bin/runc", "/usr/sbin/runc"]
        .into_iter()
        .map(Path::new)
        .find(|path| path.is_file())
        .context("runc is required in /usr/bin, /usr/local/bin or /usr/sbin")
}

pub fn run(args: Vec<OsString>) -> Result<ExitCode> {
    ensure!(cfg!(target_os = "linux"), "the OCI runtime requires Linux");
    match args.first().and_then(|arg| arg.to_str()) {
        Some("__connect-network") => return network::connect(&args[1..]),
        Some("__await-network") => return network::await_connection(&args[1..]),
        _ => {}
    }
    if let Some(options) = start_options(&args)
        && let Err(error) = prepare_bundle(&options)
    {
        if let Err(log_error) = options.log_error(&error) {
            eprintln!("remotegpu-ctk: writing OCI runtime log: {log_error:#}");
        }
        return Err(error);
    }
    let mut command = Command::new(runc_path()?);
    command.args(args);
    #[cfg(unix)]
    {
        // The shim sees runc's PID, exit status and signals directly.
        use std::os::unix::process::CommandExt;
        Err(command.exec()).context("execute runc")
    }
    #[cfg(not(unix))]
    Ok(crate::docker::exit_code(command.status()?))
}

fn prepare_bundle(options: &StartOptions) -> Result<()> {
    let docker = Docker::local();
    let source = export_path(&docker)?;
    docker
        .output(&["network", "inspect", "--format", "{{.Id}}", NETWORK])
        .context("run sudo remotegpu-ctk client update to prepare the lupine network")?;
    let (mut config, exists) = Config::load()?;
    if !exists {
        config.add_local_default(&docker)?;
    }
    let endpoints = config.endpoints()?;
    let spec_path = options.bundle.join("config.json");
    let original =
        fs::read(&spec_path).with_context(|| format!("read OCI spec {}", spec_path.display()))?;
    let mut spec: Value = serde_json::from_slice(&original).context("parse OCI spec")?;
    inject(&mut spec, &source, &endpoints)?;
    let connection = network::prepare(&mut spec, &options.bundle)?;
    write_atomic(&spec_path, &serde_json::to_vec(&spec)?, 0o600)?;
    connection.start(
        options
            .container_id
            .as_deref()
            .context("missing OCI container ID")?,
    )
}

struct StartOptions {
    bundle: PathBuf,
    container_id: Option<OsString>,
    log: Option<PathBuf>,
    json_log: bool,
}

impl StartOptions {
    fn log_error(&self, error: &anyhow::Error) -> Result<()> {
        let Some(path) = self.log.as_deref() else {
            return Ok(());
        };
        // The containerd shim reads runc's log file when a runtime operation fails.
        let mut log = fs::OpenOptions::new();
        log.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            log.mode(0o600);
        }
        let mut log = log
            .open(path)
            .with_context(|| format!("open {}", path.display()))?;
        if self.json_log {
            writeln!(
                log,
                "{}",
                json!({ "level": "error", "msg": format!("{error:#}") })
            )?;
        } else {
            writeln!(log, "level=error msg={:?}", format!("{error:#}"))?;
        }
        Ok(())
    }
}

fn start_options(args: &[OsString]) -> Option<StartOptions> {
    let mut args = args.iter();
    let mut options = StartOptions {
        bundle: PathBuf::from("."),
        container_id: None,
        log: None,
        json_log: false,
    };
    let command = loop {
        let arg = args.next()?.to_str()?;
        match arg {
            "--log" => options.log = Some(PathBuf::from(args.next()?)),
            "--log-format" => options.json_log = args.next()? == "json",
            _ if let Some(path) = arg.strip_prefix("--log=") => options.log = Some(path.into()),
            _ if let Some(format) = arg.strip_prefix("--log-format=") => {
                options.json_log = format == "json"
            }
            "--root" | "--rootless" | "--criu" => {
                args.next()?;
            }
            "--help" | "-h" | "--version" | "-v" => return None,
            _ if arg.starts_with('-') => {}
            _ => break arg,
        }
    };
    if !matches!(command, "create" | "run" | "restore") {
        return None;
    }
    while let Some(arg) = args.next() {
        if arg == "--" {
            options.container_id = args.next().cloned();
            break;
        }
        match arg.to_str() {
            Some("--help" | "-h") => return None,
            Some("--bundle" | "-b") => options.bundle = PathBuf::from(args.next()?),
            Some(arg) if arg.starts_with("--bundle=") || arg.starts_with("-b=") => {
                options.bundle = PathBuf::from(arg.split_once('=')?.1);
            }
            Some(
                "--console-socket"
                | "--pid-file"
                | "--preserve-fds"
                | "--image-path"
                | "--work-path"
                | "--manage-cgroups-mode"
                | "--empty-ns",
            ) => {
                args.next()?;
            }
            Some(value) if !value.starts_with('-') => {
                options.container_id = Some(arg.clone());
                break;
            }
            _ => {}
        }
    }
    Some(options)
}

fn export_path(docker: &Docker) -> Result<PathBuf> {
    const UPDATE: &str = "run sudo remotegpu-ctk client update to prepare the lupine-lib volume";
    let mountpoint = docker
        .output(&["volume", "inspect", "--format", "{{.Mountpoint}}", VOLUME])
        .context(UPDATE)?;
    let root = Path::new(&mountpoint);
    ensure!(
        root.is_absolute(),
        "Lupine volume requires a local Docker mountpoint"
    );
    let export = fs::read_link(root.join("current")).context(UPDATE)?;
    let generation = export
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or_default();
    ensure!(
        export == Path::new(generation)
            && generation
                .strip_prefix("export.")
                .is_some_and(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())),
        "invalid Lupine export directory"
    );
    let source = root.join(export);
    ensure!(
        source.join("lib/libcuda.so.1").is_file() && source.join("bin/nvidia-smi").is_file(),
        "incomplete Lupine export in {}",
        source.display()
    );
    Ok(source)
}

fn inject(spec: &mut Value, source: &Path, endpoints: &str) -> Result<()> {
    let spec = spec.as_object_mut().context("OCI spec must be an object")?;
    let process = spec
        .get_mut("process")
        .and_then(Value::as_object_mut)
        .context("OCI spec must contain a process")?;
    let env = process
        .entry("env")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .context("OCI process.env must be an array")?;
    prepend_env(env, "LD_PRELOAD", CUDA, |old| {
        old.split([':', ' ', '\t']).any(|entry| entry == CUDA)
    });
    prepend_env(env, "LD_LIBRARY_PATH", LIB, |old| {
        old.split(':').next() == Some(LIB)
    });
    set_env(env, "LUPINE_SERVER", endpoints);
    let mounts = spec
        .entry("mounts")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .context("OCI mounts must be an array")?;
    add_mount(mounts, source, "/opt/lupine")?;
    add_mount(
        mounts,
        &source.join("bin/nvidia-smi"),
        "/usr/bin/nvidia-smi",
    )?;
    Ok(())
}

fn env_value<'a>(entry: &'a Value, name: &str) -> Option<&'a str> {
    let (key, value) = entry.as_str()?.split_once('=')?;
    (key == name).then_some(value)
}

fn set_env(env: &mut Vec<Value>, key: &str, value: &str) {
    env.retain(|entry| env_value(entry, key).is_none());
    env.push(json!(format!("{key}={value}")));
}

fn prepend_env(
    env: &mut Vec<Value>,
    key: &str,
    value: &str,
    already_set: impl FnOnce(&str) -> bool,
) {
    let old = env
        .iter()
        .find_map(|entry| env_value(entry, key))
        .unwrap_or("");
    let combined = if already_set(old) {
        old.to_owned()
    } else if old.is_empty() {
        value.to_owned()
    } else {
        format!("{value}:{old}")
    };
    set_env(env, key, &combined);
}

fn add_mount(mounts: &mut Vec<Value>, source: &Path, destination: &str) -> Result<()> {
    let source = source.to_str().context("Lupine mountpoint must be UTF-8")?;
    let mount = json!({"type": "bind", "source": source, "destination": destination,
        "options": ["bind", "ro", "nosuid", "nodev"]});
    if let Some(existing) = mounts
        .iter()
        .find(|entry| entry["destination"] == destination)
    {
        ensure!(
            *existing == mount,
            "OCI mount conflicts with Lupine injection at {destination}"
        );
    } else {
        // OCI mounts are ordered. A nested mount must follow its parent.
        let index = mounts
            .iter()
            .position(|entry| {
                entry["destination"].as_str().is_some_and(|path| {
                    path.strip_prefix(destination)
                        .is_some_and(|suffix| suffix.starts_with('/'))
                })
            })
            .unwrap_or(mounts.len());
        mounts.insert(index, mount);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_containerd_create_and_ignores_exec() {
        let args = |values: &[&str]| values.iter().map(OsString::from).collect::<Vec<_>>();
        let options = start_options(&args(&[
            "--root",
            "/run/runc",
            "--log=/bundle/log.json",
            "--log-format=json",
            "create",
            "--bundle",
            "/bundle",
            "--pid-file",
            "/pid",
            "id",
        ]))
        .unwrap();
        assert_eq!(options.bundle, Path::new("/bundle"));
        assert_eq!(options.container_id.as_deref(), Some(OsStr::new("id")));
        assert_eq!(options.log.as_deref(), Some(Path::new("/bundle/log.json")));
        assert!(options.json_log);
        assert!(start_options(&args(&["exec", "id", "create"])).is_none());
        assert!(start_options(&args(&["create", "--help"])).is_none());
    }

    #[test]
    fn injects_once_and_preserves_image_environment() {
        let mut spec = json!({"process": {"env": ["FOO=bar", "LD_PRELOAD=other.so",
            "LD_LIBRARY_PATH=/image/lib"]}, "mounts": [{"destination": "/proc"}]});
        let source = Path::new("/var/lib/docker/volumes/lupine-lib/_data/export.test");
        inject(&mut spec, source, "gpu:14833").unwrap();
        inject(&mut spec, source, "gpu:14833").unwrap();
        let env = &spec["process"]["env"];
        assert_eq!(
            *env,
            json!([
                "FOO=bar",
                "LD_PRELOAD=/opt/lupine/lib/libcuda.so.1:other.so",
                "LD_LIBRARY_PATH=/opt/lupine/lib:/image/lib",
                "LUPINE_SERVER=gpu:14833"
            ])
        );
        assert_eq!(spec["mounts"].as_array().unwrap().len(), 3);
    }
}
