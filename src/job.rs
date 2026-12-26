//! Ce que le processus parent écrit pour l'enfant, et ce que l'enfant répond.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Compute,
    Graphics,
}

/// Un élément de la disposition des sommets, tiré de la signature d'entrée du vertex shader.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Element {
    pub semantic: String,
    pub index: u32,
    /// Valeur numérique de `DXGI_FORMAT`.
    pub format: u32,
}

/// Tout ce qu'il faut pour créer un pipeline, sans recompiler quoi que ce soit.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Job {
    pub name: String,
    pub kind: Kind,
    pub luid_high: i32,
    pub luid_low: u32,
    pub root_signature: PathBuf,
    pub cs: Option<PathBuf>,
    pub vs: Option<PathBuf>,
    pub ps: Option<PathBuf>,
    pub input_layout: Vec<Element>,
    /// Valeurs numériques de `DXGI_FORMAT`, une par cible de rendu.
    pub rt_formats: Vec<u32>,
    pub validate: bool,
    pub disable_cache: bool,
}

/// Réponse de l'enfant, une ligne de JSON sur sa sortie standard.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Outcome {
    /// `ok`, `refused` (le pilote a rendu une erreur), `lost` (carte perdue)
    /// ou `setup` (le pipeline n'a pas pu être tenté).
    pub status: String,
    /// Durée du seul appel de création du pipeline.
    pub ms: f64,
    pub hresult: Option<String>,
    pub message: Option<String>,
    pub cache_disabled: bool,
    pub validated: bool,
}
