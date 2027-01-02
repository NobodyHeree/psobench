# psobench

Direct3D 12 pipeline compilation benchmark and crash-isolation harness.

Feed it a folder of HLSL shaders: `psobench` compiles each stage with `dxc` and asks your GPU driver to build the matching Pipeline State Object (PSO) inside an isolated child process per pipeline. If the driver compiler crashes or hangs, only that child process terminates, and `psobench` pinpoints the exact offending shader.

## Features
* **Crash & Hang Isolation**: Runs each `CreateComputePipelineState`, `CreateGraphicsPipelineState`, or mesh shader `CreatePipelineState` call in a separate process, capturing Windows exception codes and faulting driver DLLs (e.g., `amdxc64.dll`).
* **Driver Cache Bypass**: Dynamically salts shader entry points (`main_xxxxxxxx`) via preprocessor macros so every run measures cold driver compilation.
* **Automatic Stage Pairing & Stubs**: Infers root signatures, input layouts, and render target formats directly from DXIL reflection, generating matching pass-through vertex or pixel shaders when needed.
* **Full Shader Model 6.6 Support**: Handles compute (`cs_6_x`), vertex/pixel (`vs_6_x`, `ps_6_x`), amplification (`as_6_x`), and mesh (`ms_6_x`) pipelines.
* **Corpus Importer & Delta Reducer**: `psobench import` preprocesses real-world multi-entry shader trees (`#include`, macros), while `psobench reduce` shrinks failing shaders down to a minimal reproducer (`job.json` + `.hlsl`).

## Quick Start

### Download
Each [release](https://github.com/NobodyHeree/psobench/releases) has `psobench-win64.zip`: `psobench.exe`, the DirectX Shader Compiler DLLs it loads (`dxcompiler.dll`, `dxil.dll`) and their licences. Unzip it anywhere and run `psobench.exe list`. `SHA256SUMS.txt` holds the zip's SHA-256. To build it yourself instead:

### Prerequisites
* Windows 10/11 with Direct3D 12
* Rust toolchain (`x86_64-pc-windows-msvc` or `x86_64-pc-windows-gnu`)
* Microsoft DirectX Shader Compiler (`dxcompiler.dll` / `dxil.dll` placed in `tools\dxc\bin\x64\`)

### Build & Run
```powershell
git clone https://github.com/NobodyHeree/psobench.git
cd psobench

# Download DXC v1.10.2611 into tools\dxc
gh release download v1.10.2611 --repo microsoft/DirectXShaderCompiler --pattern dxc_2026_11_26.zip --dir $env:TEMP
Expand-Archive $env:TEMP\dxc_2026_11_26.zip -DestinationPath tools\dxc

# Build and benchmark sample shaders
cargo build --release
.\target\release\psobench.exe list
.\target\release\psobench.exe run shaders
```

## CLI Commands
* `psobench list` — Lists available DXGI adapters, device IDs, VRAM, and driver versions.
* `psobench run <dir> [--adapter <name|id>] [--timeout <s>] [--sm 6_6] [--validate] [--keep-cache]` — Benchmarks all pipelines in `<dir>` and outputs `psobench-out\rapport.json`.
* `psobench import <src_dir> <dst_dir> [--define K=V] [--include <dir>]` — Preprocesses and splits complex HLSL codebases into standalone pipeline inputs.
* `psobench reduce <shader.hlsl>` — Minimizes a crashing, hanging, or rejected shader into `psobench-out\reduit\`.
