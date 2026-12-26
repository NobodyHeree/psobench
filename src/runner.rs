//! Le parent lance un enfant par pipeline, l'attend avec un délai, puis classe ce qui s'est passé.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::child::CRASH_TAG;
use crate::job::{Kind, Outcome};
use crate::plan::Prepared;
use crate::report::{exception_name, hresult_name, Row, Status};

pub struct Run {
    pub row: Row,
    /// La couche de débogage a-t-elle pu être activée ? `None` : l'enfant n'est pas allé assez loin pour le dire.
    pub validated: Option<bool>,
}

pub fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Compute => "calcul",
        Kind::Graphics => "graphique",
    }
}

pub fn execute(exe: &Path, prepared: &Prepared, timeout: Duration) -> Run {
    let row = |status: Status, ms: Option<f64>, detail: String, message: Option<String>| Row {
        name: prepared.job.name.clone(),
        kind: kind_label(prepared.job.kind),
        status,
        ms,
        detail,
        message,
        job: Some(prepared.job_path.display().to_string()),
    };

    let spawned = Command::new(exe)
        .arg("--child")
        .arg(&prepared.job_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => return Run { row: row(Status::Setup, None, format!("lancement du processus enfant : {e}"), None), validated: None },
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

    let Some(status) = status else {
        let detail = format!("aucune réponse après {} s, processus arrêté", timeout.as_secs());
        return Run { row: row(Status::Hung, None, detail, None), validated: None };
    };
    let code = status.code().unwrap_or(-1) as u32;

    if code == 0 {
        if let Some(outcome) = stdout.lines().rev().find_map(|line| serde_json::from_str::<Outcome>(line).ok()) {
            let validated = Some(outcome.validated);
            let error = || {
                let hresult = outcome.hresult.clone().unwrap_or_default();
                let named = u32::from_str_radix(hresult.trim_start_matches("0x"), 16).ok().and_then(hresult_name);
                let message = outcome.message.clone().unwrap_or_default();
                let mut text = match named {
                    Some(name) => format!("{name} ({hresult}) {message}"),
                    None => format!("{hresult} {message}"),
                };
                // Ce que psobench a remarqué en préparant le pipeline explique souvent le refus.
                if let Some(note) = &prepared.note {
                    text = format!("{} ; {note}", text.trim_end());
                }
                text
            };
            let run = match outcome.status.as_str() {
                "ok" => row(Status::Ok, Some(outcome.ms), prepared.note.clone().unwrap_or_default(), None),
                "refused" => row(Status::Refused, Some(outcome.ms), first_line(&error()), Some(error())),
                "lost" => row(Status::Lost, Some(outcome.ms), first_line(&error()), Some(error())),
                _ => {
                    let message = outcome.message.clone().unwrap_or_default();
                    row(Status::Setup, None, first_line(&message), Some(message))
                }
            };
            return Run { row: run, validated };
        }
    }

    // Code 101 : c'est psobench lui-même qui a paniqué, pas le pilote.
    if code == 101 {
        return Run { row: row(Status::Setup, None, format!("erreur interne de psobench : {}", first_line(&stderr)), Some(stderr)), validated: None };
    }

    let mut detail = format!("0x{code:08X}");
    if let Some(name) = exception_name(code) {
        detail += &format!(" ({name})");
    }
    if let Some(line) = stderr.lines().find(|line| line.starts_with(CRASH_TAG)) {
        let field = |key: &str| line.split_whitespace().find_map(|token| token.strip_prefix(key));
        if let (Some(module), Some(offset)) = (field("module="), field("offset=")) {
            detail += &format!(" dans {module}+{offset}");
        }
    }
    Run { row: row(Status::Crashed, None, detail, None), validated: None }
}

pub fn first_line(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
    let mut short: String = line.chars().take(150).collect();
    if line.chars().count() > 150 {
        short.push('…');
    }
    short
}
