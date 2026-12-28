# remoteGPU-container-toolkit

[简体中文](README.zh-CN.md)

Run CUDA workloads in Docker on a Linux machine using NVIDIA GPUs on another host. The toolkit ships as `remotegpu-ctk`, a command-line tool that launches the GPU service and registers a Docker runtime named `remotegpu`. Once configured, add `--runtime remotegpu` to your Docker command to give a compatible CUDA image access to the remote GPUs.

Use it to develop on a CPU-only workstation against a GPU server, run CUDA tests from a CPU-only CI runner, or point a Docker host at several GPU servers. The workload container runs on the Docker client host, and [Lupine](https://github.com/lupinemachines/lupine) forwards GPU calls over the network.

## Before you start

The **GPU host** serves the GPUs, and the **client host** runs the workload containers. One machine can also serve both roles.

Both hosts need Linux x86_64 and Docker Engine. The GPU host needs an NVIDIA driver and NVIDIA Container Toolkit configured for Docker. The client host needs `runc` and administrator access to register the runtime. The commands below assume Docker runs as a systemd service.

Download the Linux x86_64 archive from [GitHub Releases](https://github.com/YuxinZhaozyx/remoteGPU-container-toolkit/releases) and extract `remotegpu-ctk` on both hosts. To build the executable from a checkout, see [Build from source](#build-from-source).

## 1. Start Lupine on the GPU host

From the directory containing the extracted executable, install the tool and start the server.

```sh
sudo install -m 755 ./remotegpu-ctk /usr/bin/remotegpu-ctk
sudo remotegpu-ctk server up
```

On the first run, the tool pulls the Lupine server image and starts the `lupine-server` container. The service publishes TCP port `14833`. For a separate client host, note the GPU host's IP address or hostname and make sure the client can reach that port.

Repeat this step on each GPU host you want to use.

## 2. Set up the Docker client

On the client host, run the following from the directory containing the executable.

```sh
sudo ./remotegpu-ctk client init
sudo systemctl reload docker
sudo remotegpu-ctk configure
```

`client init` installs the executable to `/usr/bin/remotegpu-ctk` and registers the `remotegpu` runtime in Docker. In the configuration screen, press **A** to add each GPU host as `HOST:14833`, for example `192.168.1.37:14833`. Enter one address per row and use **Space** to enable or disable it. If the GPU server and client share a Docker host, use `lupine-server:14833`.

The default Lupine image tag is `cuda-13.3.1-ubuntu24.04`. To change it, use **Tab** to switch to the tag pane and pick a tag or enter a custom one. Use the same Lupine tag on the client and GPU hosts, and choose a workload image with a CUDA version supported by that tag. Press **F2** to save to `/etc/remotegpu-container-toolkit/config.toml`. If you quit with unsaved changes, the confirmation defaults to **Don't save**.

Next, prepare the Lupine libraries on the client and check the connection.

```sh
sudo remotegpu-ctk client update
sudo remotegpu-ctk nvidia-smi
```

`client update` pulls the Lupine client image, exports its libraries and `nvidia-smi` to the `lupine-lib` Docker volume, and creates the `lupine` network if needed. Once the command lists a GPU, you can start a workload container.

## 3. Run a Docker workload

Start with a GPU query from an ordinary Ubuntu container on the client host.

```sh
sudo docker run --rm --runtime remotegpu ubuntu:24.04 nvidia-smi
```

The runtime attaches the container to the `lupine` network, mounts the Lupine libraries and `nvidia-smi`, and sets the environment for the configured GPU endpoints. For your own workload, use the same runtime flag with your CUDA image and its usual command. Use `--runtime remotegpu` alone for GPU access.

For example, this PyTorch container runs a small calculation on the remote GPU.

```sh
sudo docker run --rm --runtime remotegpu \
  pytorch/pytorch:2.15.0-cuda13.2-cudnn9-devel \
  python -c 'import torch; print(torch.arange(10, device="cuda").sum().item())'
```

The expected result is `45`.

## Keep the installation up to date

When changing Lupine tags, save the new tag with `sudo remotegpu-ctk configure` on the GPU hosts and client first. Then run `sudo remotegpu-ctk server update` on the GPU hosts and `sudo remotegpu-ctk client update` on the client. A server image change replaces the existing server container, so schedule that update around running workloads. Recreate workload containers to pick up the updated client libraries.

To stop a GPU service, run `sudo remotegpu-ctk server down`. Bring it back with `sudo remotegpu-ctk server up`.

If Docker reports a missing `lupine-lib` volume or `lupine` network, rerun `sudo remotegpu-ctk client update` on the client. If the GPU list is empty or the connection fails, check the enabled addresses in `configure`, the server container's status, and whether the client can reach TCP port `14833` on the GPU host.

## Build from source

On Linux x86_64, with Rust installed and a musl toolchain available, run the following from the repository root.

```sh
rustup target add x86_64-unknown-linux-musl
cargo build --locked --release --target x86_64-unknown-linux-musl
```

The executable is at `target/x86_64-unknown-linux-musl/release/remotegpu-ctk`. Copy it to the deployment hosts and follow the same setup steps above.

## License

[Apache License 2.0](LICENSE)
