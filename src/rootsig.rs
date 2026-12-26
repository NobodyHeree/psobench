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

/// Les tables de descripteurs : une pour les plages bornées, une pour les échantillonneurs
/// bornés, puis une par tableau non borné. Une table vide n'est pas gardée.
///
/// Deux étapes peuvent déclarer le même registre : il n'en reste qu'une plage, la plus grande.
fn layout(bindings: &[Binding]) -> Vec<Vec<Binding>> {
    let mut merged: BTreeMap<(RangeKind, u32, u32), u32> = BTreeMap::new();
    for b in bindings {
        merged
            .entry((b.kind, b.space, b.base))
            .and_modify(|count| *count = if *count == 0 || b.count == 0 { 0 } else { (*count).max(b.count) })
            .or_insert(b.count);
    }
    let mut tables: Vec<Vec<Binding>> = vec![Vec::new(), Vec::new()];
    for (&(kind, space, base), &count) in &merged {
        let binding = Binding { kind, space, base, count };
        if count == 0 {
            tables.push(vec![binding]);
        } else if kind == RangeKind::Sampler {
            tables[1].push(binding);
        } else {
            tables[0].push(binding);
        }
    }
    tables.retain(|table| !table.is_empty());
    tables
}

pub fn build(bindings: &[Binding], graphics: bool, requires: u64) -> Result<Vec<u8>, String> {
    let tables: Vec<Vec<D3D12_DESCRIPTOR_RANGE1>> = layout(bindings)
        .iter()
        .map(|table| {
            table
                .iter()
                .map(|b| D3D12_DESCRIPTOR_RANGE1 {
                    RangeType: match b.kind {
                        RangeKind::Srv => D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                        RangeKind::Uav => D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                        RangeKind::Cbv => D3D12_DESCRIPTOR_RANGE_TYPE_CBV,
                        RangeKind::Sampler => D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER,
                    },
                    NumDescriptors: if b.count == 0 { u32::MAX } else { b.count },
                    BaseShaderRegister: b.base,
                    RegisterSpace: b.space,
                    Flags: D3D12_DESCRIPTOR_RANGE_FLAG_NONE,
                    OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
                })
                .collect()
        })
        .collect();

    let parameters: Vec<D3D12_ROOT_PARAMETER1> = tables
        .iter()
        .map(|table| D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: table.len() as u32, pDescriptorRanges: table.as_ptr() },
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

#[cfg(test)]
mod tests {
    use super::*;
    use RangeKind::*;

    fn binding(kind: RangeKind, space: u32, base: u32, count: u32) -> Binding {
        Binding { kind, space, base, count }
    }

    fn shape(tables: &[Vec<Binding>]) -> Vec<Vec<(RangeKind, u32, u32, u32)>> {
        tables.iter().map(|t| t.iter().map(|b| (b.kind, b.space, b.base, b.count)).collect()).collect()
    }

    #[test]
    fn nothing_bound_means_no_table() {
        assert!(layout(&[]).is_empty());
    }

    #[test]
    fn bounded_ranges_share_a_table_and_samplers_get_their_own() {
        let tables = layout(&[binding(Sampler, 0, 0, 1), binding(Uav, 0, 0, 1), binding(Cbv, 0, 0, 1), binding(Srv, 0, 0, 2)]);
        assert_eq!(shape(&tables), [vec![(Srv, 0, 0, 2), (Uav, 0, 0, 1), (Cbv, 0, 0, 1)], vec![(Sampler, 0, 0, 1)]]);
    }

    #[test]
    fn each_unbounded_array_gets_a_table() {
        let tables = layout(&[binding(Srv, 1, 0, 0), binding(Srv, 2, 0, 0), binding(Cbv, 0, 0, 1)]);
        assert_eq!(shape(&tables), [vec![(Cbv, 0, 0, 1)], vec![(Srv, 1, 0, 0)], vec![(Srv, 2, 0, 0)]]);
    }

    #[test]
    fn a_register_declared_by_two_stages_is_kept_once_at_its_largest() {
        let tables = layout(&[binding(Cbv, 0, 0, 1), binding(Cbv, 0, 0, 1), binding(Srv, 0, 4, 2), binding(Srv, 0, 4, 8)]);
        assert_eq!(shape(&tables), [vec![(Srv, 0, 4, 8), (Cbv, 0, 0, 1)]]);

        // Borné d'un côté, non borné de l'autre : non borné.
        let tables = layout(&[binding(Srv, 0, 0, 4), binding(Srv, 0, 0, 0)]);
        assert_eq!(shape(&tables), [vec![(Srv, 0, 0, 0)]]);
    }

    #[test]
    fn the_serialized_signature_is_a_dxbc_container() {
        for (bindings, graphics, requires) in [
            (vec![], false, 0),
            (vec![], true, REQUIRES_RESOURCE_HEAP | REQUIRES_SAMPLER_HEAP),
            (vec![binding(Srv, 1, 0, 0), binding(Sampler, 0, 0, 1), binding(Cbv, 0, 0, 1)], true, 0),
        ] {
            let blob = build(&bindings, graphics, requires).unwrap();
            assert_eq!(&blob[..4], b"DXBC");
        }
    }
}
