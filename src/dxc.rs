//! Chargement de dxcompiler.dll, compilation HLSL vers DXIL et lecture de la réflexion.
//!
//! Rien ici ne touche au pilote graphique : tout se passe dans le compilateur de Microsoft.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use windows::core::{s, Interface, GUID, HRESULT, PCWSTR};
use windows::Win32::Graphics::Direct3D::Dxc::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH};

type DxcCreateInstanceFn = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum RangeKind {
    Srv,
    Uav,
    Cbv,
    Sampler,
}

/// Une ressource que le shader lit ou écrit. `count == 0` : tableau non borné.
#[derive(Clone, Debug)]
pub struct Binding {
    pub kind: RangeKind,
    pub space: u32,
    pub base: u32,
    pub count: u32,
}

/// Un élément de signature d'entrée ou de sortie.
#[derive(Clone, Debug)]
pub struct Param {
    pub semantic: String,
    pub index: u32,
    pub register: u32,
    /// Valeur de `D3D_NAME` (0 : sémantique libre, 1 : SV_Position, 64 : SV_Target…).
    pub system: i32,
    /// Valeur de `D3D_REGISTER_COMPONENT_TYPE`.
    pub component: i32,
    /// Valeur de `D3D_MIN_PRECISION` (0 : pleine précision, 1 : `min16float`, 5 : `min16uint`…).
    pub min_precision: i32,
    pub mask: u8,
}

pub struct Shader {
    pub dxil: Vec<u8>,
    pub bindings: Vec<Binding>,
    pub inputs: Vec<Param>,
    pub outputs: Vec<Param>,
    /// Pour un mesh shader : ses sorties par primitive, tenues à part de ses sorties par sommet.
    pub per_primitive: Vec<Param>,
    /// Drapeaux `D3D_SHADER_REQUIRES_*`.
    pub requires: u64,
}

pub struct Dxc {
    compiler: IDxcCompiler3,
    utils: IDxcUtils,
    pub path: PathBuf,
    pub version: String,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Les endroits où chercher dxcompiler.dll, du plus précis au plus général.
fn candidates(hint: Option<&Path>) -> Vec<PathBuf> {
    const NAME: &str = "dxcompiler.dll";
    let mut list = Vec::new();
    let mut from = |dir: PathBuf| {
        list.push(dir.join(NAME));
        list.push(dir.join("tools").join("dxc").join("bin").join("x64").join(NAME));
    };
    if let Some(hint) = hint {
        if hint.is_file() {
            return vec![hint.to_path_buf()];
        }
        return vec![hint.join(NAME), hint.join("bin").join("x64").join(NAME)];
    }
    if let Some(dir) = std::env::var_os("PSOBENCH_DXC") {
        from(PathBuf::from(dir));
    }
    if let Ok(dir) = std::env::current_dir() {
        from(dir);
    }
    if let Ok(exe) = std::env::current_exe() {
        // À côté du programme, puis en remontant (target/release -> racine du projet).
        for dir in exe.ancestors().skip(1).take(3) {
            from(dir.to_path_buf());
        }
    }
    // Le SDK Windows en livre un : le plus récent d'abord.
    let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = std::fs::read_dir(kits) {
        let mut versions: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        versions.sort();
        for dir in versions.into_iter().rev() {
            list.push(dir.join("x64").join(NAME));
        }
    }
    list
}

impl Dxc {
    pub fn load(hint: Option<&Path>) -> Result<Dxc, String> {
        let tried = candidates(hint);
        let Some(path) = tried.iter().find(|p| p.is_file()) else {
            let shown: Vec<String> = tried.iter().take(6).map(|p| format!("  {}", p.display())).collect();
            return Err(format!(
                "dxcompiler.dll introuvable. Emplacements essayés :\n{}\nIndique son dossier avec --dxc, ou extrais la version officielle \
                 (github.com/microsoft/DirectXShaderCompiler, onglet Releases) dans tools\\dxc.",
                shown.join("\n")
            ));
        };
        let path = std::path::absolute(path).unwrap_or_else(|_| path.clone());
        let name: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        // SAFETY: `name` est une chaîne large terminée par zéro ; `DxcCreateInstance` a la signature
        // déclarée par dxcapi.h, et chaque pointeur rendu est une interface dont nous prenons la référence.
        unsafe {
            let module =
                LoadLibraryExW(PCWSTR(name.as_ptr()), None, LOAD_WITH_ALTERED_SEARCH_PATH).map_err(|e| format!("{} : {e}", path.display()))?;
            let Some(entry) = GetProcAddress(module, s!("DxcCreateInstance")) else {
                return Err(format!("{} n'exporte pas DxcCreateInstance", path.display()));
            };
            let create: DxcCreateInstanceFn = std::mem::transmute(entry);
            let instance = |class: &GUID, iid: &GUID| -> Result<*mut c_void, String> {
                let mut raw = null_mut();
                create(class, iid, &mut raw).ok().map_err(|e| format!("DxcCreateInstance : {e}"))?;
                Ok(raw)
            };
            let compiler = IDxcCompiler3::from_raw(instance(&CLSID_DxcCompiler, &IDxcCompiler3::IID)?);
            let utils = IDxcUtils::from_raw(instance(&CLSID_DxcUtils, &IDxcUtils::IID)?);
            let version = compiler
                .cast::<IDxcVersionInfo>()
                .ok()
                .and_then(|info| {
                    let (mut major, mut minor) = (0u32, 0u32);
                    info.GetVersion(&mut major, &mut minor).ok().map(|_| format!("{major}.{minor}"))
                })
                .unwrap_or_else(|| "?".to_string());
            Ok(Dxc { compiler, utils, path, version })
        }
    }

    /// Compile une source. `Err` : les messages du compilateur.
    pub fn compile(
        &self,
        name: &str,
        source: &str,
        entry: &str,
        profile: &str,
        defines: &[String],
        include_dir: Option<&Path>,
    ) -> Result<Shader, String> {
        let mut args: Vec<String> = vec![name.into(), "-E".into(), entry.into(), "-T".into(), profile.into()];
        if let Some(dir) = include_dir {
            args.push("-I".into());
            args.push(dir.to_string_lossy().into_owned());
        }
        for define in defines {
            args.push("-D".into());
            args.push(define.clone());
        }
        // SAFETY: les interfaces rendues par `invoke` sont valides, et leurs tampons vivent autant qu'elles.
        unsafe {
            let (result, messages) = self.invoke(source, &args)?;
            let object: IDxcBlob = output(&result, DXC_OUT_OBJECT).ok_or("dxc n'a produit aucun binaire")?;
            let dxil = blob_bytes(&object).to_vec();
            if dxil.is_empty() {
                return Err(if messages.is_empty() { "dxc a produit un binaire vide".to_string() } else { messages });
            }
            let reflection: IDxcBlob = output(&result, DXC_OUT_REFLECTION).ok_or("dxc n'a produit aucune réflexion")?;
            let mut shader = Shader { dxil, bindings: Vec::new(), inputs: Vec::new(), outputs: Vec::new(), per_primitive: Vec::new(), requires: 0 };
            self.reflect(&reflection, &mut shader).map_err(|e| format!("réflexion : {e}"))?;
            Ok(shader)
        }
    }

    /// Déroule les `#include` et les macros d'une source : le texte rendu se compile seul.
    /// `Err` : les messages du compilateur.
    pub fn preprocess(&self, name: &str, source: &str, defines: &[String], include_dirs: &[PathBuf]) -> Result<String, String> {
        let mut args: Vec<String> = vec![name.into(), "-P".into()];
        for dir in include_dirs {
            args.push("-I".into());
            args.push(dir.to_string_lossy().into_owned());
        }
        for define in defines {
            args.push("-D".into());
            args.push(define.clone());
        }
        // SAFETY: comme dans `compile`.
        unsafe {
            let (result, messages) = self.invoke(source, &args)?;
            let Some(text) = output::<IDxcBlob>(&result, DXC_OUT_HLSL) else {
                return Err(if messages.is_empty() { "dxc n'a rendu aucun texte".to_string() } else { messages });
            };
            Ok(String::from_utf8_lossy(blob_bytes(&text)).into_owned())
        }
    }

    /// Lance dxc sur une source. Rend son résultat et ses avertissements, ou ses messages s'il a échoué.
    unsafe fn invoke(&self, source: &str, args: &[String]) -> Result<(IDxcResult, String), String> {
        let storage: Vec<Vec<u16>> = args.iter().map(|a| wide(a)).collect();
        let pointers: Vec<PCWSTR> = storage.iter().map(|a| PCWSTR(a.as_ptr())).collect();
        let buffer = DxcBuffer { Ptr: source.as_ptr().cast(), Size: source.len(), Encoding: DXC_CP_UTF8.0 };
        let include = self.utils.CreateDefaultIncludeHandler().map_err(|e| e.to_string())?;
        let result: IDxcResult = self.compiler.Compile(&buffer, Some(&pointers), &include).map_err(|e| e.to_string())?;
        let messages = output::<IDxcBlobUtf8>(&result, DXC_OUT_ERRORS)
            .map(|blob| {
                let bytes = std::slice::from_raw_parts(blob.GetStringPointer().0, blob.GetStringLength());
                String::from_utf8_lossy(bytes).trim().to_string()
            })
            .unwrap_or_default();
        let status = result.GetStatus().map_err(|e| e.to_string())?;
        if status.is_err() {
            return Err(if messages.is_empty() { format!("dxc a échoué ({status:?})") } else { messages });
        }
        Ok((result, messages))
    }

    unsafe fn reflect(&self, blob: &IDxcBlob, shader: &mut Shader) -> windows::core::Result<()> {
        let buffer = DxcBuffer { Ptr: blob.GetBufferPointer(), Size: blob.GetBufferSize(), Encoding: 0 };
        let mut raw = null_mut();
        self.utils.CreateReflection(&buffer, &ID3D12ShaderReflection::IID, &mut raw)?;
        let reflection = ID3D12ShaderReflection::from_raw(raw);

        let mut desc = D3D12_SHADER_DESC::default();
        reflection.GetDesc(&mut desc)?;
        shader.requires = reflection.GetRequiresFlags();

        for i in 0..desc.BoundResources {
            let mut bind = D3D12_SHADER_INPUT_BIND_DESC::default();
            reflection.GetResourceBindingDesc(i, &mut bind)?;
            // Valeurs de D3D_SHADER_INPUT_TYPE.
            let kind = match bind.Type.0 {
                0 => RangeKind::Cbv,
                3 => RangeKind::Sampler,
                1 | 2 | 5 | 7 | 12 => RangeKind::Srv,
                _ => RangeKind::Uav,
            };
            shader.bindings.push(Binding { kind, space: bind.Space, base: bind.BindPoint, count: bind.BindCount });
        }
        let param = |p: &D3D12_SIGNATURE_PARAMETER_DESC| Param {
            semantic: p.SemanticName.to_string().unwrap_or_default(),
            index: p.SemanticIndex,
            register: p.Register,
            system: p.SystemValueType.0,
            component: p.ComponentType.0,
            min_precision: p.MinPrecision.0,
            mask: p.Mask,
        };
        for i in 0..desc.InputParameters {
            let mut p = D3D12_SIGNATURE_PARAMETER_DESC::default();
            reflection.GetInputParameterDesc(i, &mut p)?;
            shader.inputs.push(param(&p));
        }
        for i in 0..desc.OutputParameters {
            let mut p = D3D12_SIGNATURE_PARAMETER_DESC::default();
            reflection.GetOutputParameterDesc(i, &mut p)?;
            shader.outputs.push(param(&p));
        }
        for i in 0..desc.PatchConstantParameters {
            let mut p = D3D12_SIGNATURE_PARAMETER_DESC::default();
            reflection.GetPatchConstantParameterDesc(i, &mut p)?;
            shader.per_primitive.push(param(&p));
        }
        Ok(())
    }
}

unsafe fn output<T: Interface>(result: &IDxcResult, kind: DXC_OUT_KIND) -> Option<T> {
    if !result.HasOutput(kind).as_bool() {
        return None;
    }
    let mut out: Option<T> = None;
    result.GetOutput(kind, null_mut(), &mut out).ok()?;
    out
}

unsafe fn blob_bytes(blob: &IDxcBlob) -> &[u8] {
    let (pointer, size) = (blob.GetBufferPointer(), blob.GetBufferSize());
    if pointer.is_null() || size == 0 {
        return &[];
    }
    std::slice::from_raw_parts(pointer.cast(), size)
}
