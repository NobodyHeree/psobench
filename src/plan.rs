//! Du dossier de shaders aux pipelines prêts à être créés.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::adapters::Adapter;
use crate::dxc::{Binding, Dxc, Param, Shader};
use crate::job::{Element, Job, Kind};
use crate::rootsig::{self, Visibility};

// Valeurs de D3D_NAME utiles ici.
const NAME_UNDEFINED: i32 = 0;
pub const NAME_POSITION: i32 = 1;
const NAME_CLIP_DISTANCE: i32 = 2;
const NAME_CULL_DISTANCE: i32 = 3;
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
    /// Mesh shader.
    Ms,
    /// Étape d'amplification, devant un mesh shader.
    As,
}

impl Stage {
    /// L'étape que désigne le suffixe d'un fichier, ou la valeur de `stage=` dans ses réglages.
    pub fn parse(text: &str) -> Option<Stage> {
        match text.to_ascii_lowercase().as_str() {
            "cs" => Some(Stage::Cs),
            "vs" => Some(Stage::Vs),
            "ps" => Some(Stage::Ps),
            "mesh" | "ms" => Some(Stage::Ms),
            "as" => Some(Stage::As),
            _ => None,
        }
    }

    /// Le début du profil de compilation : `ms` dans `ms_6_6`.
    pub fn prefix(self) -> &'static str {
        match self {
            Stage::Cs => "cs",
            Stage::Vs => "vs",
            Stage::Ps => "ps",
            Stage::Ms => "ms",
            Stage::As => "as",
        }
    }

    /// Ce qui précède `.hlsl` dans le nom du fichier : `nom.mesh.hlsl`.
    pub fn suffix(self) -> &'static str {
        match self {
            Stage::Ms => "mesh",
            other => other.prefix(),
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
    /// Le texte de la source, lu une seule fois à la découverte.
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct Pipeline {
    pub name: String,
    pub cs: Option<Source>,
    pub vs: Option<Source>,
    pub ps: Option<Source>,
    /// L'étape d'amplification et le mesh shader d'un pipeline de maillage.
    pub amp: Option<Source>,
    pub ms: Option<Source>,
}

impl Pipeline {
    pub fn kind(&self) -> Kind {
        if self.cs.is_some() {
            Kind::Compute
        } else if self.ms.is_some() {
            Kind::Mesh
        } else {
            Kind::Graphics
        }
    }

    pub fn sources(&self) -> impl Iterator<Item = &Source> {
        [&self.cs, &self.vs, &self.amp, &self.ms, &self.ps].into_iter().flatten()
    }

    pub fn source_mut(&mut self, stage: Stage) -> Option<&mut Source> {
        match stage {
            Stage::Cs => self.cs.as_mut(),
            Stage::Vs => self.vs.as_mut(),
            Stage::Ps => self.ps.as_mut(),
            Stage::Ms => self.ms.as_mut(),
            Stage::As => self.amp.as_mut(),
        }
    }
}

/// Ce qu'une ligne `// psobench: clé=valeur ...` en tête de fichier peut régler.
#[derive(Default, Debug, PartialEq)]
struct Directives {
    stage: Option<Stage>,
    entry: Option<String>,
    sm: Option<String>,
    defines: Vec<String>,
}

fn directives(text: &str) -> Directives {
    let mut found = Directives::default();
    for line in text.lines().take(30) {
        let Some(rest) = line.trim().strip_prefix("//").map(str::trim_start).and_then(|l| l.strip_prefix("psobench:")) else {
            continue;
        };
        for token in rest.split_whitespace() {
            match token.split_once('=') {
                Some(("stage", value)) => found.stage = Stage::parse(value),
                Some(("entry", value)) => found.entry = Some(value.to_string()),
                Some(("sm", value)) => found.sm = Some(value.replace('.', "_")),
                Some(("define", value)) => found.defines.push(value.to_string()),
                _ => {}
            }
        }
    }
    found
}

pub fn read_source(path: &Path) -> Result<String, String> {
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
/// `nom.mesh.hlsl`, avec `nom.as.hlsl` et `nom.ps.hlsl` s'ils existent : un pipeline de maillage.
pub fn discover(root: &Path) -> Result<(Vec<Pipeline>, Vec<String>), String> {
    let mut files = Vec::new();
    walk(root, &mut files).map_err(|e| format!("{} : {e}", root.display()))?;
    files.sort();

    let shown = |path: &Path| path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/");
    // Les sources qui portent le même nom, une par étape.
    let mut found: BTreeMap<String, Vec<Source>> = BTreeMap::new();
    let mut notes = Vec::new();
    for path in files {
        let relative = shown(&path);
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
            notes.push(format!("{relative} : étape inconnue (nomme le fichier .cs.hlsl, .vs.hlsl, .ps.hlsl, .mesh.hlsl ou .as.hlsl)"));
            continue;
        };
        let sources = found.entry(name.to_string()).or_default();
        if sources.iter().any(|s| s.stage == stage) {
            notes.push(format!("{relative} : une autre source tient déjà cette étape du pipeline {name}"));
            continue;
        }
        sources.push(Source { path, stage, entry: asked.entry.unwrap_or_else(|| "main".to_string()), sm: asked.sm, defines: asked.defines, text });
    }

    let mut pipelines = Vec::new();
    for (name, sources) in found {
        let take = |stage: Stage| sources.iter().find(|s| s.stage == stage).cloned();
        let (cs, vs, ps, amp, ms) = (take(Stage::Cs), take(Stage::Vs), take(Stage::Ps), take(Stage::As), take(Stage::Ms));
        let empty = || Pipeline { name: name.clone(), cs: None, vs: None, ps: None, amp: None, ms: None };
        let mut formed = Vec::new();
        // Un pixel shader sert le vertex shader comme le mesh shader de même nom.
        if vs.is_some() || (ps.is_some() && ms.is_none()) {
            formed.push(Pipeline { vs, ps: ps.clone(), ..empty() });
        }
        if ms.is_some() {
            formed.push(Pipeline { amp, ms, ps, ..empty() });
        } else if let Some(amp) = amp {
            notes.push(format!("{} : une étape d'amplification attend un mesh shader, dans {name}.mesh.hlsl", shown(&amp.path)));
        }
        if cs.is_some() {
            formed.push(Pipeline { cs, ..empty() });
        }
        // Plusieurs pipelines sous un même nom : chacun ajoute son étape, et garde ainsi son
        // propre dossier de sortie.
        if formed.len() > 1 {
            for pipeline in &mut formed {
                let stage = match pipeline.kind() {
                    Kind::Compute => Stage::Cs,
                    Kind::Mesh => Stage::Ms,
                    Kind::Graphics if pipeline.vs.is_some() => Stage::Vs,
                    Kind::Graphics => Stage::Ps,
                };
                pipeline.name = format!("{name}.{}", stage.suffix());
            }
        }
        pipelines.extend(formed);
    }
    Ok((pipelines, notes))
}

pub struct Context<'a> {
    pub dxc: &'a Dxc,
    pub sm: &'a str,
    /// La carte sur laquelle les pipelines seront créés.
    pub adapter: &'a Adapter,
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
    /// Ce que la préparation a remarqué et qui aide à lire le résultat.
    pub note: Option<String>,
    /// Le texte des sources du pipeline, bout à bout.
    pub source_text: String,
}

fn scalar(component: i32) -> &'static str {
    // D3D_REGISTER_COMPONENT_TYPE : entiers non signés, signés, puis flottants (32, 16 et 64 bits).
    match component {
        1 | 4 | 7 => "uint",
        2 | 5 | 8 => "int",
        _ => "float",
    }
}

/// Le type HLSL d'un élément de signature, précision réduite comprise : le vertex shader doit
/// déclarer `min16float` là où le pixel shader le lit ainsi, sans quoi les deux ne se lient pas.
fn declared(component: i32, min_precision: i32) -> &'static str {
    // D3D_MIN_PRECISION : flottants sur 16 puis 10 bits, entiers signés puis non signés sur 16 bits.
    match min_precision {
        1 => "min16float",
        2 => "min10float",
        4 => "min16int",
        5 => "min16uint",
        _ => scalar(component),
    }
}

/// Format DXGI sur 32 bits par composante, selon le type et le nombre de composantes.
fn vertex_format(component: i32, mask: u8) -> u32 {
    // R32, R32G32, R32G32B32, R32G32B32A32 en FLOAT, UINT puis SINT.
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

/// Les modes d'interpolation qu'un flottant peut porter. Un vertex shader n'interpole rien : ils
/// ne servent qu'à ranger ses sorties dans les mêmes registres que le pixel shader.
const FLOAT_MODES: [&str; 6] = ["", "noperspective ", "centroid ", "noperspective centroid ", "sample ", "noperspective sample "];

/// Le mode à donner à une sortie pour qu'elle tombe dans le registre où le pixel shader la lit.
///
/// dxc ne met dans un même registre que des éléments de même mode. Un registre qui tient un
/// entier est donc tout entier `nointerpolation` ; chaque autre registre reçoit un mode à lui,
/// pour que ses éléments ne glissent pas dans la place libre d'un voisin.
fn steering(inputs: &[Param], element: &Param) -> &'static str {
    let free = |p: &&Param| p.system == NAME_UNDEFINED;
    let integer = |register: u32| inputs.iter().filter(free).any(|p| p.register == register && scalar(p.component) != "float");
    if integer(element.register) {
        return "nointerpolation ";
    }
    let mut earlier: Vec<u32> = Vec::new();
    for p in inputs.iter().filter(free).take_while(|p| p.register != element.register) {
        if !integer(p.register) && !earlier.contains(&p.register) {
            earlier.push(p.register);
        }
    }
    FLOAT_MODES[earlier.len() % FLOAT_MODES.len()]
}

/// Un vertex shader qui fournit, dans le même ordre, tout ce que le pixel shader lit.
/// `steer` : ranger les sorties registre par registre, comme le pixel shader les attend.
fn generated_vs(inputs: &[Param], steer: bool) -> Result<String, String> {
    let mut fields = String::new();
    let mut has_position = false;
    for (i, p) in inputs.iter().enumerate() {
        match p.system {
            NAME_UNDEFINED => {
                let width = p.mask.count_ones().clamp(1, 4);
                let mode = if steer { steering(inputs, p) } else { "" };
                fields += &format!("    {mode}{}{width} v{i} : {}{};\n", declared(p.component, p.min_precision), p.semantic, p.index);
            }
            NAME_CLIP_DISTANCE | NAME_CULL_DISTANCE => {
                let width = p.mask.count_ones().clamp(1, 4);
                let name = if p.system == NAME_CLIP_DISTANCE { "SV_ClipDistance" } else { "SV_CullDistance" };
                fields += &format!("    float{width} v{i} : {name}{};\n", p.index);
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

/// Le pixel shader sans entrée : il se lie à n'importe quelle étape qui le précède.
const BARE_PS: &str = "float4 main() : SV_Target\n{\n    return float4(0, 0, 0, 1);\n}\n";

/// Un pixel shader qui lit, dans le même ordre, tout ce que le mesh shader sort par sommet.
/// `steer` : ranger les entrées registre par registre, comme le mesh shader les a rangées.
/// `None` : une sortie que ce pixel shader ne saurait pas déclarer.
fn generated_ps(outputs: &[Param], steer: bool) -> Option<String> {
    let (mut fields, mut reads) = (String::new(), String::new());
    for (i, p) in outputs.iter().enumerate() {
        let width = p.mask.count_ones().clamp(1, 4);
        match p.system {
            NAME_UNDEFINED => {
                let integer = scalar(p.component) != "float";
                let mode = match steer {
                    true => steering(outputs, p),
                    false if integer => "nointerpolation ",
                    false => "",
                };
                fields += &format!("    {mode}{}{width} v{i} : {}{};\n", declared(p.component, p.min_precision), p.semantic, p.index);
            }
            NAME_CLIP_DISTANCE | NAME_CULL_DISTANCE => {
                let name = if p.system == NAME_CLIP_DISTANCE { "SV_ClipDistance" } else { "SV_CullDistance" };
                fields += &format!("    float{width} v{i} : {name}{};\n", p.index);
            }
            NAME_POSITION => fields += &format!("    float4 v{i} : SV_Position;\n"),
            _ => return None,
        }
        reads += &format!("    somme += dot((float{width})entree.v{i}, (float{width})1);\n");
    }
    if fields.is_empty() {
        return None;
    }
    Some(format!(
        "struct Entree\n{{\n{fields}}};\n\nfloat4 main(Entree entree) : SV_Target\n{{\n    float somme = 0;\n{reads}    return float4(somme, 0, 0, 1);\n}}\n"
    ))
}

/// Une sortie alimente-t-elle cette entrée ? `same_register` : et depuis le même registre ?
fn feeds(output: &Param, input: &Param, same_register: bool) -> bool {
    let placed = match same_register {
        true => output.register == input.register && output.mask & input.mask == input.mask,
        false => output.mask.count_ones() >= input.mask.count_ones(),
    };
    placed
        && output.semantic.eq_ignore_ascii_case(&input.semantic)
        && output.index == input.index
        && output.component == input.component
        && output.min_precision == input.min_precision
}

/// Chaque entrée du pixel shader a-t-elle, au même registre, une sortie du vertex shader ?
pub fn links(vs_outputs: &[Param], ps_inputs: &[Param]) -> bool {
    links_mesh(vs_outputs, &[], ps_inputs)
}

/// La même question pour un mesh shader. Ses sorties par sommet se lient comme celles d'un vertex
/// shader, au registre près. Ses sorties par primitive ont leurs propres registres : le pixel
/// shader les retrouve à leur sémantique.
pub fn links_mesh(per_vertex: &[Param], per_primitive: &[Param], ps_inputs: &[Param]) -> bool {
    let from_before = |p: &&Param| matches!(p.system, NAME_UNDEFINED | NAME_POSITION | NAME_CLIP_DISTANCE | NAME_CULL_DISTANCE);
    ps_inputs.iter().filter(from_before).all(|p| per_vertex.iter().any(|o| feeds(o, p, true)) || per_primitive.iter().any(|o| feeds(o, p, false)))
}

/// Un vertex shader seul ne forme un pipeline que s'il donne une position au rastériseur.
pub fn writes_position(vs_outputs: &[Param]) -> bool {
    vs_outputs.iter().any(|p| p.system == NAME_POSITION)
}

/// La disposition des sommets : une entrée par élément que l'assembleur doit fournir.
fn input_layout(vs_inputs: &[Param]) -> Vec<Element> {
    vs_inputs
        .iter()
        .filter(|p| !matches!(p.system, NAME_VERTEX_ID | NAME_PRIMITIVE_ID | NAME_INSTANCE_ID))
        .map(|p| Element { semantic: p.semantic.clone(), index: p.index, format: vertex_format(p.component, p.mask) })
        .collect()
}

/// Un format par cible de rendu que le pixel shader écrit, 0 (inconnu) pour un rang sauté.
fn target_formats(ps_outputs: &[Param]) -> Vec<u32> {
    let mut formats = Vec::new();
    for p in ps_outputs.iter().filter(|p| p.system == NAME_TARGET && p.index < 8) {
        let index = p.index as usize;
        if formats.len() <= index {
            formats.resize(index + 1, 0);
        }
        formats[index] = target_format(p.component);
    }
    formats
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
        // Le nom court suffit aux messages de dxc ; les #include passent par le dossier du fichier.
        let name = source.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let sm = source.sm.as_deref().unwrap_or(ctx.sm);
        compile_text(&name, &source.text, source.stage, &source.entry, sm, &source.defines, source.path.parent())
    };
    // Chaque fichier est noté dans le travail par son seul nom : le dossier se rejoue où qu'il soit.
    let save = |name: &str, bytes: &[u8]| -> Result<PathBuf, String> {
        let path = dir.join(name);
        fs::write(&path, bytes).map_err(|e| format!("{} : {e}", path.display()))?;
        Ok(PathBuf::from(name))
    };

    let mut job = Job {
        name: pipeline.name.clone(),
        kind: pipeline.kind(),
        luid_high: ctx.adapter.luid_high,
        luid_low: ctx.adapter.luid_low,
        adapter: ctx.adapter.name.clone(),
        vendor: ctx.adapter.vendor,
        device: ctx.adapter.device,
        root_signature: PathBuf::new(),
        cs: None,
        vs: None,
        ps: None,
        amp: None,
        ms: None,
        input_layout: Vec::new(),
        rt_formats: Vec::new(),
        validate: ctx.validate,
        disable_cache: ctx.disable_cache,
    };
    // Les ressources de chaque étape, avec l'étape qui les voit.
    let mut stages: Vec<(Visibility, Vec<Binding>)> = Vec::new();
    let mut requires = 0u64;
    let mut note = None;

    if let Some(source) = &pipeline.cs {
        let cs = compile(source)?;
        job.cs = Some(save("cs.dxil", &cs.dxil)?);
        stages.push((Visibility::All, cs.bindings));
        requires |= cs.requires;
    } else if let Some(source) = &pipeline.ms {
        let ms = compile(source)?;
        let sm = source.sm.as_deref().unwrap_or(ctx.sm);
        if let Some(amp) = pipeline.amp.as_ref().map(compile).transpose()? {
            job.amp = Some(save("as.dxil", &amp.dxil)?);
            stages.push((Visibility::Amplification, amp.bindings));
            requires |= amp.requires;
        }
        let ps = match &pipeline.ps {
            Some(source) => {
                let ps = compile(source)?;
                if !links_mesh(&ms.outputs, &ms.per_primitive, &ps.inputs) {
                    note = Some("les sorties du mesh shader ne couvrent pas les entrées du pixel shader".to_string());
                }
                Some(ps)
            }
            // Une position et rien qu'un pixel shader lirait : la profondeur seule, comme une passe d'ombre.
            None if writes_position(&ms.outputs) && ms.outputs.iter().all(|p| p.system != NAME_UNDEFINED) => {
                note = Some("sans pixel shader, profondeur seule".to_string());
                None
            }
            None => {
                // Un pixel shader qui lit tout ce que le mesh shader sort, pour que rien n'y soit
                // inutile. S'il ne se lie pas, même rangé registre par registre : un pixel shader sans entrée.
                let mirrors = [false, true].into_iter().filter_map(|steer| generated_ps(&ms.outputs, steer));
                let mut built = None;
                for (text, what) in
                    mirrors.map(|text| (text, "pixel shader généré")).chain([(BARE_PS.to_string(), "pixel shader généré, sans entrée")])
                {
                    let Ok(ps) = compile_text("ps_genere.hlsl", &text, Stage::Ps, "main", sm, &[], None) else {
                        continue;
                    };
                    if links(&ms.outputs, &ps.inputs) {
                        built = Some((text, what, ps));
                        break;
                    }
                }
                let (text, what, ps) = built.ok_or("le pixel shader généré ne compile pas")?;
                save("ps_genere.hlsl", text.as_bytes())?;
                note = Some(what.to_string());
                Some(ps)
            }
        };
        job.ms = Some(save("ms.dxil", &ms.dxil)?);
        stages.push((Visibility::Mesh, ms.bindings));
        requires |= ms.requires;
        if let Some(ps) = ps {
            job.rt_formats = target_formats(&ps.outputs);
            job.ps = Some(save("ps.dxil", &ps.dxil)?);
            stages.push((Visibility::Pixel, ps.bindings));
            requires |= ps.requires;
        }
    } else {
        let ps = pipeline.ps.as_ref().map(compile).transpose()?;
        let vs = match (&pipeline.vs, &ps) {
            (Some(source), ps) => {
                let vs = compile(source)?;
                if !writes_position(&vs.outputs) {
                    // Rien à rastériser : ce shader alimente une étape de géométrie ou de tessellation.
                    const NO_POSITION: &str = "le vertex shader ne sort pas de SV_Position";
                    if ps.is_none() {
                        return Err(format!("{NO_POSITION} : il alimente une étape que psobench ne teste pas encore"));
                    }
                    note = Some(NO_POSITION.to_string());
                } else if ps.as_ref().is_some_and(|ps| !links(&vs.outputs, &ps.inputs)) {
                    note = Some("les sorties du vertex shader ne couvrent pas les entrées du pixel shader".to_string());
                }
                vs
            }
            (None, Some(ps)) => {
                let sm = pipeline.ps.as_ref().and_then(|s| s.sm.as_deref()).unwrap_or(ctx.sm);
                // D'abord au plus simple ; si les registres ne tombent pas juste, en les rangeant un par un.
                let mut built = None;
                for steer in [false, true] {
                    let text = generated_vs(&ps.inputs, steer)?;
                    let vs =
                        compile_text("vs_genere.hlsl", &text, Stage::Vs, "main", sm, &[], None).map_err(|e| format!("vertex shader généré : {e}"))?;
                    if links(&vs.outputs, &ps.inputs) {
                        built = Some((text, vs));
                        break;
                    }
                }
                let Some((text, vs)) = built else {
                    return Err("les entrées du pixel shader ne se laissent pas reproduire automatiquement : ajoute un fichier .vs.hlsl".into());
                };
                save("vs_genere.hlsl", text.as_bytes())?;
                note = Some("vertex shader généré".to_string());
                vs
            }
            (None, None) => return Err("pipeline sans shader".into()),
        };

        job.input_layout = input_layout(&vs.inputs);
        job.vs = Some(save("vs.dxil", &vs.dxil)?);
        stages.push((Visibility::Vertex, vs.bindings));
        requires |= vs.requires;

        if let Some(ps) = ps {
            job.rt_formats = target_formats(&ps.outputs);
            job.ps = Some(save("ps.dxil", &ps.dxil)?);
            stages.push((Visibility::Pixel, ps.bindings));
            requires |= ps.requires;
        }
    }

    let root = rootsig::build(&stages, job.kind == Kind::Graphics, requires)?;
    job.root_signature = save("racine.bin", &root)?;
    let json = serde_json::to_vec_pretty(&job).map_err(|e| e.to_string())?;
    let job_path = dir.join(save("job.json", &json)?);
    let source_text = pipeline.sources().map(|s| s.text.as_str()).collect::<Vec<_>>().join("\n");
    Ok(Prepared { job, job_path, note, source_text })
}

#[cfg(test)]
mod tests {
    use super::*;

    // D3D_REGISTER_COMPONENT_TYPE.
    const UINT: i32 = 1;
    const SINT: i32 = 2;
    const FLOAT: i32 = 3;

    fn param(semantic: &str, index: u32, register: u32, system: i32, component: i32, mask: u8) -> Param {
        Param { semantic: semantic.into(), index, register, system, component, min_precision: 0, mask }
    }

    /// Un dossier vide et propre à ce test.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("psobench-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_directive_line_sets_stage_entry_model_and_defines() {
        let found = directives("// psobench: stage=PS entry=PSMain sm=6.5 define=A=1 define=B\nfloat4 PSMain() : SV_Target { return 0; }\n");
        assert_eq!(
            found,
            Directives { stage: Some(Stage::Ps), entry: Some("PSMain".into()), sm: Some("6_5".into()), defines: vec!["A=1".into(), "B".into()] }
        );
    }

    #[test]
    fn directives_come_only_from_comments_near_the_top() {
        assert_eq!(directives("psobench: entry=Autre\nvoid main() {}\n"), Directives::default());
        assert_eq!(directives("//psobench: entry=Colle\n").entry.as_deref(), Some("Colle"));
        let late = format!("{}// psobench: entry=Tard\n", "\n".repeat(40));
        assert_eq!(directives(&late), Directives::default());
    }

    #[test]
    fn files_become_pipelines_by_name_and_stage() {
        let dir = folder("discover");
        fs::create_dir_all(dir.join("sous")).unwrap();
        for (name, text) in [
            ("calcul.cs.hlsl", "void main() {}"),
            ("paire.vs.hlsl", "// psobench: entry=VS\n"),
            ("paire.ps.hlsl", "\u{feff}// psobench: sm=6_5\n"),
            ("sous/seul.ps.hlsl", ""),
            ("libre.hlsl", "// psobench: stage=cs\n"),
            ("perdu.hlsl", "float f() { return 1; }"),
            ("commun.hlsli", ""),
        ] {
            fs::write(dir.join(name), text).unwrap();
        }

        let (pipelines, notes) = discover(&dir).unwrap();
        let names: Vec<(&str, Kind)> = pipelines.iter().map(|p| (p.name.as_str(), p.kind())).collect();
        assert_eq!(names, [("calcul", Kind::Compute), ("libre", Kind::Compute), ("paire", Kind::Graphics), ("sous/seul", Kind::Graphics)]);

        let paire = &pipelines[2];
        assert_eq!(paire.vs.as_ref().unwrap().entry, "VS");
        let ps = paire.ps.as_ref().unwrap();
        assert_eq!((ps.entry.as_str(), ps.sm.as_deref()), ("main", Some("6_5")));
        assert!(ps.text.starts_with("//"), "la marque d'ordre des octets est retirée");
        assert!(pipelines[3].vs.is_none());

        assert_eq!(notes.len(), 1);
        assert!(notes[0].starts_with("perdu.hlsl"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_sources_cannot_hold_the_same_stage() {
        let dir = folder("doublon");
        fs::write(dir.join("a.cs.hlsl"), "").unwrap();
        fs::write(dir.join("a.hlsl"), "// psobench: stage=cs\n").unwrap();
        let (pipelines, notes) = discover(&dir).unwrap();
        assert_eq!(pipelines.len(), 1);
        assert_eq!(notes.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_generated_vertex_shader_feeds_every_pixel_input_in_order() {
        let inputs = [
            param("SV_Position", 0, 0, NAME_POSITION, FLOAT, 0b1111),
            param("TEXCOORD", 0, 1, NAME_UNDEFINED, FLOAT, 0b0011),
            param("MATERIAU", 2, 2, NAME_UNDEFINED, UINT, 0b0001),
            param("SV_IsFrontFace", 0, 3, NAME_IS_FRONT_FACE, UINT, 0b0001),
        ];
        let text = generated_vs(&inputs, false).unwrap();
        let fields: Vec<&str> = text.lines().filter(|l| l.contains(" : ") && l.ends_with(';')).map(str::trim).collect();
        assert_eq!(fields, ["float4 v0 : SV_Position;", "float2 v1 : TEXCOORD0;", "uint1 v2 : MATERIAU2;"]);
    }

    #[test]
    fn a_position_is_added_when_the_pixel_shader_reads_none() {
        let text = generated_vs(&[param("COULEUR", 0, 0, NAME_UNDEFINED, SINT, 0b0111)], false).unwrap();
        assert!(text.contains("int3 v0 : COULEUR0;"));
        assert!(text.contains("float4 position : SV_Position;"));
    }

    #[test]
    fn an_input_only_a_real_vertex_shader_can_write_is_refused() {
        // SV_RenderTargetArrayIndex (4) : rien ne permet de l'inventer.
        let error = generated_vs(&[param("SV_RenderTargetArrayIndex", 0, 1, 4, UINT, 0b0001)], false).unwrap_err();
        assert!(error.contains(".vs.hlsl"), "{error}");
    }

    #[test]
    fn the_generated_vertex_shader_follows_reduced_precision_and_clip_distances() {
        let half = Param { min_precision: 1, ..param("COLOR", 0, 1, NAME_UNDEFINED, FLOAT, 0b1111) };
        let short = Param { min_precision: 5, ..param("CAMERA", 0, 2, NAME_UNDEFINED, UINT, 0b0001) };
        let clip = param("SV_ClipDistance", 0, 3, NAME_CLIP_DISTANCE, FLOAT, 0b0011);
        let text = generated_vs(&[half.clone(), short, clip], false).unwrap();
        for field in ["min16float4 v0 : COLOR0;", "min16uint1 v1 : CAMERA0;", "float2 v2 : SV_ClipDistance0;"] {
            assert!(text.contains(field), "{field} manque dans :\n{text}");
        }

        // Pleine précision d'un côté, réduite de l'autre : D3D12 refuse de lier les deux.
        let full = param("COLOR", 0, 1, NAME_UNDEFINED, FLOAT, 0b1111);
        assert!(!links(std::slice::from_ref(&full), std::slice::from_ref(&half)));
        assert!(links(std::slice::from_ref(&half), std::slice::from_ref(&half)));
        // Une distance de découpe lue par le pixel shader doit sortir du vertex shader.
        let clip = param("SV_ClipDistance", 0, 3, NAME_CLIP_DISTANCE, FLOAT, 0b0001);
        assert!(!links(&[full], std::slice::from_ref(&clip)));
    }

    #[test]
    fn steering_gives_each_register_the_mode_that_keeps_its_elements_together() {
        // Les entrées d'un vrai pixel shader : DITHER partage le registre 3 avec des entiers.
        let inputs = [
            param("SV_Position", 0, 0, NAME_POSITION, FLOAT, 0b1111),
            param("TEXCOORD", 0, 1, NAME_UNDEFINED, FLOAT, 0b0011),
            param("SLICE", 0, 2, NAME_UNDEFINED, UINT, 0b0001),
            param("DITHER", 0, 2, NAME_UNDEFINED, FLOAT, 0b0010),
            param("NORMAL", 0, 3, NAME_UNDEFINED, FLOAT, 0b0111),
            param("FONDU", 0, 1, NAME_UNDEFINED, FLOAT, 0b0100),
        ];
        let fields = |steer: bool| -> Vec<String> {
            let text = generated_vs(&inputs, steer).unwrap();
            text.lines().filter(|l| l.contains(" : ") && l.ends_with(';')).map(|l| l.trim().to_string()).collect()
        };
        assert_eq!(fields(false)[3], "float1 v3 : DITHER0;");
        assert_eq!(
            fields(true),
            [
                "float4 v0 : SV_Position;",
                "float2 v1 : TEXCOORD0;",
                "nointerpolation uint1 v2 : SLICE0;",
                "nointerpolation float1 v3 : DITHER0;",
                "noperspective float3 v4 : NORMAL0;",
                "float1 v5 : FONDU0;",
            ]
        );
    }

    #[test]
    fn a_mesh_shader_has_its_own_suffix_and_profile() {
        assert_eq!((Stage::parse("mesh"), Stage::parse("MS"), Stage::parse("as")), (Some(Stage::Ms), Some(Stage::Ms), Some(Stage::As)));
        assert_eq!((Stage::Ms.suffix(), Stage::Ms.prefix()), ("mesh", "ms"));
        assert_eq!((Stage::As.suffix(), Stage::As.prefix()), ("as", "as"));
        assert_eq!(Stage::parse("gs"), None);
    }

    #[test]
    fn a_mesh_shader_takes_the_amplification_and_pixel_stages_of_its_name() {
        let dir = folder("maillage");
        let files = [
            "dalle.mesh.hlsl",
            "dalle.as.hlsl",
            "dalle.ps.hlsl",
            "seul.mesh.hlsl",
            "orpheline.as.hlsl",
            "double.vs.hlsl",
            "double.mesh.hlsl",
            "double.ps.hlsl",
            "double.cs.hlsl",
        ];
        for name in files {
            fs::write(dir.join(name), "").unwrap();
        }

        let (pipelines, notes) = discover(&dir).unwrap();
        let shape: Vec<(&str, Kind, Vec<Stage>)> =
            pipelines.iter().map(|p| (p.name.as_str(), p.kind(), p.sources().map(|s| s.stage).collect())).collect();
        assert_eq!(
            shape,
            [
                ("dalle", Kind::Mesh, vec![Stage::As, Stage::Ms, Stage::Ps]),
                // Trois pipelines sous un même nom : le pixel shader sert le vertex shader et le
                // mesh shader, et chacun garde son dossier de sortie.
                ("double.vs", Kind::Graphics, vec![Stage::Vs, Stage::Ps]),
                ("double.mesh", Kind::Mesh, vec![Stage::Ms, Stage::Ps]),
                ("double.cs", Kind::Compute, vec![Stage::Cs]),
                ("seul", Kind::Mesh, vec![Stage::Ms]),
            ]
        );
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].starts_with("orpheline.as.hlsl") && notes[0].contains("orpheline.mesh.hlsl"), "{notes:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_generated_pixel_shader_reads_every_vertex_output_of_the_mesh_shader() {
        // Les sorties d'un vrai mesh shader : POIDS, sans interpolation, partage le registre d'un entier.
        let outputs = [
            param("SV_Position", 0, 0, NAME_POSITION, FLOAT, 0b1111),
            param("TEXCOORD", 0, 1, NAME_UNDEFINED, FLOAT, 0b0011),
            param("POIDS", 0, 2, NAME_UNDEFINED, FLOAT, 0b0001),
            param("INDICE", 0, 2, NAME_UNDEFINED, UINT, 0b0010),
            param("SV_ClipDistance", 0, 3, NAME_CLIP_DISTANCE, FLOAT, 0b0001),
        ];
        let fields = |steer: bool| -> Vec<String> {
            let text = generated_ps(&outputs, steer).unwrap();
            text.lines().filter(|l| l.contains(" : ") && l.ends_with(';')).map(|l| l.trim().to_string()).collect()
        };
        assert_eq!(
            fields(false),
            [
                "float4 v0 : SV_Position;",
                "float2 v1 : TEXCOORD0;",
                "float1 v2 : POIDS0;",
                "nointerpolation uint1 v3 : INDICE0;",
                "float1 v4 : SV_ClipDistance0;",
            ]
        );
        // Rangé registre par registre, POIDS rejoint l'entier qu'il côtoie.
        assert_eq!(fields(true)[2], "nointerpolation float1 v2 : POIDS0;");

        let text = generated_ps(&outputs, false).unwrap();
        assert!(text.contains("somme += dot((float2)entree.v1, (float2)1);"), "{text}");
        assert_eq!(text.matches("somme += ").count(), outputs.len(), "chaque sortie est lue : {text}");

        // Une sortie qu'un pixel shader ne sait pas relire, ou aucune sortie : pas de miroir.
        assert_eq!(generated_ps(&[param("SV_RenderTargetArrayIndex", 0, 1, 4, UINT, 0b0001)], false), None);
        assert_eq!(generated_ps(&[], false), None);
    }

    #[test]
    fn per_primitive_outputs_link_by_semantic_and_per_vertex_outputs_by_register() {
        let per_vertex = [param("SV_Position", 0, 0, NAME_POSITION, FLOAT, 0b1111), param("TEXCOORD", 0, 1, NAME_UNDEFINED, FLOAT, 0b0011)];
        // Le mesh shader range ses sorties par primitive à part, depuis le registre 0.
        let per_primitive = [param("COULEUR", 0, 0, NAME_UNDEFINED, FLOAT, 0b0111), param("GROUPE", 0, 0, NAME_UNDEFINED, UINT, 0b1000)];
        // Le pixel shader, lui, les lit à la suite des entrées par sommet.
        let reads = [
            param("TEXCOORD", 0, 1, NAME_UNDEFINED, FLOAT, 0b0011),
            param("GROUPE", 0, 2, NAME_UNDEFINED, UINT, 0b0100),
            param("COULEUR", 0, 3, NAME_UNDEFINED, FLOAT, 0b0111),
        ];
        assert!(links_mesh(&per_vertex, &per_primitive, &reads));
        assert!(!links(&per_vertex, &reads), "sans sorties par primitive, rien n'alimente COULEUR");

        let moved = [param("TEXCOORD", 0, 2, NAME_UNDEFINED, FLOAT, 0b0011)];
        assert!(!links_mesh(&per_vertex, &per_primitive, &moved), "une sortie par sommet reste liée à son registre");
        let wider = [param("COULEUR", 0, 3, NAME_UNDEFINED, FLOAT, 0b1111)];
        assert!(!links_mesh(&per_vertex, &per_primitive, &wider), "le pixel shader lit plus que ce qui sort");
        let signed = [param("GROUPE", 0, 2, NAME_UNDEFINED, SINT, 0b0100)];
        assert!(!links_mesh(&per_vertex, &per_primitive, &signed));
    }

    #[test]
    fn a_vertex_shader_needs_a_position_to_stand_alone() {
        assert!(writes_position(&[param("SV_Position", 0, 0, NAME_POSITION, FLOAT, 0b1111)]));
        assert!(!writes_position(&[param("POSITION", 0, 0, NAME_UNDEFINED, FLOAT, 0b0111)]));
    }

    #[test]
    fn linkage_needs_the_same_register_type_and_a_covering_mask() {
        let ps = [param("SV_Position", 0, 0, NAME_POSITION, FLOAT, 0b1111), param("TEXCOORD", 0, 1, NAME_UNDEFINED, FLOAT, 0b0011)];
        let position = param("SV_Position", 0, 0, NAME_POSITION, FLOAT, 0b1111);
        let vs = |uv: Param| vec![position.clone(), uv];

        assert!(links(&vs(param("texcoord", 0, 1, NAME_UNDEFINED, FLOAT, 0b0111)), &ps), "une sortie plus large convient");
        assert!(!links(&vs(param("TEXCOORD", 0, 2, NAME_UNDEFINED, FLOAT, 0b0011)), &ps), "autre registre");
        assert!(!links(&vs(param("TEXCOORD", 0, 1, NAME_UNDEFINED, FLOAT, 0b0001)), &ps), "sortie trop étroite");
        assert!(!links(&vs(param("TEXCOORD", 0, 1, NAME_UNDEFINED, UINT, 0b0011)), &ps), "autre type");
        assert!(!links(&vs(param("TEXCOORD", 1, 1, NAME_UNDEFINED, FLOAT, 0b0011)), &ps), "autre indice");
        assert!(!links(std::slice::from_ref(&position), &ps), "sortie absente");

        // Ce que le rastériseur fournit n'a pas à sortir du vertex shader.
        let face = [param("SV_IsFrontFace", 0, 1, NAME_IS_FRONT_FACE, UINT, 0b0001)];
        assert!(links(&[position], &face));
    }

    #[test]
    fn the_input_layout_skips_what_the_assembler_generates() {
        let inputs = [
            param("POSITION", 0, 0, NAME_UNDEFINED, FLOAT, 0b0111),
            param("SV_VertexID", 0, 1, NAME_VERTEX_ID, UINT, 0b0001),
            param("OS", 1, 2, NAME_UNDEFINED, UINT, 0b1111),
            param("SV_InstanceID", 0, 3, NAME_INSTANCE_ID, UINT, 0b0001),
        ];
        assert_eq!(
            input_layout(&inputs),
            [Element { semantic: "POSITION".into(), index: 0, format: 6 }, Element { semantic: "OS".into(), index: 1, format: 3 }]
        );
    }

    #[test]
    fn vertex_formats_follow_type_and_width() {
        assert_eq!([1u8, 0b11, 0b111, 0b1111].map(|mask| vertex_format(FLOAT, mask)), [41, 16, 6, 2]);
        assert_eq!(vertex_format(UINT, 0b0011), 17);
        assert_eq!(vertex_format(SINT, 0b1111), 4);
        assert_eq!(vertex_format(FLOAT, 0b1100), 16, "deux composantes, où qu'elles soient dans le registre");
        assert_eq!(vertex_format(FLOAT, 0), 41, "jamais hors du tableau");
    }

    #[test]
    fn target_formats_follow_the_outputs_and_leave_gaps_unknown() {
        let outputs = [
            param("SV_Target", 0, 0, NAME_TARGET, FLOAT, 0b1111),
            param("SV_Target", 2, 2, NAME_TARGET, UINT, 0b0001),
            param("SV_Depth", 0, 0, 65, FLOAT, 0b0001),
        ];
        assert_eq!(target_formats(&outputs), [10, 0, 3]);
        assert!(target_formats(&[]).is_empty());
    }
}
