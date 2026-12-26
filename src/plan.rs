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
    /// Le texte de la source, lu une seule fois à la découverte.
    pub text: String,
}

#[derive(Clone, Debug)]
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

    pub fn sources(&self) -> impl Iterator<Item = &Source> {
        [&self.cs, &self.vs, &self.ps].into_iter().flatten()
    }

    pub fn source_mut(&mut self, stage: Stage) -> Option<&mut Source> {
        match stage {
            Stage::Cs => self.cs.as_mut(),
            Stage::Vs => self.vs.as_mut(),
            Stage::Ps => self.ps.as_mut(),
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
        let pipeline =
            found.entry((name.to_string(), stage == Stage::Cs)).or_insert_with(|| Pipeline { name: name.to_string(), cs: None, vs: None, ps: None });
        let slot = match stage {
            Stage::Cs => &mut pipeline.cs,
            Stage::Vs => &mut pipeline.vs,
            Stage::Ps => &mut pipeline.ps,
        };
        if slot.is_some() {
            notes.push(format!("{relative} : une autre source tient déjà cette étape du pipeline {name}"));
            continue;
        }
        *slot = Some(Source { path, stage, entry: asked.entry.unwrap_or_else(|| "main".to_string()), sm: asked.sm, defines: asked.defines, text });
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
        let ps = pipeline.ps.as_ref().map(compile).transpose()?;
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
                let vs =
                    compile_text("vs_genere.hlsl", &text, Stage::Vs, "main", sm, &[], None).map_err(|e| format!("vertex shader généré : {e}"))?;
                if !links(&vs.outputs, &ps.inputs) {
                    return Err("les entrées du pixel shader ne se laissent pas reproduire automatiquement : ajoute un fichier .vs.hlsl".into());
                }
                note = Some("vertex shader généré".to_string());
                vs
            }
            (None, None) => return Err("pipeline sans shader".into()),
        };

        job.input_layout = input_layout(&vs.inputs);
        job.vs = Some(save("vs.dxil", &vs.dxil)?);
        bindings.extend(vs.bindings);
        requires |= vs.requires;

        if let Some(ps) = ps {
            job.rt_formats = target_formats(&ps.outputs);
            job.ps = Some(save("ps.dxil", &ps.dxil)?);
            bindings.extend(ps.bindings);
            requires |= ps.requires;
        }
    }

    let root = rootsig::build(&bindings, job.kind == Kind::Graphics, requires)?;
    job.root_signature = save("racine.bin", &root)?;
    let json = serde_json::to_vec_pretty(&job).map_err(|e| e.to_string())?;
    let job_path = save("job.json", &json)?;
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
        Param { semantic: semantic.into(), index, register, system, component, mask }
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
        let text = generated_vs(&inputs).unwrap();
        let fields: Vec<&str> = text.lines().filter(|l| l.contains(" : ") && l.ends_with(';')).map(str::trim).collect();
        assert_eq!(fields, ["float4 v0 : SV_Position;", "float2 v1 : TEXCOORD0;", "uint1 v2 : MATERIAU2;"]);
    }

    #[test]
    fn a_position_is_added_when_the_pixel_shader_reads_none() {
        let text = generated_vs(&[param("COULEUR", 0, 0, NAME_UNDEFINED, SINT, 0b0111)]).unwrap();
        assert!(text.contains("int3 v0 : COULEUR0;"));
        assert!(text.contains("float4 position : SV_Position;"));
    }

    #[test]
    fn an_input_only_a_real_vertex_shader_can_write_is_refused() {
        // SV_ClipDistance (2) : rien ne permet de l'inventer.
        let error = generated_vs(&[param("SV_ClipDistance", 0, 1, 2, FLOAT, 0b0001)]).unwrap_err();
        assert!(error.contains(".vs.hlsl"), "{error}");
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
