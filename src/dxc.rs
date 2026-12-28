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
    /// Un dxcompiler.dll du dossier courant, quand ce n'est pas celui qui a été chargé.
    pub passed_over: Option<PathBuf>,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

const NAME: &str = "dxcompiler.dll";

/// Dans un dossier, les deux places où dxcompiler.dll peut se trouver : à sa racine, ou là où
/// l'archive officielle le pose une fois extraite dans `tools\dxc`.
fn beside(dir: &Path) -> [PathBuf; 2] {
    [dir.join(NAME), dir.join("tools").join("dxc").join("bin").join("x64").join(NAME)]
}

/// Les endroits où chercher dxcompiler.dll, du plus précis au plus général : celui qu'on a
/// désigné (`--dxc`, seul essayé, ou la variable `PSOBENCH_DXC`), les abords du programme, puis
/// le SDK Windows.
///
/// Le dossier courant n'en fait pas partie. C'est souvent un dépôt de shaders venu d'ailleurs :
/// une DLL de ce nom qui s'y trouverait serait chargée, donc exécutée, sans qu'on l'ait demandé.
fn candidates(hint: Option<&Path>, named: Option<&Path>, exe: Option<&Path>) -> Vec<PathBuf> {
    if let Some(hint) = hint {
        if hint.is_file() {
            return vec![hint.to_path_buf()];
        }
        return vec![hint.join(NAME), hint.join("bin").join("x64").join(NAME)];
    }
    let mut list = Vec::new();
    if let Some(dir) = named {
        list.extend(beside(dir));
    }
    if let Some(exe) = exe {
        // À côté du programme, puis en remontant (target/release -> racine du projet).
        for dir in exe.ancestors().skip(1).take(3) {
            list.extend(beside(dir));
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

/// Ce qu'on dit quand aucun des emplacements n'a de dxcompiler.dll. `here` : celui du dossier
/// courant, s'il y en a un. Il n'a pas été pris d'office, mais autant dire qu'il est là.
fn not_found(tried: &[PathBuf], here: Option<&Path>) -> String {
    let shown: Vec<String> = tried.iter().take(6).map(|p| format!("  {}", p.display())).collect();
    let mut message = format!(
        "dxcompiler.dll introuvable. Emplacements essayés :\n{}\nIndique son dossier avec --dxc, ou extrais la version officielle \
         (github.com/microsoft/DirectXShaderCompiler, onglet Releases) dans tools\\dxc, à côté du programme.",
        shown.join("\n")
    );
    if let Some(here) = here {
        message += &format!(
            "\nIl y en a un dans le dossier courant, que psobench ne charge pas sans qu'on le lui demande. S'il vient bien de Microsoft : --dxc \"{}\"",
            here.display()
        );
    }
    message
}

impl Dxc {
    pub fn load(hint: Option<&Path>) -> Result<Dxc, String> {
        let named = std::env::var_os("PSOBENCH_DXC").map(PathBuf::from);
        let tried = candidates(hint, named.as_deref(), std::env::current_exe().ok().as_deref());
        let here = std::env::current_dir().ok().and_then(|dir| beside(&dir).into_iter().find(|p| p.is_file()));
        let Some(path) = tried.iter().find(|p| p.is_file()) else {
            return Err(not_found(&tried, here.as_deref()));
        };
        let path = std::path::absolute(path).unwrap_or_else(|_| path.clone());
        let same = |other: &PathBuf| std::fs::canonicalize(other).ok() == std::fs::canonicalize(&path).ok();
        let passed_over = here.filter(|here| !same(here));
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
            Ok(Dxc { compiler, utils, path, version, passed_over })
        }
    }

    /// De quoi prévenir qu'un dxcompiler.dll du dossier courant n'a pas servi.
    pub fn notice(&self) -> Option<String> {
        let path = self.passed_over.as_ref()?;
        Some(format!("le dxcompiler.dll du dossier courant n'a pas été chargé ({}). Pour s'en servir : --dxc", path.display()))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(paths: &[PathBuf]) -> Vec<String> {
        paths.iter().map(|p| p.display().to_string()).collect()
    }

    #[test]
    fn the_compiler_is_searched_where_it_was_named_then_around_the_program() {
        let list = shown(&candidates(None, Some(Path::new(r"D:\dxc")), Some(Path::new(r"C:\code\psobench\target\release\psobench.exe"))));
        assert_eq!(
            list[..8],
            [
                r"D:\dxc\dxcompiler.dll",
                r"D:\dxc\tools\dxc\bin\x64\dxcompiler.dll",
                r"C:\code\psobench\target\release\dxcompiler.dll",
                r"C:\code\psobench\target\release\tools\dxc\bin\x64\dxcompiler.dll",
                r"C:\code\psobench\target\dxcompiler.dll",
                r"C:\code\psobench\target\tools\dxc\bin\x64\dxcompiler.dll",
                r"C:\code\psobench\dxcompiler.dll",
                r"C:\code\psobench\tools\dxc\bin\x64\dxcompiler.dll",
            ]
        );
        // Après eux, il ne reste que le SDK Windows.
        assert!(list[8..].iter().all(|path| path.contains("Windows Kits")), "{list:?}");
    }

    #[test]
    fn the_current_folder_is_never_searched() {
        // Un dépôt de shaders venu d'ailleurs peut contenir une DLL de ce nom.
        let here = std::env::current_dir().unwrap();
        let list = candidates(None, None, Some(Path::new(r"C:\outils\psobench.exe")));
        assert!(!list.is_empty());
        assert!(list.iter().all(|path| !path.starts_with(&here)), "{list:?}");
        assert!(candidates(None, None, None).iter().all(|path| path.starts_with(r"C:\Program Files (x86)\Windows Kits")));
    }

    #[test]
    fn a_named_place_is_the_only_one_tried() {
        let list = shown(&candidates(Some(Path::new(r"E:\ailleurs")), Some(Path::new(r"D:\dxc")), Some(Path::new(r"C:\outils\psobench.exe"))));
        assert_eq!(list, [r"E:\ailleurs\dxcompiler.dll", r"E:\ailleurs\bin\x64\dxcompiler.dll"]);
    }

    #[test]
    fn a_compiler_left_in_the_current_folder_is_pointed_out_not_loaded() {
        let tried = [PathBuf::from(r"C:\outils\dxcompiler.dll")];
        let plain = not_found(&tried, None);
        assert!(plain.contains(r"C:\outils\dxcompiler.dll") && plain.contains("--dxc") && !plain.contains("dossier courant"), "{plain}");

        let pointed = not_found(&tried, Some(Path::new(r"C:\depot\dxcompiler.dll")));
        assert!(pointed.ends_with("--dxc \"C:\\depot\\dxcompiler.dll\""), "{pointed}");
        assert!(pointed.contains("ne charge pas sans qu'on le lui demande"), "{pointed}");
    }
}
