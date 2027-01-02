# Changelog

## 0.2.0

The release zip now comes from the `Publication` workflow, built from the tag. Besides `psobench.exe`, `dxcompiler.dll` and `dxil.dll` it holds the licences of the DirectX Shader Compiler (`licenses\DXC-LICENSE-*.txt`) and the README, and `SHA256SUMS.txt` lies beside it.

### Fixed

- **Default card.** Without `--adapter`, psobench took the first hardware card DXGI lists, which can be the integrated chip on a PC that also has a dedicated card. It now takes the hardware card with the most dedicated video memory, and `psobench list` marks it.
- **Software renderer.** Microsoft's Basic Render Driver is known as software even when DXGI lists it without the software flag, as on a machine with no graphics card. It is never taken by default.
- **`--adapter 7900`.** A number of three digits or more that is no rank in the list is searched in the card names, instead of answering "pas de carte numéro 7900".
- **Module behind a crash.** The crash handler walks the stack. A C++ exception raised from `KERNELBASE.dll`, or a corrupted heap noticed in `ntdll.dll`, is blamed on the first caller that is neither Windows nor the C runtime: `dans amdxc64.dll+0x51234, via KERNELBASE.dll+0xC56CA`. Built with the MSVC toolchain, psobench used to report such a crash as `0xC0000409` with no module.
- **Replaying a job.** `psobench --child <job.json>` works after a restart, after a driver install and once the output folder has moved: `job.json` names the card by model as well as by LUID, and its files relative to its own folder. A `job.json` written by 0.1.0 is still read.
- **Overlapping registers.** Two stages that use the same registers for different things (`t0` to `t3` in the vertex shader, `t2` in the pixel shader) each get their own root tables. The pipeline used to be skipped.
- **A `dxcompiler.dll` in the current folder is never loaded.** The compiler is searched where it was named (`--dxc`, `PSOBENCH_DXC`), around the program, then in the Windows SDK. When the current folder holds one that was not used, `run` and `import` say so.

### Added

- `rapport.json` has two more fields per result: `removed_reason`, the code and name of what `GetDeviceRemovedReason` returned for a lost device, and `stack`, the `module+0xOFFSET` frames of a crash.
- A device lost at root signature creation is reported as lost, not as "non tenté".
- `PSOBENCH_SIMULATE` gains `lost`, `throw`, `jump`, `overflow` and `panic`, each also as `-if:TEXT`, to test these paths on the software renderer.

### Changed

- Built with the MSVC toolchain, `psobench.exe` carries the C runtime in itself: it starts on a Windows where the Visual C++ redistributable was never installed.

## 0.1.0

First release.
