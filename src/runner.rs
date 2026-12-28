//! Le parent lance un enfant par pipeline, l'attend avec un délai, puis classe ce qui s'est passé.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::child::{CRASH_TAG, PANIC_CODE, STACK_TAG};
use crate::job::{ChildStatus, Kind, Outcome};
use crate::plan::Prepared;
use crate::report::{exception_name, first_line, hresult_text, RemovedReason, Row, Status};

pub struct Run {
    pub row: Row,
    /// La couche de débogage a-t-elle pu être activée ? `None` : l'enfant n'est pas allé assez loin pour le dire.
    pub validated: Option<bool>,
}

pub fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Compute => "calcul",
        Kind::Graphics => "graphique",
        Kind::Mesh => "maillage",
    }
}

/// Comment l'enfant a fini, vu du parent.
#[derive(Debug)]
pub enum Waited {
    Exited { code: u32, stdout: String, stderr: String },
    TimedOut,
    NotStarted(String),
}

/// Un pilote qui plante sur commande, ça ne se trouve pas. Pour vérifier le banc lui-même, la
/// variable `PSOBENCH_SIMULATE` fait jouer ce rôle à l'enfant : `crash` (violation d'accès),
/// `throw` (exception C++ que personne ne rattrape), `jump` (appel par un pointeur qui ne mène
/// nulle part), `overflow` (débordement de pile), `hang` ou `lost`. Suivi de `-if:TEXTE`, comme
/// dans `crash-if:TEXTE`, le mot ne vaut que pour les pipelines dont la source contient TEXTE.
/// `panic` imite une erreur de psobench lui-même.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Simulation {
    fault: &'static str,
    marker: Option<String>,
}

impl Simulation {
    pub const VARIABLE: &'static str = "PSOBENCH_SIMULATE";

    pub fn from_env() -> Option<Simulation> {
        Simulation::parse(&std::env::var(Simulation::VARIABLE).ok()?)
    }

    fn parse(text: &str) -> Option<Simulation> {
        let (word, marker) = match text.split_once(':') {
            Some((word, marker)) => (word, Some(marker.to_string())),
            None => (text, None),
        };
        let fault = match (word, marker.is_some()) {
            ("crash", false) | ("crash-if", true) => "crash",
            ("throw", false) | ("throw-if", true) => "throw",
            ("jump", false) | ("jump-if", true) => "jump",
            ("panic", false) | ("panic-if", true) => "panic",
            ("overflow", false) | ("overflow-if", true) => "overflow",
            ("hang", false) | ("hang-if", true) => "hang",
            ("lost", false) | ("lost-if", true) => "lost",
            _ => return None,
        };
        Some(Simulation { fault, marker })
    }

    /// Ce que l'enfant chargé de cette source doit imiter, s'il doit imiter quelque chose.
    fn fault_for(&self, source: &str) -> Option<&'static str> {
        match &self.marker {
            Some(marker) if !source.contains(marker.as_str()) => None,
            _ => Some(self.fault),
        }
    }
}

pub fn execute(exe: &Path, prepared: &Prepared, timeout: Duration, simulation: Option<&Simulation>) -> Run {
    let fault = simulation.and_then(|s| s.fault_for(&prepared.source_text));
    let waited = wait(exe, &prepared.job_path, timeout, fault);
    classify(prepared, timeout, waited)
}

fn wait(exe: &Path, job_path: &Path, timeout: Duration, fault: Option<&str>) -> Waited {
    let mut command = Command::new(exe);
    command.arg("--child").arg(job_path).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // L'enfant ne lit que le nom de la faute : c'est le parent qui décide pour qui.
    command.env_remove(Simulation::VARIABLE);
    if let Some(fault) = fault {
        command.env(Simulation::VARIABLE, fault);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => return Waited::NotStarted(e.to_string()),
    };

    // Les deux sorties sont lues à part, pour qu'un enfant bavard ne se bloque pas sur un tube plein.
    let mut stdout = child.stdout.take().expect("sortie standard de l'enfant");
    let mut stderr = child.stderr.take().expect("sortie d'erreur de l'enfant");
    let read_out = thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    });
    let read_err = thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    });

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => thread::sleep(Duration::from_millis(2)),
            Err(_) => break None,
        }
    };
    let stdout = read_out.join().unwrap_or_default();
    let stderr = read_err.join().unwrap_or_default();
    match status {
        Some(status) => Waited::Exited { code: status.code().unwrap_or(-1) as u32, stdout, stderr },
        None => Waited::TimedOut,
    }
}

/// Du code de sortie et des deux sorties de l'enfant à une ligne de résultat.
pub fn classify(prepared: &Prepared, timeout: Duration, waited: Waited) -> Run {
    let row = |status: Status, signature: String, ms: Option<f64>, detail: String, message: Option<String>| Row {
        name: prepared.job.name.clone(),
        kind: kind_label(prepared.job.kind),
        status,
        signature,
        ms,
        detail,
        removed_reason: None,
        stack: None,
        message,
        job: Some(prepared.job_path.display().to_string()),
    };
    let setup = |detail: String, message: Option<String>| Run { row: row(Status::Setup, "setup".into(), None, detail, message), validated: None };

    let (code, stdout, stderr) = match waited {
        Waited::NotStarted(error) => return setup(format!("lancement du processus enfant : {error}"), None),
        Waited::TimedOut => {
            let detail = format!("aucune réponse après {} s, processus arrêté", timeout.as_secs());
            return Run { row: row(Status::Hung, "hung".into(), None, detail, None), validated: None };
        }
        Waited::Exited { code, stdout, stderr } => (code, stdout, stderr),
    };

    if code == 0 {
        let Some(outcome) = stdout.lines().rev().find_map(|line| serde_json::from_str::<Outcome>(line).ok()) else {
            return setup("réponse illisible du processus enfant".into(), Some(stdout));
        };
        let validated = Some(outcome.validated);
        // Un refus ou une carte perdue : le code d'erreur, son nom, le message, puis ce que
        // psobench a remarqué en préparant le pipeline, qui explique souvent le refus.
        let error = |status: Status, word: &str| {
            let hresult = outcome.hresult.unwrap_or(0);
            let mut text = hresult_text(hresult);
            // Pour une carte perdue, la raison que Direct3D en donne, quand elle dit autre chose
            // que l'appel raté. Le rapport, lui, la garde dans tous les cas.
            let removed = outcome.removed_reason.filter(|_| status == Status::Lost);
            if let Some(reason) = removed.filter(|&reason| reason != hresult) {
                text += &format!(", raison : {}", hresult_text(reason));
            }
            if let Some(message) = outcome.message.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
                text += &format!(" {message}");
            }
            if let Some(note) = &prepared.note {
                text += &format!(" ; {note}");
            }
            Row {
                removed_reason: removed.map(RemovedReason::of),
                ..row(status, format!("{word}:{hresult:08X}"), Some(outcome.ms), first_line(&text), Some(text))
            }
        };
        let row = match outcome.status {
            ChildStatus::Ok => row(Status::Ok, "ok".into(), Some(outcome.ms), prepared.note.clone().unwrap_or_default(), None),
            ChildStatus::Refused => error(Status::Refused, "refused"),
            ChildStatus::Lost => error(Status::Lost, "lost"),
            ChildStatus::Setup => {
                let message = outcome.message.clone().unwrap_or_default();
                row(Status::Setup, "setup".into(), None, first_line(&message), Some(message))
            }
        };
        return Run { row, validated };
    }

    // C'est psobench lui-même qui s'est arrêté sur une erreur, pas le pilote.
    if code == PANIC_CODE {
        return setup(format!("erreur interne de psobench : {}", first_line(&stderr)), Some(stderr));
    }

    let mut detail = format!("0x{code:08X}");
    let mut signature = format!("crashed:{code:08X}");
    if let Some(name) = exception_name(code) {
        detail += &format!(" ({name})");
    }
    // La pile d'appels, quand l'enfant a pu la remonter.
    let frames: Vec<String> = stderr
        .lines()
        .find_map(|line| line.strip_prefix(STACK_TAG))
        .map(|rest| rest.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default();
    if let Some(line) = stderr.lines().find(|line| line.starts_with(CRASH_TAG)) {
        let field = |key: &str| line.split_whitespace().find_map(|token| token.strip_prefix(key));
        if let (Some(module), Some(offset)) = (field("module="), field("offset=")) {
            // L'exception a eu lieu dans `module`. Si c'est Windows ou la bibliothèque C, c'est
            // pour le compte d'un appelant, et c'est lui que le résultat met en cause.
            match blamed(&frames).filter(|(caller, _)| !caller.eq_ignore_ascii_case(module)) {
                Some((caller, at)) if relays(module) || module == "?" => {
                    detail += &format!(" dans {caller}+{at}, via {module}+{offset}");
                    signature += &format!(":{caller}");
                }
                _ => {
                    detail += &format!(" dans {module}+{offset}");
                    signature += &format!(":{module}");
                }
            }
        }
    }
    let stack = Some(frames).filter(|frames| !frames.is_empty());
    Run { row: Row { stack, ..row(Status::Crashed, signature, None, detail, None) }, validated: None }
}

/// Windows et la bibliothèque C : les modules par lesquels un autre signale sa propre faute.
/// `throw` passe par KERNELBASE.dll, un tas corrompu se remarque dans ntdll.dll, `abort` et
/// `memcpy` sont dans la bibliothèque C.
fn relays(module: &str) -> bool {
    let name = module.to_ascii_lowercase();
    ["ntdll.dll", "kernelbase.dll", "kernel32.dll"].contains(&name.as_str())
        || ["ucrtbase", "vcruntime", "msvcp", "msvcr"].iter().any(|prefix| name.starts_with(prefix))
}

/// Dans une pile d'appels, le premier module qui n'est ni Windows ni la bibliothèque C, avec
/// son décalage : celui pour le compte de qui l'exception a été levée.
fn blamed(frames: &[String]) -> Option<(&str, &str)> {
    frames.iter().filter_map(|frame| frame.rsplit_once('+')).find(|(module, _)| *module != "?" && !relays(module))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::Job;
    use std::path::PathBuf;

    fn prepared(note: Option<&str>) -> Prepared {
        Prepared {
            job: Job {
                name: "essai".into(),
                kind: Kind::Compute,
                luid_high: 0,
                luid_low: 0,
                adapter: String::new(),
                vendor: 0,
                device: 0,
                root_signature: PathBuf::new(),
                cs: None,
                vs: None,
                ps: None,
                amp: None,
                ms: None,
                input_layout: Vec::new(),
                rt_formats: Vec::new(),
                validate: false,
                disable_cache: false,
            },
            job_path: PathBuf::from("job.json"),
            note: note.map(str::to_string),
            source_text: String::new(),
        }
    }

    #[test]
    fn a_simulation_is_for_every_pipeline_or_for_those_with_a_marker() {
        let all = Simulation::parse("crash").unwrap();
        assert_eq!(all.fault_for("n'importe quoi"), Some("crash"));
        assert_eq!(Simulation::parse("hang").unwrap().fault_for(""), Some("hang"));
        assert_eq!(Simulation::parse("lost").unwrap().fault_for(""), Some("lost"));
        assert_eq!(Simulation::parse("lost-if:Texture").unwrap().fault_for("Texture2D t;"), Some("lost"));
        assert_eq!(Simulation::parse("throw").unwrap().fault_for(""), Some("throw"));
        assert_eq!(Simulation::parse("throw-if:Texture").unwrap().fault_for("Buffer b;"), None);
        assert_eq!(Simulation::parse("panic-if:Texture").unwrap().fault_for("Texture2D t;"), Some("panic"));
        assert_eq!(Simulation::parse("overflow").unwrap().fault_for(""), Some("overflow"));
        assert_eq!(Simulation::parse("jump").unwrap().fault_for(""), Some("jump"));

        let marked = Simulation::parse("hang-if:WavePrefixSum").unwrap();
        assert_eq!(marked.fault_for("x = WavePrefixSum(v);"), Some("hang"));
        assert_eq!(marked.fault_for("x = WaveActiveSum(v);"), None);

        // Le texte cherché peut contenir des deux-points.
        assert_eq!(Simulation::parse("crash-if:a : b").unwrap().fault_for("float a : b;"), Some("crash"));
    }

    #[test]
    fn an_unknown_simulation_is_ignored() {
        for text in ["", "explose", "crash-if", "crash:texte", "hang:texte", "lost-if", "lost:texte", "throw-if", "throw:texte", "panic:texte"] {
            assert_eq!(Simulation::parse(text), None, "{text}");
        }
    }

    fn exited(code: u32, stdout: &str, stderr: &str) -> Waited {
        Waited::Exited { code, stdout: stdout.into(), stderr: stderr.into() }
    }

    fn classified(note: Option<&str>, waited: Waited) -> Run {
        classify(&prepared(note), Duration::from_secs(7), waited)
    }

    #[test]
    fn a_created_pipeline_keeps_its_time_and_the_note() {
        let answer = r#"{"status":"ok","ms":12.5,"hresult":null,"message":null,"validated":true}"#;
        let run = classified(Some("vertex shader généré"), exited(0, answer, ""));
        assert_eq!(run.row.status, Status::Ok);
        assert_eq!(run.row.signature, "ok");
        assert_eq!(run.row.ms, Some(12.5));
        assert_eq!(run.row.detail, "vertex shader généré");
        assert_eq!(run.validated, Some(true));
    }

    #[test]
    fn a_refusal_names_the_error_and_adds_what_was_noticed() {
        let answer = r#"{"status":"refused","ms":0.4,"hresult":2147942487,"message":"Paramètre incorrect.","validated":false}"#;
        let run = classified(Some("les sorties ne couvrent pas les entrées"), exited(0, answer, ""));
        assert_eq!(run.row.status, Status::Refused);
        assert_eq!(run.row.signature, "refused:80070057");
        assert_eq!(run.row.detail, "E_INVALIDARG (0x80070057) Paramètre incorrect. ; les sorties ne couvrent pas les entrées");
        assert_eq!(run.validated, Some(false));
    }

    #[test]
    fn a_lost_device_is_a_driver_fault_with_its_reason() {
        // L'appel raté ne dit que « carte retirée ». La raison, elle, dit que la carte s'est bloquée.
        let answer = r#"{"status":"lost","ms":3.0,"hresult":2289696773,"removed_reason":2289696774,"message":null,"validated":false}"#;
        let run = classified(None, exited(0, answer, ""));
        assert_eq!(run.row.status, Status::Lost);
        assert!(run.row.status.is_driver_fault());
        assert_eq!(run.row.signature, "lost:887A0005");
        assert_eq!(run.row.detail, "DXGI_ERROR_DEVICE_REMOVED (0x887A0005), raison : DXGI_ERROR_DEVICE_HUNG (0x887A0006)");
        assert_eq!(run.row.removed_reason, Some(RemovedReason { code: "0x887A0006".into(), name: Some("DXGI_ERROR_DEVICE_HUNG") }));
    }

    #[test]
    fn a_reason_that_repeats_the_error_is_kept_but_not_shown_twice() {
        let answer = r#"{"status":"lost","ms":3.0,"hresult":2289696773,"removed_reason":2289696773,"message":"Carte retirée.","validated":false}"#;
        let run = classified(Some("vertex shader généré"), exited(0, answer, ""));
        assert_eq!(run.row.detail, "DXGI_ERROR_DEVICE_REMOVED (0x887A0005) Carte retirée. ; vertex shader généré");
        assert_eq!(run.row.removed_reason, Some(RemovedReason::of(0x887A_0005)));
    }

    #[test]
    fn a_reason_without_a_name_is_kept_as_its_code() {
        let answer = r#"{"status":"lost","ms":3.0,"hresult":2289696773,"removed_reason":2289697023,"message":null,"validated":false}"#;
        let run = classified(None, exited(0, answer, ""));
        assert_eq!(run.row.detail, "DXGI_ERROR_DEVICE_REMOVED (0x887A0005), raison : 0x887A00FF");
        assert_eq!(run.row.removed_reason, Some(RemovedReason { code: "0x887A00FF".into(), name: None }));
    }

    #[test]
    fn an_answer_without_a_reason_is_still_read() {
        // La réponse d'un enfant d'avant ce champ : la carte est perdue, sans qu'on sache pourquoi.
        let old = r#"{"status":"lost","ms":3.0,"hresult":2289696773,"message":null,"validated":false}"#;
        let run = classified(None, exited(0, old, ""));
        assert_eq!((run.row.status, run.row.removed_reason.clone()), (Status::Lost, None));
        assert_eq!(run.row.detail, "DXGI_ERROR_DEVICE_REMOVED (0x887A0005)");

        // Un refus n'a pas de raison à garder.
        let refused = r#"{"status":"refused","ms":0.4,"hresult":2147942487,"removed_reason":null,"message":null,"validated":false}"#;
        assert_eq!(classified(None, exited(0, refused, "")).row.removed_reason, None);
    }

    #[test]
    fn the_child_writes_the_reason_in_its_answer() {
        let outcome = Outcome { status: ChildStatus::Lost, hresult: Some(0x887A_0005), removed_reason: Some(0x887A_0020), ..Default::default() };
        let line = serde_json::to_string(&outcome).unwrap();
        assert!(line.contains(r#""removed_reason":2289696800"#), "{line}");
        assert_eq!(serde_json::from_str::<Outcome>(&line).unwrap(), outcome);
    }

    #[test]
    fn a_crash_is_read_from_the_exit_code_and_the_tagged_line() {
        let stderr = "bruit\nPSOBENCH-CRASH code=0xC0000005 module=amdxc64.dll offset=0x1A2B3C\n";
        let run = classified(None, exited(0xC000_0005, "", stderr));
        assert_eq!(run.row.status, Status::Crashed);
        assert_eq!(run.row.signature, "crashed:C0000005:amdxc64.dll");
        assert_eq!(run.row.detail, "0xC0000005 (violation d'accès) dans amdxc64.dll+0x1A2B3C");
        assert_eq!(run.row.ms, None);
    }

    /// Ce qu'un enfant écrit en plantant : l'endroit de l'exception, puis la pile d'appels.
    fn crashed(code: u32, place: &str, stack: &str) -> Run {
        let (module, offset) = place.rsplit_once('+').unwrap();
        let mut stderr = format!("PSOBENCH-CRASH code=0x{code:08X} module={module} offset={offset}\n");
        if !stack.is_empty() {
            stderr += &format!("PSOBENCH-STACK {stack}\n");
        }
        classified(None, exited(code, "", &stderr))
    }

    #[test]
    fn an_exception_raised_through_windows_is_blamed_on_its_caller() {
        // `throw` dans le pilote : Windows lève l'exception depuis KERNELBASE.dll, pour son compte.
        let stack = "KERNELBASE.dll+0xC56CA VCRUNTIME140.dll+0x6BA8 amdxc64.dll+0x51234 amdxc64.dll+0x4F00 D3D12Core.dll+0x9ABC psobench.exe+0x1234 \
                     KERNEL32.DLL+0x2DDA7 ntdll.dll+0xC9C6C";
        let run = crashed(0xE06D_7363, "KERNELBASE.dll+0xC56CA", stack);
        assert_eq!(run.row.status, Status::Crashed);
        assert_eq!(run.row.signature, "crashed:E06D7363:amdxc64.dll");
        assert_eq!(run.row.detail, "0xE06D7363 (exception C++ non rattrapée) dans amdxc64.dll+0x51234, via KERNELBASE.dll+0xC56CA");
        // La pile entière reste dans le rapport, dans l'ordre.
        let frames = run.row.stack.unwrap();
        assert_eq!((frames.len(), frames[0].as_str(), frames[7].as_str()), (8, "KERNELBASE.dll+0xC56CA", "ntdll.dll+0xC9C6C"));

        // Un tas corrompu se remarque dans ntdll.dll, à la libération suivante.
        let run = crashed(
            0xC000_0374,
            "ntdll.dll+0x1039C9",
            "ntdll.dll+0x1039C9 ntdll.dll+0x10C0CA ucrtbase.dll+0xF05B amdxc64.dll+0x2A10 D3D12Core.dll+0x77",
        );
        assert_eq!(run.row.signature, "crashed:C0000374:amdxc64.dll");
        assert_eq!(run.row.detail, "0xC0000374 (tas corrompu) dans amdxc64.dll+0x2A10, via ntdll.dll+0x1039C9");

        // Un appel par un pointeur nul : l'exception n'est dans aucun module, l'appelant si.
        let run = crashed(0xC000_0005, "?+0x0", "?+0x0 amdxc64.dll+0x777 D3D12Core.dll+0x77");
        assert_eq!(run.row.signature, "crashed:C0000005:amdxc64.dll");
        assert_eq!(run.row.detail, "0xC0000005 (violation d'accès) dans amdxc64.dll+0x777, via ?+0x0");
    }

    #[test]
    fn a_fault_in_a_module_of_its_own_stays_there() {
        // Le pilote lui-même : rien à chercher plus haut.
        let run = crashed(0xC000_0005, "amdxc64.dll+0x1A2B3C", "amdxc64.dll+0x1A2B3C amdxc64.dll+0x99 D3D12Core.dll+0x77 psobench.exe+0x1234");
        assert_eq!(run.row.signature, "crashed:C0000005:amdxc64.dll");
        assert_eq!(run.row.detail, "0xC0000005 (violation d'accès) dans amdxc64.dll+0x1A2B3C");
        assert_eq!(run.row.stack.map(|frames| frames.len()), Some(4));

        // Direct3D non plus n'est pas un simple relais : c'est lui que le résultat nomme.
        let run = crashed(0xC000_0005, "D3D12Core.dll+0x77", "D3D12Core.dll+0x77 psobench.exe+0x1234 KERNEL32.DLL+0x2DDA7");
        assert_eq!(run.row.signature, "crashed:C0000005:D3D12Core.dll");

        // Une pile où il n'y a que Windows : faute de mieux, l'endroit de l'exception.
        let run = crashed(0xC000_0005, "ntdll.dll+0x4242", "ntdll.dll+0x4242 KERNEL32.DLL+0x2DDA7 ntdll.dll+0xC9C6C");
        assert_eq!(run.row.signature, "crashed:C0000005:ntdll.dll");
        assert_eq!(run.row.detail, "0xC0000005 (violation d'accès) dans ntdll.dll+0x4242");

        // Pas de pile du tout, comme en écrivaient les versions précédentes.
        let run = crashed(0xE06D_7363, "KERNELBASE.dll+0xC56CA", "");
        assert_eq!((run.row.signature.as_str(), run.row.stack), ("crashed:E06D7363:KERNELBASE.dll", None));
    }

    #[test]
    fn windows_and_the_c_library_only_pass_a_fault_along() {
        for module in [
            "ntdll.dll",
            "KERNELBASE.dll",
            "KERNEL32.DLL",
            "ucrtbase.dll",
            "ucrtbased.dll",
            "VCRUNTIME140.dll",
            "VCRUNTIME140_1.dll",
            "MSVCP140.dll",
            "msvcrt.dll",
        ] {
            assert!(relays(module), "{module}");
        }
        for module in ["amdxc64.dll", "nvwgf2umx.dll", "igd12umd64.dll", "D3D12Core.dll", "d3d10warp.dll", "dxgi.dll", "psobench.exe", "?"] {
            assert!(!relays(module), "{module}");
        }
    }

    #[test]
    fn a_crash_without_the_tagged_line_still_counts() {
        // Un dépassement de pile ou un arrêt immédiat ne laisse pas le gestionnaire écrire.
        let run = classified(None, exited(0xC000_0409, "", ""));
        assert_eq!(run.row.status, Status::Crashed);
        assert_eq!(run.row.signature, "crashed:C0000409");
        assert_eq!(run.row.detail, "0xC0000409 (arrêt immédiat demandé par le module)");
    }

    #[test]
    fn a_timeout_is_a_hang() {
        let run = classified(None, Waited::TimedOut);
        assert_eq!(run.row.status, Status::Hung);
        assert_eq!(run.row.signature, "hung");
        assert_eq!(run.row.detail, "aucune réponse après 7 s, processus arrêté");
    }

    #[test]
    fn our_own_failures_are_not_blamed_on_the_driver() {
        for waited in [
            exited(101, "", "thread 'main' panicked at src/child.rs"),
            exited(0, "pas du JSON", ""),
            Waited::NotStarted("introuvable".into()),
            exited(0, r#"{"status":"setup","ms":0.0,"hresult":null,"message":"carte introuvable","validated":false}"#, ""),
        ] {
            let run = classified(None, waited);
            assert_eq!(run.row.status, Status::Setup);
            assert!(!run.row.status.is_driver_fault());
        }
    }
}
