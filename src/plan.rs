//! Du dossier de shaders aux pipelines prêts à être créés.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::dxc::{Binding, Dxc, Param, Shader};
use crate::job::{Element, Job, Kind};
use crate::rootsig;

// Valeurs de D3D_NAME utiles ici.
const NAME_UNDEFINED: i32 = 0;
const NAME_POSITION: i32 = 1;
const NAME_VERTEX_ID: i32 = 6;
const NAME_PRIMITIVE_ID: i32 = 7;
const NAME_INSTANCE_ID: i32 = 8;
const NAME_IS_FRONT_FACE: i32 = 9;
const NAME_SAMPLE_INDEX: i32 = 10;
const NAME_TARGET: i32 = 64;
const NAME_COVERAGE: i32 = 66;
const NAME_INNER_COVERAGE: i32 = 70;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    Cs,
    Vs,
    Ps,
}

impl Stage {
    fn parse(text: &str) -> Option<Stage> {
        match text.to_ascii_lowercase().as_str() {
            "cs" => Some(Stage::Cs),
            "vs" => Some(Stage::Vs),
            "ps" => Some(Stage::Ps),
            _ => None,
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Stage::Cs => "cs",
            Stage::Vs => "vs",
            Stage::Ps => "ps",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Source {
    pub path: PathBuf,
    pub stage: Stage,
    pub entry: String,
    pub sm: Option<String>,
    pub defines: Vec<String>,
}

#[derive(Debug)]
pub struct Pipeline {
    pub name: String,
    pub cs: Option<Source>,
    pub vs: Option<Source>,
    pub ps: Option<Source>,
}

impl Pipeline {
    pub fn kind(&self) -> Kind {
        if self.cs.is_some() {
            Kind::Compute
        } else {
            Kind::Graphics
        }
    }
}

/// Ce qu'une ligne `// psobench: clé=valeur ...` en tête de fichier peut régler.
#[derive(Default)]
struct Directives {
    stage: Option<Stage>,
    entry: Option<String>,
    sm: Option<String>,
    defines: Vec<String>,
}

fn directives(text: &str) -> Directives {
    let mut found = Directives::default();
    for line in text.lines().take(30) {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("//").map(str::trim_start).and_then(|l| l.strip_prefix("psobench:")) else {
            continue;
        };
        for token in rest.split_whitespace() {
            match token.split_once('=') {
                Some(("stage", value)) => found.stage = Stage::parse(value),
                Some(("entry", value)) => found.entry = Some(value.to_string()),
                Some(("sm", value)) => found.sm = Some(value.to_string()),
                Some(("define", value)) => found.defines.push(value.to_string()),
                _ => {}
            }
        }
    }
    found
}

fn read_source(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("{} : {e}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

fn walk(dir: &Path, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            walk(&path, files)?;
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("hlsl")) {
            files.push(path);
        }
    }
    Ok(())
}

/// Les pipelines d'un dossier, et ce qui a été laissé de côté.
///
/// `nom.cs.hlsl` : un pipeline de calcul. `nom.vs.hlsl` et `nom.ps.hlsl` : un pipeline graphique.
pub fn discover(root: &Path) -> Result<(Vec<Pipeline>, Vec<String>), String> {
    let mut files = Vec::new();
    walk(root, &mut files).map_err(|e| format!("{} : {e}", root.display()))?;
    files.sort();

    let mut found: BTreeMap<(String, bool), Pipeline> = BTreeMap::new();
    let mut notes = Vec::new();
    for path in files {
        let relative = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
        let stem = &relative[..relative.len() - ".hlsl".len()];
        let text = match read_source(&path) {
            Ok(text) => text,
            Err(e) => {
                notes.push(e);
                continue;
            }
        };
        let asked = directives(&text);
        let (name, by_name) = match stem.rsplit_once('.') {
            Some((name, suffix)) if Stage::parse(suffix).is_some() => (name, Stage::parse(suffix)),
            _ => (stem, None),
        };
        let Some(stage) = asked.stage.or(by_name) else {
            notes.push(format!("{relative} : étape inconnue (nomme le fichier .cs.hlsl, .vs.hlsl ou .ps.hlsl)"));
            continue;
        };
        let pipeline = found.entry((name.to_string(), stage == Stage::Cs)).or_insert_with(|| Pipeline {
            name: name.to_string(),
            cs: None,
            vs: None,
            ps: None,
        });
        let slot = match stage {
            Stage::Cs => &mut pipeline.cs,
            Stage::Vs => &mut pipeline.vs,
            Stage::Ps => &mut pipeline.ps,
        };
        if slot.is_some() {
            notes.push(format!("{relative} : une autre source tient déjà cette étape du pipeline {name}"));
            continue;
        }
        *slot = Some(Source {
            path,
            stage,
            entry: asked.entry.unwrap_or_else(|| "main".to_string()),
            sm: asked.sm,
            defines: asked.defines,
        });
    }
    Ok((found.into_values().collect(), notes))
}

pub struct Context<'a> {
    pub dxc: &'a Dxc,
    pub sm: &'a str,
    pub luid_high: i32,
    pub luid_low: u32,
    pub out: &'a Path,
    pub validate: bool,
    pub disable_cache: bool,
    /// Suffixe ajouté au nom du point d'entrée de chaque shader. Le binaire change, donc le
    /// cache du pilote ne le connaît pas, et le compilateur du pilote travaille vraiment.
    pub salt: Option<&'a str>,
}

pub struct Prepared {
    pub job: Job,
    pub job_path: PathBuf,
    pub note: Option<String>,
}

fn scalar(component: i32) -> &'static str {
    // D3D_REGISTER_COMPONENT_TYPE : entiers non signés, signés, puis flottants.
    match component {
        1 | 4 | 7 => "uint",
        2 | 5 | 8 => "int",
        _ => "float",
    }
}

/// Format DXGI sur 32 bits par composante, selon le type et le nombre de composantes.
fn vertex_format(component: i32, mask: u8) -> u32 {
    const FORMATS: [[u32; 4]; 3] = [[41, 16, 6, 2], [42, 17, 7, 3], [43, 18, 8, 4]];
    let class = match scalar(component) {
        "uint" => 1,
        "int" => 2,
        _ => 0,
    };
    FORMATS[class][mask.count_ones().clamp(1, 4) as usize - 1]
}

fn target_format(component: i32) -> u32 {
    match scalar(component) {
        "uint" => 3, // R32G32B32A32_UINT
        "int" => 4,  // R32G32B32A32_SINT
        _ => 10,     // R16G16B16A16_FLOAT
    }
}

/// Un vertex shader qui fournit, dans le même ordre, tout ce que le pixel shader lit.
fn generated_vs(inputs: &[Param]) -> Result<String, String> {
    let mut fields = String::new();
    let mut has_position = false;
    for (i, p) in inputs.iter().enumerate() {
        match p.system {
            NAME_UNDEFINED => {
                let width = p.mask.count_ones().clamp(1, 4);
                fields += &format!("    {}{width} v{i} : {}{};\n", scalar(p.component), p.semantic, p.index);
            }
            NAME_POSITION => {
                has_position = true;
                fields += &format!("    float4 v{i} : SV_Position;\n");
            }
            // Fournis par le rastériseur.
            NAME_PRIMITIVE_ID | NAME_IS_FRONT_FACE | NAME_SAMPLE_INDEX | NAME_COVERAGE | NAME_INNER_COVERAGE => {}
            _ => return Err(format!("l'entrée {} demande un vertex shader écrit à la main : ajoute un fichier .vs.hlsl", p.semantic)),
        }
    }
    if !has_position {
        fields += "    float4 position : SV_Position;\n";
    }
    Ok(format!(
        "struct Sortie\n{{\n{fields}}};\n\nSortie main(uint sommet : SV_VertexID)\n{{\n    Sortie sortie = (Sortie)0;\n    return sortie;\n}}\n"
    ))
}

/// Chaque entrée du pixel shader a-t-elle, au même registre, une sortie du vertex shader ?
fn links(vs_outputs: &[Param], ps_inputs: &[Param]) -> bool {
    ps_inputs.iter().filter(|p| matches!(p.system, NAME_UNDEFINED | NAME_POSITION)).all(|p| {
        vs_outputs.iter().any(|o| {
            o.semantic.eq_ignore_ascii_case(&p.semantic)
                && o.index == p.index
                && o.register == p.register
                && o.component == p.component
                && o.mask & p.mask == p.mask
        })
    })
}

/// Compile les étapes d'un pipeline et écrit ce dont le processus enfant a besoin.
/// `Err` : le pipeline ne peut pas être tenté (erreur HLSL, cas non pris en charge).
pub fn prepare(ctx: &Context, pipeline: &Pipeline) -> Result<Prepared, String> {
    let dir = ctx.out.join(pipeline.name.replace(['/', '\\', ':'], "__"));
    fs::create_dir_all(&dir).map_err(|e| format!("{} : {e}", dir.display()))?;
    let dir = std::path::absolute(&dir).unwrap_or(dir);

    let compile_text = |name: &str, text: &str, stage: Stage, entry: &str, sm: &str, defines: &[String], include: Option<&Path>| {
        let mut defines = defines.to_vec();
        let mut entry = entry.to_string();
        if let Some(salt) = ctx.salt {
            // Une macro renomme le point d'entrée : la source reste telle quelle.
            let unique = format!("{entry}_{salt}");
            defines.push(format!("{entry}={unique}"));
            entry = unique;
        }
        ctx.dxc.compile(name, text, &entry, &format!("{}_{sm}", stage.prefix()), &defines, include)
    };
    let compile = |source: &Source| -> Result<Shader, String> {
        let text = read_source(&source.path)?;
        // Le nom court suffit aux messages de dxc ; les #include passent par le dossier du fichier.
        let name = source.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let sm = source.sm.as_deref().unwrap_or(ctx.sm);
        compile_text(&name, &text, source.stage, &source.entry, sm, &source.defines, source.path.parent())
    };
    let save = |name: &str, bytes: &[u8]| -> Result<PathBuf, String> {
        let path = dir.join(name);
        fs::write(&path, bytes).map_err(|e| format!("{} : {e}", path.display()))?;
        Ok(path)
    };

    let mut job = Job {
        name: pipeline.name.clone(),
        kind: pipeline.kind(),
        luid_high: ctx.luid_high,
        luid_low: ctx.luid_low,
        root_signature: PathBuf::new(),
        cs: None,
        vs: None,
        ps: None,
        input_layout: Vec::new(),
        rt_formats: Vec::new(),
        validate: ctx.validate,
        disable_cache: ctx.disable_cache,
    };
    let mut bindings: Vec<Binding> = Vec::new();
    let mut requires = 0u64;
    let mut note = None;

    if let Some(source) = &pipeline.cs {
        let cs = compile(source)?;
        job.cs = Some(save("cs.dxil", &cs.dxil)?);
        bindings.extend(cs.bindings);
        requires |= cs.requires;
    } else {
        let ps = pipeline.ps.as_ref().map(&compile).transpose()?;
        let vs = match (&pipeline.vs, &ps) {
            (Some(source), ps) => {
                let vs = compile(source)?;
                if ps.as_ref().is_some_and(|ps| !links(&vs.outputs, &ps.inputs)) {
                    note = Some("les sorties du vertex shader ne couvrent pas les entrées du pixel shader".to_string());
                }
                vs
            }
            (None, Some(ps)) => {
                let text = generated_vs(&ps.inputs)?;
                save("vs_genere.hlsl", text.as_bytes())?;
                let sm = pipeline.ps.as_ref().and_then(|s| s.sm.as_deref()).unwrap_or(ctx.sm);
                let vs = compile_text("vs_genere.hlsl", &text, Stage::Vs, "main", sm, &[], None)
                    .map_err(|e| format!("vertex shader généré : {e}"))?;
                if !links(&vs.outputs, &ps.inputs) {
                    return Err("les entrées du pixel shader ne se laissent pas reproduire automatiquement : ajoute un fichier .vs.hlsl".into());
                }
                note = Some("vertex shader généré".to_string());
                vs
            }
            (None, None) => return Err("pipeline sans shader".into()),
        };

        for p in &vs.inputs {
            if matches!(p.system, NAME_VERTEX_ID | NAME_PRIMITIVE_ID | NAME_INSTANCE_ID) {
                continue;
            }
            job.input_layout.push(Element { semantic: p.semantic.clone(), index: p.index, format: vertex_format(p.component, p.mask) });
        }
        job.vs = Some(save("vs.dxil", &vs.dxil)?);
        bindings.extend(vs.bindings);
        requires |= vs.requires;

        if let Some(ps) = ps {
            for p in ps.outputs.iter().filter(|p| p.system == NAME_TARGET && p.index < 8) {
                let index = p.index as usize;
                if job.rt_formats.len() <= index {
                    job.rt_formats.resize(index + 1, 0);
                }
                job.rt_formats[index] = target_format(p.component);
            }
            job.ps = Some(save("ps.dxil", &ps.dxil)?);
            bindings.extend(ps.bindings);
            requires |= ps.requires;
        }
    }

    let root = rootsig::build(&bindings, job.kind == Kind::Graphics, requires)?;
    job.root_signature = save("racine.bin", &root)?;
    let json = serde_json::to_vec_pretty(&job).map_err(|e| e.to_string())?;
    let job_path = save("job.json", &json)?;
    Ok(Prepared { job, job_path, note })
}
