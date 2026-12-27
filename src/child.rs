//! Le processus enfant : il crée un seul pipeline, sur la carte demandée, puis s'arrête.
//!
//! C'est ici que le compilateur du pilote travaille. S'il plante ou se bloque, seul ce
//! processus est perdu, et le parent sait quel pipeline en est la cause.

use std::ffi::CString;
use std::fmt::Write as _;
use std::fs;
use std::mem::ManuallyDrop;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use windows::core::{Interface, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Storage::FileSystem::WriteFile;
use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
use windows::Win32::System::Diagnostics::Debug::*;
use windows::Win32::System::LibraryLoader::*;

use crate::job::{ChildStatus, Job, Kind, Outcome};

/// Début de la ligne que l'enfant écrit sur sa sortie d'erreur quand il plante.
pub const CRASH_TAG: &str = "PSOBENCH-CRASH";

pub fn main(job_path: Option<&String>) -> ExitCode {
    // SAFETY: réglages du processus, faits avant tout autre fil d'exécution.
    unsafe {
        // Pas de fenêtre « ce programme a cessé de fonctionner » : le parent attend un code de sortie.
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
        SetUnhandledExceptionFilter(Some(on_crash));
    }
    let outcome = job_path
        .ok_or_else(|| "chemin du travail manquant".to_string())
        .and_then(|path| load(path))
        .and_then(|job| build(&job))
        .unwrap_or_else(|message| Outcome { status: ChildStatus::Setup, message: Some(message), ..Default::default() });
    println!("{}", serde_json::to_string(&outcome).unwrap_or_default());
    ExitCode::SUCCESS
}

fn load(path: &str) -> Result<Job, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{path} : {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("{path} : {e}"))
}

/// Tampon sur la pile : le gestionnaire de plantage n'alloue rien.
struct StackText {
    bytes: [u8; 512],
    len: usize,
}

impl std::fmt::Write for StackText {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        let n = text.len().min(self.bytes.len() - self.len);
        self.bytes[self.len..self.len + n].copy_from_slice(&text.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

/// Écrit le code de l'exception et le module fautif, puis laisse Windows terminer le processus.
unsafe extern "system" fn on_crash(info: *const EXCEPTION_POINTERS) -> i32 {
    let mut text = StackText { bytes: [0; 512], len: 0 };
    if !info.is_null() && !(*info).ExceptionRecord.is_null() {
        let record = &*(*info).ExceptionRecord;
        let address = record.ExceptionAddress as usize;
        let mut module = HMODULE::default();
        let mut path = [0u16; 260];
        let (mut len, mut base) = (0usize, 0usize);
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        if GetModuleHandleExW(flags, PCWSTR(address as *const u16), &mut module).is_ok() {
            base = module.0 as usize;
            len = (GetModuleFileNameW(Some(module), &mut path) as usize).min(path.len());
        }
        let start = path[..len].iter().rposition(|&c| c == b'\\' as u16).map_or(0, |i| i + 1);
        let _ = write!(text, "{CRASH_TAG} code=0x{:08X} module=", record.ExceptionCode.0 as u32);
        if start == len {
            let _ = text.write_str("?");
        }
        for &c in &path[start..len] {
            let _ = text.write_char(if c < 128 && c != b' ' as u16 { c as u8 as char } else { '_' });
        }
        let _ = writeln!(text, " offset=0x{:X}", address.wrapping_sub(base));
    }
    if let Ok(handle) = GetStdHandle(STD_ERROR_HANDLE) {
        let _ = WriteFile(handle, Some(&text.bytes[..text.len]), None, None);
    }
    1 // EXCEPTION_EXECUTE_HANDLER : le code de sortie du processus sera celui de l'exception.
}

fn read(path: &Option<PathBuf>) -> Result<Vec<u8>, String> {
    match path {
        Some(path) => fs::read(path).map_err(|e| format!("{} : {e}", path.display())),
        None => Ok(Vec::new()),
    }
}

fn bytecode(bytes: &[u8]) -> D3D12_SHADER_BYTECODE {
    if bytes.is_empty() {
        return D3D12_SHADER_BYTECODE::default();
    }
    D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() }
}

fn build(job: &Job) -> Result<Outcome, String> {
    // SAFETY: appels Direct3D 12 ; chaque pointeur passé désigne une donnée locale encore vivante.
    unsafe {
        let mut validated = false;
        if job.validate {
            let mut debug: Option<ID3D12Debug> = None;
            if D3D12GetDebugInterface(&mut debug).is_ok() {
                if let Some(debug) = debug {
                    debug.EnableDebugLayer();
                    validated = true;
                }
            }
        }

        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(|e| format!("DXGI : {e}"))?;
        let adapter: IDXGIAdapter1 =
            factory.EnumAdapterByLuid(LUID { LowPart: job.luid_low, HighPart: job.luid_high }).map_err(|e| format!("carte introuvable : {e}"))?;
        let mut device: Option<ID3D12Device2> = None;
        D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(|e| format!("création du périphérique : {e}"))?;
        let device = device.ok_or("création du périphérique : aucun résultat")?;

        // Une simple demande : les shaders de ce test ne servent qu'une fois, autant ne pas les
        // ranger dans les caches. Le pilote reste libre de l'ignorer, et celui d'AMD garde le
        // sien : ce qui garantit une vraie compilation, c'est le suffixe du point d'entrée.
        if job.disable_cache {
            if let Ok(device9) = device.cast::<ID3D12Device9>() {
                let kinds = D3D12_SHADER_CACHE_KIND_FLAG_IMPLICIT_D3D_CACHE_FOR_DRIVER
                    | D3D12_SHADER_CACHE_KIND_FLAG_IMPLICIT_D3D_CONVERSIONS
                    | D3D12_SHADER_CACHE_KIND_FLAG_IMPLICIT_DRIVER_MANAGED;
                let _ = device9.ShaderCacheControl(kinds, D3D12_SHADER_CACHE_CONTROL_FLAG_DISABLE);
            }
        }

        // Pour vérifier le banc lui-même : l'enfant imite un pilote qui plante, qui se bloque ou
        // qui perd la carte.
        let simulated = std::env::var(crate::runner::Simulation::VARIABLE).ok();
        match simulated.as_deref() {
            Some("crash") => std::ptr::write_volatile(8usize as *mut u32, 1),
            Some("hang") => loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
            },
            _ => {}
        }

        let root_bytes = fs::read(&job.root_signature).map_err(|e| format!("{} : {e}", job.root_signature.display()))?;
        let root: ID3D12RootSignature = match device.CreateRootSignature(0, &root_bytes) {
            Ok(root) => root,
            Err(error) => {
                // Une carte perdue avant le pipeline reste une carte perdue, pas un essai manqué.
                let Some(reason) = removed_reason(&device) else {
                    return Err(format!("signature racine : {error}"));
                };
                return Ok(Outcome {
                    status: ChildStatus::Lost,
                    hresult: Some(error.code().0 as u32),
                    removed_reason: Some(reason),
                    message: Some(format!("à la création de la signature racine : {}", error.message())),
                    validated,
                    ..Default::default()
                });
            }
        };

        // La carte perdue, elle, s'imite au moment du pipeline : Direct3D déclare perdu le
        // périphérique de ce processus, et rien n'est demandé au pilote.
        if simulated.as_deref() == Some("lost") {
            device.cast::<ID3D12Device5>().map_err(|e| format!("simulation d'une carte perdue : {e}"))?.RemoveDevice();
        }

        let (result, ms) = match job.kind {
            Kind::Compute => compute(&device, &root, job)?,
            Kind::Graphics => graphics(&device, &root, job)?,
            Kind::Mesh => mesh(&device, &root, job)?,
        };

        let mut outcome = Outcome { status: ChildStatus::Ok, ms, validated, ..Default::default() };
        if let Err(error) = result {
            // Une carte perdue le dit ici, et dit pourquoi : bloquée, réinitialisée, erreur
            // interne du pilote. L'appel raté, lui, ne rend le plus souvent que « carte retirée ».
            let removed = removed_reason(&device);
            let mut message = messages(&device);
            if message.is_empty() {
                message = error.message().to_string();
            }
            outcome.status = if removed.is_some() { ChildStatus::Lost } else { ChildStatus::Refused };
            outcome.hresult = Some(error.code().0 as u32);
            outcome.removed_reason = removed;
            outcome.message = Some(message);
        }
        Ok(outcome)
    }
}

/// Pourquoi la carte est perdue, d'après Direct3D. `None` : elle ne l'est pas.
unsafe fn removed_reason(device: &ID3D12Device2) -> Option<u32> {
    device.GetDeviceRemovedReason().err().map(|reason| reason.code().0 as u32)
}

type Created = (windows::core::Result<ID3D12PipelineState>, f64);

unsafe fn compute(device: &ID3D12Device2, root: &ID3D12RootSignature, job: &Job) -> Result<Created, String> {
    let cs = read(&job.cs)?;
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature: ManuallyDrop::new(Some(root.clone())), CS: bytecode(&cs), ..Default::default() };
    let start = Instant::now();
    let result = device.CreateComputePipelineState(&desc);
    Ok((result, start.elapsed().as_secs_f64() * 1000.0))
}

unsafe fn graphics(device: &ID3D12Device2, root: &ID3D12RootSignature, job: &Job) -> Result<Created, String> {
    let vs = read(&job.vs)?;
    let ps = read(&job.ps)?;
    let names: Vec<CString> = job.input_layout.iter().map(|e| CString::new(e.semantic.as_str()).unwrap_or_default()).collect();
    let elements: Vec<D3D12_INPUT_ELEMENT_DESC> = job
        .input_layout
        .iter()
        .zip(&names)
        .map(|(element, name)| D3D12_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(name.as_ptr().cast()),
            SemanticIndex: element.index,
            Format: DXGI_FORMAT(element.format as i32),
            InputSlot: 0,
            AlignedByteOffset: D3D12_APPEND_ALIGNED_ELEMENT,
            InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        })
        .collect();

    let state = State::of(job);
    let layout = match elements.len() {
        0 => D3D12_INPUT_LAYOUT_DESC::default(),
        count => D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: elements.as_ptr(), NumElements: count as u32 },
    };
    let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
        pRootSignature: ManuallyDrop::new(Some(root.clone())),
        VS: bytecode(&vs),
        PS: bytecode(&ps),
        BlendState: state.blend,
        SampleMask: state.sample_mask,
        RasterizerState: state.rasterizer,
        DepthStencilState: state.depth,
        InputLayout: layout,
        PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
        NumRenderTargets: state.targets.NumRenderTargets,
        RTVFormats: state.targets.RTFormats,
        DSVFormat: state.depth_format,
        SampleDesc: state.samples,
        ..Default::default()
    };

    let start = Instant::now();
    let result = device.CreateGraphicsPipelineState(&desc);
    Ok((result, start.elapsed().as_secs_f64() * 1000.0))
}

/// Ce qu'un pipeline dessine avec, en dehors de ses shaders.
///
/// Un état ordinaire : pas de mélange, pas de pochoir, profondeur active. Seuls les shaders comptent ici.
struct State {
    blend: D3D12_BLEND_DESC,
    sample_mask: u32,
    rasterizer: D3D12_RASTERIZER_DESC,
    depth: D3D12_DEPTH_STENCIL_DESC,
    targets: D3D12_RT_FORMAT_ARRAY,
    depth_format: DXGI_FORMAT,
    samples: DXGI_SAMPLE_DESC,
}

impl State {
    fn of(job: &Job) -> State {
        let target = D3D12_RENDER_TARGET_BLEND_DESC {
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_ZERO,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_ZERO,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let stencil = D3D12_DEPTH_STENCILOP_DESC {
            StencilFailOp: D3D12_STENCIL_OP_KEEP,
            StencilDepthFailOp: D3D12_STENCIL_OP_KEEP,
            StencilPassOp: D3D12_STENCIL_OP_KEEP,
            StencilFunc: D3D12_COMPARISON_FUNC_ALWAYS,
        };
        let mut formats = [DXGI_FORMAT_UNKNOWN; 8];
        for (slot, format) in formats.iter_mut().zip(&job.rt_formats) {
            *slot = DXGI_FORMAT(*format as i32);
        }
        State {
            blend: D3D12_BLEND_DESC { RenderTarget: [target; 8], ..Default::default() },
            sample_mask: u32::MAX,
            rasterizer: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            depth: D3D12_DEPTH_STENCIL_DESC {
                DepthEnable: true.into(),
                DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                DepthFunc: D3D12_COMPARISON_FUNC_LESS_EQUAL,
                FrontFace: stencil,
                BackFace: stencil,
                ..Default::default()
            },
            targets: D3D12_RT_FORMAT_ARRAY { RTFormats: formats, NumRenderTargets: job.rt_formats.len().min(8) as u32 },
            depth_format: DXGI_FORMAT_D32_FLOAT,
            samples: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        }
    }
}

/// Un flux de sous-objets, la seule description qu'un pipeline de maillage accepte.
///
/// Chaque sous-objet commence par son type, sur une frontière de pointeur, et sa valeur suit à
/// son propre alignement : la disposition des `CD3DX12_PIPELINE_STATE_STREAM_*` de d3dx12.h.
#[derive(Default)]
struct Stream {
    /// Des mots de 64 bits, pour l'alignement.
    words: Vec<u64>,
    bytes: usize,
}

impl Stream {
    fn push<T: Copy>(&mut self, kind: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, value: T) {
        let word = size_of::<u64>();
        assert!(align_of::<T>() <= word, "un sous-objet ne s'aligne pas au-delà d'un pointeur");
        let at = (self.bytes + size_of_val(&kind)).next_multiple_of(align_of::<T>());
        let end = (at + size_of::<T>()).next_multiple_of(word);
        self.words.resize(end / word, 0);
        let base = self.words.as_mut_ptr().cast::<u8>();
        // SAFETY: `base` couvre `end` octets, alignés sur 8 ; `self.bytes` et `at` y tombent sur
        // des adresses alignées pour ce qu'on y écrit.
        unsafe {
            base.add(self.bytes).cast::<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE>().write(kind);
            base.add(at).cast::<T>().write(value);
        }
        self.bytes = end;
    }
}

unsafe fn mesh(device: &ID3D12Device2, root: &ID3D12RootSignature, job: &Job) -> Result<Created, String> {
    let mut support = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
    let asked = device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS7, (&raw mut support).cast(), size_of_val(&support) as u32);
    if asked.is_err() || support.MeshShaderTier == D3D12_MESH_SHADER_TIER_NOT_SUPPORTED {
        return Err("cette carte ne prend pas en charge les mesh shaders".into());
    }

    let amp = read(&job.amp)?;
    let ms = read(&job.ms)?;
    let ps = read(&job.ps)?;
    let state = State::of(job);
    let mut stream = Stream::default();
    // Le pointeur est emprunté : `root` vit jusqu'au bout de l'appel.
    stream.push(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw());
    if !amp.is_empty() {
        stream.push(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_AS, bytecode(&amp));
    }
    stream.push(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, bytecode(&ms));
    if !ps.is_empty() {
        stream.push(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, bytecode(&ps));
    }
    stream.push(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, state.blend);
    stream.push(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, state.sample_mask);
    stream.push(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, state.rasterizer);
    stream.push(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, state.depth);
    stream.push(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, state.targets);
    stream.push(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, state.depth_format);
    stream.push(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, state.samples);
    let desc = D3D12_PIPELINE_STATE_STREAM_DESC { SizeInBytes: stream.bytes, pPipelineStateSubobjectStream: stream.words.as_mut_ptr().cast() };

    let start = Instant::now();
    let result = device.CreatePipelineState(&desc);
    Ok((result, start.elapsed().as_secs_f64() * 1000.0))
}

/// Les messages de la couche de débogage, quand `--validate` l'a activée.
unsafe fn messages(device: &ID3D12Device2) -> String {
    let Ok(queue) = device.cast::<ID3D12InfoQueue>() else {
        return String::new();
    };
    let mut lines: Vec<String> = Vec::new();
    for index in 0..queue.GetNumStoredMessages().min(6) {
        let mut size = 0usize;
        let _ = queue.GetMessage(index, None, &mut size);
        if size == 0 {
            continue;
        }
        // Des u64 pour l'alignement de D3D12_MESSAGE.
        let mut storage = vec![0u64; size.div_ceil(8)];
        let message = storage.as_mut_ptr().cast::<D3D12_MESSAGE>();
        if queue.GetMessage(index, Some(message), &mut size).is_ok() {
            let message = &*message;
            if !message.pDescription.is_null() && message.DescriptionByteLength > 0 {
                let bytes = std::slice::from_raw_parts(message.pDescription, message.DescriptionByteLength);
                lines.push(String::from_utf8_lossy(bytes).trim_end_matches('\0').trim().to_string());
            }
        }
    }
    lines.join(" | ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;

    #[test]
    fn each_subobject_starts_on_a_pointer_boundary_and_its_value_follows_at_its_own_alignment() {
        let mut stream = Stream::default();
        // Un entier : il tient à côté du type.
        stream.push(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, 0xAABB_CCDDu32);
        // Un pointeur : quatre octets de marge après le type.
        stream.push(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, 0x1122_3344_5566_7788usize as *mut c_void);
        // Neuf entiers : collés au type, puis quatre octets de marge avant le sous-objet suivant.
        let targets = D3D12_RT_FORMAT_ARRAY { RTFormats: [DXGI_FORMAT_R16G16B16A16_FLOAT; 8], NumRenderTargets: 1 };
        stream.push(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, targets);
        stream.push(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, D3D12_SHADER_BYTECODE { pShaderBytecode: 8 as *const c_void, BytecodeLength: 3 });

        assert_eq!(stream.bytes, 8 + 16 + 40 + 24);
        assert_eq!(stream.words.len() * 8, stream.bytes);
        let halves = |word: u64| (word as u32, (word >> 32) as u32);
        let words = &stream.words;
        assert_eq!(halves(words[0]), (D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK.0 as u32, 0xAABB_CCDD));
        assert_eq!((halves(words[1]), words[2]), ((D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE.0 as u32, 0), 0x1122_3344_5566_7788));
        let float16 = DXGI_FORMAT_R16G16B16A16_FLOAT.0 as u32;
        assert_eq!(halves(words[3]), (D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS.0 as u32, float16));
        assert_eq!(halves(words[7]), (float16, 1), "le dernier format, puis le nombre de cibles");
        assert_eq!((halves(words[8]), words[9], words[10]), ((D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS.0 as u32, 0), 8, 3));
    }
}
