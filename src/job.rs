//! Ce que le processus parent écrit pour l'enfant, et ce que l'enfant répond.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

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
///
/// Écrit dans `job.json`, à côté des fichiers du pipeline. Le dossier se rejoue tel quel avec
/// `psobench --child`, le lendemain ou après avoir été déplacé.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Job {
    pub name: String,
    pub kind: Kind,
    /// L'identifiant de la carte. Windows en donne un nouveau à chaque démarrage et à chaque
    /// installation de pilote : passé ce moment, c'est le modèle qui la désigne.
    pub luid_high: i32,
    pub luid_low: u32,
    /// Le modèle de la carte : son nom, son fabricant et sa puce. À zéro dans un fichier écrit
    /// par une version qui ne les notait pas.
    #[serde(default)]
    pub adapter: String,
    #[serde(default)]
    pub vendor: u32,
    #[serde(default)]
    pub device: u32,
    /// Les fichiers du pipeline, par leur chemin depuis le dossier de `job.json`.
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

impl Job {
    /// Le même travail, ses fichiers pris depuis `dir`, le dossier de son `job.json`. Un chemin
    /// absolu, comme en écrivaient les versions précédentes, reste ce qu'il est.
    pub fn anchored(mut self, dir: &Path) -> Job {
        self.root_signature = dir.join(&self.root_signature);
        for path in [&mut self.cs, &mut self.vs, &mut self.ps, &mut self.amp, &mut self.ms].into_iter().flatten() {
            *path = dir.join(&*path);
        }
        self
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_files_of_a_job_are_taken_from_the_folder_of_its_file() {
        let text = r#"{"name":"triangle","kind":"graphics","luid_high":0,"luid_low":7,"adapter":"Carte","vendor":4098,"device":29772,
            "root_signature":"racine.bin","cs":null,"vs":"vs.dxil","ps":"ps.dxil","input_layout":[],"rt_formats":[28],"validate":false,"disable_cache":true}"#;
        let job = serde_json::from_str::<Job>(text).unwrap().anchored(Path::new(r"D:\ailleurs\triangle"));
        assert_eq!(job.root_signature, Path::new(r"D:\ailleurs\triangle\racine.bin"));
        assert_eq!(job.vs.as_deref(), Some(Path::new(r"D:\ailleurs\triangle\vs.dxil")));
        assert_eq!(job.ps.as_deref(), Some(Path::new(r"D:\ailleurs\triangle\ps.dxil")));
        assert_eq!((job.cs, job.amp, job.ms), (None, None, None));
        assert_eq!((job.adapter.as_str(), job.vendor, job.device), ("Carte", 0x1002, 0x744C));

        // Lancé depuis le dossier du travail, `job.json` n'a pas de dossier à lui : les fichiers
        // sont pris tels qu'ils sont écrits.
        let here = serde_json::from_str::<Job>(text).unwrap().anchored(Path::new(""));
        assert_eq!(here.root_signature, Path::new("racine.bin"));
    }

    #[test]
    fn a_job_written_by_an_earlier_version_is_still_read() {
        // Des chemins absolus, et rien sur le modèle de la carte.
        let text = r#"{"name":"vagues","kind":"compute","luid_high":0,"luid_low":7,"root_signature":"C:\\sortie\\vagues\\racine.bin",
            "cs":"C:\\sortie\\vagues\\cs.dxil","vs":null,"ps":null,"input_layout":[],"rt_formats":[],"validate":false,"disable_cache":true}"#;
        let job = serde_json::from_str::<Job>(text).unwrap().anchored(Path::new(r"D:\ailleurs\vagues"));
        assert_eq!(job.root_signature, Path::new(r"C:\sortie\vagues\racine.bin"));
        assert_eq!(job.cs.as_deref(), Some(Path::new(r"C:\sortie\vagues\cs.dxil")));
        assert_eq!((job.adapter.as_str(), job.vendor, job.device), ("", 0, 0));
    }
}
