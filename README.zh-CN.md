# remoteGPU-container-toolkit

[English](README.md)

让一台 Linux 机器里的 Docker 容器使用另一台主机上的 NVIDIA GPU。本项目提供命令行工具 `remotegpu-ctk`，用于启动 GPU 服务并注册名为 `remotegpu` 的 Docker runtime。配置完成后，在启动容器时加上 `--runtime remotegpu`，兼容的 CUDA 镜像就可以使用远程 GPU。

你可以在没有 GPU 的工作站上开发 CUDA 应用，在纯 CPU 的 CI runner 上运行 CUDA 测试，也可以让同一台 Docker 主机连接多台 GPU 服务器。业务容器仍在客户端运行，GPU 调用由 [Lupine](https://github.com/lupinemachines/lupine) 通过网络转发。

## 开始之前

下面以两台机器为例。**GPU 主机**提供 GPU 服务，**客户端主机**运行需要使用 GPU 的容器。一台机器也可以同时承担两个角色。

两端都需要 Linux x86_64 和 Docker Engine。GPU 主机还需要安装 NVIDIA 驱动和 NVIDIA Container Toolkit，并为 Docker 配置 GPU 支持。客户端需要 `runc`，注册 runtime 时需要管理员权限。下面的命令以 systemd 管理 Docker 为例。

从 [GitHub Releases](https://github.com/YuxinZhaozyx/remoteGPU-container-toolkit/releases) 下载 Linux x86_64 压缩包，在两端解压出 `remotegpu-ctk`。也可以按[从源码构建](#从源码构建)一节自行编译。

## 1. 在 GPU 主机启动 Lupine

在解压出的可执行文件所在目录执行以下命令，安装工具并启动服务端。

```sh
sudo install -m 755 ./remotegpu-ctk /usr/bin/remotegpu-ctk
sudo remotegpu-ctk server up
```

首次启动时，工具会拉取 Lupine 服务端镜像并启动 `lupine-server` 容器。服务发布在 TCP `14833` 端口。如果客户端位于另一台机器，记下 GPU 主机的 IP 地址或主机名，并确认客户端可以访问该端口。

如果要使用多台 GPU 主机，在每台主机上重复这一步。

## 2. 配置 Docker 客户端

在客户端主机上，进入解压出的可执行文件所在目录，执行以下命令。

```sh
sudo ./remotegpu-ctk client init
sudo systemctl reload docker
sudo remotegpu-ctk configure
```

`client init` 将工具安装到 `/usr/bin/remotegpu-ctk`，并向 Docker 注册 `remotegpu` runtime。进入配置界面后，按 **A** 逐个添加 GPU 主机的地址，格式为 `HOST:14833`，例如 `192.168.1.37:14833`。每行填写一个地址，按**空格**启用或停用。若服务端与客户端位于同一台 Docker 主机，填写 `lupine-server:14833`。

Lupine 镜像默认使用 `cuda-13.3.1-ubuntu24.04` 标签。需要调整时，按 **Tab** 切到镜像标签面板，选择标签或输入自定义标签。客户端和 GPU 主机使用相同的 Lupine 标签，业务镜像的 CUDA 版本应在该标签支持的范围内。按 **F2** 将配置保存到 `/etc/remotegpu-container-toolkit/config.toml`。退出时如果还有未保存的变更，确认界面默认选中“不保存”。

然后在客户端准备 Lupine 库，并检查能否连接到 GPU。

```sh
sudo remotegpu-ctk client update
sudo remotegpu-ctk nvidia-smi
```

`client update` 会拉取 Lupine 客户端镜像，将所需的库和 `nvidia-smi` 导出到 `lupine-lib` Docker 卷，并在需要时创建 `lupine` 网络。看到 GPU 列表后，就可以启动自己的容器。

## 3. 在容器中使用远程 GPU

先在客户端用一个普通的 Ubuntu 容器查询 GPU。

```sh
sudo docker run --rm --runtime remotegpu ubuntu:24.04 nvidia-smi
```

runtime 会把容器接入 `lupine` 网络，挂载 Lupine 库和 `nvidia-smi`，并将配置的 GPU 服务端地址传给容器。运行自己的任务时，沿用同一个 runtime 参数，换成你的 CUDA 镜像和日常使用的启动命令即可。GPU 接入只需指定 `--runtime remotegpu`。

例如，可以在 PyTorch 容器中用远程 GPU 做一次简单计算。

```sh
sudo docker run --rm --runtime remotegpu \
  pytorch/pytorch:2.15.0-cuda13.2-cudnn9-devel \
  python -c 'import torch; print(torch.arange(10, device="cuda").sum().item())'
```

预期输出为 `45`。

## 日常维护

要切换 Lupine 版本，先在 GPU 主机和客户端通过 `sudo remotegpu-ctk configure` 保存新标签。然后在 GPU 主机执行 `sudo remotegpu-ctk server update`，在客户端执行 `sudo remotegpu-ctk client update`。服务端镜像有变化时会替换容器，更新请安排在 GPU 任务结束后。客户端库更新后，重新创建业务容器即可使用新版本。

用 `sudo remotegpu-ctk server down` 停止 GPU 服务，用 `sudo remotegpu-ctk server up` 恢复运行。

如果 Docker 提示缺少 `lupine-lib` 卷或 `lupine` 网络，在客户端重新执行 `sudo remotegpu-ctk client update`。如果查不到 GPU 或连接失败，检查 `configure` 中勾选的地址、服务端容器的状态，以及客户端能否访问 GPU 主机的 TCP `14833` 端口。

## 从源码构建

在 Linux x86_64 上准备好 Rust 和 musl 工具链，然后从仓库根目录执行以下命令。

```sh
rustup target add x86_64-unknown-linux-musl
cargo build --locked --release --target x86_64-unknown-linux-musl
```

可执行文件位于 `target/x86_64-unknown-linux-musl/release/remotegpu-ctk`。将它复制到需要部署的机器，按前面的步骤安装和配置。

## 许可证

[Apache License 2.0](LICENSE)
