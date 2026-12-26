//! Les résultats, à l'écran et dans le rapport JSON.

use serde::Serialize;

#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Le pipeline a été créé.
    Ok,
    /// Le pilote a rendu une erreur.
    Refused,
    /// La carte a été perdue pendant la création.
    Lost,
    /// Le processus enfant est mort pendant la création.
    Crashed,
    /// Le processus enfant n'a pas répondu dans le délai.
    Hung,
    /// Le pipeline n'a pas pu être tenté sur la carte (périphérique, signature racine).
    Setup,
    /// Écarté avant la carte : erreur HLSL ou cas non pris en charge.
    Skipped,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Ok => "réussi",
            Status::Refused => "refusé",
            Status::Lost => "CARTE PERDUE",
            Status::Crashed => "PLANTÉ",
            Status::Hung => "BLOQUÉ",
            Status::Setup => "non tenté",
            Status::Skipped => "ignoré",
        }
    }

    /// Ce qu'un pilote sain ne fait jamais.
    pub fn is_driver_fault(self) -> bool {
        matches!(self, Status::Lost | Status::Crashed | Status::Hung)
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct Row {
    pub name: String,
    pub kind: &'static str,
    pub status: Status,
    /// Le résultat en une chaîne stable, sans temps ni adresse : `ok`, `refused:80070057`,
    /// `crashed:C0000005:amdxc64.dll`, `hung`... Deux tests se comparent là-dessus.
    pub signature: String,
    pub ms: Option<f64>,
    pub detail: String,
    /// Le message complet, quand `detail` n'en garde que la première ligne.
    pub message: Option<String>,
    /// Le fichier à rejouer avec `psobench --child`.
    pub job: Option<String>,
}

pub fn hresult_name(code: u32) -> Option<&'static str> {
    Some(match code {
        0x8000_4005 => "E_FAIL",
        0x8007_0057 => "E_INVALIDARG",
        0x8007_000E => "E_OUTOFMEMORY",
        0x8000_4001 => "E_NOTIMPL",
        0x887A_0001 => "DXGI_ERROR_INVALID_CALL",
        0x887A_0004 => "DXGI_ERROR_UNSUPPORTED",
        0x887A_0005 => "DXGI_ERROR_DEVICE_REMOVED",
        0x887A_0006 => "DXGI_ERROR_DEVICE_HUNG",
        0x887A_0007 => "DXGI_ERROR_DEVICE_RESET",
        0x887A_0020 => "DXGI_ERROR_DRIVER_INTERNAL_ERROR",
        0x887E_0003 => "D3D12_ERROR_DRIVER_VERSION_MISMATCH",
        _ => return None,
    })
}

pub fn exception_name(code: u32) -> Option<&'static str> {
    Some(match code {
        0xC000_0005 => "violation d'accès",
        0xC000_001D => "instruction illégale",
        0xC000_0094 => "division entière par zéro",
        0xC000_00FD => "dépassement de pile",
        0xC000_0374 => "tas corrompu",
        0xC000_0409 => "arrêt immédiat demandé par le module",
        0xC000_0420 => "assertion",
        0xE06D_7363 => "exception C++ non rattrapée",
        0x8000_0003 => "point d'arrêt",
        _ => return None,
    })
}

pub fn milliseconds(ms: Option<f64>) -> String {
    match ms {
        Some(ms) if ms >= 100.0 => format!("{ms:.0} ms"),
        Some(ms) => format!("{ms:.1} ms"),
        None => String::new(),
    }
}

/// La première ligne non vide d'un message, raccourcie pour tenir dans le tableau.
pub fn first_line(text: &str) -> String {
    const LIMIT: usize = 150;
    let line = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
    let mut short: String = line.chars().take(LIMIT).collect();
    if line.chars().count() > LIMIT {
        short.push('…');
    }
    short
}

/// La ligne d'un message de dxc qui dit l'erreur, sans les avertissements qui la précèdent.
pub fn main_line(text: &str) -> String {
    first_line(text.lines().find(|line| line.contains("error:")).unwrap_or(text))
}

pub fn summary(rows: &[Row]) -> String {
    let count = |status: Status| rows.iter().filter(|r| r.status == status).count();
    let mut parts = vec![format!("{} réussi(s)", count(Status::Ok))];
    for (status, word) in [
        (Status::Refused, "refusé(s)"),
        (Status::Crashed, "planté(s)"),
        (Status::Hung, "bloqué(s)"),
        (Status::Lost, "carte perdue"),
        (Status::Setup, "non tenté(s)"),
        (Status::Skipped, "ignoré(s)"),
    ] {
        if count(status) > 0 {
            parts.push(format!("{} {word}", count(status)));
        }
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(status: Status) -> Row {
        Row { name: "p".into(), kind: "calcul", status, signature: String::new(), ms: None, detail: String::new(), message: None, job: None }
    }

    #[test]
    fn only_crashes_hangs_and_lost_devices_are_driver_faults() {
        for status in [Status::Crashed, Status::Hung, Status::Lost] {
            assert!(status.is_driver_fault(), "{status:?}");
        }
        for status in [Status::Ok, Status::Refused, Status::Setup, Status::Skipped] {
            assert!(!status.is_driver_fault(), "{status:?}");
        }
    }

    #[test]
    fn the_summary_names_only_what_happened() {
        assert_eq!(summary(&[]), "0 réussi(s)");
        let rows = [row(Status::Ok), row(Status::Ok), row(Status::Crashed), row(Status::Skipped)];
        assert_eq!(summary(&rows), "2 réussi(s), 1 planté(s), 1 ignoré(s)");
    }

    #[test]
    fn times_keep_one_decimal_below_a_hundred_milliseconds() {
        assert_eq!(milliseconds(Some(6.24)), "6.2 ms");
        assert_eq!(milliseconds(Some(99.96)), "100.0 ms");
        assert_eq!(milliseconds(Some(250.4)), "250 ms");
        assert_eq!(milliseconds(None), "");
    }

    #[test]
    fn the_main_line_is_the_error_not_the_warnings_before_it() {
        let message = "a.hlsl:3:1: warning: conversion\n    x = y;\na.hlsl:9:2: error: identifiant inconnu\na.hlsl:12:1: error: autre";
        assert_eq!(main_line(message), "a.hlsl:9:2: error: identifiant inconnu");
        assert_eq!(main_line("\nrien de spécial\nsuite"), "rien de spécial");
    }

    #[test]
    fn the_first_line_skips_blank_lines_and_is_cut_at_the_limit() {
        assert_eq!(first_line("\n\n  erreur ici  \nsuite"), "erreur ici");
        assert_eq!(first_line(""), "");
        let long = "é".repeat(200);
        let short = first_line(&long);
        assert_eq!(short.chars().count(), 151);
        assert!(short.ends_with('…'));
    }

    #[test]
    fn known_codes_have_names() {
        assert_eq!(hresult_name(0x8007_0057), Some("E_INVALIDARG"));
        assert_eq!(hresult_name(0x1234_5678), None);
        assert_eq!(exception_name(0xC000_0005), Some("violation d'accès"));
        assert_eq!(exception_name(1), None);
    }
}
