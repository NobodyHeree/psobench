//! Signature racine déduite des ressources que les shaders déclarent.
//!
//! Sérialisée par d3d12.dll, sans créer de périphérique : le pilote n'est pas sollicité ici.

use std::collections::BTreeMap;
use std::ptr::null;

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;

use crate::dxc::{Binding, RangeKind};

// D3D_SHADER_REQUIRES_RESOURCE_DESCRIPTOR_HEAP_INDEXING et son pendant pour les échantillonneurs.
const REQUIRES_RESOURCE_HEAP: u64 = 0x0200_0000;
const REQUIRES_SAMPLER_HEAP: u64 = 0x0400_0000;

/// Une table pour les plages bornées, une pour les échantillonneurs, puis une par tableau non borné.
pub fn build(bindings: &[Binding], graphics: bool, requires: u64) -> Result<Vec<u8>, String> {
    // Deux étapes peuvent déclarer le même registre : une seule plage, la plus grande.
    let mut merged: BTreeMap<(RangeKind, u32, u32), u32> = BTreeMap::new();
    for b in bindings {
        merged
            .entry((b.kind, b.space, b.base))
            .and_modify(|count| *count = if *count == 0 || b.count == 0 { 0 } else { (*count).max(b.count) })
            .or_insert(b.count);
    }

    let mut tables: Vec<Vec<D3D12_DESCRIPTOR_RANGE1>> = vec![Vec::new(), Vec::new()];
    for (&(kind, space, base), &count) in &merged {
        let range = D3D12_DESCRIPTOR_RANGE1 {
            RangeType: match kind {
                RangeKind::Srv => D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                RangeKind::Uav => D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                RangeKind::Cbv => D3D12_DESCRIPTOR_RANGE_TYPE_CBV,
                RangeKind::Sampler => D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER,
            },
            NumDescriptors: if count == 0 { u32::MAX } else { count },
            BaseShaderRegister: base,
            RegisterSpace: space,
            Flags: D3D12_DESCRIPTOR_RANGE_FLAG_NONE,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        };
        if count == 0 {
            tables.push(vec![range]);
        } else if kind == RangeKind::Sampler {
            tables[1].push(range);
        } else {
            tables[0].push(range);
        }
    }
    tables.retain(|table| !table.is_empty());

    let parameters: Vec<D3D12_ROOT_PARAMETER1> = tables
        .iter()
        .map(|table| D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                    NumDescriptorRanges: table.len() as u32,
                    pDescriptorRanges: table.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        })
        .collect();

    let mut flags = D3D12_ROOT_SIGNATURE_FLAG_NONE;
    if graphics {
        flags |= D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT;
    }
    if requires & REQUIRES_RESOURCE_HEAP != 0 {
        flags |= D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED;
    }
    if requires & REQUIRES_SAMPLER_HEAP != 0 {
        flags |= D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED;
    }

    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: parameters.len() as u32,
                pParameters: if parameters.is_empty() { null() } else { parameters.as_ptr() },
                NumStaticSamplers: 0,
                pStaticSamplers: null(),
                Flags: flags,
            },
        },
    };

    let mut blob: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: `desc` pointe sur `parameters` et `tables`, vivants jusqu'à la fin de la fonction.
    unsafe {
        if let Err(e) = D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut errors)) {
            let text = errors.map(|b| String::from_utf8_lossy(blob_bytes(&b)).trim().to_string()).unwrap_or_default();
            return Err(format!("signature racine : {e} {text}"));
        }
        let blob = blob.ok_or("signature racine : aucun résultat")?;
        Ok(blob_bytes(&blob).to_vec())
    }
}

unsafe fn blob_bytes(blob: &ID3DBlob) -> &[u8] {
    std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize())
}
