//! psobench : banc de test de compilation de pipelines Direct3D 12.
//!
//! Le parent compile les shaders HLSL (dxc) et prépare chaque pipeline. La création du
//! pipeline, là où le compilateur du pilote graphique travaille, se fait dans un processus
//! enfant par pipeline : un plantage ou un blocage du pilote n'emporte que cet enfant.

mod adapters;
mod child;
mod dxc;
mod hlsl;
mod import;
mod job;
mod plan;
mod reduce;
mod report;
mod rootsig;
mod runner;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use report::{Row, Status};

const USAGE: &str = "\
psobench : banc de test de compilation de pipelines Direct3D 12

Utilisation :
  psobench list
      Liste les cartes graphiques et leur pilote.

  psobench run <dossier> [options]
      Compile chaque shader HLSL du dossier, puis crée son pipeline sur la carte
      choisie, dans un processus séparé.

  psobench reduce <fichier.hlsl> [options]
      Réduit un shader dont le pipeline plante, se bloque ou est refusé aux seules
      lignes qui suffisent à reproduire ce défaut.

  psobench import <source> <destination> [options]
      Prépare les shaders d'un autre projet pour « run » : déroule les #include et les
      macros, reconnaît les points d'entrée de chaque fichier et écrit un fichier
      autonome par shader, nommé comme « run » l'attend.

Options :
  --adapter <n|texte>   Carte à tester : numéro de « list » ou partie du nom,
                        « 7900 » compris (par défaut : la carte matérielle qui a
                        le plus de mémoire vidéo, marquée dans « list »)
  --timeout <secondes>  Délai avant de déclarer un pipeline bloqué (par défaut : 60)
  --sm <6_x>            Shader Model par défaut (par défaut : 6_6)
  --dxc <chemin>        Dossier ou fichier de dxcompiler.dll
  --out <dossier>       Dossier des binaires et du rapport (par défaut : psobench-out)
  --validate            Active la couche de débogage D3D12, pour le motif des refus
  --keep-cache          Laisse le cache de shaders du pilote répondre (par défaut,
                        chaque shader reçoit un nom unique pour le contourner)

Options de « import » (avec --sm et --dxc) :
  --define <NOM[=VALEUR]>  Macro définie pendant le prétraitement, répétable
  --include <dossier>      Dossier d'en-têtes supplémentaire, répétable

Fichiers reconnus : nom.cs.hlsl (calcul), nom.vs.hlsl et nom.ps.hlsl (graphique),
nom.mesh.hlsl avec, s'il y en a, nom.as.hlsl et nom.ps.hlsl (maillage).
Un .ps.hlsl seul reçoit un vertex shader généré, un .mesh.hlsl seul un pixel shader généré.
";

/// Le Shader Model utilisé quand rien d'autre n'est demandé.
const DEFAULT_SM: &str = "6_6";

#[derive(Debug, PartialEq)]
struct Options {
    /// Le dossier de shaders de `run` et de `import`, ou le fichier de `reduce`.
    path: PathBuf,
    /// Le dossier où `import` écrit.
    destination: Option<PathBuf>,
    /// Les macros et les dossiers d'en-têtes de `import`.
    defines: Vec<String>,
    includes: Vec<PathBuf>,
    adapter: Option<String>,
    timeout: u64,
    sm: String,
    dxc: Option<PathBuf>,
    out: PathBuf,
    validate: bool,
    keep_cache: bool,
}

/// Lit les arguments d'une commande. `paths` : le nombre de chemins qu'elle attend.
fn parse(args: &[String], paths: usize) -> Result<Options, String> {
    let mut options = Options {
        path: PathBuf::new(),
        destination: None,
        defines: Vec::new(),
        includes: Vec::new(),
        adapter: None,
        timeout: 60,
        sm: DEFAULT_SM.to_string(),
        dxc: None,
        out: PathBuf::from("psobench-out"),
        validate: false,
        keep_cache: false,
    };
    let mut given: Vec<PathBuf> = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let mut value = |name: &str| rest.next().cloned().ok_or_else(|| format!("{name} attend une valeur"));
        match arg.as_str() {
            "--adapter" => options.adapter = Some(value("--adapter")?),
            "--timeout" => options.timeout = value("--timeout")?.parse().map_err(|_| "--timeout attend un nombre de secondes".to_string())?,
            "--sm" => options.sm = value("--sm")?.replace('.', "_"),
            "--dxc" => options.dxc = Some(PathBuf::from(value("--dxc")?)),
            "--out" => options.out = PathBuf::from(value("--out")?),
            "--validate" => options.validate = true,
            "--keep-cache" => options.keep_cache = true,
            "--define" => options.defines.push(value("--define")?),
            "--include" => options.includes.push(PathBuf::from(value("--include")?)),
            other if other.starts_with("--") => return Err(format!("option inconnue : {other}")),
            other if given.len() < paths => given.push(PathBuf::from(other)),
            other => return Err(format!("argument en trop : {other}")),
        }
    }
    let mut given = given.into_iter();
    options.path = given.next().ok_or(if paths == 2 { "il manque le dossier source" } else { "il manque le dossier ou le fichier à tester" })?;
    options.destination = given.next();
    if paths == 2 && options.destination.is_none() {
        return Err("il manque le dossier de destination".into());
    }
    Ok(options)
}

/// Ce dont un test a besoin, ouvert une fois : la carte, le compilateur, le chemin du programme.
struct Session {
    adapter: adapters::Adapter,
    dxc: dxc::Dxc,
    exe: PathBuf,
    /// Suffixe des points d'entrée pendant ce lancement. `None` : le cache du pilote peut répondre.
    salt: Option<String>,
    simulation: Option<runner::Simulation>,
}

impl Session {
    fn open(options: &Options) -> Result<Session, String> {
        let found = adapters::list().map_err(|e| format!("impossible de lister les cartes : {e}"))?;
        Ok(Session {
            adapter: adapters::pick(&found, options.adapter.as_deref())?.clone(),
            dxc: dxc::Dxc::load(options.dxc.as_deref())?,
            exe: std::env::current_exe().map_err(|e| format!("chemin de psobench : {e}"))?,
            salt: if options.keep_cache { None } else { Some(new_salt()) },
            simulation: runner::Simulation::from_env(),
        })
    }

    fn context<'a>(&'a self, options: &'a Options) -> plan::Context<'a> {
        plan::Context {
            dxc: &self.dxc,
            sm: &options.sm,
            adapter: &self.adapter,
            out: &options.out,
            validate: options.validate,
            disable_cache: !options.keep_cache,
            salt: self.salt.as_deref(),
        }
    }

    fn describe(&self) {
        let driver = self.adapter.driver.as_deref().unwrap_or("inconnu");
        println!("Carte   : {} [{:04X}:{:04X}], pilote {driver}", self.adapter.name, self.adapter.vendor, self.adapter.device);
        println!("dxc     : {} ({})", self.dxc.version, short_path(&self.dxc.path));
        if let Some(notice) = self.dxc.notice() {
            println!("Note    : {notice}");
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or_default();
    // Les commandes qui testent sur une carte ouvrent une session ; `import` n'a besoin que de dxc.
    let on_adapter = |command: fn(&Options, &Session) -> Result<ExitCode, String>| {
        parse(rest, 1).and_then(|options| {
            let session = Session::open(&options)?;
            command(&options, &session)
        })
    };
    let done = match args.first().map(String::as_str) {
        Some("--child") => return child::main(args.get(1)),
        Some("list") => return list(),
        Some("run") => on_adapter(run),
        Some("reduce") => on_adapter(reduce::command),
        Some("import") => parse(rest, 2).and_then(|options| import::command(&options)),
        _ => {
            print!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match done {
        Ok(code) => code,
        Err(message) => {
            eprintln!("psobench : {message}");
            ExitCode::from(2)
        }
    }
}

fn list() -> ExitCode {
    match adapters::list() {
        Ok(found) => {
            // La carte qu'un test prend quand on ne lui en désigne aucune.
            let default = adapters::pick(&found, None).ok().map(|a| a.index);
            for a in &found {
                println!(
                    "{:>2}  {}  [{} {:04X}:{:04X}]  {:.0} Go  pilote {}{}{}",
                    a.index,
                    a.name,
                    a.vendor_name(),
                    a.vendor,
                    a.device,
                    a.vram as f64 / (1u64 << 30) as f64,
                    a.driver.as_deref().unwrap_or("inconnu"),
                    if a.software { "  (logicielle)" } else { "" },
                    if default == Some(a.index) { "  (par défaut)" } else { "" },
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("psobench : impossible de lister les cartes : {e}");
            ExitCode::FAILURE
        }
    }
}

#[derive(serde::Serialize)]
struct Report<'a> {
    tool: &'static str,
    version: &'static str,
    unix_time: u64,
    adapter: &'a str,
    vendor_id: String,
    device_id: String,
    driver: Option<&'a str>,
    dxc: &'a str,
    shader_model: &'a str,
    /// Suffixe des points d'entrée pendant ce test. `null` : le cache du pilote a pu répondre.
    entry_salt: Option<&'a str>,
    debug_layer: bool,
    results: &'a [Row],
}

/// Un suffixe différent à chaque lancement.
fn new_salt() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0) as u64;
    let mixed = (nanos ^ (std::process::id() as u64).rotate_left(32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    format!("{:08x}", (mixed >> 32) as u32)
}

/// Le chemin tel qu'on le taperait depuis le dossier courant, quand c'est possible.
fn short_path(path: &Path) -> String {
    let relative = std::env::current_dir().ok().and_then(|here| path.strip_prefix(here).ok().map(Path::to_path_buf));
    relative.unwrap_or_else(|| path.to_path_buf()).display().to_string()
}

fn run(options: &Options, session: &Session) -> Result<ExitCode, String> {
    if !options.path.is_dir() {
        return Err(format!("{} n'est pas un dossier", options.path.display()));
    }
    let (pipelines, notes) = plan::discover(&options.path)?;
    std::fs::create_dir_all(&options.out).map_err(|e| format!("{} : {e}", options.out.display()))?;

    session.describe();
    println!("Dossier : {} ({} pipeline(s), Shader Model {})", options.path.display(), pipelines.len(), options.sm.replace('_', "."));
    for note in &notes {
        println!("Note    : {note}");
    }
    println!();
    if pipelines.is_empty() {
        return Err("aucun shader reconnu dans ce dossier".into());
    }

    let context = session.context(options);
    let width = pipelines.iter().map(|p| p.name.chars().count()).max().unwrap_or(8).max(8);
    println!("  {:<width$}  {:<9}  {:<12}  {:>9}  détail", "pipeline", "type", "résultat", "temps");

    let mut rows: Vec<Row> = Vec::new();
    let mut validated: Option<bool> = None;
    for pipeline in &pipelines {
        let kind = runner::kind_label(pipeline.kind());
        // Le nom d'abord : si le pilote se bloque, on voit sur quel pipeline.
        print!("  {:<width$}  {:<9}  ", pipeline.name, kind);
        let _ = std::io::stdout().flush();
        let row = match plan::prepare(&context, pipeline) {
            Ok(prepared) => {
                let run = runner::execute(&session.exe, &prepared, Duration::from_secs(options.timeout), session.simulation.as_ref());
                if let Some(state) = run.validated {
                    validated = Some(validated.unwrap_or(true) && state);
                }
                run.row
            }
            Err(message) => Row {
                name: pipeline.name.clone(),
                kind,
                status: Status::Skipped,
                signature: "skipped".into(),
                ms: None,
                detail: report::main_line(&message),
                removed_reason: None,
                stack: None,
                message: Some(message),
                job: None,
            },
        };
        println!("{:<12}  {:>9}  {}", row.status.label(), report::milliseconds(row.ms), row.detail);
        rows.push(row);
    }

    println!();
    println!("Bilan : {}", report::summary(&rows));
    match &session.salt {
        Some(salt) => println!("Cache contourné : les points d'entrée portent le suffixe _{salt}, le pilote ne les a donc jamais vus."),
        None => println!("Cache conservé (--keep-cache) : un pipeline déjà vu peut sortir du cache du pilote sans être recompilé."),
    }
    if options.validate && validated == Some(false) {
        println!(
            "Couche de débogage absente : installe « Outils graphiques » dans les fonctionnalités facultatives de Windows pour que --validate explique les refus."
        );
    }
    for row in rows.iter().filter(|r| r.status.is_driver_fault()) {
        if let Some(job) = &row.job {
            println!("Rejouer {} : psobench --child \"{job}\"", row.name);
        }
    }

    let report = Report {
        tool: "psobench",
        version: env!("CARGO_PKG_VERSION"),
        unix_time: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        adapter: &session.adapter.name,
        vendor_id: format!("{:04X}", session.adapter.vendor),
        device_id: format!("{:04X}", session.adapter.device),
        driver: session.adapter.driver.as_deref(),
        dxc: &session.dxc.version,
        shader_model: &options.sm,
        entry_salt: session.salt.as_deref(),
        debug_layer: options.validate && validated == Some(true),
        results: &rows,
    };
    let path = options.out.join("rapport.json");
    let json = serde_json::to_vec_pretty(&report).map_err(|e| e.to_string())?;
    std::fs::write(&path, json).map_err(|e| format!("{} : {e}", path.display()))?;
    println!("Rapport : {}", path.display());

    Ok(if rows.iter().any(|r| r.status.is_driver_fault()) { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn a_path_alone_takes_the_defaults() {
        let options = parse(&args(&["shaders"]), 1).unwrap();
        assert_eq!(options.path, PathBuf::from("shaders"));
        assert_eq!((options.timeout, options.sm.as_str(), options.out.as_path()), (60, "6_6", Path::new("psobench-out")));
        assert!(!options.validate && !options.keep_cache && options.adapter.is_none() && options.dxc.is_none());
    }

    #[test]
    fn options_are_read_in_any_order() {
        let options =
            parse(&args(&["--timeout", "5", "--sm", "6.5", "shaders", "--adapter", "RX 7900", "--out", "ailleurs", "--validate", "--keep-cache"]), 1)
                .unwrap();
        assert_eq!(options.timeout, 5);
        assert_eq!(options.sm, "6_5", "6.5 et 6_5 disent la même chose");
        assert_eq!(options.adapter.as_deref(), Some("RX 7900"));
        assert_eq!(options.out, PathBuf::from("ailleurs"));
        assert!(options.validate && options.keep_cache);
    }

    #[test]
    fn mistakes_are_named() {
        let error = |words: &[&str]| parse(&args(words), 1).unwrap_err();
        assert!(error(&[]).contains("il manque le dossier ou le fichier"));
        assert!(error(&["shaders", "--timeout"]).contains("--timeout attend une valeur"));
        assert!(error(&["shaders", "--timeout", "vite"]).contains("nombre de secondes"));
        assert!(error(&["shaders", "--vite"]).contains("option inconnue : --vite"));
        assert!(error(&["shaders", "autre"]).contains("argument en trop : autre"));
    }

    #[test]
    fn import_takes_a_source_a_destination_and_repeatable_options() {
        let options =
            parse(&args(&["moteur/shaders", "--define", "HLSL6", "corpus", "--include", "commun", "--define", "N=4", "--sm", "6_8"]), 2).unwrap();
        assert_eq!((options.path.as_path(), options.destination.as_deref()), (Path::new("moteur/shaders"), Some(Path::new("corpus"))));
        assert_eq!(options.defines, ["HLSL6", "N=4"]);
        assert_eq!(options.includes, [PathBuf::from("commun")]);
        assert_eq!(options.sm, "6_8");

        let error = |words: &[&str]| parse(&args(words), 2).unwrap_err();
        assert!(error(&[]).contains("il manque le dossier source"));
        assert!(error(&["moteur"]).contains("il manque le dossier de destination"));
        assert!(error(&["moteur", "corpus", "encore"]).contains("argument en trop : encore"));
    }

    #[test]
    fn a_salt_is_eight_hexadecimal_digits() {
        let salt = new_salt();
        assert_eq!(salt.len(), 8);
        assert!(salt.chars().all(|c| c.is_ascii_hexdigit()), "{salt}");
    }
}
