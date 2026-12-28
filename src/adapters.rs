//! Les cartes graphiques vues par DXGI, dans l'ordre où DXGI les donne quand on lui demande la
//! plus puissante d'abord.

use windows::core::Interface;
use windows::Win32::Graphics::Dxgi::*;

#[derive(Clone, Debug)]
pub struct Adapter {
    pub index: usize,
    pub name: String,
    pub vendor: u32,
    pub device: u32,
    pub luid_high: i32,
    pub luid_low: u32,
    pub vram: u64,
    pub software: bool,
    /// Version du pilote en mode utilisateur, telle que Windows l'affiche.
    pub driver: Option<String>,
}

impl Adapter {
    pub fn vendor_name(&self) -> &'static str {
        match self.vendor {
            0x1002 => "AMD",
            0x10DE => "NVIDIA",
            0x8086 => "Intel",
            0x1414 => "Microsoft",
            _ => "autre",
        }
    }
}

/// Une carte logicielle se reconnaît au drapeau que DXGI lui met, mais il ne le met pas toujours :
/// sur une machine sans carte graphique, le rendu logiciel de Microsoft (« Basic Render Driver »,
/// 1414:008C) arrive sans lui. Son identité suffit alors.
fn is_software(flags: u32, vendor: u32, device: u32) -> bool {
    flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || (vendor, device) == (0x1414, 0x008C)
}

/// Les cartes à choisir : une ligne par carte.
pub fn list() -> windows::core::Result<Vec<Adapter>> {
    let mut found: Vec<Adapter> = Vec::new();
    for adapter in enumerate()? {
        // Un écran virtuel (bureau à distance, casque) fait réapparaître la carte sur laquelle
        // il s'appuie : même puce, même pilote. Une seule ligne suffit.
        let seen = found.iter().any(|a| {
            a.name == adapter.name && a.vendor == adapter.vendor && a.device == adapter.device && a.driver == adapter.driver && a.vram == adapter.vram
        });
        if !seen {
            found.push(Adapter { index: found.len(), ..adapter });
        }
    }
    Ok(found)
}

/// Tout ce que DXGI énumère, chaque entrée avec son identifiant du moment.
pub fn enumerate() -> windows::core::Result<Vec<Adapter>> {
    let mut found = Vec::new();
    // SAFETY: appels DXGI simples, chaque interface est tenue par son objet Rust.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        for index in 0u32.. {
            let adapter: IDXGIAdapter1 = match factory.EnumAdapterByGpuPreference(index, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE) {
                Ok(adapter) => adapter,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e),
            };
            let desc = adapter.GetDesc1()?;
            let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
            let driver = adapter.CheckInterfaceSupport(&IDXGIDevice::IID).ok().map(|version| {
                let v = version as u64;
                format!("{}.{}.{}.{}", v >> 48, (v >> 32) & 0xffff, (v >> 16) & 0xffff, v & 0xffff)
            });
            let name = String::from_utf16_lossy(&desc.Description[..len]).trim().to_string();
            found.push(Adapter {
                index: found.len(),
                name,
                vendor: desc.VendorId,
                device: desc.DeviceId,
                luid_high: desc.AdapterLuid.HighPart,
                luid_low: desc.AdapterLuid.LowPart,
                vram: desc.DedicatedVideoMemory as u64,
                software: is_software(desc.Flags, desc.VendorId, desc.DeviceId),
                driver,
            });
        }
    }
    Ok(found)
}

/// La carte qu'un travail désigne, parmi celles de `enumerate`.
///
/// Son identifiant la désigne à coup sûr, tant qu'il vaut : Windows en donne un nouveau à chaque
/// démarrage et à chaque installation de pilote, et l'ancien ne désigne alors plus rien, ou
/// désigne une autre carte. Le modèle (fabricant et puce) prend le relais. `vendor` et `device`
/// à zéro : un travail écrit avant que le modèle y figure, que seul son identifiant désigne.
pub fn locate(adapters: &[Adapter], luid: (i32, u32), vendor: u32, device: u32) -> Option<&Adapter> {
    let known = vendor != 0 || device != 0;
    let model = |a: &&Adapter| a.vendor == vendor && a.device == device;
    match adapters.iter().find(|a| (a.luid_high, a.luid_low) == luid) {
        Some(adapter) if !known || model(&adapter) => Some(adapter),
        _ if known => adapters.iter().find(model),
        _ => None,
    }
}

/// `None` : la carte matérielle qui a le plus de mémoire vidéo. Un nombre : son rang dans `list`.
/// Un texte : une partie du nom.
///
/// Un nombre trop long pour être un rang, sans carte à ce rang, est un texte comme un autre :
/// `7900` désigne la carte dont le nom le contient.
pub fn pick<'a>(adapters: &'a [Adapter], wanted: Option<&str>) -> Result<&'a Adapter, String> {
    match wanted {
        // L'ordre de DXGI ne suffit pas : selon la machine et ses réglages, la puce intégrée au
        // processeur y passe devant la carte dédiée. La mémoire vidéo les départage. À mémoire
        // égale, la première de la liste : `max_by_key` garde la dernière, d'où le retournement.
        None => {
            let hardware = adapters.iter().filter(|a| !a.software);
            hardware.rev().max_by_key(|a| a.vram).ok_or_else(|| {
                "aucune carte graphique matérielle. Pour tester le rendu logiciel, désigne-le avec --adapter (voir « psobench list »)".to_string()
            })
        }
        Some(text) => {
            if let Ok(index) = text.parse::<usize>() {
                if let Some(adapter) = adapters.get(index) {
                    return Ok(adapter);
                }
                // Un ou deux chiffres : un rang mal choisi, à signaler plutôt qu'à deviner.
                if text.len() < 3 {
                    return Err(format!("pas de carte numéro {index} (voir « psobench list »)"));
                }
            }
            let needle = text.to_lowercase();
            adapters
                .iter()
                .find(|a| a.name.to_lowercase().contains(&needle))
                .ok_or_else(|| format!("aucune carte dont le nom contient « {text} » (voir « psobench list »)"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(index: usize, name: &str, software: bool) -> Adapter {
        Adapter { index, name: name.into(), vendor: 0x1002, device: 0x744C, luid_high: 0, luid_low: index as u32, vram: 0, software, driver: None }
    }

    fn cards() -> Vec<Adapter> {
        vec![
            adapter(0, "Microsoft Basic Render Driver", true),
            adapter(1, "AMD Radeon RX 7900 XTX", false),
            adapter(2, "AMD Radeon(TM) Graphics", false),
        ]
    }

    #[test]
    fn the_default_is_the_hardware_card_with_the_most_video_memory() {
        // L'ordre de DXGI sur une machine à deux cartes : ici la puce intégrée vient d'abord.
        let mut cards = vec![
            adapter(0, "AMD Radeon(TM) Graphics", false),
            adapter(1, "AMD Radeon RX 7900 XTX", false),
            adapter(2, "Microsoft Basic Render Driver", true),
        ];
        (cards[0].vram, cards[1].vram) = (512 << 20, 24 << 30);
        assert_eq!(pick(&cards, None).unwrap().index, 1);

        // Une carte logicielle ne se choisit pas toute seule, quelle que soit la mémoire qu'elle annonce.
        cards[2].vram = 64 << 30;
        assert_eq!(pick(&cards, None).unwrap().index, 1);
        // Sans carte matérielle, rien n'est pris d'office : il faut désigner le rendu logiciel.
        assert!(pick(&cards[2..], None).unwrap_err().contains("--adapter"));
        assert!(pick(&[], None).is_err());
        assert_eq!(pick(&cards[2..], Some("Basic Render")).unwrap().index, 2);

        // À mémoire égale, la première de la liste.
        cards[0].vram = 24 << 30;
        assert_eq!(pick(&cards, None).unwrap().index, 0);
        assert_eq!(pick(&self::cards(), None).unwrap().index, 1, "aucune mémoire annoncée : la première carte matérielle");
    }

    #[test]
    fn the_software_renderer_is_known_by_its_flag_or_by_its_identity() {
        let flag = DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32;
        assert!(is_software(flag, 0x1414, 0x008C));
        // Sur une machine sans carte graphique, il arrive sans le drapeau.
        assert!(is_software(0, 0x1414, 0x008C));
        // Un autre rendu logiciel, signalé comme tel.
        assert!(is_software(flag, 0x1234, 0x0001));
        // Une vraie carte, et un autre périphérique de Microsoft.
        assert!(!is_software(0, 0x1002, 0x744C));
        assert!(!is_software(0, 0x1414, 0x0001));
        assert!(!is_software(DXGI_ADAPTER_FLAG_REMOTE.0 as u32, 0x1002, 0x744C));
    }

    #[test]
    fn a_number_is_a_rank_and_a_text_is_part_of_the_name() {
        assert_eq!(pick(&cards(), Some("0")).unwrap().index, 0, "une carte logicielle se choisit par son rang");
        assert_eq!(pick(&cards(), Some("rx 7900")).unwrap().index, 1);
        assert_eq!(pick(&cards(), Some("Basic Render")).unwrap().index, 0);
        assert!(pick(&cards(), Some("7")).unwrap_err().contains("numéro 7"));
        assert!(pick(&cards(), Some("GeForce")).unwrap_err().contains("GeForce"));
    }

    #[test]
    fn a_model_number_is_part_of_the_name_not_a_rank() {
        assert_eq!(pick(&cards(), Some("7900")).unwrap().index, 1);
        // Aucune carte de ce modèle : c'est le nom qui manque, pas un rang.
        assert!(pick(&cards(), Some("4090")).unwrap_err().contains("dont le nom contient « 4090 »"));
        // Un rang reste un rang, même quand un nom contient ce chiffre.
        assert_eq!(pick(&cards(), Some("2")).unwrap().index, 2);
        assert!(pick(&cards(), Some("79")).unwrap_err().contains("numéro 79"));
    }

    #[test]
    fn a_job_finds_its_card_by_its_identifier_then_by_its_model() {
        let mut cards = cards();
        (cards[0].vendor, cards[0].device) = (0x1414, 0x008C);
        (cards[2].vendor, cards[2].device) = (0x1002, 0x164E);
        let found = |luid: (i32, u32), vendor: u32, device: u32| locate(&cards, luid, vendor, device).map(|a| a.index);

        // Le même jour : l'identifiant désigne la carte.
        assert_eq!(found((0, 1), 0x1002, 0x744C), Some(1));
        // Après un redémarrage, il ne désigne plus rien : le modèle la retrouve.
        assert_eq!(found((0, 99), 0x1002, 0x744C), Some(1));
        // Ou il désigne une autre carte, et ce n'est pas elle qu'il faut prendre.
        assert_eq!(found((0, 2), 0x1002, 0x744C), Some(1));
        assert_eq!(found((0, 1), 0x1414, 0x008C), Some(0));
        // Une carte qui n'est pas sur cette machine.
        assert_eq!(found((0, 1), 0x10DE, 0x2684), None);

        // Un travail d'avant : seul son identifiant le dit, et rien ne le remplace.
        assert_eq!(found((0, 2), 0, 0), Some(2));
        assert_eq!(found((0, 99), 0, 0), None);
    }

    #[test]
    fn vendors_are_named_by_their_pci_id() {
        let mut card = adapter(0, "x", false);
        assert_eq!(card.vendor_name(), "AMD");
        card.vendor = 0x10DE;
        assert_eq!(card.vendor_name(), "NVIDIA");
        card.vendor = 0x1234;
        assert_eq!(card.vendor_name(), "autre");
    }
}
