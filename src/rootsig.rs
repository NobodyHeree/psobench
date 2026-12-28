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

/// Qui voit une table de descripteurs : toutes les étapes du pipeline, ou une seule.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Visibility {
    All,
    Vertex,
    Pixel,
    Amplification,
    Mesh,
}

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

/// Deux plages se recouvrent quand elles ont un registre en commun : même genre de registre,
/// même espace.
fn overlap(a: &Binding, b: &Binding) -> bool {
    let end = |range: &Binding| if range.count == 0 { u64::MAX } else { range.base as u64 + range.count as u64 };
    a.kind == b.kind && a.space == b.space && (a.base as u64) < end(b) && (b.base as u64) < end(a)
}

/// Les tables de la signature, chacune avec les étapes qui la voient.
///
/// Au plus simple, une seule série de tables, vue de tout le pipeline : deux étapes qui
/// déclarent le même registre s'y partagent une plage. Mais deux étapes peuvent aussi se servir
/// des mêmes registres pour des choses différentes, t0 à t3 pour l'une et t2 pour l'autre. Ces
/// plages se recouvriraient, ce que Direct3D refuse : chaque étape reçoit alors ses propres
/// tables, qu'elle est seule à voir.
fn tables(stages: &[(Visibility, Vec<Binding>)]) -> Vec<(Visibility, Vec<Binding>)> {
    let everything: Vec<Binding> = stages.iter().flat_map(|(_, bindings)| bindings.iter().cloned()).collect();
    let shared = layout(&everything);
    let ranges: Vec<&Binding> = shared.iter().flatten().collect();
    let clash = ranges.iter().enumerate().any(|(i, a)| ranges[i + 1..].iter().any(|b| overlap(a, b)));
    if !clash {
        return shared.into_iter().map(|table| (Visibility::All, table)).collect();
    }
    stages.iter().flat_map(|(visibility, bindings)| layout(bindings).into_iter().map(|table| (*visibility, table))).collect()
}

/// `stages` : les ressources de chaque étape du pipeline, avec l'étape qui les voit.
pub fn build(stages: &[(Visibility, Vec<Binding>)], graphics: bool, requires: u64) -> Result<Vec<u8>, String> {
    let laid_out = tables(stages);
    let tables: Vec<Vec<D3D12_DESCRIPTOR_RANGE1>> = laid_out
        .iter()
        .map(|(_, table)| {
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
        .zip(&laid_out)
        .map(|(table, (visibility, _))| D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: table.len() as u32, pDescriptorRanges: table.as_ptr() },
            },
            ShaderVisibility: match visibility {
                Visibility::All => D3D12_SHADER_VISIBILITY_ALL,
                Visibility::Vertex => D3D12_SHADER_VISIBILITY_VERTEX,
                Visibility::Pixel => D3D12_SHADER_VISIBILITY_PIXEL,
                Visibility::Amplification => D3D12_SHADER_VISIBILITY_AMPLIFICATION,
                Visibility::Mesh => D3D12_SHADER_VISIBILITY_MESH,
            },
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
            // Le texte de Direct3D finit par un zéro, qui n'a rien à faire dans un message.
            let text = errors.map(|b| String::from_utf8_lossy(blob_bytes(&b)).trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string());
            let text = text.unwrap_or_default();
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

    /// Une plage, à plat : genre, espace, premier registre, nombre.
    type Range = (RangeKind, u32, u32, u32);

    fn shape(tables: &[Vec<Binding>]) -> Vec<Vec<Range>> {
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
    fn ranges_overlap_on_a_shared_register_of_the_same_kind_and_space() {
        assert!(overlap(&binding(Srv, 0, 0, 4), &binding(Srv, 0, 2, 1)));
        assert!(overlap(&binding(Srv, 0, 2, 1), &binding(Srv, 0, 0, 4)));
        assert!(!overlap(&binding(Srv, 0, 0, 2), &binding(Srv, 0, 2, 1)), "t0 et t1, puis t2 : côte à côte");
        assert!(!overlap(&binding(Srv, 0, 0, 4), &binding(Uav, 0, 2, 1)), "t2 et u2 ne sont pas le même registre");
        assert!(!overlap(&binding(Srv, 0, 0, 4), &binding(Srv, 1, 2, 1)), "ni t2 dans un autre espace");
        // Un tableau non borné prend tout ce qui le suit.
        assert!(overlap(&binding(Srv, 0, 1, 0), &binding(Srv, 0, 900, 1)));
        assert!(!overlap(&binding(Srv, 0, 1, 0), &binding(Srv, 0, 0, 1)));
    }

    fn seen(stages: &[(Visibility, Vec<Binding>)]) -> Vec<(Visibility, Vec<Range>)> {
        tables(stages).iter().map(|(visibility, table)| (*visibility, table.iter().map(|b| (b.kind, b.space, b.base, b.count)).collect())).collect()
    }

    #[test]
    fn stages_that_agree_share_tables_seen_by_the_whole_pipeline() {
        // Le même tampon en b0 des deux côtés, et une texture que seul le pixel shader lit.
        let stages = [
            (Visibility::Vertex, vec![binding(Cbv, 0, 0, 1)]),
            (Visibility::Pixel, vec![binding(Cbv, 0, 0, 1), binding(Srv, 0, 0, 1), binding(Sampler, 0, 0, 1)]),
        ];
        assert_eq!(seen(&stages), [(Visibility::All, vec![(Srv, 0, 0, 1), (Cbv, 0, 0, 1)]), (Visibility::All, vec![(Sampler, 0, 0, 1)])]);
        // Un pipeline de calcul n'a qu'une étape, et rien avec quoi se disputer.
        assert_eq!(seen(&[(Visibility::All, vec![binding(Uav, 0, 0, 1)])]), [(Visibility::All, vec![(Uav, 0, 0, 1)])]);
        assert!(seen(&[]).is_empty());
    }

    #[test]
    fn stages_that_use_the_same_registers_differently_get_their_own_tables() {
        // Quatre textures en t0 pour le vertex shader, une autre en t2 pour le pixel shader.
        let stages = [
            (Visibility::Vertex, vec![binding(Srv, 0, 0, 4), binding(Sampler, 0, 0, 1)]),
            (Visibility::Pixel, vec![binding(Srv, 0, 2, 1), binding(Sampler, 0, 0, 1)]),
        ];
        assert_eq!(
            seen(&stages),
            [
                (Visibility::Vertex, vec![(Srv, 0, 0, 4)]),
                (Visibility::Vertex, vec![(Sampler, 0, 0, 1)]),
                (Visibility::Pixel, vec![(Srv, 0, 2, 1)]),
                (Visibility::Pixel, vec![(Sampler, 0, 0, 1)]),
            ]
        );
        // Vue de tout le pipeline, cette disposition serait refusée. Par étape, Direct3D la prend.
        let blob = build(&stages, true, 0).unwrap();
        assert_eq!(&blob[..4], b"DXBC");
        let merged = [(Visibility::All, stages.iter().flat_map(|(_, bindings)| bindings.clone()).collect::<Vec<_>>())];
        let refused = build(&merged, true, 0).unwrap_err();
        assert!(refused.contains("overlaps") && !refused.contains('\0'), "{refused:?}");
    }

    #[test]
    fn the_serialized_signature_is_a_dxbc_container() {
        for (bindings, graphics, requires) in [
            (vec![], false, 0),
            (vec![], true, REQUIRES_RESOURCE_HEAP | REQUIRES_SAMPLER_HEAP),
            (vec![binding(Srv, 1, 0, 0), binding(Sampler, 0, 0, 1), binding(Cbv, 0, 0, 1)], true, 0),
        ] {
            let blob = build(&[(Visibility::All, bindings)], graphics, requires).unwrap();
            assert_eq!(&blob[..4], b"DXBC");
        }
        // Une étape d'amplification, un mesh shader et un pixel shader qui se recouvrent.
        let mesh = [
            (Visibility::Amplification, vec![binding(Cbv, 0, 0, 2)]),
            (Visibility::Mesh, vec![binding(Cbv, 0, 1, 1), binding(Srv, 0, 0, 0)]),
            (Visibility::Pixel, vec![binding(Srv, 0, 3, 1)]),
        ];
        assert_eq!(&build(&mesh, false, 0).unwrap()[..4], b"DXBC");
    }
}
