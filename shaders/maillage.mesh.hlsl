// Mesh shader : chaque groupe dessine une dalle de terrain, une grille de 4 x 4 carreaux dont le
// relief vient d'une texture. La dalle à dessiner est prise dans la charge que remplit l'étape
// d'amplification (maillage.as.hlsl).
//
// Il n'y a pas de maillage.ps.hlsl : psobench génère un pixel shader qui lit les sorties par sommet.

#include "maillage.hlsli"

Texture2D<float> Relief : register(t1);
SamplerState Filtre : register(s0);

struct Sommet
{
    float4 position : SV_Position;
    float3 normale : NORMAL;
    float2 uv : TEXCOORD0;
};

// Sorties par primitive : une valeur par triangle, sans interpolation.
struct Triangle
{
    float3 teinte : COLOR0;
    uint dalle : DALLE;
};

static const uint CARREAUX = 4;
static const uint SOMMETS = CARREAUX + 1;
static const float PAS = 1.0 / 64.0;

float3 Normale(float2 uv)
{
    float ouest = Relief.SampleLevel(Filtre, uv - float2(PAS, 0), 0);
    float est = Relief.SampleLevel(Filtre, uv + float2(PAS, 0), 0);
    float sud = Relief.SampleLevel(Filtre, uv - float2(0, PAS), 0);
    float nord = Relief.SampleLevel(Filtre, uv + float2(0, PAS), 0);
    return normalize(float3(ouest - est, 2 * PAS, sud - nord));
}

[outputtopology("triangle")]
[numthreads(25, 1, 1)]
void main(
    uint fil : SV_GroupThreadID,
    uint groupe : SV_GroupID,
    in payload Charge charge,
    out vertices Sommet sommets[25],
    out indices uint3 triangles[32],
    out primitives Triangle faces[32])
{
    SetMeshOutputCounts(SOMMETS * SOMMETS, 2 * CARREAUX * CARREAUX);

    uint indice = charge.dalles[groupe];
    Dalle dalle = Dalles[indice];

    // Un sommet par fil.
    float2 uv = float2(fil % SOMMETS, fil / SOMMETS) / CARREAUX;
    float3 local = float3(uv.x - 0.5, Relief.SampleLevel(Filtre, uv, 0), uv.y - 0.5);
    sommets[fil].position = mul(VueProjection, float4(dalle.centre + local * dalle.rayon, 1));
    sommets[fil].normale = Normale(uv);
    sommets[fil].uv = uv;

    // Deux triangles par carreau : les seize premiers fils en écrivent chacun un carreau.
    if (fil < CARREAUX * CARREAUX)
    {
        uint coin = (fil / CARREAUX) * SOMMETS + fil % CARREAUX;
        triangles[2 * fil] = uint3(coin, coin + SOMMETS, coin + 1);
        triangles[2 * fil + 1] = uint3(coin + 1, coin + SOMMETS, coin + SOMMETS + 1);

        Triangle face;
        face.teinte = 0.5 + 0.5 * float3(indice & 1, (indice >> 1) & 1, (indice >> 2) & 1);
        face.dalle = indice;
        faces[2 * fil] = face;
        faces[2 * fil + 1] = face;
    }
}
