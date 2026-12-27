//! Ce que le processus parent écrit pour l'enfant, et ce que l'enfant répond.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Compute,
    Graphics,
    /// Un mesh shader, précédé ou non d'une étape d'amplification.
    Mesh,
}

/// Un élément de la disposition des sommets, tiré de la signature d'entrée du vertex shader.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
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
    /// L'étape d'amplification et le mesh shader d'un pipeline de maillage.
    #[serde(default)]
    pub amp: Option<PathBuf>,
    #[serde(default)]
    pub ms: Option<PathBuf>,
    pub input_layout: Vec<Element>,
    /// Valeurs numériques de `DXGI_FORMAT`, une par cible de rendu.
    pub rt_formats: Vec<u32>,
    pub validate: bool,
    /// Demande à Direct3D de ne rien ranger dans ses caches de shaders pendant ce travail.
    pub disable_cache: bool,
}

/// Ce que l'enfant a pu constater lui-même. Un plantage ou un blocage, lui, se lit du dehors.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum ChildStatus {
    /// Le pipeline a été créé.
    Ok,
    /// Le pilote a rendu une erreur.
    Refused,
    /// La carte a été perdue pendant la création.
    Lost,
    /// Le pipeline n'a pas pu être tenté : périphérique, signature racine, fichier manquant.
    #[default]
    Setup,
}

/// Réponse de l'enfant, une ligne de JSON sur sa sortie standard.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    pub status: ChildStatus,
    /// Durée du seul appel de création du pipeline, en millisecondes.
    pub ms: f64,
    pub hresult: Option<u32>,
    /// Pourquoi la carte est perdue : le code que `GetDeviceRemovedReason` a rendu.
    /// `None` tant qu'elle ne l'est pas.
    #[serde(default)]
    pub removed_reason: Option<u32>,
    pub message: Option<String>,
    /// La couche de débogage a-t-elle pu être activée ?
    pub validated: bool,
}
