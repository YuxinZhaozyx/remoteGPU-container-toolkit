use std::{
    ffi::OsString,
    fs,
    path::Path,
    process::{Command, ExitCode, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tempfile::NamedTempFile;

use crate::docker::{Docker, NETWORK};

use super::add_mount;

const INIT: &str = "/run/remotegpu-ctk/init";
const STATUS: &str = "/run/remotegpu-ctk/network-status";
const TIMEOUT: Duration = Duration::from_secs(30);

pub struct Connection {
    status: NamedTempFile,
}

pub fn prepare(spec: &mut Value, bundle: &Path) -> Result<Connection> {
    let status = tempfile::Builder::new()
        .prefix("remotegpu-network-")
        .tempfile_in(bundle.canonicalize()?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        status
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))?;
    }
    let args = spec["process"]["args"]
        .as_array_mut()
        .context("OCI process.args must be an array")?;
    ensure!(!args.is_empty(), "OCI process.args must specify a command");
    args.splice(
        0..0,
        [json!(INIT), json!("runtime"), json!("__await-network")],
    );
    let mounts = spec["mounts"]
        .as_array_mut()
        .context("OCI mounts must be an array")?;
    add_mount(mounts, &std::env::current_exe()?, INIT)?;
    add_mount(mounts, status.path(), STATUS)?;
    Ok(Connection { status })
}

impl Connection {
    pub fn start(self, container_id: &std::ffi::OsStr) -> Result<()> {
        let child = Command::new(std::env::current_exe()?)
            .args(["runtime", "__connect-network"])
            .arg(container_id)
            .stdin(Stdio::null())
            .stdout(self.status.reopen()?)
            .stderr(Stdio::null())
            .spawn()
            .context("start Lupine network attachment")?;
        // The shim owns the bundle directory. Keep the file until it removes the bundle.
        if let Err(error) = self.status.keep() {
            let mut child = child;
            let _ = child.kill();
            let _ = child.wait();
            return Err(error).context("keep Lupine network status file");
        }
        Ok(())
    }
}

pub fn connect(args: &[OsString]) -> Result<ExitCode> {
    let [id] = args else {
        bail!("missing Docker container ID")
    };
    let id = id.to_str().context("invalid Docker container ID")?;
    let docker = Docker::local();
    // Docker holds the container lock while runc creates and starts the task. This
    // worker can wait for that lock while the container's init waits for the result.
    let result = docker.output(&["network", "connect", "--", NETWORK, id]);
    let status = match result {
        Ok(_) => None,
        Err(_) if already_connected(&docker, id) => None,
        Err(error) => Some(format!("{error:#}")),
    };
    println!("{}", serde_json::to_string(&status)?);
    Ok(ExitCode::SUCCESS)
}

fn already_connected(docker: &Docker, id: &str) -> bool {
    docker
        .output(&[
            "network",
            "inspect",
            "--format",
            "{{json .Containers}}",
            NETWORK,
        ])
        .ok()
        .and_then(|json| serde_json::from_str::<Value>(&json).ok())
        .is_some_and(|containers| containers.get(id).is_some())
}

pub fn await_connection(args: &[OsString]) -> Result<ExitCode> {
    let Some((executable, args)) = args.split_first() else {
        bail!("missing OCI process command");
    };
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let status = fs::read_to_string(STATUS).context("read Lupine network status")?;
        if let Some(status) = status.strip_suffix('\n') {
            if let Some(error) = serde_json::from_str::<Option<String>>(status)? {
                bail!("could not join the {NETWORK} network: {error}");
            }
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "timed out joining the {NETWORK} network"
        );
        thread::sleep(Duration::from_millis(25));
    }

    let mut command = Command::new(executable);
    command.args(args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec()).context("execute container process")
    }
    #[cfg(not(unix))]
    Ok(crate::docker::exit_code(command.status()?))
}
