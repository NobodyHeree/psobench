// Étape d'amplification : elle écarte les dalles hors du champ, puis lance un groupe de mesh
// shader par dalle gardée (maillage.mesh.hlsl). Les dalles gardées voyagent dans la charge.

#include "maillage.hlsli"

groupshared Charge charge;

bool DansLeChamp(Dalle dalle)
{
    for (uint i = 0; i < 6; i++)
    {
        if (dot(Plans[i], float4(dalle.centre, 1)) < -dalle.rayon)
        {
            return false;
        }
    }
    return true;
}

[numthreads(32, 1, 1)]
void main(uint dalle : SV_DispatchThreadID)
{
    bool gardee = dalle < NombreDalles && DansLeChamp(Dalles[dalle]);

    // Les dalles gardées se serrent au début de la charge, dans l'ordre des fils.
    if (gardee)
    {
        charge.dalles[WavePrefixCountBits(gardee)] = dalle;
    }
    DispatchMesh(WaveActiveCountBits(gardee), 1, 1, charge);
}
