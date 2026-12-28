//! `psobench import` : d'un dossier de shaders quelconque à un dossier que `run` sait lire.
//!
//! Chaque fichier est d'abord déroulé par le préprocesseur de dxc, `#include` et macros compris,
//! ce qui donne un texte autonome. Ses points d'entrée sont reconnus dans ce texte, puis chacun
//! est compilé pour de bon : seul ce que dxc accepte est écrit.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::Serialize;

use crate::dxc::{Dxc, Param};
use crate::hlsl::{self, Role};
use crate::plan::{self, Stage};
use crate::report::main_line;
use crate::{short_path, Options, DEFAULT_SM};

/// Le compte rendu écrit dans la destination. Il dit aussi quoi effacer au prochain import.
const REPORT: &str = "import.json";

/// Un point d'entrée que dxc a accepté, avec son texte autonome.
struct Found {
    /// Le rang du fichier d'origine.
    file: usize,
    entry: String,
    stage: Stage,
    text: String,
    inputs: Vec<Param>,
    outputs: Vec<Param>,
    /// Pour un mesh shader : ses sorties par primitive.
    per_primitive: Vec<Param>,
}

#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
enum Reason {
    /// dxc n'a pas pu dérouler le fichier : `#include` introuvable, `#error`...
    Preprocess,
    /// Rien dans le fichier n'a la forme d'un shader : un en-tête, le plus souvent.
    NoEntry,
    /// Une étape que psobench ne teste pas encore.
    UnsupportedStage,
    /// dxc a refusé le point d'entrée.
    Compile,
}

#[derive(Serialize)]
struct Skipped {
    source: String,
    entry: Option<String>,
    reason: Reason,
    detail: String,
}

#[derive(Serialize)]
struct Written {
    file: String,
    source: String,
    entry: String,
    stage: &'static str,
}

#[derive(Serialize)]
struct Report<'a> {
    tool: &'static str,
    version: &'static str,
    source: String,
    dxc: &'a str,
    shader_model: &'a str,
    defines: &'a [String],
    written: &'a [Written],
    skipped: &'a [Skipped],
}

/// Un fichier à écrire : `nom.étape.hlsl`.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Output {
    name: String,
    stage: &'static str,
    /// Le rang du point d'entrée dans la liste des trouvés.
    found: usize,
}

/// Le nom d'un fichier sans `.hlsl`, ni l'étape que psobench y lit (`.cs`, `.vs`, `.ps`, `.mesh`, `.as`).
fn stem(file_name: &str) -> &str {
    let bare = match file_name.len().checked_sub(5) {
        Some(at) if file_name.is_char_boundary(at) && file_name[at..].eq_ignore_ascii_case(".hlsl") => &file_name[..at],
        _ => file_name,
    };
    match bare.rsplit_once('.') {
        Some((name, suffix)) if Stage::parse(suffix).is_some() && !name.is_empty() => name,
        _ => bare,
    }
}

/// Un nom court et unique par fichier : son nom sans extension, précédé de ses dossiers parents
/// tant que deux fichiers se confondent. `relative` : les chemins, séparés par des `/`.
fn names(relative: &[String]) -> Vec<String> {
    let clean = |part: &str| -> String { part.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect() };
    let parts: Vec<Vec<String>> = relative
        .iter()
        .map(|path| {
            let mut parts: Vec<&str> = path.split('/').collect();
            let file = parts.pop().unwrap_or_default();
            parts.push(stem(file));
            parts.into_iter().map(clean).collect()
        })
        .collect();
    let mut depth = vec![1usize; parts.len()];
    loop {
        let current: Vec<String> = parts.iter().zip(&depth).map(|(parts, &depth)| parts[parts.len() - depth..].join("_")).collect();
        let mut same: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, name) in current.iter().enumerate() {
            same.entry(name.to_lowercase()).or_default().push(i);
        }
        let mut grew = false;
        for &i in same.values().filter(|group| group.len() > 1).flatten() {
            if depth[i] < parts[i].len() {
                depth[i] += 1;
                grew = true;
            }
        }
        if !grew {
            return current;
        }
    }
}

/// Un nom sans sa marque d'étape : `ModelViewerPS` et `ModelViewerVS` donnent `ModelViewer`.
fn without_marker(name: &str) -> String {
    let Some((_, at)) = hlsl::marker(name) else {
        return name.to_string();
    };
    let joined = format!("{}{}", &name[..at.start], &name[at.end..]).replace("__", "_");
    let bare = joined.trim_matches(['_', '-']);
    if bare.is_empty() {
        name.to_string()
    } else {
        bare.to_string()
    }
}

/// Un mesh shader qui reçoit une charge attend une étape d'amplification devant lui.
fn takes_payload(text: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices("payload").any(|(at, found)| !text[..at].ends_with(word) && !text[at + found.len()..].starts_with(word))
}

/// Décide des fichiers à écrire : quels shaders vont ensemble, et sous quel nom.
///
/// `run` forme un pipeline graphique des fichiers `nom.vs.hlsl` et `nom.ps.hlsl`, un pipeline de
/// maillage de `nom.mesh.hlsl`, `nom.as.hlsl` et `nom.ps.hlsl`. Deux shaders ne reçoivent donc le
/// même nom que si les sorties du premier couvrent les entrées du second. Une étape
/// d'amplification, elle, suit le mesh shader de même nom, s'il reçoit une charge.
fn arrange(names: &[String], relative: &[String], found: &[Found]) -> Vec<Output> {
    let mut by_file: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, shader) in found.iter().enumerate() {
        by_file.entry(shader.file).or_default().push(i);
    }
    // `before` : un vertex shader ou un mesh shader, `p` : un pixel shader.
    let links = |before: usize, p: usize| plan::links_mesh(&found[before].outputs, &found[before].per_primitive, &found[p].inputs);
    let of = |list: &[usize], stage: Stage| -> Vec<usize> { list.iter().copied().filter(|&i| found[i].stage == stage).collect() };
    let bare = |i: usize| without_marker(&found[i].entry).to_lowercase();
    // Parmi des candidats, celui qui porte le même nom que `i` à la marque d'étape près, sinon le premier.
    let closest = |candidates: &[usize], i: usize| candidates.iter().copied().find(|&c| bare(c) == bare(i)).or(candidates.first().copied());

    // (nom souhaité, shaders du groupe)
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    let mut grouped: HashSet<usize> = HashSet::new();

    // Dans un même fichier : chaque pixel shader prend le vertex shader qui l'alimente.
    for (&file, list) in &by_file {
        let vertex = of(list, Stage::Vs);
        for p in of(list, Stage::Ps) {
            let fitting: Vec<usize> = vertex.iter().copied().filter(|&v| links(v, p)).collect();
            if let Some(v) = closest(&fitting, p) {
                let name = if list.len() == 2 { names[file].clone() } else { format!("{}_{}", names[file], found[p].entry) };
                groups.push((name, vec![v, p]));
                grouped.extend([v, p]);
            }
        }
        // Chaque mesh shader prend le pixel shader qu'il alimente, et l'étape d'amplification qui le lance.
        for m in of(list, Stage::Ms) {
            let fitting: Vec<usize> = of(list, Stage::Ps).into_iter().filter(|&p| links(m, p)).collect();
            let amplification = if takes_payload(&found[m].text) { of(list, Stage::As) } else { Vec::new() };
            let group: Vec<usize> = [Some(m), closest(&fitting, m), closest(&amplification, m)].into_iter().flatten().collect();
            if group.len() > 1 {
                let name = if list.len() == group.len() { names[file].clone() } else { format!("{}_{}", names[file], found[m].entry) };
                grouped.extend(&group);
                groups.push((name, group));
            }
        }
    }

    // Entre fichiers voisins qui ne tiennent chacun qu'un shader : fooPS.hlsl et fooVS.hlsl, puis
    // fooMS.hlsl avec fooPS.hlsl et fooAS.hlsl.
    let alone: HashMap<String, usize> = by_file
        .iter()
        .filter(|(_, list)| list.len() == 1)
        .map(|(&file, list)| (relative[file][..relative[file].len() - ".hlsl".len()].to_lowercase(), list[0]))
        .collect();
    // Le voisin d'un fichier seul : le même chemin, une autre marque d'étape à la place de la sienne.
    let neighbour = |file: usize, role: Role, markers: &[&str], stage: Stage| -> Option<usize> {
        let path = &relative[file][..relative[file].len() - ".hlsl".len()];
        let (folder, file_stem) = path.rsplit_once('/').map_or(("", path), |(folder, stem)| (folder, stem));
        let (_, at) = hlsl::marker(file_stem).filter(|(found, _)| *found == role)?;
        markers.iter().find_map(|marker| {
            let other = format!("{folder}/{}{marker}{}", &file_stem[..at.start], &file_stem[at.end..]).to_lowercase();
            alone.get(other.trim_start_matches('/')).copied().filter(|&i| found[i].stage == stage)
        })
    };
    let singles: Vec<(usize, usize)> = by_file.iter().filter(|(_, list)| list.len() == 1).map(|(&file, list)| (file, list[0])).collect();
    for &(file, p) in &singles {
        if found[p].stage != Stage::Ps || grouped.contains(&p) {
            continue;
        }
        let partner = neighbour(file, Role::Pixel, &["vs", "vert", "vertex"], Stage::Vs);
        if let Some(v) = partner.filter(|&v| !grouped.contains(&v) && links(v, p)) {
            groups.push((without_marker(&names[file]), vec![v, p]));
            grouped.extend([v, p]);
        }
    }
    for &(file, m) in &singles {
        if found[m].stage != Stage::Ms || grouped.contains(&m) {
            continue;
        }
        let pixel = neighbour(file, Role::Mesh, &["ps", "frag", "pixel"], Stage::Ps).filter(|&p| links(m, p));
        let amplification = neighbour(file, Role::Mesh, &["as"], Stage::As).filter(|&a| takes_payload(&found[m].text) && !grouped.contains(&a));
        if pixel.is_none() && amplification.is_none() {
            continue;
        }
        grouped.insert(m);
        grouped.extend(amplification);
        let mut joining: Vec<usize> = [Some(m), amplification].into_iter().flatten().collect();
        // Un pixel shader déjà pris par son vertex shader voisin sert aussi le mesh shader : même nom.
        match pixel.and_then(|p| groups.iter_mut().find(|(_, members)| members.contains(&p) && grouped.contains(&p))) {
            Some((_, members)) => members.append(&mut joining),
            None => {
                joining.extend(pixel);
                grouped.extend(pixel);
                groups.push((without_marker(&names[file]), joining));
            }
        }
    }

    // Sur le disque, `Nom` et `nom` sont le même fichier. Les calculs ne gênent pas les autres :
    // leur suffixe leur est propre.
    let mut taken: HashSet<(String, bool)> = HashSet::new();
    let mut unique = |wanted: String, compute: bool| -> String {
        let mut name = wanted.clone();
        let mut rank = 2;
        while !taken.insert((name.to_lowercase(), compute)) {
            name = format!("{wanted}_{rank}");
            rank += 1;
        }
        name
    };
    let mut outputs = Vec::new();
    // Les shaders seuls d'abord : ils gardent le nom de leur fichier. Une étape d'amplification
    // restée seule n'est pas écrite : elle ne forme pas de pipeline.
    for (&file, list) in &by_file {
        for &i in list.iter().filter(|i| !grouped.contains(i) && found[**i].stage != Stage::As) {
            let wanted = if list.len() == 1 { names[file].clone() } else { format!("{}_{}", names[file], found[i].entry) };
            outputs.push(Output { name: unique(wanted, found[i].stage == Stage::Cs), stage: found[i].stage.suffix(), found: i });
        }
    }
    for (wanted, members) in groups {
        let name = unique(wanted, false);
        outputs.extend(members.into_iter().map(|i| Output { name: name.clone(), stage: found[i].stage.suffix(), found: i }));
    }
    outputs.sort();
    outputs
}

/// Les premières lignes d'un fichier importé : ce que `run` doit savoir, et d'où vient le texte.
fn header(source: &str, entry: &str, sm: &str) -> String {
    let mut directives = Vec::new();
    if entry != "main" {
        directives.push(format!("entry={entry}"));
    }
    if sm != DEFAULT_SM {
        directives.push(format!("sm={sm}"));
    }
    let mut header = String::new();
    if !directives.is_empty() {
        header += &format!("// psobench: {}\n", directives.join(" "));
    }
    header + &format!("// Importé par psobench depuis {source}, point d'entrée {entry}.\n\n")
}

/// Prépare la destination : un dossier vide, ou débarrassé de ce qu'un import précédent y a écrit.
fn prepare(destination: &Path) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("{} : {e}", destination.display());
    fs::create_dir_all(destination).map_err(failed)?;
    let report = destination.join(REPORT);
    if let Ok(bytes) = fs::read(&report) {
        let previous: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        for file in previous["written"].as_array().into_iter().flatten().filter_map(|written| written["file"].as_str()) {
            // Rien d'autre qu'un fichier .hlsl posé dans ce dossier.
            let plain = !file.contains(['/', '\\', ':']) && file.ends_with(".hlsl");
            if plain {
                let _ = fs::remove_file(destination.join(file));
            }
        }
        let _ = fs::remove_file(&report);
    }
    if fs::read_dir(destination).map_err(failed)?.next().is_some() {
        return Err(format!("{} n'est pas vide : choisis un dossier vide, ou un dossier rempli par un import précédent", destination.display()));
    }
    Ok(())
}

/// Le nom de l'en-tête que dxc dit ne pas trouver.
fn missing_include(message: &str) -> Option<&str> {
    let end = message.find("' file not found")?;
    let start = message[..end].rfind('\'')?;
    Some(&message[start + 1..end])
}

/// Le dossier à ajouter aux chemins d'inclusion pour que `missing` se trouve, quand le projet
/// d'origine le réglait dans son système de construction. Parmi les fichiers du dossier source
/// qui portent ce nom, le plus proche de `from` l'emporte. Les chemins sont relatifs, en `/`.
fn nearest_include(tree: &[String], missing: &str, from: &str, tried: &[String]) -> Option<String> {
    let missing = missing.replace('\\', "/").to_lowercase();
    let missing = missing.trim_start_matches("./");
    if missing.is_empty() || missing.contains("..") {
        return None;
    }
    let folder = |path: &str| path.rsplit_once('/').map_or(String::new(), |(folder, _)| folder.to_string());
    let here = folder(from);
    let shared = |dir: &str| here.split('/').zip(dir.split('/')).take_while(|(a, b)| !a.is_empty() && a.eq_ignore_ascii_case(b)).count();
    tree.iter()
        .filter_map(|path| {
            let lower = path.to_lowercase();
            let dir = lower.strip_suffix(missing)?;
            (dir.is_empty() || dir.ends_with('/')).then(|| path[..dir.len()].trim_end_matches('/').to_string())
        })
        .filter(|dir| !tried.contains(dir))
        // Le plus de dossiers en commun, puis le chemin le plus court, puis l'ordre alphabétique.
        .min_by_key(|dir| (usize::MAX - shared(dir), dir.len(), dir.clone()))
}

/// Tous les fichiers d'un dossier, sauf ce que git et un import précédent y ont mis.
fn tree(dir: &Path, skip: &Path, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            if path != skip && path.file_name().is_some_and(|name| name != ".git") {
                tree(&path, skip, files)?;
            }
        } else {
            files.push(path);
        }
    }
    Ok(())
}

/// Les messages de dxc sans le chemin du dossier source, qui les allonge sans rien dire.
fn shorten(message: &str, source: &Path) -> String {
    let root = source.display().to_string();
    message.replace(&format!("{root}\\"), "").replace(&format!("{root}/"), "")
}

struct Import<'a> {
    dxc: &'a Dxc,
    options: &'a Options,
    source: &'a Path,
    /// Tous les fichiers du dossier source, pour y chercher un en-tête introuvable.
    tree: &'a [String],
    found: Vec<Found>,
    skipped: Vec<Skipped>,
    /// Les fichiers qui ont eu besoin de cette recherche.
    searched: usize,
}

impl Import<'_> {
    /// Lit un fichier : le déroule, y cherche les points d'entrée et compile chacun.
    fn read(&mut self, file: usize, path: &Path, relative: &str) {
        let mut skip = |entry: Option<&str>, reason: Reason, detail: String| {
            self.skipped.push(Skipped { source: relative.to_string(), entry: entry.map(str::to_string), reason, detail });
        };
        let mut include_dirs: Vec<PathBuf> = path.parent().map(Path::to_path_buf).into_iter().collect();
        include_dirs.push(self.source.to_path_buf());
        include_dirs.extend(self.options.includes.iter().cloned());

        // Un en-tête introuvable est cherché par son nom dans le dossier source, puis dxc réessaie.
        const SEARCHES: usize = 8;
        let mut tried: Vec<String> = Vec::new();
        let flat = plan::read_source(path).and_then(|text| loop {
            let flat = self.dxc.preprocess(&path.to_string_lossy(), &text, &self.options.defines, &include_dirs);
            let missing = flat.as_ref().err().and_then(|message| missing_include(message)).filter(|_| tried.len() < SEARCHES);
            match missing.and_then(|missing| nearest_include(self.tree, missing, relative, &tried)) {
                Some(dir) => {
                    include_dirs.push(self.source.join(&dir));
                    tried.push(dir);
                }
                None => break flat,
            }
        });
        let flat = match flat {
            Ok(flat) => hlsl::tidy(&flat),
            Err(message) => return skip(None, Reason::Preprocess, shorten(&message, self.source)),
        };
        if !tried.is_empty() {
            self.searched += 1;
        }
        let file_name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let unit = hlsl::scan(&flat);
        let entries = unit.entries(hlsl::marker(stem(&file_name)).map(|(role, _)| role));
        if entries.is_empty() {
            return skip(None, Reason::NoEntry, "aucun point d'entrée reconnu".into());
        }
        for entry in entries {
            let stage = match entry.role {
                Role::Compute => Stage::Cs,
                Role::Vertex => Stage::Vs,
                Role::Pixel => Stage::Ps,
                Role::Mesh => Stage::Ms,
                Role::Amplification => Stage::As,
                Role::Unsupported(stage) => {
                    skip(Some(&entry.name), Reason::UnsupportedStage, stage.to_string());
                    continue;
                }
            };
            let profile = format!("{}_{}", stage.prefix(), self.options.sm);
            let compile = |text: &str| self.dxc.compile(&file_name, text, &entry.name, &profile, &[], None);
            // Sans les fonctions inutiles si dxc l'accepte encore, sinon le texte entier.
            let pruned = hlsl::tidy(&unit.prune(&flat, &entry.name));
            let compiled = match compile(&pruned) {
                Ok(shader) => Ok((pruned, shader)),
                Err(_) => compile(&flat).map(|shader| (flat.clone(), shader)),
            };
            match compiled {
                // Sans position, rien à rastériser : ce vertex shader alimente une étape que `run` ne teste pas.
                Ok((_, shader)) if stage == Stage::Vs && !plan::writes_position(&shader.outputs) => {
                    skip(Some(&entry.name), Reason::UnsupportedStage, "vertex sans position".into())
                }
                Ok((text, shader)) => self.found.push(Found {
                    file,
                    entry: entry.name,
                    stage,
                    text,
                    inputs: shader.inputs,
                    outputs: shader.outputs,
                    per_primitive: shader.per_primitive,
                }),
                Err(message) => skip(Some(&entry.name), Reason::Compile, message),
            }
        }
    }
}

/// Le bilan affiché : ce qui a été écrit, et pourquoi le reste ne l'a pas été.
fn summary(outputs: &[Output], skipped: &[Skipped]) -> Vec<String> {
    let of = |stage: Stage| outputs.iter().filter(|o| o.stage == stage.suffix()).count();
    // Comme `run` les formera : un pixel shader seul fait un pipeline, et il sert aussi bien le
    // vertex shader que le mesh shader de même nom.
    let named = |stage: Stage| -> HashSet<&str> { outputs.iter().filter(|o| o.stage == stage.suffix()).map(|o| o.name.as_str()).collect() };
    let (vertex, pixel, mesh) = (named(Stage::Vs), named(Stage::Ps), named(Stage::Ms));
    let pipelines = of(Stage::Cs) + vertex.len() + mesh.len() + pixel.iter().filter(|name| !vertex.contains(*name) && !mesh.contains(*name)).count();
    let mut stages = format!("{} calcul, {} vertex, {} pixel", of(Stage::Cs), of(Stage::Vs), of(Stage::Ps));
    if of(Stage::Ms) + of(Stage::As) > 0 {
        stages += &format!(", {} mesh, {} amplification", of(Stage::Ms), of(Stage::As));
    }
    let mut lines = vec![format!("Importés : {} shader(s) en {pipelines} pipeline(s) ({stages})", outputs.len())];
    if skipped.is_empty() {
        return lines;
    }
    lines.push(format!("Laissés  : {}", skipped.len()));
    let count = |reason: Reason| skipped.iter().filter(|s| s.reason == reason).count();

    let mut stages: BTreeMap<&str, usize> = BTreeMap::new();
    for skipped in skipped.iter().filter(|s| s.reason == Reason::UnsupportedStage) {
        *stages.entry(skipped.detail.as_str()).or_default() += 1;
    }
    if !stages.is_empty() {
        let detail: Vec<String> = stages.iter().map(|(stage, count)| format!("{stage} {count}")).collect();
        lines.push(format!("  {:>4}  étape pas encore prise en charge ({})", count(Reason::UnsupportedStage), detail.join(", ")));
    }
    for (reason, label) in [
        (Reason::NoEntry, "fichier(s) sans point d'entrée reconnu"),
        (Reason::Compile, "point(s) d'entrée refusé(s) par dxc"),
        (Reason::Preprocess, "fichier(s) que dxc n'a pas pu dérouler"),
    ] {
        if count(reason) > 0 {
            lines.push(format!("  {:>4}  {label}", count(reason)));
        }
    }
    // Les refus de dxc se corrigent souvent d'une option : autant les montrer.
    const SHOWN: usize = 8;
    let refused: Vec<&Skipped> = skipped.iter().filter(|s| matches!(s.reason, Reason::Compile | Reason::Preprocess)).collect();
    for skipped in refused.iter().take(SHOWN) {
        let entry = skipped.entry.as_deref().map(|entry| format!(" ({entry})")).unwrap_or_default();
        lines.push(format!("  {}{entry} : {}", skipped.source, main_line(&skipped.detail)));
    }
    if refused.len() > SHOWN {
        lines.push(format!("  ... et {} autre(s), dans {REPORT}", refused.len() - SHOWN));
    }
    lines
}

pub fn command(options: &Options) -> Result<ExitCode, String> {
    let destination = options.destination.as_deref().ok_or("il manque le dossier de destination")?;
    if !options.path.is_dir() {
        return Err(format!("{} n'est pas un dossier", options.path.display()));
    }
    let absolute = |path: &Path| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let (source, destination) = (absolute(&options.path), absolute(destination));
    if source.starts_with(&destination) {
        return Err("la destination ne peut pas être le dossier source, ni le contenir".into());
    }
    let dxc = Dxc::load(options.dxc.as_deref())?;

    let mut everything = Vec::new();
    tree(&source, &destination, &mut everything).map_err(|e| format!("{} : {e}", source.display()))?;
    everything.sort();
    let slashed = |file: &PathBuf| file.strip_prefix(&source).unwrap_or(file).to_string_lossy().replace('\\', "/");
    let tree: Vec<String> = everything.iter().map(slashed).collect();
    let files: Vec<PathBuf> = everything.into_iter().filter(|file| file.extension().is_some_and(|e| e.eq_ignore_ascii_case("hlsl"))).collect();
    if files.is_empty() {
        return Err(format!("aucun fichier .hlsl dans {}", source.display()));
    }
    prepare(&destination)?;

    println!("Source      : {} ({} fichier(s) .hlsl)", options.path.display(), files.len());
    println!("Destination : {}", options.destination.as_deref().unwrap_or(&destination).display());
    println!("dxc         : {} ({}), Shader Model {}", dxc.version, short_path(&dxc.path), options.sm.replace('_', "."));
    if let Some(notice) = dxc.notice() {
        println!("Note        : {notice}");
    }
    println!();

    let relative: Vec<String> = files.iter().map(slashed).collect();
    let mut import = Import { dxc: &dxc, options, source: &source, tree: &tree, found: Vec::new(), skipped: Vec::new(), searched: 0 };
    for (index, (file, relative)) in files.iter().zip(&relative).enumerate() {
        import.read(index, file, relative);
        if (index + 1) % 50 == 0 && index + 1 < files.len() {
            println!("  {} fichiers lus sur {}", index + 1, files.len());
        }
    }
    let Import { found, mut skipped, searched, .. } = import;

    let outputs = arrange(&names(&relative), &relative, &found);
    // Ce qu'`arrange` n'a placé nulle part : une étape d'amplification que rien ne suit.
    let placed: HashSet<usize> = outputs.iter().map(|output| output.found).collect();
    for (_, shader) in found.iter().enumerate().filter(|(i, _)| !placed.contains(i)) {
        skipped.push(Skipped {
            source: relative[shader.file].clone(),
            entry: Some(shader.entry.clone()),
            reason: Reason::UnsupportedStage,
            detail: "amplification sans mesh shader".into(),
        });
    }
    let mut written = Vec::new();
    for output in &outputs {
        let shader = &found[output.found];
        let file = format!("{}.{}.hlsl", output.name, output.stage);
        let path = destination.join(&file);
        let text = header(&relative[shader.file], &shader.entry, &options.sm) + &shader.text;
        fs::write(&path, text).map_err(|e| format!("{} : {e}", path.display()))?;
        written.push(Written { file, source: relative[shader.file].clone(), entry: shader.entry.clone(), stage: output.stage });
    }

    let report = Report {
        tool: "psobench",
        version: env!("CARGO_PKG_VERSION"),
        source: source.display().to_string(),
        dxc: &dxc.version,
        shader_model: &options.sm,
        defines: &options.defines,
        written: &written,
        skipped: &skipped,
    };
    let path = destination.join(REPORT);
    let json = serde_json::to_vec_pretty(&report).map_err(|e| e.to_string())?;
    fs::write(&path, json).map_err(|e| format!("{} : {e}", path.display()))?;

    for line in summary(&outputs, &skipped) {
        println!("{line}");
    }
    if searched > 0 {
        println!("Note     : {searched} fichier(s) incluaient un en-tête absent des chemins habituels, trouvé par son nom dans le dossier source");
    }
    println!("Détail   : {}", short_path(&path));
    Ok(if outputs.is_empty() { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}

#[cfg(test)]
mod tests {
    use super::*;

    // D3D_NAME et D3D_REGISTER_COMPONENT_TYPE.
    const POSITION: i32 = 1;
    const FLOAT: i32 = 3;

    fn position() -> Param {
        Param { semantic: "SV_Position".into(), index: 0, register: 0, system: POSITION, component: FLOAT, min_precision: 0, mask: 0b1111 }
    }

    fn uv(register: u32) -> Param {
        Param { semantic: "TEXCOORD".into(), index: 0, register, system: 0, component: FLOAT, min_precision: 0, mask: 0b0011 }
    }

    fn shader(file: usize, entry: &str, stage: Stage, inputs: Vec<Param>, outputs: Vec<Param>) -> Found {
        Found { file, entry: entry.into(), stage, text: String::new(), inputs, outputs, per_primitive: Vec::new() }
    }

    fn paths(list: &[&str]) -> Vec<String> {
        list.iter().map(|p| p.to_string()).collect()
    }

    /// Ce que `arrange` écrit, sous la forme `nom.étape <- rang du shader`.
    fn arranged(relative: &[&str], found: &[Found]) -> Vec<String> {
        let relative = paths(relative);
        arrange(&names(&relative), &relative, found).iter().map(|o| format!("{}.{} <- {}", o.name, o.stage, o.found)).collect()
    }

    #[test]
    fn the_stem_drops_the_extension_and_the_stage_suffix() {
        assert_eq!(stem("BlurCS.hlsl"), "BlurCS");
        assert_eq!(stem("vagues.cs.hlsl"), "vagues");
        assert_eq!(stem("Triangle.PS.HLSL"), "Triangle");
        assert_eq!(stem("a.b.hlsl"), "a.b");
        assert_eq!(stem(".vs.hlsl"), ".vs");
        assert_eq!(stem("é.hlsl"), "é");
    }

    #[test]
    fn names_are_short_and_grow_only_to_stay_unique() {
        let relative = paths(&[
            "Core/BlurCS.hlsl",
            "HelloTriangle/shaders.hlsl",
            "HelloTexture/shaders.hlsl",
            "Bundles/src/shaders.hlsl",
            "Fallback/src/Shaders.hlsl",
            "post fx/tone-map.ps.hlsl",
        ]);
        assert_eq!(
            names(&relative),
            ["BlurCS", "HelloTriangle_shaders", "HelloTexture_shaders", "Bundles_src_shaders", "Fallback_src_Shaders", "tone-map"]
        );
        // Deux chemins que rien ne distingue gardent leur nom : `arrange` les départage.
        assert_eq!(names(&paths(&["a.hlsl", "A.hlsl"])), ["a", "A"]);
    }

    #[test]
    fn a_marker_leaves_a_clean_common_name() {
        assert_eq!(without_marker("ModelViewerPS"), "ModelViewer");
        assert_eq!(without_marker("objectPS_alphatest"), "object_alphatest");
        assert_eq!(without_marker("blur_ps"), "blur");
        assert_eq!(without_marker("PSMain"), "Main");
        assert_eq!(without_marker("PS"), "PS");
        assert_eq!(without_marker("ecran"), "ecran");
    }

    #[test]
    fn one_vertex_and_one_pixel_entry_of_a_file_become_a_pipeline() {
        let found =
            [shader(0, "VSMain", Stage::Vs, vec![], vec![position(), uv(1)]), shader(0, "PSMain", Stage::Ps, vec![position(), uv(1)], vec![])];
        assert_eq!(arranged(&["demo/shaders.hlsl"], &found), ["shaders.ps <- 1", "shaders.vs <- 0"]);
    }

    #[test]
    fn entries_that_do_not_link_stay_apart() {
        let found = [shader(0, "VSMain", Stage::Vs, vec![], vec![position()]), shader(0, "PSMain", Stage::Ps, vec![position(), uv(1)], vec![])];
        assert_eq!(arranged(&["shaders.hlsl"], &found), ["shaders_PSMain.ps <- 1", "shaders_VSMain.vs <- 0"]);
    }

    #[test]
    fn each_pixel_entry_takes_the_vertex_entry_that_feeds_it() {
        let found = [
            shader(0, "VSQuad", Stage::Vs, vec![], vec![position(), uv(1)]),
            shader(0, "VSFlou", Stage::Vs, vec![], vec![position(), uv(1)]),
            shader(0, "PSCopie", Stage::Ps, vec![position(), uv(1)], vec![]),
            shader(0, "PSFlou", Stage::Ps, vec![position(), uv(1)], vec![]),
            shader(0, "CSMain", Stage::Cs, vec![], vec![]),
        ];
        assert_eq!(
            arranged(&["post.hlsl"], &found),
            ["post_CSMain.cs <- 4", "post_PSCopie.ps <- 2", "post_PSCopie.vs <- 0", "post_PSFlou.ps <- 3", "post_PSFlou.vs <- 1"]
        );
    }

    #[test]
    fn neighbour_files_pair_up_when_they_link() {
        let found = [
            shader(0, "main", Stage::Ps, vec![position(), uv(1)], vec![]),
            shader(1, "main", Stage::Vs, vec![], vec![position(), uv(1)]),
            shader(2, "main", Stage::Ps, vec![position(), uv(2)], vec![]),
            shader(3, "main", Stage::Vs, vec![], vec![position(), uv(1)]),
            shader(4, "main", Stage::Cs, vec![], vec![]),
        ];
        let relative = ["Model/ViewerPS.hlsl", "Model/ViewerVS.hlsl", "Model/depth_ps.hlsl", "Model/depth_vs.hlsl", "Model/Viewer.hlsl"];
        assert_eq!(arranged(&relative, &found), ["Viewer.cs <- 4", "Viewer.ps <- 0", "Viewer.vs <- 1", "depth_ps.ps <- 2", "depth_vs.vs <- 3"]);
    }

    #[test]
    fn two_outputs_never_share_a_file() {
        // Le nom commun de la paire est déjà celui d'un pixel shader seul.
        let found = [
            shader(0, "main", Stage::Ps, vec![position()], vec![]),
            shader(1, "main", Stage::Ps, vec![position()], vec![]),
            shader(2, "main", Stage::Vs, vec![], vec![position()]),
        ];
        assert_eq!(arranged(&["Ecran.hlsl", "EcranPS.hlsl", "EcranVS.hlsl"], &found), ["Ecran.ps <- 0", "Ecran_2.ps <- 1", "Ecran_2.vs <- 2"]);
    }

    #[test]
    fn a_missing_header_is_searched_by_name_nearest_first() {
        let message = "In file included from a.hlsl:3:\nb.hlsli:1:10: fatal error: 'Compat.h' file not found\n#include \"Compat.h\"";
        assert_eq!(missing_include(message), Some("Compat.h"));
        assert_eq!(missing_include("a.hlsl:9:2: error: inconnu"), None);

        let tree =
            paths(&["Compat.h", "Ombres/Compat.h", "Rayons/Compat.h", "Rayons/Commun/Outils.hlsli", "Rayons/AO/Shaders/AO.hlsl", "NotCompat.h"]);
        let nearest = |missing: &str, from: &str, tried: &[&str]| nearest_include(&tree, missing, from, &paths(tried));
        assert_eq!(nearest("Compat.h", "Rayons/AO/Shaders/AO.hlsl", &[]).as_deref(), Some("Rayons"));
        assert_eq!(nearest("Compat.h", "Rayons/AO/Shaders/AO.hlsl", &["Rayons"]).as_deref(), Some(""), "le suivant, si le premier n'a pas suffi");
        assert_eq!(nearest("Compat.h", "Ombres/Lumiere.hlsl", &[]).as_deref(), Some("Ombres"));
        assert_eq!(nearest("commun\\outils.hlsli", "Rayons/AO/Shaders/AO.hlsl", &[]).as_deref(), Some("Rayons"));
        assert_eq!(nearest("Absent.h", "Rayons/AO/Shaders/AO.hlsl", &[]), None);
        assert_eq!(nearest("../Compat.h", "Rayons/AO/Shaders/AO.hlsl", &[]), None);
    }

    #[test]
    fn the_header_says_what_run_needs_and_where_the_text_comes_from() {
        assert_eq!(header("Core/BlurCS.hlsl", "main", "6_6"), "// Importé par psobench depuis Core/BlurCS.hlsl, point d'entrée main.\n\n");
        let other = header("a/shaders.hlsl", "PSMain", "6_8");
        assert!(other.starts_with("// psobench: entry=PSMain sm=6_8\n"), "{other}");
    }

    fn mesh(file: usize, entry: &str, text: &str, outputs: Vec<Param>) -> Found {
        Found { text: text.into(), ..shader(file, entry, Stage::Ms, vec![], outputs) }
    }

    #[test]
    fn a_payload_is_a_whole_word() {
        assert!(takes_payload("void main(uint fil : SV_GroupThreadID, in payload Charge charge)"));
        assert!(!takes_payload("float payload_size; uint unpayload; // Payload"));
    }

    #[test]
    fn a_mesh_shader_takes_the_pixel_and_amplification_stages_of_its_file() {
        let found = [
            shader(0, "ASMain", Stage::As, vec![], vec![]),
            mesh(0, "MSMain", "in payload Charge charge", vec![position(), uv(1)]),
            shader(0, "PSMain", Stage::Ps, vec![position(), uv(1)], vec![]),
        ];
        assert_eq!(arranged(&["terrain.hlsl"], &found), ["terrain.as <- 0", "terrain.mesh <- 1", "terrain.ps <- 2"]);

        // Un pixel shader qu'il n'alimente pas reste à part, et le groupe prend le nom du mesh shader.
        let found = [
            shader(0, "ASMain", Stage::As, vec![], vec![]),
            mesh(0, "MSMain", "in payload Charge charge", vec![position()]),
            shader(0, "PSMain", Stage::Ps, vec![position(), uv(1)], vec![]),
        ];
        assert_eq!(arranged(&["terrain.hlsl"], &found), ["terrain_MSMain.as <- 0", "terrain_MSMain.mesh <- 1", "terrain_PSMain.ps <- 2"]);
    }

    #[test]
    fn neighbour_files_form_a_mesh_pipeline() {
        let relative =
            ["lod/MeshletAS.hlsl", "lod/MeshletMS.hlsl", "lod/MeshletPS.hlsl", "lod/CullAS.hlsl", "lod/SphereAS.hlsl", "lod/SphereMS.hlsl"];
        let found = [
            shader(0, "main", Stage::As, vec![], vec![]),
            mesh(1, "main", "in payload Charge charge", vec![position(), uv(1)]),
            shader(2, "main", Stage::Ps, vec![position(), uv(1)], vec![]),
            // Aucun mesh shader de ce nom.
            shader(3, "main", Stage::As, vec![], vec![]),
            // Un mesh shader de ce nom, mais qui ne reçoit pas de charge.
            shader(4, "main", Stage::As, vec![], vec![]),
            mesh(5, "main", "", vec![position()]),
        ];
        // Une étape d'amplification que rien ne suit n'est pas écrite.
        assert_eq!(arranged(&relative, &found), ["Meshlet.as <- 0", "Meshlet.mesh <- 1", "Meshlet.ps <- 2", "SphereMS.mesh <- 5"]);
    }

    #[test]
    fn a_pixel_shader_serves_its_vertex_and_its_mesh_neighbours() {
        let found = [
            shader(0, "main", Stage::Vs, vec![], vec![position(), uv(1)]),
            mesh(1, "main", "", vec![position(), uv(1)]),
            shader(2, "main", Stage::Ps, vec![position(), uv(1)], vec![]),
        ];
        assert_eq!(arranged(&["EcranVS.hlsl", "EcranMS.hlsl", "EcranPS.hlsl"], &found), ["Ecran.mesh <- 1", "Ecran.ps <- 2", "Ecran.vs <- 0"]);
    }

    #[test]
    fn the_summary_counts_pipelines_and_names_what_was_left() {
        let outputs = [
            Output { name: "a".into(), stage: "cs", found: 0 },
            Output { name: "b".into(), stage: "ps", found: 1 },
            Output { name: "b".into(), stage: "vs", found: 2 },
            Output { name: "c".into(), stage: "ps", found: 3 },
        ];
        assert_eq!(summary(&outputs, &[]), ["Importés : 4 shader(s) en 3 pipeline(s) (1 calcul, 1 vertex, 2 pixel)"]);

        // Un pixel shader sert le vertex shader et le mesh shader de son nom : deux pipelines.
        let with_mesh = [
            Output { name: "b".into(), stage: "mesh", found: 0 },
            Output { name: "b".into(), stage: "ps", found: 1 },
            Output { name: "b".into(), stage: "vs", found: 2 },
            Output { name: "d".into(), stage: "as", found: 3 },
            Output { name: "d".into(), stage: "mesh", found: 4 },
        ];
        assert_eq!(summary(&with_mesh, &[]), ["Importés : 5 shader(s) en 3 pipeline(s) (0 calcul, 1 vertex, 1 pixel, 2 mesh, 1 amplification)"]);

        let skipped = |entry: Option<&str>, reason, detail: &str| Skipped {
            source: "f.hlsl".into(),
            entry: entry.map(str::to_string),
            reason,
            detail: detail.into(),
        };
        let left = [
            skipped(Some("GS"), Reason::UnsupportedStage, "géométrie"),
            skipped(Some("HS"), Reason::UnsupportedStage, "tessellation"),
            skipped(Some("DS"), Reason::UnsupportedStage, "tessellation"),
            skipped(None, Reason::NoEntry, "aucun point d'entrée reconnu"),
            skipped(Some("main"), Reason::Compile, "f.hlsl:3:1: warning: bof\nf.hlsl:9:2: error: inconnu"),
        ];
        let lines = summary(&outputs, &left);
        assert_eq!(lines[1], "Laissés  : 5");
        assert_eq!(lines[2], "     3  étape pas encore prise en charge (géométrie 1, tessellation 2)");
        assert_eq!(lines[3], "     1  fichier(s) sans point d'entrée reconnu");
        assert_eq!(lines[4], "     1  point(s) d'entrée refusé(s) par dxc");
        assert_eq!(lines[5], "  f.hlsl (main) : f.hlsl:9:2: error: inconnu");
    }
}
