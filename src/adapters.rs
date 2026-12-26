//! Liste des cartes graphiques vues par DXGI, la plus puissante d'abord.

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

pub fn list() -> windows::core::Result<Vec<Adapter>> {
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
            // Un écran virtuel (bureau à distance, casque) fait réapparaître la carte sur laquelle
            // il s'appuie : même puce, même pilote. Une seule ligne suffit.
            let seen = found.iter().any(|a: &Adapter| {
                a.name == name && a.vendor == desc.VendorId && a.device == desc.DeviceId && a.driver == driver && a.vram == desc.DedicatedVideoMemory as u64
            });
            if seen {
                continue;
            }
            found.push(Adapter {
                index: found.len(),
                name,
                vendor: desc.VendorId,
                device: desc.DeviceId,
                luid_high: desc.AdapterLuid.HighPart,
                luid_low: desc.AdapterLuid.LowPart,
                vram: desc.DedicatedVideoMemory as u64,
                software: desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
                driver,
            });
        }
    }
    Ok(found)
}

/// `None` : la première carte matérielle. Un nombre : son rang dans `list`. Un texte : une partie du nom.
pub fn pick<'a>(adapters: &'a [Adapter], wanted: Option<&str>) -> Result<&'a Adapter, String> {
    match wanted {
        None => adapters.iter().find(|a| !a.software).ok_or_else(|| "aucune carte graphique matérielle".to_string()),
        Some(text) => {
            if let Ok(index) = text.parse::<usize>() {
                return adapters.get(index).ok_or_else(|| format!("pas de carte numéro {index} (voir « psobench list »)"));
            }
            let needle = text.to_lowercase();
            adapters
                .iter()
                .find(|a| a.name.to_lowercase().contains(&needle))
                .ok_or_else(|| format!("aucune carte dont le nom contient « {text} » (voir « psobench list »)"))
        }
    }
}
